// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.
//
// CustomAgentAndPolicyTests.cpp
//
// Covers two areas that were previously untested at the settings-model
// layer (see PR #123):
//
//   1. JSON round-trip of the custom-agent settings. A regression that
//      drops the "custom:" prefix from AcpAgent / DelegateAgent breaks
//      every downstream consumer that keys on the prefix (the
//      EffectiveAcpAgent policy gate, the launcher's command-line
//      resolver, and the custom-edit/delete UI gates). The first half
//      of this file asserts that these settings survive an unmodified
//      load.
//
//   2. The GPO policy matrix on EffectiveAcpAgent / EffectiveDelegateAgent.
//      AllowedAgents (registry REG_MULTI_SZ) only filters built-in agent
//      IDs; the custom: scheme is gated separately by AllowCustomAgents
//      (registry REG_DWORD). This file pins that behavior so a future
//      refactor of the policy gate doesn't silently change it.
//      Policy state is injected via GlobalAppSettings::_TestHookSetAgentPolicy
//      so the tests do not touch the user's registry.

#include "pch.h"

#include "../TerminalSettingsModel/GlobalAppSettings.h"
#include "../TerminalSettingsModel/CascadiaSettings.h"
#include "../TerminalSettingsModel/AcpRuntimeState.h"
#include "../TerminalSettingsModel/AgentProfileGenerator.h"
#include "../TerminalSettingsModel/DynamicProfileUtils.h"
#include "../TerminalSettingsModel/SettingsTelemetry.h"
#include "../TerminalSettingsModel/ActionArgs.h"
#include "../TerminalApp/AgentProviderTelemetry.h"
#include "../inc/AgentPolicy.h"
#include "../inc/AgentRegistry.h"
#include "../inc/AcpAgentCatalog.h"
#include "../inc/AcpModelUtils.h"
#include "../inc/CustomAcpAgentCommands.h"
#include "../inc/CustomModelProviderUtils.h"
#include "../inc/AgentProfileUtils.h"
#include "../inc/ProfileSplitPolicy.h"
#include "JsonTestClass.h"
#include <cstring>
#include <fstream>
#include <tuple>
#include <winioctl.h>

using namespace Microsoft::Console;
using namespace WEX::Logging;
using namespace WEX::TestExecution;
using namespace WEX::Common;
using namespace winrt::Microsoft::Terminal::Settings::Model;
namespace AgentPolicy = ::Microsoft::Terminal::Settings::Model::AgentPolicy;

namespace SettingsModelUnitTests
{
    static std::vector<std::wstring> ParseFullCommandLine(const std::wstring& command)
    {
        int argc = 0;
        wil::unique_hlocal_ptr<PWSTR[]> argv{ ::CommandLineToArgvW(command.c_str(), &argc) };
        THROW_LAST_ERROR_IF_NULL(argv.get());
        std::vector<std::wstring> arguments;
        for (int i = 0; i < argc; ++i)
        {
            arguments.emplace_back(argv[i]);
        }
        return arguments;
    }

    class CustomAgentAndPolicyTests : public JsonTestClass
    {
        TEST_CLASS(CustomAgentAndPolicyTests);

        // Round-trip tests
        TEST_METHOD(CustomAcpAgentRoundtrips);
        TEST_METHOD(InstalledAcpCatalogDiscovery);
        TEST_METHOD(InstalledAcpCatalogProjection);
        TEST_METHOD(InstalledAcpCatalogSelectionAndPolicy);
        TEST_METHOD(InstalledAcpCatalogSnapshotLifecycle);
        TEST_METHOD(InstalledAcpCatalogLaunchResolution);
        TEST_METHOD(AgentProfileSettingsRoundtrip);
        TEST_METHOD(AgentProfileLegacyPermissionModeIgnored);
        TEST_METHOD(AgentProfileAntigravitySettingsRoundtrip);
        TEST_METHOD(AgentProfileCommandQuoting);
        TEST_METHOD(AgentProfileNativeCommands);
        TEST_METHOD(AgentProfileResumeArguments);
        TEST_METHOD(CustomAgentNativeProfileGeneration);
        TEST_METHOD(CustomAgentOriginalProtectionSurvivesPolicy);
        TEST_METHOD(GeneratedAgentProfileGuidCompatibility);
        TEST_METHOD(AgentProfileOriginalCaseReload);
        TEST_METHOD(AgentProfileBuiltinOrphanProtectionReload);
        TEST_METHOD(AgentProfileStartingDirectoryMigration);
        TEST_METHOD(AgentProfileStartingDirectoryMigrationPreservesDefaults);
        TEST_METHOD(AgentProfileArgumentValidation);
        TEST_METHOD(AgentProfileUserArguments);
        TEST_METHOD(AgentProfileDiscoveryLifecycle);
        TEST_METHOD(AgentProfileDiscoveryExecutionAliases);
        TEST_METHOD(AgentProfileDiscoveryCacheLifecycle);
        TEST_METHOD(AgentProfileDiscoveryCacheFirstFailure);
        TEST_METHOD(AgentProfileNativeAllowlist);
        TEST_METHOD(AgentProfileUninstallPreservesOverrides);
        TEST_METHOD(AgentProfileGenerationPolicy);
        TEST_METHOD(AgentProfileBatchCommand);
        TEST_METHOD(AgentProfileSplitTargets);
        TEST_METHOD(CustomDelegateAgentRoundtrips);
        TEST_METHOD(CustomAgentCollectionsRoundtrip);
        TEST_METHOD(QuotedPathCustomCommandRoundtrips);
        TEST_METHOD(AgentTelemetryProviderBuckets);
        TEST_METHOD(AgentTelemetryProviderTransitions);
        TEST_METHOD(AgentTelemetryPolicyAndInPlaceChanges);
        TEST_METHOD(AgentTelemetryUnusedCustomInventory);
        TEST_METHOD(AgentTelemetryCustomInventoryDeduplicates);
        TEST_METHOD(AgentTelemetryPolicyCategories);
        TEST_METHOD(AgentTelemetryAppliedSettingsLifecycle);
        TEST_METHOD(AgentTelemetryProviderSnapshots);

        // Policy: AcpAgent
        TEST_METHOD(EffectiveAcpAgentEmptyStaysEmpty);
        TEST_METHOD(EffectiveAcpAgentBuiltInPassesWhenNoAllowlist);
        TEST_METHOD(EffectiveAcpAgentBuiltInPassesWhenInAllowlist);
        TEST_METHOD(EffectiveAcpAgentBuiltInBlockedWhenMissingFromAllowlist);
        TEST_METHOD(EffectiveAcpAgentBuiltInMatchIsCaseInsensitive);
        TEST_METHOD(EffectiveAcpAgentBuiltInBlockedByEmptyAllowlist);
        TEST_METHOD(EffectiveAcpAgentCustomPassesWhenNoCustomPolicy);
        TEST_METHOD(EffectiveAcpAgentCustomBlockedByCustomPolicy);
        TEST_METHOD(EffectiveAcpAgentCustomIgnoresAllowedAgentsAllowlist);

        // Policy: DelegateAgent (parallel matrix)
        TEST_METHOD(EffectiveDelegateAgentEmptyStaysEmpty);
        TEST_METHOD(EffectiveDelegateAgentBuiltInPassesWhenNoAllowlist);
        TEST_METHOD(EffectiveDelegateAgentBuiltInBlockedWhenMissingFromAllowlist);
        TEST_METHOD(EffectiveDelegateAgentCustomBlockedByCustomPolicy);
        TEST_METHOD(EffectiveDelegateAgentCustomIgnoresAllowedAgentsAllowlist);
        TEST_METHOD(NativeAgentCreationPolicyUsesCurrentSnapshot);
        void _NativeAgentCreationPolicyUsesCurrentSnapshot()
        {
            namespace Registry = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
            AgentPolicy::PolicySnapshot policy;
            VERIFY_IS_TRUE(Registry::IsNativeAgentProviderAllowed(L"copilot", policy));
            policy.allowedAgents.emplace();
            VERIFY_IS_FALSE(Registry::IsNativeAgentProviderAllowed(L"copilot", policy));
            VERIFY_IS_TRUE(Registry::IsNativeAgentProviderAllowed(L"custom:fixture", policy));
            policy.allowedAgents->insert(L"copilot");
            VERIFY_IS_TRUE(Registry::IsNativeAgentProviderAllowed(L"COPILOT", policy));
            policy.customAgents = AgentPolicy::PolicyState::Blocked;
            VERIFY_IS_FALSE(Registry::IsNativeAgentProviderAllowed(L"custom:fixture", policy));
            policy.customAgents = AgentPolicy::PolicyState::Allowed;
            VERIFY_IS_TRUE(Registry::IsNativeAgentProviderAllowed(L"custom:fixture", policy));
            VERIFY_IS_FALSE(Registry::IsNativeAgentProviderAllowed(L"unknown", policy));
        }

        // Lock-state mirroring
        TEST_METHOD(IsAgentPolicyLockedTracksAllowedAgents);
        TEST_METHOD(IsCustomAgentPolicyLockedTracksBlocked);

        // Built-in agent + feature settings round-trip
        TEST_METHOD(BuiltInAcpAgentRoundtrips);
        TEST_METHOD(BuiltInDelegateAgentRoundtrips);
        TEST_METHOD(AcpAndDelegateModelRoundtrip);
        TEST_METHOD(CustomModelProvidersRoundtrip);
        TEST_METHOD(CustomModelProviderContractNormalization);
        TEST_METHOD(CustomModelProviderContractFiltering);
        TEST_METHOD(CustomModelProviderSelectionPreservesUnsupportedContract);
        TEST_METHOD(CustomModelProviderDerivedNameSanitizesEndpoint);
        TEST_METHOD(CustomModelProviderEditorMergePreservesUnsupported);
        TEST_METHOD(CustomModelProviderMultiModelDisplay);
        TEST_METHOD(AcpRuntimeModelsAreScopedByAgent);
        TEST_METHOD(AgentPanePositionRoundtripsAndDefaults);
        TEST_METHOD(ShowTokenUsageAndCostRoundtripsAndDefaultsOn);
        TEST_METHOD(AgentSessionManagementRoundtripsDefaultsOnAndHonorsPolicy);
        TEST_METHOD(AutoErrorSettingsRoundtrip);
        TEST_METHOD(EffectiveAutoFixFalseWhenDetectionOff);
        TEST_METHOD(AutoFixPolicyPreservesErrorDetection);
        TEST_METHOD(AgentPaneYoloModeRoundtripsAndDefaults);
        TEST_METHOD(EffectiveAgentPaneYoloModeFalseForOpenCode);
        TEST_METHOD(EffectiveAgentPaneYoloModeFalseWhenDefaultAgentBlocked);
        TEST_METHOD(CanEnableAgentPaneYoloModeTracksPolicyAndProvider);
        TEST_METHOD(OpenCodeDefaultClearsStoredAgentPaneYoloMode);
        TEST_METHOD(EffectiveAgentPaneYoloModeFalseWhenPolicyBlocked);
        TEST_METHOD(PolicyBlockClearsStoredAgentPaneYoloMode);
        TEST_METHOD(IsYoloModePolicyLockedTracksBlocked);
        TEST_METHOD(YoloSettingsNoticeTracksSelectedProviderAndPreference);
        TEST_METHOD(PolicyChangeWatcherTargetsProductKey);
        TEST_METHOD(PolicyChangeWatcherObservesRecursiveMutation);
        TEST_METHOD(PolicyChangeWatcherTracksPolicyCreatedFromMissingAncestors);

        TEST_CLASS_CLEANUP(ClassCleanup)
        {
            // Defense in depth: never leave a test snapshot lying around
            // for the next test class to inherit.
            implementation::GlobalAppSettings::_TestHookResetAgentPolicy();
            implementation::GlobalAppSettings::_TestHookResetAcpAgentCatalog();
            return true;
        }

        TEST_METHOD_CLEANUP(MethodCleanup)
        {
            // Every test that calls const auto settings = MakeSettings({}); SetPolicy() should be followed by a
            // reset so the next test isn't poisoned by stale state.
            implementation::GlobalAppSettings::_TestHookResetAgentPolicy();
            implementation::GlobalAppSettings::_TestHookResetAcpAgentCatalog();
            return true;
        }

    private:
        // Build a minimal CascadiaSettings JSON with the supplied global
        // overrides spliced in. Profiles are required, so we provide one.
        static winrt::com_ptr<implementation::CascadiaSettings> MakeSettings(std::string_view globalsExtra)
        {
            const auto userJson = std::string{ R"({
                "defaultProfile": "{6239a42c-1111-49a3-80bd-e8fdd045185c}",
                "profiles": [
                    {
                        "name": "p0",
                        "guid": "{6239a42c-1111-49a3-80bd-e8fdd045185c}"
                    }
                ])" } +
                                  (globalsExtra.empty() ? "" : ("," + std::string{ globalsExtra })) +
                                  "}";
            return winrt::make_self<implementation::CascadiaSettings>(userJson, std::string_view{});
        }

        static std::shared_ptr<AgentPolicy::PolicySnapshot> MakePolicy(
            std::optional<std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>> allowedAgents = std::nullopt,
            AgentPolicy::PolicyState customAgents = AgentPolicy::PolicyState::NotConfigured,
            AgentPolicy::PolicyState yoloMode = AgentPolicy::PolicyState::NotConfigured,
            AgentPolicy::PolicyState autoFix = AgentPolicy::PolicyState::NotConfigured,
            AgentPolicy::PolicyState agentSessionHooks = AgentPolicy::PolicyState::NotConfigured)
        {
            auto snap = std::make_shared<AgentPolicy::PolicySnapshot>();
            snap->allowedAgents = std::move(allowedAgents);
            snap->customAgents = customAgents;
            snap->yoloMode = yoloMode;
            snap->agentSessionHooks = agentSessionHooks;
            snap->autoFix = autoFix;
            return snap;
        }

        // Install a policy snapshot in the SettingsModel DLL for the
        // remainder of the test.
        //
        // IMPORTANT: Must be called AFTER MakeSettings(). CascadiaSettings'
        // load path calls AgentPolicy::Reload() which reads the real
        // registry and clobbers any test snapshot installed beforehand.
        static void SetPolicy(std::shared_ptr<const AgentPolicy::PolicySnapshot> snap)
        {
            implementation::GlobalAppSettings::_TestHookSetAgentPolicy(std::move(snap));
        }
    };

    void CustomAgentAndPolicyTests::InstalledAcpCatalogDiscovery()
    {
        namespace Catalog = ::Microsoft::Terminal::Settings::Model::AcpAgentCatalog;
        GUID guid;
        THROW_IF_FAILED(CoCreateGuid(&guid));
        const auto root = std::filesystem::current_path() / (L"Installed ACP " + Utils::GuidToString(guid));
        std::filesystem::create_directory(root);
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        const auto add = [&](const wchar_t* name) { std::ofstream{ root / name }.put('\n'); };
        // Inert files only. Discovery must never run these "executables".
        for (const auto name : { L"node.exe", L"npx.cmd", L"python.exe", L"uvx.exe", L"unknown-agent.exe" })
        {
            add(name);
        }
        VERIFY_IS_TRUE(Catalog::Discover(root.c_str()).empty());
        std::filesystem::create_directory(root / L"cline.exe");
        VERIFY_IS_TRUE(Catalog::Discover(root.c_str()).empty());
        add(L"cline.cmd");
        add(L"bob.exe");
        add(L"amp-acp.exe");
        add(L"pi-acp.cmd");
        auto installed = Catalog::Discover(root.c_str());
        // Adapter alone is insufficient when its provider executable is needed.
        VERIFY_ARE_EQUAL(size_t{ 2 }, installed.size());
        const auto cline = Catalog::Find(L"custom:acp-registry:cline");
        VERIFY_IS_NULL(Catalog::Find(L"custom:acp-registry-cline"));
        VERIFY_IS_NOT_NULL(cline);
        const auto argv = ParseFullCommandLine(Catalog::Command(*cline, root.c_str()));
        VERIFY_ARE_EQUAL(size_t{ 2 }, argv.size());
        VERIFY_ARE_EQUAL((root / L"cline.cmd").native(), argv[0]);
        VERIFY_ARE_EQUAL(std::wstring{ L"--acp" }, argv[1]);
        add(L"amp.cmd");
        add(L"pi.exe");
        installed = Catalog::Discover(root.c_str());
        VERIFY_ARE_EQUAL(size_t{ 4 }, installed.size());
        std::filesystem::remove(root / L"cline.cmd");
        VERIFY_IS_TRUE(Catalog::Command(*cline, root.c_str()).empty());
        const auto poolside = Catalog::Find(L"custom:acp-registry:poolside");
        VERIFY_IS_NOT_NULL(poolside);
        const auto archiveName = std::wstring{ Catalog::PoolsideArchiveExecutable } + L".exe";
        const auto wrongArchiveName = Catalog::PoolsideArchiveExecutable == L"pool-windows-arm64" ?
                                          L"pool-windows-amd64.exe" :
                                          L"pool-windows-arm64.exe";
        add(wrongArchiveName);
        VERIFY_IS_TRUE(Catalog::Command(*poolside, root.c_str()).empty());
        add(archiveName.c_str());
        VERIFY_ARE_EQUAL((root / archiveName).native(), ParseFullCommandLine(Catalog::Command(*poolside, root.c_str()))[0]);
        add(L"pool.cmd");
        const auto poolArguments = ParseFullCommandLine(Catalog::Command(*poolside, root.c_str()));
        VERIFY_ARE_EQUAL((root / L"pool.cmd").native(), poolArguments[0]);
        VERIFY_ARE_EQUAL(std::wstring{ L"acp" }, poolArguments[1]);
        installed = Catalog::Discover(root.c_str());
        VERIFY_ARE_EQUAL(ptrdiff_t{ 1 }, std::ranges::count_if(installed, [&](const auto& agent) { return agent.metadata == poolside; }));
        std::filesystem::remove(root / L"pool.cmd");
        std::filesystem::remove(root / archiveName);
        VERIFY_IS_TRUE(Catalog::Command(*poolside, root.c_str()).empty());
        for (const auto& agent : Catalog::Agents)
        {
            VERIFY_IS_FALSE(::Microsoft::Terminal::Settings::Model::AgentRegistry::SupportsSessionHooks(Catalog::Id(agent)));
        }
    }

    void CustomAgentAndPolicyTests::InstalledAcpCatalogProjection()
    {
        namespace Catalog = ::Microsoft::Terminal::Settings::Model::AcpAgentCatalog;
        const auto globals = MakeSettings({})->GlobalSettings();
        SetPolicy(MakePolicy());
        size_t detections = 0;
        implementation::GlobalAppSettings::_TestHookSetAcpAgentDetector([&]() {
            ++detections;
            std::vector<Catalog::InstalledAgent> installed;
            for (const auto& agent : Catalog::Agents)
            {
                installed.push_back({ &agent, L"\"C:\\inert fixture\\" + std::wstring{ agent.executable } + L".exe\"" });
            }
            return installed;
        });
        globals.InitializeAcpAgentCatalog();
        VERIFY_ARE_EQUAL(30u, globals.InstalledAcpAgents().Size());
        Json::Value settings{ Json::objectValue };
        settings["acpCustomCommands"].append("user-owned-agent --stdio");
        settings["acpCustomCommands"].append("acp-registry-cline.cmd --manual");
        settings["acpAgent"] = "custom:acp-registry:cline";
        const auto before = settings.toStyledString();
        const auto commands = ::Microsoft::Terminal::Settings::Model::ProjectCustomAcpAgentCommands(settings);
        VERIFY_ARE_EQUAL(2u, commands.size());
        VERIFY_ARE_EQUAL(std::string{ "user-owned-agent --stdio" }, commands["custom:user-owned-agent"].asString());
        VERIFY_ARE_EQUAL(std::string{ "acp-registry-cline.cmd --manual" }, commands["custom:acp-registry-cline"].asString());
        // All choices are visible, but none becomes an implicit runtime/history
        // initialization candidate. The selected pane carries its trusted command.
        for (const auto& agent : Catalog::Agents)
        {
            VERIFY_IS_FALSE(commands.isMember(winrt::to_string(Catalog::Id(agent))));
        }
        VERIFY_ARE_EQUAL(before, settings.toStyledString());
        VERIFY_IS_FALSE(settings.isMember("acpNamedCustomCommands"));
        VERIFY_IS_FALSE(settings.isMember("profiles"));
        for (size_t poll = 0; poll < 20; ++poll)
        {
            VERIFY_ARE_EQUAL(2u, ::Microsoft::Terminal::Settings::Model::ProjectCustomAcpAgentCommands(settings).size());
        }
        VERIFY_ARE_EQUAL(size_t{ 1 }, detections);
    }

    void CustomAgentAndPolicyTests::InstalledAcpCatalogSnapshotLifecycle()
    {
        namespace Catalog = ::Microsoft::Terminal::Settings::Model::AcpAgentCatalog;
        const auto globals = MakeSettings(R"("acpAgent":"custom:acp-registry:bob")")->GlobalSettings();
        const auto anotherSettingsOwner = MakeSettings(R"("acpAgent":"custom:acp-registry:bob")")->GlobalSettings();
        SetPolicy(MakePolicy());
        size_t detections = 0;
        bool bobInstalled = false;
        const auto bob = Catalog::Find(L"custom:acp-registry:bob");
        const auto cline = Catalog::Find(L"custom:acp-registry:cline");
        implementation::GlobalAppSettings::_TestHookSetAcpAgentDetector([&]() {
            ++detections;
            std::vector<Catalog::InstalledAgent> installed{ { cline, L"\"C:\\inert\\cline.cmd\" --acp" } };
            if (bobInstalled)
            {
                installed.push_back({ bob, L"\"C:\\inert\\bob.exe\" acp" });
            }
            return installed;
        });
        // Properties cannot lazily start discovery, even before startup.
        VERIFY_ARE_EQUAL(winrt::hstring{ Catalog::Id(*bob) }, globals.EffectiveAcpAgent());
        VERIFY_ARE_EQUAL(0u, globals.InstalledAcpAgents().Size());
        VERIFY_ARE_EQUAL(size_t{ 0 }, detections);
        globals.InitializeAcpAgentCatalog();
        VERIFY_ARE_EQUAL(size_t{ 1 }, detections);
        // Other settings clones/windows, repeated startup and new-tab consumers
        // all address the same SettingsModel process owner, not their own cache.
        for (size_t tab = 0; tab < 8; ++tab)
        {
            anotherSettingsOwner.InitializeAcpAgentCatalog();
            VERIFY_ARE_EQUAL(1u, anotherSettingsOwner.InstalledAcpAgents().Size());
            VERIFY_ARE_EQUAL(winrt::hstring{ Catalog::Id(*bob) }, anotherSettingsOwner.EffectiveAcpAgent());
        }
        VERIFY_ARE_EQUAL(size_t{ 1 }, detections);
        // Genuine entry invokes the same gate used by MainPage navigation.
        Catalog::RefreshOnAgentsPageEntry(false, [&]() { globals.RefreshAcpAgentCatalog(); });
        VERIFY_ARE_EQUAL(size_t{ 2 }, detections);
        bobInstalled = true;
        Json::Value config{ Json::objectValue };
        config["acpCustomCommands"].append("user-owned-agent --stdio");
        for (size_t interaction = 0; interaction < 20; ++interaction)
        {
            // Dropdown/property reads and the exact existing configuration
            // projection used by wtcli do not observe a newly installed agent.
            VERIFY_ARE_EQUAL(1u, globals.InstalledAcpAgents().Size());
            VERIFY_ARE_EQUAL(winrt::hstring{ Catalog::Id(*bob) }, globals.EffectiveAcpAgent());
            VERIFY_IS_TRUE(globals.EffectiveAcpCustomCommand().empty());
            VERIFY_ARE_EQUAL(1u, ::Microsoft::Terminal::Settings::Model::ProjectCustomAcpAgentCommands(config).size());
        }
        VERIFY_ARE_EQUAL(size_t{ 2 }, detections);
        // Actual MainPage entry gate: reload (including failed TryUpdateSettings)
        // and Reset reconstruct Agents while it is still the current frame page.
        Catalog::RefreshOnAgentsPageEntry(true, [&]() { globals.RefreshAcpAgentCatalog(); });
        Catalog::RefreshOnAgentsPageEntry(true, [&]() { anotherSettingsOwner.RefreshAcpAgentCatalog(); });
        VERIFY_ARE_EQUAL(size_t{ 2 }, detections);
        VERIFY_ARE_EQUAL(1u, globals.InstalledAcpAgents().Size());
        // Navigate away/reenter Agents: the installation is now discovered once.
        Catalog::RefreshOnAgentsPageEntry(false, [&]() { anotherSettingsOwner.RefreshAcpAgentCatalog(); });
        VERIFY_ARE_EQUAL(size_t{ 3 }, detections);
        VERIFY_ARE_EQUAL(2u, globals.InstalledAcpAgents().Size());
        VERIFY_ARE_EQUAL(winrt::hstring{ Catalog::Id(*bob) }, globals.EffectiveAcpAgent());
        const auto command = globals.EffectiveAcpCustomCommand();
        bobInstalled = false;
        VERIFY_ARE_EQUAL(command, anotherSettingsOwner.EffectiveAcpCustomCommand());
        anotherSettingsOwner.InitializeAcpAgentCatalog();
        VERIFY_ARE_EQUAL(size_t{ 3 }, detections);
        // Uninstall also takes effect only at the next permitted refresh.
        globals.RefreshAcpAgentCatalog();
        VERIFY_ARE_EQUAL(size_t{ 4 }, detections);
        globals.AcpCustomCommand(L"unrelated-command --stdio");
        VERIFY_ARE_EQUAL(winrt::hstring{ Catalog::Id(*bob) }, globals.EffectiveAcpAgent());
        VERIFY_IS_TRUE(globals.EffectiveAcpCustomCommand().empty());
        SetPolicy(MakePolicy(std::nullopt, AgentPolicy::PolicyState::Blocked));
        globals.RefreshAcpAgentCatalog();
        VERIFY_IS_TRUE(globals.InstalledAcpAgents().Size() == 0);
        VERIFY_ARE_EQUAL(size_t{ 4 }, detections);
    }

    void CustomAgentAndPolicyTests::InstalledAcpCatalogLaunchResolution()
    {
        namespace Catalog = ::Microsoft::Terminal::Settings::Model::AcpAgentCatalog;
        namespace Models = ::Microsoft::Terminal::AcpModels;
        SetPolicy(MakePolicy());
        const auto globals = MakeSettings(R"("acpAgent":"custom:acp-registry:bob")")->GlobalSettings();
        const auto bob = Catalog::Find(L"custom:acp-registry:bob");
        bool installed = false;
        implementation::GlobalAppSettings::_TestHookSetAcpAgentDetector([&]() {
            std::vector<Catalog::InstalledAgent> agents;
            if (installed)
            {
                agents.push_back({ bob, L"\"C:\\inert\\bob.exe\" acp" });
            }
            return agents;
        });
        globals.InitializeAcpAgentCatalog();
        size_t fallbacks = 0;
        size_t builtinCommands = 0;
        const auto resolve = [&]() {
            return Models::ResolveEffectiveCommandLine(
                std::wstring_view{ globals.EffectiveAcpAgent() },
                std::wstring_view{ globals.EffectiveAcpCustomCommand() },
                [&]() {
                    ++fallbacks;
                    return std::wstring{ L"copilot" };
                },
                [&](const std::wstring_view id) {
                    ++builtinCommands;
                    return Models::BuildAgentCommandLine(id);
                });
        };
        // Actual production launch resolver, not just a property assertion:
        // an unavailable explicit choice must not auto-detect another provider.
        globals.AcpCustomCommand(L"unrelated-command --stdio");
        VERIFY_IS_TRUE(resolve().empty());
        VERIFY_ARE_EQUAL(size_t{ 0 }, fallbacks);
        VERIFY_ARE_EQUAL(size_t{ 0 }, builtinCommands);
        installed = true;
        globals.RefreshAcpAgentCatalog();
        VERIFY_ARE_EQUAL(std::wstring{ L"\"C:\\inert\\bob.exe\" acp" }, resolve());
        VERIFY_ARE_EQUAL(resolve(), Models::BuildProbeCommandLine(globals.EffectiveAcpCustomCommand()));
        installed = false;
        globals.RefreshAcpAgentCatalog();
        VERIFY_IS_TRUE(resolve().empty());
        VERIFY_ARE_EQUAL(size_t{ 0 }, fallbacks);
        VERIFY_ARE_EQUAL(size_t{ 0 }, builtinCommands);
        // A saved ID from a newer/removed catalog is still an explicit catalog
        // choice, not a handwritten command or an executable to probe.
        for (const auto id : { L"custom:acp-registry:unknown-future-agent", L"custom:acp-registry:" })
        {
            globals.AcpAgent(id);
            globals.AcpModel(L"saved-catalog-model");
            VERIFY_ARE_EQUAL(winrt::hstring{ id }, globals.EffectiveAcpAgent());
            VERIFY_IS_TRUE(globals.EffectiveAcpCustomCommand().empty());
            VERIFY_IS_TRUE(resolve().empty());
            VERIFY_IS_TRUE(Models::BuildProbeCommandLine(globals.EffectiveAcpAgent()).empty());
            VERIFY_ARE_EQUAL(winrt::hstring{ L"saved-catalog-model" }, globals.AcpModel());
        }
        VERIFY_IS_TRUE(Models::BuildProbeCommandLine(L"custom:acp-registry:bob").empty());
        // A similarly named original handwritten ID is not in the namespace.
        globals.AcpAgent(L"custom:acp-registry-bob");
        VERIFY_ARE_EQUAL(std::wstring{ L"unrelated-command --stdio" }, resolve());
        VERIFY_ARE_EQUAL(size_t{ 0 }, fallbacks);
        VERIFY_ARE_EQUAL(size_t{ 0 }, builtinCommands);
        // No selection still uses the existing allowed built-in fallback.
        globals.AcpAgent(L"");
        VERIFY_ARE_EQUAL(std::wstring{ L"copilot --acp --stdio" }, resolve());
        VERIFY_ARE_EQUAL(size_t{ 1 }, fallbacks);
        VERIFY_ARE_EQUAL(size_t{ 1 }, builtinCommands);
        globals.AcpAgent(L"gemini");
        VERIFY_ARE_EQUAL(std::wstring{ L"gemini --acp" }, resolve());
        VERIFY_ARE_EQUAL(size_t{ 1 }, fallbacks);
        VERIFY_ARE_EQUAL(size_t{ 2 }, builtinCommands);
    }

    void CustomAgentAndPolicyTests::InstalledAcpCatalogSelectionAndPolicy()
    {
        namespace Catalog = ::Microsoft::Terminal::Settings::Model::AcpAgentCatalog;
        GUID guid;
        THROW_IF_FAILED(CoCreateGuid(&guid));
        const auto root = std::filesystem::current_path() / (L"ACP Selection " + Utils::GuidToString(guid));
        std::filesystem::create_directory(root);
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        const auto originalPath = wil::TryGetEnvironmentVariableW<std::wstring>(L"PATH");
        const auto restorePath = wil::scope_exit([&]() { SetEnvironmentVariableW(L"PATH", originalPath.c_str()); });
        THROW_IF_WIN32_BOOL_FALSE(SetEnvironmentVariableW(L"PATH", root.c_str()));
        std::ofstream{ root / L"stakpak.exe" }.put('\n');
        const auto settings = MakeSettings(R"("acpAgent":"custom:acp-registry:stakpak","agentSessionManagementEnabled":false)");
        // Hook policy and an empty BUILT-IN allowlist must not require new hooks
        // or inadvertently promote catalog IDs to built-ins.
        SetPolicy(MakePolicy(std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{},
                             AgentPolicy::PolicyState::NotConfigured,
                             AgentPolicy::PolicyState::NotConfigured,
                             AgentPolicy::PolicyState::NotConfigured,
                             AgentPolicy::PolicyState::Blocked));
        const auto globals = settings->GlobalSettings();
        globals.InitializeAcpAgentCatalog();
        VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:acp-registry:stakpak" }, globals.EffectiveAcpAgent());
        const auto command = globals.EffectiveAcpCustomCommand();
        VERIFY_ARE_EQUAL(winrt::hstring{ L"\"" + (root / L"stakpak.exe").native() + L"\" acp" }, command);
        VERIFY_IS_TRUE(globals.AcpCustomCommand().empty());
        VERIFY_ARE_EQUAL(0u, globals.AcpCustomCommands().Size());
        std::vector<winrt::com_ptr<implementation::Profile>> profiles;
        AgentProfileGenerator generator{ winrt::get_self<implementation::GlobalAppSettings>(globals) };
        generator.GenerateProfiles(profiles);
        VERIFY_IS_TRUE(std::ranges::none_of(profiles, [](const auto& profile) {
            return std::wstring_view{ profile->AgentProfileId() }.starts_with(L"custom:acp-registry:");
        }));
        SetPolicy(MakePolicy(std::nullopt, AgentPolicy::PolicyState::Blocked));
        VERIFY_IS_TRUE(globals.EffectiveAcpAgent().empty());
        VERIFY_IS_TRUE(globals.EffectiveAcpCustomCommand().empty());
        SetPolicy(MakePolicy());
        std::filesystem::remove(root / L"stakpak.exe");
        // The old command remains stable until the explicit Agents-page refresh.
        VERIFY_ARE_EQUAL(command, globals.EffectiveAcpCustomCommand());
        globals.RefreshAcpAgentCatalog();
        const auto originalDirectory = std::filesystem::current_path();
        const auto restoreDirectory = wil::scope_exit([&]() { std::filesystem::current_path(originalDirectory); });
        const auto uninstalledDirectory = root / L"Not On PATH";
        std::filesystem::create_directory(uninstalledDirectory);
        std::ofstream{ uninstalledDirectory / L"stakpak.exe" }.put('\n');
        std::filesystem::current_path(uninstalledDirectory);
        VERIFY_IS_TRUE(Catalog::Executable(L"stakpak", L"").empty());
        VERIFY_IS_TRUE(Catalog::Executable(L"stakpak", L";").empty());
        globals.AcpCustomCommand(L"wrong-unrelated-command --stdio");
        // A matching file in a workspace is not an installed agent. A saved
        // unavailable selection must not resolve it or a stale custom command.
        VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:acp-registry:stakpak" }, globals.EffectiveAcpAgent());
        VERIFY_IS_TRUE(globals.EffectiveAcpCustomCommand().empty());
        globals.AcpAgent(L"custom:user-owned-agent");
        VERIFY_ARE_EQUAL(winrt::hstring{ L"wrong-unrelated-command --stdio" }, globals.EffectiveAcpCustomCommand());
    }

    void CustomAgentAndPolicyTests::AgentTelemetryProviderBuckets()
    {
        using namespace implementation::AgentSettingsTelemetry;
        for (const auto id : { L"copilot", L"claude", L"codex", L"gemini", L"opencode", L"antigravity" })
        {
            VERIFY_ARE_EQUAL(winrt::to_string(id), std::string{ ProviderId(id) });
        }
        VERIFY_ARE_EQUAL(std::string{ "none" }, std::string{ ProviderId(L"") });
        VERIFY_ARE_EQUAL(std::string{ "custom" }, std::string{ ProviderId(L"custom:private-agent --secret") });
        VERIFY_ARE_EQUAL(std::string{ "unknown" }, std::string{ ProviderId(L"private-agent --secret") });
        VERIFY_ARE_EQUAL(std::string{ "unknown" }, std::string{ ProviderId(L"custom") });
        VERIFY_ARE_EQUAL(std::string{ "unknown" }, std::string{ ProviderId(L"agy --model private") });
    }

    void CustomAgentAndPolicyTests::AgentTelemetryProviderTransitions()
    {
        using namespace implementation::AgentSettingsTelemetry;
        VERIFY_IS_FALSE(GetProviderChange(L"copilot", L"copilot").has_value());
        VERIFY_IS_FALSE(GetProviderChange(L"", L"").has_value());
        VERIFY_IS_FALSE(GetProviderChange(L"custom:one", L"custom:one").has_value());
        const auto builtin = GetProviderChange(L"copilot", L"claude");
        VERIFY_IS_TRUE(builtin.has_value());
        VERIFY_ARE_EQUAL(std::string{ "copilot" }, std::string{ builtin->from });
        VERIFY_ARE_EQUAL(std::string{ "claude" }, std::string{ builtin->to });
        const auto custom = GetProviderChange(L"custom:one", L"custom:two");
        VERIFY_IS_TRUE(custom.has_value());
        VERIFY_ARE_EQUAL(std::string{ "custom" }, std::string{ custom->from });
        VERIFY_ARE_EQUAL(std::string{ "custom" }, std::string{ custom->to });
        const auto cleared = GetProviderChange(L"custom:two", L"");
        VERIFY_IS_TRUE(cleared.has_value());
        VERIFY_ARE_EQUAL(std::string{ "none" }, std::string{ cleared->to });
    }

    void CustomAgentAndPolicyTests::AgentTelemetryAppliedSettingsLifecycle()
    {
        using namespace implementation::AgentSettingsTelemetry;
        for (const auto initialSucceeded : { false, true })
        {
            ::TerminalApp::AgentProviderTelemetryBaseline baseline;
            const auto globals = initialSucceeded ?
                                     MakeSettings(R"("acpAgent":"codex","delegateAgent":"gemini")")->GlobalSettings() :
                                     implementation::CascadiaSettings::LoadDefaults().GlobalSettings();
            const auto initialPrimary = globals.AcpAgent();
            const auto initialDelegate = globals.DelegateAgent();

            // A failed initial load applies defaults; neither startup path is a change.
            VERIFY_IS_FALSE(baseline.ObserveAppliedSettings({ initialPrimary, initialDelegate }).has_value());

            globals.AcpAgent(L"claude");
            const auto recovered = baseline.ObserveAppliedSettings({ globals.AcpAgent(), globals.DelegateAgent() });
            VERIFY_IS_TRUE(recovered.has_value());
            VERIFY_ARE_EQUAL(initialPrimary, recovered->primary);
            VERIFY_ARE_EQUAL(initialDelegate, recovered->delegate);
            const auto change = GetProviderChange(recovered->primary, globals.AcpAgent());
            VERIFY_IS_TRUE(change.has_value());
            VERIFY_ARE_EQUAL(std::string{ "claude" }, std::string{ change->to });
            VERIFY_IS_FALSE(GetProviderChange(recovered->delegate, globals.DelegateAgent()).has_value());

            const auto unchanged = baseline.ObserveAppliedSettings({ L"claude", initialDelegate });
            VERIFY_IS_TRUE(unchanged.has_value());
            VERIFY_IS_FALSE(GetProviderChange(unchanged->primary, L"claude").has_value());
            VERIFY_ARE_EQUAL(initialDelegate, unchanged->delegate);

            const auto customFirst = baseline.ObserveAppliedSettings({ L"custom:first", L"custom:delegate-first" });
            VERIFY_IS_TRUE(customFirst.has_value());
            VERIFY_ARE_EQUAL(winrt::hstring{ L"claude" }, customFirst->primary);
            const auto customNext = baseline.ObserveAppliedSettings({ L"custom:second", L"custom:delegate-second" });
            VERIFY_IS_TRUE(customNext.has_value());
            VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:first" }, customNext->primary);
            VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:delegate-first" }, customNext->delegate);
            VERIFY_IS_TRUE(GetProviderChange(customNext->primary, L"custom:second").has_value());
            VERIFY_IS_TRUE(GetProviderChange(customNext->delegate, L"custom:delegate-second").has_value());
        }
    }

    void CustomAgentAndPolicyTests::AgentTelemetryProviderSnapshots()
    {
        using namespace implementation::AgentSettingsTelemetry;
        const auto settings = MakeSettings(R"(
            "acpAgent":"copilot",
            "acpCustomCommands":["unused --acp"],
            "delegateAgent":"custom:delegate",
            "delegateCustomCommands":["delegate --stdio"])");
        SetPolicy(MakePolicy(std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{}, AgentPolicy::PolicyState::Blocked));
        const auto globals = settings->GlobalSettings();
        const auto primary = GetProviderSnapshot(globals, true);
        const auto delegate = GetProviderSnapshot(globals, false);
        VERIFY_ARE_EQUAL(std::string{ "copilot" }, std::string{ primary.configured });
        VERIFY_ARE_EQUAL(std::string{ "none" }, std::string{ primary.effective });
        VERIFY_ARE_EQUAL(uint32_t{ 1 }, primary.custom.count);
        VERIFY_IS_FALSE(primary.custom.selectedCommandConfigured);
        VERIFY_ARE_EQUAL(std::string{ "custom" }, std::string{ delegate.configured });
        VERIFY_ARE_EQUAL(std::string{ "none" }, std::string{ delegate.effective });
        VERIFY_ARE_EQUAL(uint32_t{ 1 }, delegate.custom.count);
        VERIFY_IS_TRUE(delegate.custom.selectedCommandConfigured);

        const auto inherited = winrt::get_self<implementation::GlobalAppSettings>(globals)->CreateChild().as<GlobalAppSettings>();
        const auto inheritedPrimary = GetProviderSnapshot(inherited, true);
        const auto inheritedDelegate = GetProviderSnapshot(inherited, false);
        VERIFY_ARE_EQUAL(std::string{ primary.configured }, std::string{ inheritedPrimary.configured });
        VERIFY_ARE_EQUAL(primary.custom.count, inheritedPrimary.custom.count);
        VERIFY_ARE_EQUAL(std::string{ delegate.configured }, std::string{ inheritedDelegate.configured });
        VERIFY_IS_TRUE(inheritedDelegate.custom.selectedCommandConfigured);
    }

    void CustomAgentAndPolicyTests::AgentTelemetryPolicyAndInPlaceChanges()
    {
        using namespace implementation::AgentSettingsTelemetry;
        const auto settings = MakeSettings(R"("acpAgent":"copilot","delegateAgent":"custom:delegate")");
        const auto globals = settings->GlobalSettings();
        const auto previousAcp = globals.AcpAgent();
        const auto previousDelegate = globals.DelegateAgent();
        SetPolicy(MakePolicy(std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{}, AgentPolicy::PolicyState::Blocked));
        VERIFY_IS_TRUE(globals.EffectiveAcpAgent().empty());
        VERIFY_IS_TRUE(globals.EffectiveDelegateAgent().empty());
        VERIFY_IS_FALSE(GetProviderChange(previousAcp, globals.AcpAgent()).has_value());
        VERIFY_IS_FALSE(GetProviderChange(previousDelegate, globals.DelegateAgent()).has_value());

        globals.AcpAgent(L"claude");
        const auto change = GetProviderChange(previousAcp, globals.AcpAgent());
        VERIFY_IS_TRUE(change.has_value());
        VERIFY_ARE_EQUAL(std::string{ "copilot" }, std::string{ change->from });
        VERIFY_ARE_EQUAL(std::string{ "claude" }, std::string{ change->to });
        VERIFY_IS_FALSE(GetProviderChange(previousDelegate, globals.DelegateAgent()).has_value());
    }

    void CustomAgentAndPolicyTests::AgentTelemetryUnusedCustomInventory()
    {
        using namespace implementation::AgentSettingsTelemetry;
        const auto settings = MakeSettings(R"(
            "acpAgent":"copilot",
            "acpCustomCommands":["unused-one --acp","unused-two --acp"],
            "acpCustomCommand":"legacy-unused --acp",
            "delegateAgent":"custom:delegate",
            "delegateCustomCommands":["delegate --stdio"])");
        const auto globals = settings->GlobalSettings();
        const auto primary = GetCustomInventory(globals.AcpAgent(), globals.AcpCustomCommand(), globals.AcpCustomCommands());
        VERIFY_ARE_EQUAL(uint32_t{ 3 }, primary.count);
        VERIFY_IS_FALSE(primary.selectedCommandConfigured);
        const auto delegate = GetCustomInventory(globals.DelegateAgent(), globals.DelegateCustomCommand(), globals.DelegateCustomCommands());
        VERIFY_ARE_EQUAL(uint32_t{ 1 }, delegate.count);
        VERIFY_IS_TRUE(delegate.selectedCommandConfigured);

        const auto missing = GetCustomInventory(L"custom:missing", L"", nullptr);
        VERIFY_ARE_EQUAL(uint32_t{ 0 }, missing.count);
        VERIFY_IS_FALSE(missing.selectedCommandConfigured);
    }

    void CustomAgentAndPolicyTests::AgentTelemetryCustomInventoryDeduplicates()
    {
        using namespace implementation::AgentSettingsTelemetry;
        const auto commands = winrt::single_threaded_vector<winrt::hstring>(
            { L"helper.cmd --old", L"helper.exe --new", L"", L" \t", L"\"\" --invalid", L"\"C:\\Program Files\\other.exe\" --acp" });
        const auto inventory = GetCustomInventory(L"custom:helper", L"helper.bat --legacy", commands);
        VERIFY_ARE_EQUAL(uint32_t{ 2 }, inventory.count);
        VERIFY_IS_TRUE(inventory.selectedCommandConfigured);
    }

    void CustomAgentAndPolicyTests::AgentTelemetryPolicyCategories()
    {
        using namespace implementation::AgentSettingsTelemetry;
        for (const auto custom : { AgentPolicy::PolicyState::NotConfigured, AgentPolicy::PolicyState::Allowed, AgentPolicy::PolicyState::Blocked })
        {
            for (const auto allowlistKind : { 0, 1, 2 })
            {
                auto policy = MakePolicy(std::nullopt, custom);
                if (allowlistKind != 0)
                {
                    policy->allowedAgents.emplace();
                    if (allowlistKind == 2)
                    {
                        policy->allowedAgents->insert(L"private-agent-never-emitted");
                    }
                }
                const auto summary = SummarizePolicy(*policy);
                VERIFY_ARE_EQUAL(std::string{ allowlistKind == 0 ? "not_configured" : (allowlistKind == 1 ? "empty" : "allowlist") }, std::string{ summary.allowedAgentsCategory });
                VERIFY_ARE_EQUAL(std::string{ custom == AgentPolicy::PolicyState::NotConfigured ? "not_configured" : (custom == AgentPolicy::PolicyState::Allowed ? "allowed" : "blocked") }, std::string{ summary.allowCustomAgentsCategory });
            }
        }
    }

    // ── Round-trip ──────────────────────────────────────────────────────

    void CustomAgentAndPolicyTests::AgentProfileSettingsRoundtrip()
    {
        Json::Value json{ Json::objectValue };
        json["agentProfile.id"] = "claude";
        json["agentProfile.model"] = "example-model";
        json["agentProfile.permissionMode"] = "plan";
        json["agentProfile.arguments"] = "--add-dir \"C:\\source tree\"";
        json["agentProfile.resumeArguments"] = "--resume";
        json["defaultSplitProfile"] = "default";
        auto parent = implementation::Profile::FromJson(json);
        auto child = winrt::make_self<implementation::Profile>();
        child->AddLeastImportantParent(parent);
        VERIFY_ARE_EQUAL(winrt::hstring{ L"claude" }, child->AgentProfileId());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"example-model" }, child->AgentProfileModel());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"default" }, child->DefaultSplitProfile());
        child->AgentProfileModel(L"override");
        VERIFY_ARE_EQUAL(winrt::hstring{ L"override" }, child->AgentProfileModel());
        child->ClearAgentProfileModel();
        VERIFY_ARE_EQUAL(winrt::hstring{ L"example-model" }, child->AgentProfileModel());
        const auto copy = parent->CopySettings();
        const auto restored = implementation::Profile::FromJson(copy->ToJson());
        VERIFY_ARE_EQUAL(parent->AgentProfileId(), restored->AgentProfileId());
        VERIFY_IS_FALSE(copy->ToJson().isMember("agentProfile.permissionMode"));
        VERIFY_ARE_EQUAL(parent->AgentProfileArguments(), restored->AgentProfileArguments());
        VERIFY_ARE_EQUAL(parent->AgentProfileResumeArguments(), restored->AgentProfileResumeArguments());
        VERIFY_ARE_EQUAL(std::wstring{ L"\"claude.exe\" \"--model\" \"example-model\" \"--add-dir\" \"C:\\source tree\"" },
                         ::Microsoft::Terminal::AgentProfiles::Command(*restored, false, L""));
        VERIFY_IS_TRUE(::Microsoft::Terminal::AgentProfiles::IsManaged(*restored));
        restored->Commandline(L"claude --model edited");
        VERIFY_IS_FALSE(::Microsoft::Terminal::AgentProfiles::IsManaged(*restored));
        VERIFY_ARE_EQUAL(std::string{ "claude --model edited" }, restored->ToJson()["commandline"].asString());
        restored->ClearCommandline();
        VERIFY_IS_TRUE(::Microsoft::Terminal::AgentProfiles::IsManaged(*restored));
        VERIFY_ARE_EQUAL(winrt::hstring{ L"claude" }, parent->AgentProfileId());
    }

    void CustomAgentAndPolicyTests::AgentProfileLegacyPermissionModeIgnored()
    {
        namespace Agents = ::Microsoft::Terminal::AgentProfiles;
        auto user = VerifyParseSucceeded(R"({
            "defaultProfile":"{00000000-0000-0000-0000-000000000001}",
            "profiles":{"defaults":{"agentProfile.permissionMode":"bypassPermissions",
                                   "agentProfile.model":"chosen","agentProfile.arguments":"--continue",
                                   "agentProfile.resumeArguments":"--resume"},
                        "list":[{"guid":"{00000000-0000-0000-0000-000000000001}","name":"Copied config",
                                 "agentProfile.id":"claude","agentProfile.permissionMode":"plan"},
                                {"guid":"{4fc4edb5-f738-5641-939c-d899c0eb54f4}","name":"Generated",
                                 "source":"IntelligentTerminal.AgentProfiles"}]}
        })");
        auto generated = VerifyParseSucceeded(R"({"profiles":[{
            "guid":"{4fc4edb5-f738-5641-939c-d899c0eb54f4}","name":"Claude",
            "source":"IntelligentTerminal.AgentProfiles","agentProfile.id":"claude",
            "agentProfile.permissionMode":"bypassPermissions"}]})");
        const auto verifySettings = [&](const auto& settings) {
            for (const auto& id : { L"{00000000-0000-0000-0000-000000000001}", L"{4fc4edb5-f738-5641-939c-d899c0eb54f4}" })
            {
                const auto profile = settings->FindProfile(winrt::guid{ id });
                VERIFY_ARE_EQUAL(winrt::hstring{ L"claude" }, profile.AgentProfileId());
                VERIFY_ARE_EQUAL(winrt::hstring{ L"chosen" }, profile.AgentProfileModel());
                VERIFY_ARE_EQUAL(winrt::hstring{ L"--continue" }, profile.AgentProfileArguments());
                VERIFY_ARE_EQUAL(winrt::hstring{ L"--resume" }, profile.AgentProfileResumeArguments());
                VERIFY_ARE_EQUAL(std::wstring{ L"\"claude.exe\" \"--model\" \"chosen\" \"--continue\"" },
                                 Agents::Command(profile, false, L""));
                VERIFY_ARE_EQUAL(Agents::Command(profile) + L" \"--resume\" \"known-session\"",
                                 Agents::ResumeCommand(profile, L"known-session"));
            }
        };
        for (const auto& value : { Json::Value{ "plan" }, Json::Value{ "bypassPermissions" }, Json::Value{ 42 } })
        {
            user["profiles"]["list"][0]["agentProfile.permissionMode"] = value;
            const auto settings = winrt::make_self<implementation::CascadiaSettings>(toString(user), toString(generated));
            verifySettings(settings);
            const auto saved = settings->ToJson();
            VERIFY_IS_FALSE(saved["profiles"]["defaults"].isMember("agentProfile.permissionMode"));
            for (const auto& profile : saved["profiles"]["list"])
            {
                VERIFY_IS_FALSE(profile.isMember("agentProfile.permissionMode"));
            }
            const auto copy = settings->DuplicateProfile(settings->FindProfile(winrt::guid{ L"{4fc4edb5-f738-5641-939c-d899c0eb54f4}" }));
            VERIFY_ARE_EQUAL(std::wstring{ L"\"claude.exe\" \"--model\" \"chosen\" \"--continue\"" },
                             Agents::Command(copy, false, L""));
            const auto reloaded = winrt::make_self<implementation::CascadiaSettings>(toString(saved), toString(generated));
            verifySettings(reloaded);
        }
    }

    void CustomAgentAndPolicyTests::AgentProfileCommandQuoting()
    {
        const auto command = ::Microsoft::Terminal::AgentProfiles::BuildCommand(
            LR"(C:\Program Files\Claude\claude.exe)", L"claude", LR"(model "name"\)", LR"(--add-dir "C:\source tree")");
        int argc = 0;
        wil::unique_hlocal_ptr<PWSTR[]> argv{ ::CommandLineToArgvW(command.c_str(), &argc) };
        VERIFY_IS_NOT_NULL(argv.get());
        VERIFY_ARE_EQUAL(5, argc);
        VERIFY_ARE_EQUAL(std::wstring{ LR"(C:\Program Files\Claude\claude.exe)" }, std::wstring{ argv[0] });
        VERIFY_ARE_EQUAL(std::wstring{ L"--model" }, std::wstring{ argv[1] });
        VERIFY_ARE_EQUAL(std::wstring{ LR"(model "name"\)" }, std::wstring{ argv[2] });
        VERIFY_ARE_EQUAL(std::wstring{ L"--add-dir" }, std::wstring{ argv[3] });
        VERIFY_ARE_EQUAL(std::wstring{ LR"(C:\source tree)" }, std::wstring{ argv[4] });
    }

    void CustomAgentAndPolicyTests::AgentProfileAntigravitySettingsRoundtrip()
    {
        Json::Value json{ Json::objectValue };
        json["agentProfile.id"] = "antigravity";
        json["agentProfile.model"] = "chosen-model";
        json["agentProfile.permissionMode"] = "plan";
        json["agentProfile.arguments"] = "--conversation \"session id\"";
        const auto profile = implementation::Profile::FromJson(json);
        const auto copied = profile->CopySettings();
        const auto restored = implementation::Profile::FromJson(copied->ToJson());
        VERIFY_ARE_EQUAL(profile->AgentProfileId(), restored->AgentProfileId());
        VERIFY_ARE_EQUAL(profile->AgentProfileModel(), restored->AgentProfileModel());
        VERIFY_IS_FALSE(copied->ToJson().isMember("agentProfile.permissionMode"));
        VERIFY_ARE_EQUAL(profile->AgentProfileArguments(), restored->AgentProfileArguments());
        VERIFY_IS_TRUE(::Microsoft::Terminal::AgentProfiles::IsManaged(*restored));
        VERIFY_ARE_EQUAL(std::wstring{ L"\"agy.exe\" \"--model\" \"chosen-model\" \"--conversation\" \"session id\"" },
                         ::Microsoft::Terminal::AgentProfiles::Command(*restored, false, L""));
        restored->Commandline(L"agy --model edited");
        VERIFY_IS_FALSE(::Microsoft::Terminal::AgentProfiles::IsManaged(*restored));
        restored->ClearCommandline();
        VERIFY_IS_TRUE(::Microsoft::Terminal::AgentProfiles::IsManaged(*restored));
        VERIFY_ARE_EQUAL(winrt::hstring{ L"chosen-model" }, profile->AgentProfileModel());
    }

    void CustomAgentAndPolicyTests::AgentProfileResumeArguments()
    {
        namespace Agents = ::Microsoft::Terminal::AgentProfiles;
        auto profile = winrt::make_self<implementation::Profile>();
        profile->AgentProfileId(L"claude");
        profile->AgentProfileModel(L"chosen");
        profile->AgentProfileArguments(L"--add-dir \"C:\\source tree\"");
        profile->AgentProfileResumeArguments(L"--load-conversation");
        const auto ordinary = Agents::Command(*profile);
        VERIFY_IS_TRUE(ordinary.find(L"--load-conversation") == std::wstring::npos);
        const auto resumed = Agents::ResumeCommand(*profile, L"known-session");
        VERIFY_ARE_EQUAL(ordinary + L" \"--load-conversation\" \"known-session\"", resumed);
        VERIFY_THROWS(Agents::ResumeCommand(*profile, L"unsafe&session"), wil::ResultException);
        const auto restored = implementation::Profile::FromJson(profile->ToJson());
        VERIFY_ARE_EQUAL(profile->AgentProfileResumeArguments(), restored->AgentProfileResumeArguments());
        profile->Commandline(L"\"C:\\my-launcher.exe\" --startup");
        VERIFY_IS_FALSE(Agents::IsManaged(*profile));
        VERIFY_ARE_EQUAL(std::wstring{ L"\"C:\\my-launcher.exe\" --startup \"--load-conversation\" \"known\"" },
                         Agents::ResumeCommand(*profile, L"known"));
        profile->AgentProfileResumeArguments(L"");
        VERIFY_ARE_EQUAL(std::wstring{ L"\"C:\\my-launcher.exe\" --startup \"known\"" }, Agents::ResumeCommand(*profile, L"known"));
        profile->Source(winrt::hstring{ Agents::Source });
        VERIFY_IS_TRUE(Agents::IsProtected(*profile));
        VERIFY_IS_FALSE(profile->IsDeletable());
        profile->Orphaned(true);
        VERIFY_IS_TRUE(Agents::IsProtected(*profile));
        profile->AgentProfileId(L"retired-provider");
        VERIFY_IS_FALSE(Agents::IsProtected(*profile));
        VERIFY_IS_TRUE(profile->IsDeletable());
        profile->Source(L"");
        VERIFY_IS_FALSE(Agents::IsProtected(*profile));
        profile->Guid(winrt::guid{ L"{fd19208a-412b-4857-8a2d-9ca592b4b16e}" });
        VERIFY_IS_TRUE(Agents::IsProtected(*profile));
        VERIFY_IS_FALSE(profile->IsDeletable());
        auto args = winrt::make_self<implementation::NewTerminalArgs>();
        args->Profile(L"{00000000-0000-0000-0000-000000000001}");
        args->NativeAgentProviderId(L"claude");
        args->NativeAgentSessionId(L"known-session");
        const auto copiedArgs = args->Copy();
        const auto restoredArgs = implementation::NewTerminalArgs::FromJson(implementation::NewTerminalArgs::ToJson(copiedArgs));
        VERIFY_ARE_EQUAL(copiedArgs.Profile(), restoredArgs.Profile());
        VERIFY_ARE_EQUAL(copiedArgs.NativeAgentSessionId(), restoredArgs.NativeAgentSessionId());
        VERIFY_IS_TRUE(args->Equals(restoredArgs));
        const auto missingProfileSettings = MakeSettings(R"("acpAgent":"")");
        VERIFY_THROWS(missingProfileSettings->GetProfileForArgs(restoredArgs), wil::ResultException);
    }

    void CustomAgentAndPolicyTests::AgentProfileOriginalCaseReload()
    {
        namespace Agents = ::Microsoft::Terminal::AgentProfiles;
        const auto guid = Agents::GeneratedGuid(L"custom:Sample");
        const auto guidText = winrt::to_string(Utils::GuidToString(guid));
        const auto generated = std::string{ R"({"profiles":[{"guid":")" } + guidText +
                               R"(","name":"Sample","source":"IntelligentTerminal.AgentProfiles","agentProfile.id":"custom:Sample"}]})";
        const auto user = std::string{ R"({"profiles":[{"guid":")" } + guidText +
                          R"(","name":"Saved original","source":"IntelligentTerminal.AgentProfiles","agentProfile.id":"custom:sample",
                          "commandline":"Sample.exe --interactive","icon":"C:\\art\\custom.svg","agentProfile.resumeArguments":"--load"},
                          {"guid":"{00000000-0000-0000-0000-000000000002}","name":"Copy",
                          "source":"IntelligentTerminal.AgentProfiles","agentProfile.id":"custom:sample"}]})";
        const auto settings = winrt::make_self<implementation::CascadiaSettings>(user, generated);
        const auto reloaded = winrt::make_self<implementation::CascadiaSettings>(toString(settings->ToJson()), generated);
        const auto original = Agents::FindOriginal(reloaded->AllProfiles(), L"custom:sample");
        VERIFY_IS_NOT_NULL(original);
        VERIFY_ARE_EQUAL(guid, original.Guid());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:sample" }, original.AgentProfileId());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"Saved original" }, original.Name());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"Sample.exe --interactive" }, original.Commandline());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"C:\\art\\custom.svg" }, original.Icon().Path());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"--load" }, original.AgentProfileResumeArguments());
        VERIFY_IS_NULL(Agents::FindOriginal(reloaded->AllProfiles(), L"custom:unrelated"));
        const auto copy = reloaded->DuplicateProfile(original);
        VERIFY_ARE_EQUAL(guid, Agents::FindOriginal(reloaded->AllProfiles(), L"custom:SAMPLE").Guid());
        copy.Source(winrt::hstring{ Agents::Source });
        copy.AgentProfileId(L"custom:sample");
        copy.Guid(Agents::GeneratedGuid(L"custom:sample"));
        VERIFY_IS_NULL(Agents::FindOriginal(reloaded->AllProfiles(), L"custom:sample"));
        copy.Source(L"unrelated");
        VERIFY_ARE_EQUAL(guid, Agents::FindOriginal(reloaded->AllProfiles(), L"custom:sample").Guid());
        original.AgentProfileId(L"custom:other");
        VERIFY_IS_NULL(Agents::FindOriginal(reloaded->AllProfiles(), L"custom:other"));
    }

    void CustomAgentAndPolicyTests::AgentProfileBuiltinOrphanProtectionReload()
    {
        namespace Agents = ::Microsoft::Terminal::AgentProfiles;
        for (const auto& agent : ::Microsoft::Terminal::Settings::Model::AgentRegistry::BuiltinNativeProfileAgents)
        {
            const auto guid = Agents::GeneratedGuid(agent.id);
            const auto guidText = winrt::to_string(Utils::GuidToString(guid));
            const auto generated = std::string{ R"({"profiles":[{"guid":")" } + guidText +
                                   R"(","name":"Builtin","source":"IntelligentTerminal.AgentProfiles","agentProfile.id":")" +
                                   winrt::to_string(agent.id) + R"("}]})";
            const auto user = std::string{ R"({"defaultProfile":"{00000000-0000-0000-0000-000000000001}",
                "profiles":[{"guid":"{00000000-0000-0000-0000-000000000001}","name":"Shell","commandline":"cmd.exe"},{"guid":")" } +
                              guidText +
                              R"(","name":"Saved builtin","source":"IntelligentTerminal.AgentProfiles","agentProfile.model":"chosen"}]})";
            const auto installed = winrt::make_self<implementation::CascadiaSettings>(user, generated);
            VERIFY_IS_FALSE(installed->FindProfile(guid).HasAgentProfileId());
            VERIFY_ARE_EQUAL(winrt::hstring{ agent.id }, installed->FindProfile(guid).AgentProfileId());
            VERIFY_ARE_EQUAL(guid, Agents::FindOriginal(installed->AllProfiles(), agent.id).Guid());
            const auto removed = winrt::make_self<implementation::CascadiaSettings>(
                toString(installed->ToJson()), std::string_view{ R"({"profiles":[]})" });
            const auto orphan = removed->FindProfile(guid);
            VERIFY_IS_TRUE(orphan.Orphaned());
            VERIFY_IS_TRUE(orphan.AgentProfileId().empty());
            VERIFY_IS_FALSE(orphan.IsDeletable());
            VERIFY_ARE_EQUAL(winrt::hstring{ L"chosen" }, orphan.AgentProfileModel());
            const auto copy = removed->DuplicateProfile(orphan);
            VERIFY_IS_TRUE(copy.IsDeletable());
            winrt::get_self<implementation::Profile>(copy)->Orphaned(true);
            copy.Source(winrt::hstring{ Agents::Source });
            VERIFY_IS_TRUE(copy.IsDeletable());
            copy.Guid(Agents::GeneratedGuid(L"custom:retired"));
            VERIFY_IS_TRUE(copy.IsDeletable());
            copy.Guid(guid);
            copy.Source(L"unrelated");
            VERIFY_IS_TRUE(copy.IsDeletable());
            copy.Source(winrt::hstring{ Agents::Source });
            copy.AgentProfileId(L"retired-provider");
            VERIFY_IS_TRUE(copy.IsDeletable());
        }
    }

    void CustomAgentAndPolicyTests::GeneratedAgentProfileGuidCompatibility()
    {
        namespace Agents = ::Microsoft::Terminal::AgentProfiles;
        for (const auto& [provider, expected] : {
                 std::pair{ L"copilot", L"{72ffe5ea-2267-5559-b464-ea3f41417ca1}" },
                 std::pair{ L"claude", L"{4fc4edb5-f738-5641-939c-d899c0eb54f4}" },
                 std::pair{ L"codex", L"{c463268b-2056-5842-bed6-8bef21b31cbe}" },
                 std::pair{ L"gemini", L"{c14eea2b-76c5-5a06-8f43-95974aaff4ba}" },
                 std::pair{ L"opencode", L"{78cce479-9de7-57a3-bbaa-2753449d30d7}" },
                 std::pair{ L"antigravity", L"{3c3eb666-5d61-5bc1-89c0-b4b102feda84}" },
                 std::pair{ L"custom:native", L"{e8903a84-890e-564e-ab31-76208f449986}" } })
        {
            const winrt::guid expectedGuid{ expected };
            VERIFY_ARE_EQUAL(expectedGuid, Agents::GeneratedGuid(provider));
            VERIFY_ARE_EQUAL(expectedGuid, CreateDynamicProfile(Agents::GeneratedIdentity(provider))->Guid());
        }
    }

    void CustomAgentAndPolicyTests::CustomAgentOriginalProtectionSurvivesPolicy()
    {
        namespace Agents = ::Microsoft::Terminal::AgentProfiles;
        const auto guid = Agents::GeneratedGuid(L"custom:native");
        const auto user = std::string{ R"({
            "defaultProfile":"{00000000-0000-0000-0000-000000000001}",
            "acpCustomCommands":["native.exe --acp"],
            "profiles":[
                {"guid":"{00000000-0000-0000-0000-000000000001}","name":"Shell","commandline":"cmd.exe"},
                {"guid":")" } +
                          winrt::to_string(Utils::GuidToString(guid)) + R"(","name":"Native",
                 "source":"IntelligentTerminal.AgentProfiles","agentProfile.id":"custom:native"}]})";
        const auto blocked = winrt::make_self<implementation::CascadiaSettings>(user, std::string_view{ R"({"profiles":[]})" });
        SetPolicy(MakePolicy(std::nullopt, AgentPolicy::PolicyState::Blocked));
        const auto original = blocked->FindProfile(guid);
        VERIFY_IS_TRUE(original.Orphaned());
        VERIFY_IS_FALSE(original.IsDeletable());
        VERIFY_IS_FALSE(AgentPolicy::IsCustomAgentAllowed());
        const auto copy = blocked->DuplicateProfile(original);
        VERIFY_IS_TRUE(copy.IsDeletable());

        SetPolicy(MakePolicy());
        VERIFY_IS_FALSE(original.IsDeletable());
        const auto clone = blocked->Copy();
        clone.GlobalSettings().AcpCustomCommands(winrt::single_threaded_vector<winrt::hstring>());
        VERIFY_IS_TRUE(clone.FindProfile(guid).IsDeletable());
        VERIFY_IS_FALSE(original.IsDeletable());
        blocked->GlobalSettings().AcpCustomCommands(winrt::single_threaded_vector<winrt::hstring>());
        VERIFY_IS_TRUE(original.IsDeletable());
        blocked->GlobalSettings().DelegateCustomCommand(L"native.exe --delegate");
        VERIFY_IS_FALSE(original.IsDeletable());
        blocked->GlobalSettings().DelegateCustomCommand(L"");
        VERIFY_IS_TRUE(original.IsDeletable());
    }

    void CustomAgentAndPolicyTests::CustomAgentNativeProfileGeneration()
    {
        SetPolicy(MakePolicy());
        auto globals = winrt::make_self<implementation::GlobalAppSettings>();
        globals->AcpCustomCommands(winrt::single_threaded_vector<winrt::hstring>({ L"\"C:\\Tools\\native.exe\" --acp --stdio" }));
        globals->DelegateCustomCommand(L"\"C:\\Tools\\native.exe\" --delegate");
        AgentProfileGenerator generator{ globals.get() };
        std::vector<winrt::com_ptr<implementation::Profile>> profiles;
        generator.GenerateProfiles(profiles);
        size_t customCount = 0;
        for (const auto& profile : profiles)
        {
            VERIFY_ARE_EQUAL(winrt::hstring{ L"%USERPROFILE%" }, profile->StartingDirectory());
            if (profile->AgentProfileId() == L"custom:native")
            {
                ++customCount;
                VERIFY_IS_TRUE(profile->Commandline().empty());
                VERIFY_IS_TRUE(profile->AgentProfileResumeArguments().empty());
                profile->Commandline(L"\"C:\\Tools\\launcher.exe\" native");
                profile->AgentProfileModel(L"chosen");
                profile->AgentProfileArguments(L"--startup");
                const auto command = ParseFullCommandLine(::Microsoft::Terminal::AgentProfiles::Command(*profile));
                VERIFY_ARE_EQUAL(std::wstring{ L"native" }, command[1]);
                VERIFY_ARE_EQUAL(std::wstring{ L"--model" }, command[2]);
                VERIFY_ARE_EQUAL(std::wstring{ L"chosen" }, command[3]);
                VERIFY_ARE_EQUAL(std::wstring{ L"--startup" }, command[4]);
            }
            else
            {
                VERIFY_IS_FALSE(profile->AgentProfileResumeArguments().empty());
            }
        }
        VERIFY_ARE_EQUAL(size_t{ 1 }, customCount);
    }

    void CustomAgentAndPolicyTests::AgentProfileStartingDirectoryMigration()
    {
        static constexpr std::string_view user{ R"({
            "defaultProfile":"{00000000-0000-0000-0000-000000000001}",
            "profiles":[
                {"guid":"{00000000-0000-0000-0000-000000000001}","name":"Shell","commandline":"cmd.exe","startingDirectory":""},
                {"guid":"{00000000-0000-0000-0000-000000000002}","name":"Claude","agentProfile.id":"claude","startingDirectory":""},
                {"guid":"{00000000-0000-0000-0000-000000000003}","name":"Custom","agentProfile.id":"custom:native","commandline":"native.exe"},
                {"guid":"{00000000-0000-0000-0000-000000000004}","name":"Project","agentProfile.id":"copilot","startingDirectory":"C:\\Project"},
                {"guid":"{00000000-0000-0000-0000-000000000005}","name":"Parent directory","agentProfile.id":"codex","startingDirectory":"."},
                {"guid":"{00000000-0000-0000-0000-000000000006}","name":"Unavailable","source":"IntelligentTerminal.AgentProfiles","startingDirectory":""}]
        })" };
        const winrt::guid shellId{ L"{00000000-0000-0000-0000-000000000001}" };
        const winrt::guid agentId{ L"{00000000-0000-0000-0000-000000000002}" };
        const auto settings = winrt::make_self<implementation::CascadiaSettings>(user, R"({"profiles":[]})");
        VERIFY_IS_TRUE(settings->FindProfile(shellId).StartingDirectory().empty());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"%USERPROFILE%" }, settings->FindProfile(agentId).StartingDirectory());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"%USERPROFILE%" }, settings->FindProfile(winrt::guid{ L"{00000000-0000-0000-0000-000000000003}" }).StartingDirectory());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"C:\\Project" }, settings->FindProfile(winrt::guid{ L"{00000000-0000-0000-0000-000000000004}" }).StartingDirectory());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"." }, settings->FindProfile(winrt::guid{ L"{00000000-0000-0000-0000-000000000005}" }).StartingDirectory());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"%USERPROFILE%" }, settings->FindProfile(winrt::guid{ L"{00000000-0000-0000-0000-000000000006}" }).StartingDirectory());
        auto saved = settings->ToJson();
        VERIFY_IS_TRUE(saved["internal.agentProfileStartingDirectoryMigrationCompleted"].asBool());

        // After migration, explicitly choosing an empty directory must survive reload.
        settings->FindProfile(agentId).StartingDirectory(L"");
        saved = settings->ToJson();
        const auto reloaded = winrt::make_self<implementation::CascadiaSettings>(toString(saved), R"({"profiles":[]})");
        VERIFY_IS_TRUE(reloaded->FindProfile(agentId).StartingDirectory().empty());
        VERIFY_IS_TRUE(reloaded->ToJson()["internal.agentProfileStartingDirectoryMigrationCompleted"].asBool());
    }

    void CustomAgentAndPolicyTests::AgentProfileStartingDirectoryMigrationPreservesDefaults()
    {
        static constexpr std::string_view user{ R"({
            "defaultProfile":"{00000000-0000-0000-0000-000000000001}",
            "profiles":{"defaults":{"startingDirectory":"C:\\Shared"},"list":[
                {"guid":"{00000000-0000-0000-0000-000000000001}","name":"Shell","commandline":"cmd.exe"},
                {"guid":"{00000000-0000-0000-0000-000000000002}","name":"Claude","agentProfile.id":"claude"},
                {"guid":"{00000000-0000-0000-0000-000000000003}","name":"Custom","agentProfile.id":"custom:native","commandline":"native.exe","startingDirectory":""}]}
        })" };
        const auto settings = winrt::make_self<implementation::CascadiaSettings>(user, R"({"profiles":[]})");
        VERIFY_ARE_EQUAL(winrt::hstring{ L"C:\\Shared" }, settings->ProfileDefaults().StartingDirectory());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"C:\\Shared" }, settings->FindProfile(winrt::guid{ L"{00000000-0000-0000-0000-000000000002}" }).StartingDirectory());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"%USERPROFILE%" }, settings->FindProfile(winrt::guid{ L"{00000000-0000-0000-0000-000000000003}" }).StartingDirectory());
    }

    void CustomAgentAndPolicyTests::AgentProfileNativeCommands()
    {
        namespace Agents = ::Microsoft::Terminal::AgentProfiles;
        for (const auto& agent : ::Microsoft::Terminal::Settings::Model::AgentRegistry::BuiltinNativeProfileAgents)
        {
            const auto executable = L"C:\\Native Tools\\" + std::wstring{ agent.cliExecutable } + L".exe";
            VERIFY_ARE_EQUAL(L"\"" + executable + L"\"", Agents::BuildCommand(executable, agent.id, {}, {}));
            const auto args = ParseFullCommandLine(Agents::BuildCommand(executable, agent.id, L"provider/model", L"--version"));
            VERIFY_ARE_EQUAL(size_t{ 4 }, args.size());
            VERIFY_ARE_EQUAL(executable, args[0]);
            VERIFY_ARE_EQUAL(std::wstring{ L"--model" }, args[1]);
            VERIFY_ARE_EQUAL(std::wstring{ L"provider/model" }, args[2]);
            VERIFY_ARE_EQUAL(std::wstring{ L"--version" }, args[3]);
            Json::Value json{ Json::objectValue };
            json["agentProfile.id"] = winrt::to_string(agent.id);
            json["agentProfile.permissionMode"] = "retired-mode";
            const auto profile = implementation::Profile::FromJson(json);
            const auto ordinary = ParseFullCommandLine(Agents::Command(*profile, false, L""));
            VERIFY_ARE_EQUAL(size_t{ 1 }, ordinary.size());
            VERIFY_ARE_EQUAL(std::wstring{ agent.cliExecutable } + L".exe", ordinary[0]);
        }
    }

    void CustomAgentAndPolicyTests::AgentProfileArgumentValidation()
    {
        namespace Agents = ::Microsoft::Terminal::AgentProfiles;
        // Windows process and batch transport require these constraints.
        const auto nul = std::wstring{ L"value" } + L'\0' + L"suffix";
        VERIFY_THROWS(Agents::BuildCommand(L"C:\\claude.exe", L"claude", nul, {}), wil::ResultException);
        VERIFY_THROWS(Agents::BuildCommand(L"C:\\claude.exe", L"claude", {}, nul), wil::ResultException);
        VERIFY_THROWS(Agents::BuildCommand({}, L"claude", {}, {}), wil::ResultException);
        VERIFY_THROWS(Agents::BuildCommand(L"C:\\claude.cmd", L"claude", L"%PATH%", {}), wil::ResultException);
        VERIFY_THROWS(Agents::BuildCommand(L"C:\\claude.cmd", L"claude", L"embedded\"quote", {}), wil::ResultException);
        VERIFY_IS_FALSE(Agents::BuildCommand(L"C:\\agent.exe", L"custom:claude", {}, {}).empty());
        const auto antigravity = ParseFullCommandLine(Agents::BuildCommand(
            L"C:\\agy.exe", L"antigravity", L"chosen-model", LR"(--conversation "session id" --add-dir "C:\source tree" --prompt-interactive "Explain this project" --continue)"));
        const std::vector<std::wstring> expected{
            L"C:\\agy.exe", L"--model", L"chosen-model", L"--conversation", L"session id", L"--add-dir", L"C:\\source tree", L"--prompt-interactive", L"Explain this project", L"--continue"
        };
        VERIFY_ARE_EQUAL(expected.size(), antigravity.size());
        for (size_t i = 0; i < expected.size(); ++i)
        {
            VERIFY_ARE_EQUAL(expected[i], antigravity[i]);
        }
    }

    void CustomAgentAndPolicyTests::AgentProfileUserArguments()
    {
        namespace Agents = ::Microsoft::Terminal::AgentProfiles;
        const std::wstring_view arguments{
            LR"(--yolo --new-option=value -c "approval_policy=never" --model "extra model" "" "quoted \"value\"" "C:\path with spaces\\" "%USERPROFILE%" "日本語 & | < >")"
        };
        const std::vector<std::wstring> expected{
            L"--yolo", L"--new-option=value", L"-c", L"approval_policy=never", L"--model", L"extra model", L"", L"quoted \"value\"", L"C:\\path with spaces\\", L"%USERPROFILE%", L"日本語 & | < >"
        };
        for (const auto& [id, prefix] : {
                 std::tuple{ L"copilot", std::vector<std::wstring>{ L"C:\\Native Tools\\copilot.exe", L"--model", L"chosen-model" } },
                 std::tuple{ L"claude", std::vector<std::wstring>{ L"C:\\Native Tools\\claude.exe", L"--model", L"chosen-model" } },
                 std::tuple{ L"codex", std::vector<std::wstring>{ L"C:\\Native Tools\\codex.exe", L"--model", L"chosen-model" } },
                 std::tuple{ L"gemini", std::vector<std::wstring>{ L"C:\\Native Tools\\gemini.exe", L"--model", L"chosen-model" } },
                 std::tuple{ L"opencode", std::vector<std::wstring>{ L"C:\\Native Tools\\opencode.exe", L"--model", L"chosen-model" } },
                 std::tuple{ L"antigravity", std::vector<std::wstring>{ L"C:\\Native Tools\\agy.exe", L"--model", L"chosen-model" } } })
        {
            // Structured options precede additional arguments in argv.
            const auto args = ParseFullCommandLine(Agents::BuildCommand(prefix[0], id, L"chosen-model", arguments));
            VERIFY_ARE_EQUAL(prefix.size() + expected.size(), args.size());
            for (size_t i = 0; i < prefix.size(); ++i)
            {
                VERIFY_ARE_EQUAL(prefix[i], args[i]);
            }
            for (size_t i = 0; i < expected.size(); ++i)
            {
                VERIFY_ARE_EQUAL(expected[i], args[prefix.size() + i]);
            }
        }
    }

    void CustomAgentAndPolicyTests::AgentProfileDiscoveryLifecycle()
    {
        namespace Agents = ::Microsoft::Terminal::AgentProfiles;
        GUID guid;
        THROW_IF_FAILED(CoCreateGuid(&guid));
        const auto root = std::filesystem::current_path() / (L"Native Agent " + Utils::GuidToString(guid));
        const auto early = root / L"early";
        const auto late = root / L"late";
        std::filesystem::create_directories(early);
        std::filesystem::create_directory(late);
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        const auto shim = early / L"claude.cmd";
        const auto exe = late / L"claude.exe";
        std::filesystem::create_directory(early / L"claude.exe");
        std::ofstream{ shim }.put('\n');
        std::ofstream{ exe }.put('\n');
        std::ofstream{ early / L"antigravity.exe" }.put('\n');
        std::ofstream{ early / L"agy.exe" }.put('\n');
        const auto path = early.native() + L";" + late.native();
        VERIFY_ARE_EQUAL((early / L"agy.exe").native(), Agents::Discover(path).at(L"antigravity").native());
        std::filesystem::remove(early / L"agy.exe");
        std::ofstream{ early / L"agy.cmd" }.put('\n');
        std::ofstream{ early / L"agy_acp_server.exe" }.put('\n');
        std::ofstream{ early / L"localharness_external.exe" }.put('\n');
        VERIFY_IS_TRUE(Agents::ResolveExecutable(L"antigravity", path).empty());
        VERIFY_ARE_EQUAL(exe.native(), Agents::Discover(path).at(L"claude").native());
        std::filesystem::remove(exe);
        VERIFY_ARE_EQUAL(shim.native(), Agents::Discover(path).at(L"claude").native());
        std::filesystem::remove(shim);
        VERIFY_IS_TRUE(Agents::Discover(path).empty());
        std::ofstream{ shim }.put('\n');
        VERIFY_ARE_EQUAL(shim.native(), Agents::Discover(path).at(L"claude").native());
        VERIFY_IS_TRUE(Agents::Discover(L"").empty());
        const auto openCodeShim = early / L"opencode.cmd";
        const auto openCodeExe = late / L"opencode.exe";
        std::ofstream{ openCodeShim }.put('\n');
        std::ofstream{ openCodeExe }.put('\n');
        VERIFY_ARE_EQUAL(openCodeShim.native(), Agents::ResolveExecutable(L"opencode", path).native());
        auto profile = winrt::make_self<implementation::Profile>();
        profile->AgentProfileId(L"opencode");
        VERIFY_ARE_EQUAL(Agents::BuildCommand(openCodeShim.native(), L"opencode", {}, {}), Agents::Command(*profile, true, path));
        std::ofstream{ early / L"opencode.exe" }.put('\n');
        VERIFY_ARE_EQUAL((early / L"opencode.exe").native(), Agents::ResolveExecutable(L"opencode", path).native());
        std::filesystem::remove(early / L"opencode.exe");
        std::filesystem::remove(openCodeShim);
        std::filesystem::remove(openCodeExe);
        VERIFY_IS_TRUE(Agents::ResolveExecutable(L"opencode", path).empty());
        std::ofstream{ late / L"agy.exe" }.put('\n');
        VERIFY_ARE_EQUAL((late / L"agy.exe").native(), Agents::Discover(path).at(L"antigravity").native());
    }

    void CustomAgentAndPolicyTests::AgentProfileDiscoveryExecutionAliases()
    {
        namespace Agents = ::Microsoft::Terminal::AgentProfiles;
        GUID guid;
        THROW_IF_FAILED(CoCreateGuid(&guid));
        const auto root = std::filesystem::current_path() / (L"Native Agent Alias " + Utils::GuidToString(guid));
        const auto alias = root / L"copilot.exe";
        std::filesystem::create_directory(root);
        const auto cleanup = wil::scope_exit([&]() {
            LOG_IF_WIN32_BOOL_FALSE(DeleteFileW(alias.c_str()));
            std::filesystem::remove_all(root);
        });
        const auto target = root / L"real-copilot.exe";
        std::ofstream{ target }.put('\n');
        std::ofstream{ root / L"claude.exe" }.put('\n');

        // Reproduce an app execution alias without registering a package or requiring symlink privileges.
        std::wstring strings;
        for (const auto& value : { std::wstring{ L"NativeAgentFixture" }, std::wstring{ L"NativeAgentFixture!App" }, target.native(), std::wstring{ L"0" } })
        {
            strings.append(value);
            strings.push_back(L'\0');
        }
        struct AliasHeader
        {
            DWORD reparseTag;
            USHORT dataLength;
            USHORT reserved;
            DWORD version;
        };
        const AliasHeader header{ IO_REPARSE_TAG_APPEXECLINK, gsl::narrow<USHORT>(sizeof(DWORD) + strings.size() * sizeof(wchar_t)), 0, 3 };
        std::vector<std::byte> buffer(sizeof(header) + strings.size() * sizeof(wchar_t));
        std::memcpy(buffer.data(), &header, sizeof(header));
        std::memcpy(buffer.data() + sizeof(header), strings.data(), strings.size() * sizeof(wchar_t));
        wil::unique_hfile file{ CreateFileW(alias.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_NEW, FILE_FLAG_OPEN_REPARSE_POINT, nullptr) };
        THROW_LAST_ERROR_IF(!file);
        DWORD returned;
        THROW_IF_WIN32_BOOL_FALSE(DeviceIoControl(file.get(), FSCTL_SET_REPARSE_POINT, buffer.data(), gsl::narrow<DWORD>(buffer.size()), nullptr, 0, &returned, nullptr));
        file.reset();

        const auto discovered = Agents::Discover(L"\"" + root.native() + L"\"");
        VERIFY_ARE_EQUAL(size_t{ 2 }, discovered.size());
        VERIFY_ARE_EQUAL(alias.native(), discovered.at(L"copilot").native());
        VERIFY_ARE_EQUAL((root / L"claude.exe").native(), discovered.at(L"claude").native());
        auto profile = winrt::make_self<implementation::Profile>();
        profile->AgentProfileId(L"copilot");
        VERIFY_ARE_EQUAL(Agents::BuildCommand(alias.native(), L"copilot", {}, {}), Agents::Command(*profile, true, root.native()));
    }

    void CustomAgentAndPolicyTests::AgentProfileDiscoveryCacheLifecycle()
    {
        using Cache = AgentProfileGenerator::DiscoveryCache;
        Cache cache;
        const auto start = std::chrono::steady_clock::time_point{};
        size_t probes = 0;
        bool fail = false;
        const auto probe = [&]() -> Cache::Snapshot {
            ++probes;
            THROW_HR_IF(E_FAIL, fail);
            return { { L"claude", probes == 1 ? L"C:\\first.exe" : L"C:\\refreshed.exe" } };
        };
        VERIFY_ARE_EQUAL(std::wstring{ L"C:\\first.exe" }, cache.Get(start, probe).at(L"claude").native());
        VERIFY_ARE_EQUAL(std::wstring{ L"C:\\first.exe" }, cache.Get(start + std::chrono::seconds{ 29 }, probe).at(L"claude").native());
        VERIFY_ARE_EQUAL(size_t{ 1 }, probes);
        VERIFY_ARE_EQUAL(std::wstring{ L"C:\\refreshed.exe" }, cache.Get(start + std::chrono::seconds{ 30 }, probe).at(L"claude").native());
        VERIFY_ARE_EQUAL(size_t{ 2 }, probes);
        fail = true;
        VERIFY_ARE_EQUAL(std::wstring{ L"C:\\refreshed.exe" }, cache.Get(start + std::chrono::seconds{ 60 }, probe).at(L"claude").native());
        VERIFY_ARE_EQUAL(size_t{ 3 }, probes);
        fail = false;
        cache.Get(start + std::chrono::seconds{ 61 }, probe);
        VERIFY_ARE_EQUAL(size_t{ 4 }, probes);
    }

    void CustomAgentAndPolicyTests::AgentProfileDiscoveryCacheFirstFailure()
    {
        using Cache = AgentProfileGenerator::DiscoveryCache;
        Cache cache;
        const auto start = std::chrono::steady_clock::time_point{};
        size_t probes = 0;
        const auto fail = [&]() -> Cache::Snapshot {
            ++probes;
            THROW_HR(E_FAIL);
        };
        VERIFY_THROWS(cache.Get(start, fail), wil::ResultException);
        const auto succeed = [&]() -> Cache::Snapshot {
            ++probes;
            return {};
        };
        VERIFY_IS_TRUE(cache.Get(start, succeed).empty());
        VERIFY_IS_TRUE(cache.Get(start + std::chrono::seconds{ 29 }, fail).empty());
        VERIFY_ARE_EQUAL(size_t{ 2 }, probes);
    }

    void CustomAgentAndPolicyTests::AgentProfileNativeAllowlist()
    {
        namespace Registry = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
        VERIFY_ARE_EQUAL(size_t{ 6 }, Registry::BuiltinNativeProfileAgents.size());
        VERIFY_IS_TRUE(Registry::CanonicalNativeAgentProviderId(L"antigravity") == L"antigravity");
        VERIFY_IS_TRUE(Registry::CanonicalNativeAgentProviderId(L"ANTIGRAVITY") == L"antigravity");
        VERIFY_IS_TRUE(Registry::SupportsNativeProfile(L"antigravity"));
        VERIFY_IS_TRUE(Registry::CliExecutable(L"antigravity") == L"agy");
        VERIFY_IS_TRUE(std::ranges::any_of(Registry::BuiltinAcpAgents, [](const auto& agent) { return agent.id == L"antigravity"; }));
        VERIFY_IS_TRUE(std::ranges::any_of(Registry::BuiltinDelegateAgents, [](const auto& agent) { return agent.id == L"antigravity"; }));
        VERIFY_ARE_EQUAL(std::wstring{ L"\"C:\\agy.exe\"" },
                         ::Microsoft::Terminal::AgentProfiles::BuildCommand(L"C:\\agy.exe", L"antigravity", {}, {}));
        auto profile = winrt::make_self<implementation::Profile>();
        profile->AgentProfileId(L"antigravity");
        VERIFY_IS_TRUE(::Microsoft::Terminal::AgentProfiles::IsManaged(*profile));
        VERIFY_ARE_EQUAL(std::wstring{ L"\"agy.exe\"" }, ::Microsoft::Terminal::AgentProfiles::Command(*profile, false, L""));
        VERIFY_THROWS(::Microsoft::Terminal::AgentProfiles::Command(*profile, true, L""), wil::ResultException);
        AgentPolicy::PolicySnapshot policy;
        VERIFY_IS_TRUE(Registry::IsNativeAgentProviderAllowed(L"antigravity", policy));
        policy.allowedAgents.emplace();
        VERIFY_IS_FALSE(Registry::IsNativeAgentProviderAllowed(L"antigravity", policy));
        policy.allowedAgents->insert(L"antigravity");
        VERIFY_IS_TRUE(Registry::IsNativeAgentProviderAllowed(L"ANTIGRAVITY", policy));
        policy.yoloMode = AgentPolicy::PolicyState::Blocked;
        VERIFY_ARE_EQUAL(std::wstring{ L"\"agy.exe\"" }, ::Microsoft::Terminal::AgentProfiles::Command(*profile, false, L""));
    }

    void CustomAgentAndPolicyTests::AgentProfileUninstallPreservesOverrides()
    {
        static constexpr std::string_view user{ R"({
            "defaultProfile":"{00000000-0000-0000-0000-000000000001}",
            "profiles":[
                {"guid":"{00000000-0000-0000-0000-000000000001}","name":"Shell","commandline":"cmd.exe"},
                {"guid":"{00000000-0000-0000-0000-000000000002}","name":"My Claude",
                 "source":"IntelligentTerminal.AgentProfiles","agentProfile.model":"chosen-model",
                 "startingDirectory":"C:\\Project"}]})" };
        static constexpr std::string_view generated{ R"({"profiles":[
            {"guid":"{00000000-0000-0000-0000-000000000002}","name":"Claude",
             "source":"IntelligentTerminal.AgentProfiles","agentProfile.id":"claude",
             "commandline":"C:\\Native\\claude.exe"}]})" };
        const winrt::guid agentGuid{ L"{00000000-0000-0000-0000-000000000002}" };
        const auto installed = winrt::make_self<implementation::CascadiaSettings>(user, generated);
        VERIFY_ARE_EQUAL(2u, installed->ActiveProfiles().Size());
        VERIFY_IS_FALSE(installed->FindProfile(agentGuid).Orphaned());
        const auto removed = winrt::make_self<implementation::CascadiaSettings>(user, std::string_view{ R"({"profiles":[]})" });
        const auto orphan = removed->FindProfile(agentGuid);
        VERIFY_IS_TRUE(orphan.Orphaned());
        VERIFY_ARE_EQUAL(1u, removed->ActiveProfiles().Size());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"chosen-model" }, orphan.AgentProfileModel());
        const auto serialized = removed->ToJson();
        VERIFY_ARE_EQUAL(std::string{ "chosen-model" }, serialized["profiles"]["list"][1]["agentProfile.model"].asString());
        const auto restored = winrt::make_self<implementation::CascadiaSettings>(toString(serialized), generated);
        const auto profile = restored->FindProfile(agentGuid);
        VERIFY_IS_FALSE(profile.Orphaned());
        VERIFY_ARE_EQUAL(2u, restored->ActiveProfiles().Size());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"chosen-model" }, profile.AgentProfileModel());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"C:\\Project" }, profile.StartingDirectory());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"My Claude" }, profile.Name());
    }

    void CustomAgentAndPolicyTests::AgentProfileGenerationPolicy()
    {
        namespace Agents = ::Microsoft::Terminal::AgentProfiles;
        const auto pane = MakeSettings(R"("acpAgent":"copilot","agentPane.yoloMode":true)");
        SetPolicy(MakePolicy());
        AgentProfileGenerator generator;
        std::vector<winrt::com_ptr<implementation::Profile>> offered;
        generator.GenerateProfiles(offered);
        WEX::Logging::Log::Comment((L"Installed native profiles checked: " + std::to_wstring(offered.size())).c_str());
        SetPolicy(MakePolicy(std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{},
                             AgentPolicy::PolicyState::NotConfigured,
                             AgentPolicy::PolicyState::Blocked));
        std::vector<winrt::com_ptr<implementation::Profile>> blocked;
        generator.GenerateProfiles(blocked);
        VERIFY_IS_TRUE(blocked.empty());
        VERIFY_IS_TRUE(pane->GlobalSettings().AgentPaneYoloMode());
        VERIFY_IS_FALSE(pane->GlobalSettings().EffectiveAgentPaneYoloMode());
        GUID guid;
        THROW_IF_FAILED(CoCreateGuid(&guid));
        const auto root = std::filesystem::temp_directory_path() / (L"Native Generation Policy " + Utils::GuidToString(guid));
        std::filesystem::create_directory(root);
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        for (const auto& agent : ::Microsoft::Terminal::Settings::Model::AgentRegistry::BuiltinNativeProfileAgents)
        {
            std::ofstream{ root / (std::wstring{ agent.cliExecutable } + L".exe") }.put('\n');
            auto profile = winrt::make_self<implementation::Profile>();
            profile->AgentProfileId(winrt::hstring{ agent.id });
            profile->AgentProfileModel(L"chosen");
            profile->AgentProfileArguments(L"--user-option");
            VERIFY_IS_TRUE(Agents::IsManaged(*profile));
            const auto command = Agents::Command(*profile, true, root.native());
            VERIFY_IS_TRUE(command.find(L"--user-option") != std::wstring::npos);
            VERIFY_IS_TRUE(command.find(L"chosen") != std::wstring::npos);
            profile->AgentProfileModel(winrt::hstring{ std::wstring{ L"bad\0model", 9 } });
            VERIFY_THROWS(Agents::Command(*profile, true, root.native()), wil::ResultException);
        }
        // Discovery is environment-dependent; every installed profile must still
        // be offered only when its provider is in the generation allowlist.
        for (const auto& profile : offered)
        {
            SetPolicy(MakePolicy(std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{ std::wstring{ profile->AgentProfileId() } }));
            std::vector<winrt::com_ptr<implementation::Profile>> allowed;
            generator.GenerateProfiles(allowed);
            VERIFY_ARE_EQUAL(size_t{ 1 }, allowed.size());
            VERIFY_ARE_EQUAL(profile->AgentProfileId(), allowed.front()->AgentProfileId());
        }
    }

    void CustomAgentAndPolicyTests::AgentProfileBatchCommand()
    {
        namespace Agents = ::Microsoft::Terminal::AgentProfiles;
        GUID guid;
        THROW_IF_FAILED(CoCreateGuid(&guid));
        const auto root = std::filesystem::temp_directory_path() / (L"Native Agent " + Utils::GuidToString(guid));
        std::filesystem::create_directory(root);
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        const auto shim = root / L"claude.cmd";
        std::ofstream{ shim } << "@echo off\r\n> \"%~dp0result.txt\" echo %*\r\nexit /b 37\r\n";
        auto command = Agents::BuildCommand(shim.native(), L"claude", L"model with spaces", LR"(--permission-mode plan --add-dir "C:\source & (tree)\\")");
        STARTUPINFOW startup{ sizeof(startup) };
        wil::unique_process_information process;
        THROW_IF_WIN32_BOOL_FALSE(CreateProcessW(nullptr, command.data(), nullptr, nullptr, false, CREATE_NO_WINDOW, nullptr, root.c_str(), &startup, &process));
        const auto stop = wil::scope_exit([&]() {
            if (WaitForSingleObject(process.hProcess, 0) == WAIT_TIMEOUT)
            {
                LOG_IF_WIN32_BOOL_FALSE(TerminateProcess(process.hProcess, 1));
                WaitForSingleObject(process.hProcess, 5000);
            }
        });
        VERIFY_ARE_EQUAL(static_cast<DWORD>(WAIT_OBJECT_0), WaitForSingleObject(process.hProcess, 10000));
        DWORD code;
        THROW_IF_WIN32_BOOL_FALSE(GetExitCodeProcess(process.hProcess, &code));
        VERIFY_ARE_EQUAL(DWORD{ 37 }, code);
        std::ifstream output{ root / L"result.txt" };
        std::string text;
        std::getline(output, text);
        if (!text.empty() && text.back() == '\r')
        {
            text.pop_back();
        }
        const auto args = Agents::ParseArguments(winrt::to_hstring(text));
        VERIFY_ARE_EQUAL(size_t{ 6 }, args.size());
        VERIFY_ARE_EQUAL(std::wstring{ L"--model" }, args[0]);
        VERIFY_ARE_EQUAL(std::wstring{ L"model with spaces" }, args[1]);
        VERIFY_ARE_EQUAL(std::wstring{ L"--permission-mode" }, args[2]);
        VERIFY_ARE_EQUAL(std::wstring{ L"plan" }, args[3]);
        VERIFY_ARE_EQUAL(std::wstring{ L"--add-dir" }, args[4]);
        VERIFY_ARE_EQUAL(std::wstring{ LR"(C:\source & (tree)\)" }, args[5]);
    }

    void CustomAgentAndPolicyTests::AgentProfileSplitTargets()
    {
        Json::Value action{ Json::objectValue };
        action["splitMode"] = "profile";
        const auto [parsed, warnings] = implementation::SplitPaneArgs::FromJson(action);
        VERIFY_IS_TRUE(warnings.empty());
        VERIFY_ARE_EQUAL(SplitType::Profile, parsed.as<SplitPaneArgs>().SplitMode());
        VERIFY_ARE_EQUAL(std::string{ "profile" }, implementation::SplitPaneArgs::ToJson(parsed)["splitMode"].asString());

        const auto settings = winrt::make<implementation::CascadiaSettings>(std::string_view{
            R"({"defaultProfile":"{00000000-0000-0000-0000-000000000001}","profiles":[
              {"guid":"{00000000-0000-0000-0000-000000000001}","name":"Shell","commandline":"cmd.exe"},
              {"guid":"{00000000-0000-0000-0000-000000000002}","name":"Agent","commandline":"cmd.exe"}]})" });
        auto source = settings.ActiveProfiles().GetAt(1);
        const auto shell = settings.ActiveProfiles().GetAt(0);
        namespace Splits = ::Microsoft::Terminal::ProfileSplits;
        VERIFY_IS_TRUE(Splits::Resolve(settings, source, nullptr).duplicate);
        source.DefaultSplitProfile(L"default");
        VERIFY_ARE_EQUAL(shell.Guid(), Splits::Resolve(settings, source, nullptr).target.Guid());
        source.DefaultSplitProfile(L"{00000000-0000-0000-0000-000000000001}");
        VERIFY_ARE_EQUAL(shell.Guid(), Splits::Resolve(settings, source, nullptr).target.Guid());
        const auto defaults = CascadiaSettings::LoadDefaults().ActionMap();
        for (const auto id : { L"Terminal.SplitProfileDown", L"Terminal.SplitProfileRight", L"Terminal.SplitProfileAuto" })
        {
            const auto args = defaults.GetActionByID(id).ActionAndArgs().Args().as<SplitPaneArgs>();
            VERIFY_ARE_EQUAL(SplitType::Profile, args.SplitMode());
            const auto decision = Splits::Resolve(settings, source, args.ContentArgs());
            VERIFY_IS_FALSE(decision.duplicate);
            VERIFY_IS_FALSE(decision.unavailable);
            VERIFY_ARE_EQUAL(shell.Guid(), decision.target.Guid());
        }
        source.DefaultSplitProfile(L"invalid-guid");
        const auto missing = Splits::Resolve(settings, source, nullptr);
        VERIFY_IS_TRUE(missing.unavailable);
        VERIFY_ARE_EQUAL(shell.Guid(), missing.target.Guid());
        NewTerminalArgs explicitArgs{};
        explicitArgs.Profile(L"Agent");
        const auto explicitDecision = Splits::Resolve(settings, source, explicitArgs);
        VERIFY_IS_FALSE(explicitDecision.duplicate);
        VERIFY_IS_FALSE(explicitDecision.unavailable);
        VERIFY_IS_NULL(explicitDecision.target);
        explicitArgs.Profile(L"");
        explicitArgs.Commandline(L"cmd.exe");
        VERIFY_IS_NULL(Splits::Resolve(settings, source, explicitArgs).target);
        explicitArgs.Commandline(L"");
        explicitArgs = NewTerminalArgs{ 0 };
        VERIFY_IS_NULL(Splits::Resolve(settings, source, explicitArgs).target);
        VERIFY_IS_NULL(Splits::Resolve(settings, source, BaseContentArgs{ L"scratchpad" }).target);
        source.DefaultSplitProfile(L"{00000000-0000-0000-0000-000000000002}");
        source.Hidden(true);
        VERIFY_IS_TRUE(Splits::Resolve(settings, source, nullptr).unavailable);
    }

    void CustomAgentAndPolicyTests::NativeAgentCreationPolicyUsesCurrentSnapshot()
    {
        _NativeAgentCreationPolicyUsesCurrentSnapshot();
    }

    void CustomAgentAndPolicyTests::CustomAcpAgentRoundtrips()
    {
        // The whole point of PR #123: a custom agent must survive load
        // with its "custom:" prefix intact. If this regresses, the
        // settings page reverts to the default agent on next load.
        const auto settings = MakeSettings(R"("acpAgent": "custom:helper", "acpCustomCommand": "helper.cmd --acp")");
        const auto& globals = settings->GlobalSettings();
        VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:helper" }, globals.AcpAgent());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"helper.cmd --acp" }, globals.AcpCustomCommand());
    }

    void CustomAgentAndPolicyTests::CustomDelegateAgentRoundtrips()
    {
        const auto settings = MakeSettings(R"("delegateAgent": "custom:helper", "delegateCustomCommand": "helper.cmd --acp")");
        const auto& globals = settings->GlobalSettings();
        VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:helper" }, globals.DelegateAgent());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"helper.cmd --acp" }, globals.DelegateCustomCommand());
    }

    void CustomAgentAndPolicyTests::CustomAgentCollectionsRoundtrip()
    {
        const auto settings = MakeSettings(
            R"("acpCustomCommands": ["test", "test2"], "delegateCustomCommands": ["delegate1", "delegate2"])");
        const auto& globals = settings->GlobalSettings();

        const auto acpCommands = globals.AcpCustomCommands();
        VERIFY_ARE_EQUAL(uint32_t{ 2 }, acpCommands.Size());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"test" }, acpCommands.GetAt(0));
        VERIFY_ARE_EQUAL(winrt::hstring{ L"test2" }, acpCommands.GetAt(1));

        const auto delegateCommands = globals.DelegateCustomCommands();
        VERIFY_ARE_EQUAL(uint32_t{ 2 }, delegateCommands.Size());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"delegate1" }, delegateCommands.GetAt(0));
        VERIFY_ARE_EQUAL(winrt::hstring{ L"delegate2" }, delegateCommands.GetAt(1));

        const auto serialized = settings->ToJson();
        VERIFY_ARE_EQUAL(Json::ArrayIndex{ 2 }, serialized["acpCustomCommands"].size());
        VERIFY_ARE_EQUAL(std::string{ "test" }, serialized["acpCustomCommands"][0].asString());
        VERIFY_ARE_EQUAL(std::string{ "test2" }, serialized["acpCustomCommands"][1].asString());
        VERIFY_ARE_EQUAL(Json::ArrayIndex{ 2 }, serialized["delegateCustomCommands"].size());
        VERIFY_ARE_EQUAL(std::string{ "delegate1" }, serialized["delegateCustomCommands"][0].asString());
        VERIFY_ARE_EQUAL(std::string{ "delegate2" }, serialized["delegateCustomCommands"][1].asString());
    }

    void CustomAgentAndPolicyTests::QuotedPathCustomCommandRoundtrips()
    {
        // Commands containing spaces (so containing JSON-escaped quotes)
        // are common for users on the Windows installer paths. Make sure
        // the parser preserves them verbatim.
        const auto settings = MakeSettings(
            R"("acpAgent": "custom:helper", "acpCustomCommand": "\"C:\\Program Files\\helper\\helper.cmd\" --acp")");
        const auto& globals = settings->GlobalSettings();
        VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:helper" }, globals.AcpAgent());
        VERIFY_ARE_EQUAL(winrt::hstring{ LR"("C:\Program Files\helper\helper.cmd" --acp)" },
                         globals.AcpCustomCommand());
    }

    // ── EffectiveAcpAgent ───────────────────────────────────────────────

    void CustomAgentAndPolicyTests::EffectiveAcpAgentEmptyStaysEmpty()
    {
        // User explicitly cleared the agent (vs. relying on the "copilot"
        // default). EffectiveAcpAgent must short-circuit before policy
        // checks and return empty unchanged.
        const auto settings = MakeSettings(R"("acpAgent": "")");
        SetPolicy(MakePolicy());
        VERIFY_ARE_EQUAL(winrt::hstring{}, settings->GlobalSettings().EffectiveAcpAgent());
    }

    void CustomAgentAndPolicyTests::EffectiveAcpAgentBuiltInPassesWhenNoAllowlist()
    {
        // No AllowedAgents policy → all built-in agents pass through.
        const auto settings = MakeSettings(R"("acpAgent": "copilot")");
        SetPolicy(MakePolicy());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"copilot" }, settings->GlobalSettings().EffectiveAcpAgent());
    }

    void CustomAgentAndPolicyTests::EffectiveAcpAgentBuiltInPassesWhenInAllowlist()
    {
        const auto settings = MakeSettings(R"("acpAgent": "copilot")");
        SetPolicy(MakePolicy(std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{ L"copilot", L"gemini" }));
        VERIFY_ARE_EQUAL(winrt::hstring{ L"copilot" }, settings->GlobalSettings().EffectiveAcpAgent());
    }

    void CustomAgentAndPolicyTests::EffectiveAcpAgentBuiltInBlockedWhenMissingFromAllowlist()
    {
        // IT admin published an allowlist that does NOT contain "copilot".
        // EffectiveAcpAgent must collapse the user's choice to empty.
        const auto settings = MakeSettings(R"("acpAgent": "copilot")");
        SetPolicy(MakePolicy(std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{ L"gemini" }));
        VERIFY_ARE_EQUAL(winrt::hstring{}, settings->GlobalSettings().EffectiveAcpAgent());
    }

    void CustomAgentAndPolicyTests::EffectiveAcpAgentBuiltInMatchIsCaseInsensitive()
    {
        // AgentPolicy::CaseInsensitiveLess is used so admin can spell
        // "Copilot" / "COPILOT" / "copilot" and they all match.
        const auto settings = MakeSettings(R"("acpAgent": "copilot")");
        SetPolicy(MakePolicy(std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{ L"Copilot" }));
        VERIFY_ARE_EQUAL(winrt::hstring{ L"copilot" }, settings->GlobalSettings().EffectiveAcpAgent());
    }

    void CustomAgentAndPolicyTests::EffectiveAcpAgentBuiltInBlockedByEmptyAllowlist()
    {
        // Empty allowlist (configured but empty) means *nothing* is
        // allowed. Distinct from "not configured" (nullopt) which means
        // everything is allowed.
        const auto settings = MakeSettings(R"("acpAgent": "copilot")");
        SetPolicy(MakePolicy(std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{}));
        VERIFY_ARE_EQUAL(winrt::hstring{}, settings->GlobalSettings().EffectiveAcpAgent());
    }

    void CustomAgentAndPolicyTests::EffectiveAcpAgentCustomPassesWhenNoCustomPolicy()
    {
        const auto settings = MakeSettings(R"("acpAgent": "custom:helper", "acpCustomCommand": "helper.cmd")");
        SetPolicy(MakePolicy(/*allowedAgents*/ std::nullopt, AgentPolicy::PolicyState::NotConfigured));
        VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:helper" }, settings->GlobalSettings().EffectiveAcpAgent());
    }

    void CustomAgentAndPolicyTests::EffectiveAcpAgentCustomBlockedByCustomPolicy()
    {
        const auto settings = MakeSettings(R"("acpAgent": "custom:helper", "acpCustomCommand": "helper.cmd")");
        SetPolicy(MakePolicy(/*allowedAgents*/ std::nullopt, AgentPolicy::PolicyState::Blocked));
        VERIFY_ARE_EQUAL(winrt::hstring{}, settings->GlobalSettings().EffectiveAcpAgent());
    }

    void CustomAgentAndPolicyTests::EffectiveAcpAgentCustomIgnoresAllowedAgentsAllowlist()
    {
        // Documented behavior: AllowedAgents only filters built-in IDs.
        // A custom: agent is gated solely by AllowCustomAgents.
        //
        // Admin allowlist with only "gemini" — would block built-in
        // copilot. But a custom: agent passes through unchanged because
        // customAgents policy is NotConfigured / Allowed.
        const auto settings = MakeSettings(R"("acpAgent": "custom:helper", "acpCustomCommand": "helper.cmd")");
        SetPolicy(MakePolicy(std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{ L"gemini" },
                             AgentPolicy::PolicyState::NotConfigured));
        VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:helper" }, settings->GlobalSettings().EffectiveAcpAgent());
    }

    // ── EffectiveDelegateAgent ──────────────────────────────────────────

    void CustomAgentAndPolicyTests::EffectiveDelegateAgentEmptyStaysEmpty()
    {
        const auto settings = MakeSettings(R"("delegateAgent": "")");
        SetPolicy(MakePolicy());
        VERIFY_ARE_EQUAL(winrt::hstring{}, settings->GlobalSettings().EffectiveDelegateAgent());
    }

    void CustomAgentAndPolicyTests::EffectiveDelegateAgentBuiltInPassesWhenNoAllowlist()
    {
        const auto settings = MakeSettings(R"("delegateAgent": "copilot")");
        SetPolicy(MakePolicy());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"copilot" }, settings->GlobalSettings().EffectiveDelegateAgent());
    }

    void CustomAgentAndPolicyTests::EffectiveDelegateAgentBuiltInBlockedWhenMissingFromAllowlist()
    {
        const auto settings = MakeSettings(R"("delegateAgent": "copilot")");
        SetPolicy(MakePolicy(std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{ L"gemini" }));
        VERIFY_ARE_EQUAL(winrt::hstring{}, settings->GlobalSettings().EffectiveDelegateAgent());
    }

    void CustomAgentAndPolicyTests::EffectiveDelegateAgentCustomBlockedByCustomPolicy()
    {
        const auto settings = MakeSettings(R"("delegateAgent": "custom:helper", "delegateCustomCommand": "helper.cmd")");
        SetPolicy(MakePolicy(/*allowedAgents*/ std::nullopt, AgentPolicy::PolicyState::Blocked));
        VERIFY_ARE_EQUAL(winrt::hstring{}, settings->GlobalSettings().EffectiveDelegateAgent());
    }

    void CustomAgentAndPolicyTests::EffectiveDelegateAgentCustomIgnoresAllowedAgentsAllowlist()
    {
        const auto settings = MakeSettings(R"("delegateAgent": "custom:helper", "delegateCustomCommand": "helper.cmd")");
        SetPolicy(MakePolicy(std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{ L"gemini" },
                             AgentPolicy::PolicyState::NotConfigured));
        VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:helper" }, settings->GlobalSettings().EffectiveDelegateAgent());
    }

    // ── Lock-state ──────────────────────────────────────────────────────

    void CustomAgentAndPolicyTests::IsAgentPolicyLockedTracksAllowedAgents()
    {
        // No allowlist → not locked.
        auto settings = MakeSettings({});
        SetPolicy(MakePolicy());
        VERIFY_IS_FALSE(settings->GlobalSettings().IsAgentPolicyLocked());

        // Allowlist present → locked.
        settings = MakeSettings({});
        SetPolicy(MakePolicy(std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{ L"copilot" }));
        VERIFY_IS_TRUE(settings->GlobalSettings().IsAgentPolicyLocked());

        // Empty allowlist also counts as configured → locked.
        settings = MakeSettings({});
        SetPolicy(MakePolicy(std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{}));
        VERIFY_IS_TRUE(settings->GlobalSettings().IsAgentPolicyLocked());
    }

    void CustomAgentAndPolicyTests::IsCustomAgentPolicyLockedTracksBlocked()
    {
        auto settings = MakeSettings({});
        SetPolicy(MakePolicy(std::nullopt, AgentPolicy::PolicyState::NotConfigured));
        VERIFY_IS_FALSE(settings->GlobalSettings().IsCustomAgentPolicyLocked());

        settings = MakeSettings({});
        SetPolicy(MakePolicy(std::nullopt, AgentPolicy::PolicyState::Allowed));
        VERIFY_IS_FALSE(settings->GlobalSettings().IsCustomAgentPolicyLocked());

        settings = MakeSettings({});
        SetPolicy(MakePolicy(std::nullopt, AgentPolicy::PolicyState::Blocked));
        VERIFY_IS_TRUE(settings->GlobalSettings().IsCustomAgentPolicyLocked());
    }

    // ── Built-in agent + feature settings round-trip ────────────────────

    void CustomAgentAndPolicyTests::BuiltInAcpAgentRoundtrips()
    {
        // A built-in agent id (no "custom:" prefix) must survive load verbatim.
        const auto settings = MakeSettings(R"("acpAgent": "gemini")");
        VERIFY_ARE_EQUAL(winrt::hstring{ L"gemini" }, settings->GlobalSettings().AcpAgent());
    }

    void CustomAgentAndPolicyTests::BuiltInDelegateAgentRoundtrips()
    {
        const auto settings = MakeSettings(R"("delegateAgent": "claude")");
        VERIFY_ARE_EQUAL(winrt::hstring{ L"claude" }, settings->GlobalSettings().DelegateAgent());
    }

    void CustomAgentAndPolicyTests::AcpAndDelegateModelRoundtrip()
    {
        const auto settings = MakeSettings(R"("acpModel": "gpt-5", "delegateModel": "claude-4")");
        VERIFY_ARE_EQUAL(winrt::hstring{ L"gpt-5" }, settings->GlobalSettings().AcpModel());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"claude-4" }, settings->GlobalSettings().DelegateModel());
    }

    void CustomAgentAndPolicyTests::CustomModelProvidersRoundtrip()
    {
        const auto settings = MakeSettings(
            R"("customModelSelection": "custom:provider-openrouter:qwen/qwen3.5-9b", "customModelProviders": [{"id":"provider-openrouter","name":"OpenRouter","baseUrl":"https://openrouter.ai/api/v1","apiContract":"openai-compatible","location":"cloud","apiKeyCredential":"{11111111-1111-1111-1111-111111111111}","models":[{"id":"qwen/qwen3.5-9b","name":"Qwen 3.5 9B"},{"id":"deepseek/deepseek-v3","name":"DeepSeek V3"}]},{"id":"provider-ollama","baseUrl":"http://localhost:11434/v1","location":"auto","models":[{"id":"qwen3.5:9b","name":"Qwen 3.5 9B"}]}])");
        const auto& globals = settings->GlobalSettings();
        VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:provider-openrouter:qwen/qwen3.5-9b" }, globals.CustomModelSelection());
        const auto providers = globals.CustomModelProviders();
        VERIFY_ARE_EQUAL(2u, providers.Size());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"provider-openrouter" }, providers.GetAt(0).Id());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"https://openrouter.ai/api/v1" }, providers.GetAt(0).BaseUrl());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"openai-compatible" }, providers.GetAt(0).ApiContract());
        VERIFY_IS_TRUE(providers.GetAt(0).ApiKeyRequired());
        VERIFY_ARE_EQUAL(2u, providers.GetAt(0).Models().Size());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"qwen/qwen3.5-9b" }, providers.GetAt(0).Models().GetAt(0).Id());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"provider-ollama" }, providers.GetAt(1).Id());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"localhost" }, providers.GetAt(1).Name());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"openai-compatible" }, providers.GetAt(1).ApiContract());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"auto" }, providers.GetAt(1).Location());
        VERIFY_IS_FALSE(providers.GetAt(1).ApiKeyRequired());
        VERIFY_ARE_EQUAL(1u, providers.GetAt(1).Models().Size());

        const auto copy = settings->Copy();
        const auto copyImpl = winrt::get_self<implementation::CascadiaSettings>(copy);
        copyImpl->GlobalSettings().CustomModelProviders().GetAt(0).Name(L"Changed");
        VERIFY_ARE_EQUAL(winrt::hstring{ L"OpenRouter" }, providers.GetAt(0).Name());

        auto addedProviders = winrt::single_threaded_vector<CustomModelProvider>();
        auto addedProvider = CustomModelProvider{ L"provider-added", L"Added", L"https://example.test/v1" };
        addedProvider.Location(L"cloud");
        addedProvider.ApiKeyCredential(L"{22222222-2222-2222-2222-222222222222}");
        addedProvider.ApiKeyRequired(true);
        addedProvider.Models().Append(CustomModel{ L"test-model", L"Test model" });
        addedProviders.Append(addedProvider);
        globals.CustomModelProviders(addedProviders);

        const auto serialized = settings->ToJson();
        const auto& serializedProviders = serialized["customModelProviders"];
        VERIFY_IS_TRUE(serializedProviders.isArray());
        VERIFY_ARE_EQUAL(Json::ArrayIndex{ 1 }, serializedProviders.size());
        VERIFY_ARE_EQUAL(std::string{ "provider-added" }, serializedProviders[0]["id"].asString());
        VERIFY_ARE_EQUAL(std::string{ "openai-compatible" }, serializedProviders[0]["apiContract"].asString());
        VERIFY_IS_TRUE(serializedProviders[0]["apiKeyRequired"].asBool());
    }

    void CustomAgentAndPolicyTests::CustomModelProviderContractNormalization()
    {
        const auto settings = MakeSettings(
            R"("customModelProviders": [{"id":"missing","baseUrl":"https://missing.test/v1","models":[]},{"id":"blank","baseUrl":"https://blank.test/v1","apiContract":" \t ","models":[]},{"id":"unsupported","baseUrl":"https://unsupported.test/v1","apiContract":"openai-responses","models":[]},{"id":"padded","baseUrl":"https://padded.test/v1","apiContract":" openai-compatible ","models":[]}])");
        const auto providers = settings->GlobalSettings().CustomModelProviders();
        VERIFY_ARE_EQUAL(4u, providers.Size());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"openai-compatible" }, providers.GetAt(0).ApiContract());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"openai-compatible" }, providers.GetAt(1).ApiContract());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"openai-responses" }, providers.GetAt(2).ApiContract());
        VERIFY_ARE_EQUAL(winrt::hstring{ L" openai-compatible " }, providers.GetAt(3).ApiContract());
    }

    void CustomAgentAndPolicyTests::CustomModelProviderContractFiltering()
    {
        namespace CustomModels = ::Microsoft::Terminal::CustomModels;

        auto providers = winrt::single_threaded_vector<CustomModelProvider>();
        auto supported = CustomModelProvider{ L"supported", L"Supported", L"https://supported.test/v1" };
        supported.Models().Append(CustomModel{ L"model-a", L"Model A" });
        providers.Append(supported);

        auto unsupported = CustomModelProvider{ L"unsupported", L"Unsupported", L"https://unsupported.test/v1" };
        unsupported.ApiContract(L"openai-responses");
        unsupported.Models().Append(CustomModel{ L"model-b", L"Model B" });
        providers.Append(unsupported);

        const auto catalog = CustomModels::CaptureCatalog(providers);
        VERIFY_ARE_EQUAL(size_t{ 1 }, catalog.size());
        VERIFY_ARE_EQUAL(std::string{ "custom:supported:model-a" }, catalog[0].selectionId);
        VERIFY_ARE_EQUAL(
            std::string{ CustomModels::CanonicalApiContractUtf8 },
            catalog[0].apiContract);
    }

    void CustomAgentAndPolicyTests::CustomModelProviderSelectionPreservesUnsupportedContract()
    {
        namespace CustomModels = ::Microsoft::Terminal::CustomModels;

        const auto settings = MakeSettings(
            R"("customModelSelection":"custom:future:future-model","customModelProviders":[{"id":"future","baseUrl":"https://user:password@future.example/v2?token=secret#fragment","apiContract":"future-contract-v2","models":[{"id":"future-model","name":"Future Model"}]}])");
        const auto& globals = settings->GlobalSettings();
        VERIFY_ARE_EQUAL(
            winrt::hstring{ L"custom:future:future-model" },
            globals.CustomModelSelection());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"future.example" }, globals.CustomModelProviders().GetAt(0).Name());
        VERIFY_IS_TRUE(CustomModels::SelectionExists(
            globals.CustomModelProviders(),
            std::wstring_view{ globals.CustomModelSelection() }));
        VERIFY_IS_FALSE(CustomModels::SelectionExists(
            globals.CustomModelProviders(),
            L"custom:future:missing-model"));

        const auto helperCatalog = CustomModels::CaptureCatalog(globals.CustomModelProviders());
        VERIFY_ARE_EQUAL(size_t{ 0 }, helperCatalog.size());
        const auto serialized = settings->ToJson();
        VERIFY_ARE_EQUAL(
            std::string{ "custom:future:future-model" },
            serialized["customModelSelection"].asString());
    }

    void CustomAgentAndPolicyTests::CustomModelProviderDerivedNameSanitizesEndpoint()
    {
        namespace CustomModels = ::Microsoft::Terminal::CustomModels;

        const auto settings = MakeSettings(
            R"("customModelProviders":[{"id":"provider","name":"https://user:password@models.example:8443/v1?token=secret#fragment","baseUrl":"https://user:password@models.example:8443/v1?token=secret#fragment","models":[{"id":"model-a"}]}])");
        const auto provider = settings->GlobalSettings().CustomModelProviders().GetAt(0);
        VERIFY_ARE_EQUAL(winrt::hstring{ L"models.example" }, provider.Name());

        const auto catalog = CustomModels::CaptureCatalog(
            settings->GlobalSettings().CustomModelProviders());
        VERIFY_ARE_EQUAL(size_t{ 1 }, catalog.size());
        const auto serialized = CustomModels::SerializeCatalog(catalog);
        VERIFY_ARE_EQUAL(std::string::npos, serialized.find("user"));
        VERIFY_ARE_EQUAL(std::string::npos, serialized.find("password"));
        VERIFY_ARE_EQUAL(std::string::npos, serialized.find("token"));
        VERIFY_ARE_EQUAL(std::string::npos, serialized.find("base_url"));
        VERIFY_ARE_EQUAL(std::string::npos, serialized.find("/v1"));
        VERIFY_IS_TRUE(serialized.find("models.example") != std::string::npos);
    }

    void CustomAgentAndPolicyTests::CustomModelProviderEditorMergePreservesUnsupported()
    {
        namespace CustomModels = ::Microsoft::Terminal::CustomModels;

        auto removed = CustomModelProvider{ L"removed", L"Removed", L"https://removed.test/v1" };
        removed.Models().Append(CustomModel{ L"removed-model", L"Removed Model" });

        auto hidden = CustomModelProvider{ L"future", L"Future Provider", L"https://future.test/v2" };
        hidden.ApiContract(L"future-contract-v2");
        hidden.Location(L"cloud");
        hidden.ApiKeyCredential(L"{11111111-1111-1111-1111-111111111111}");
        hidden.ApiKeyRequired(true);
        hidden.Models().Append(CustomModel{ L"future-model", L"Future Model" });

        auto editedOriginal = CustomModelProvider{ L"edited", L"Before", L"https://before.test/v1" };
        editedOriginal.Models().Append(CustomModel{ L"old-model", L"Old Model" });

        auto editedVisible = CustomModelProvider{ L"edited", L"After", L"https://after.test/v1" };
        editedVisible.Models().Append(CustomModel{ L"new-model", L"New Model" });
        auto addedVisible = CustomModelProvider{ L"added", L"Added", L"https://added.test/v1" };
        addedVisible.Models().Append(CustomModel{ L"added-model", L"Added Model" });

        const std::array original{ removed, hidden, editedOriginal };
        const std::array visible{ editedVisible, addedVisible };
        const auto merged =
            CustomModels::MergeProviderEditsPreservingUnsupported(original, visible);

        VERIFY_ARE_EQUAL(size_t{ 3 }, merged.size());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"future" }, merged[0].Id());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"future-contract-v2" }, merged[0].ApiContract());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"https://future.test/v2" }, merged[0].BaseUrl());
        VERIFY_ARE_EQUAL(
            winrt::hstring{ L"{11111111-1111-1111-1111-111111111111}" },
            merged[0].ApiKeyCredential());
        VERIFY_IS_TRUE(merged[0].ApiKeyRequired());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"future-model" }, merged[0].Models().GetAt(0).Id());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"edited" }, merged[1].Id());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"After" }, merged[1].Name());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"new-model" }, merged[1].Models().GetAt(0).Id());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"added" }, merged[2].Id());
        VERIFY_IS_FALSE(std::ranges::any_of(merged, [](const auto& provider) {
            return provider.Id() == L"removed";
        }));
    }

    void CustomAgentAndPolicyTests::CustomModelProviderMultiModelDisplay()
    {
        namespace CustomModels = ::Microsoft::Terminal::CustomModels;

        auto provider = CustomModelProvider{ L"provider", L"Provider", L"https://example.test/v1" };
        provider.Models().Append(CustomModel{ L"model-a", L"Friendly Model" });
        provider.Models().Append(CustomModel{ L"model-b", L"model-b" });

        VERIFY_ARE_EQUAL(
            winrt::hstring{ L"Friendly Model (model-a)\n"
                            L"model-b" },
            CustomModels::FormatModelDisplayText(provider));

        const auto providers = std::array{ provider };
        const auto catalog = CustomModels::CaptureCatalog(providers);
        VERIFY_ARE_EQUAL(size_t{ 2 }, catalog.size());
        VERIFY_ARE_EQUAL(std::string{ "custom:provider:model-a" }, catalog[0].selectionId);
        VERIFY_ARE_EQUAL(std::string{ "custom:provider:model-b" }, catalog[1].selectionId);
    }

    void CustomAgentAndPolicyTests::AcpRuntimeModelsAreScopedByAgent()
    {
        const auto state = AcpRuntimeState::Current();
        auto copilotModels = winrt::single_threaded_vector<AcpModelInfo>();
        copilotModels.Append(winrt::make<implementation::AcpModelInfo>(
            L"custom:openrouter:deepseek",
            L"deepseek (BYOK)",
            L"OpenRouter"));
        auto claudeModels = winrt::single_threaded_vector<AcpModelInfo>();
        claudeModels.Append(winrt::make<implementation::AcpModelInfo>(
            L"default",
            L"Default",
            L"Claude default"));

        state.SetAvailableModels(L"custom:Test-Copilot", copilotModels.GetView(), L"custom:openrouter:deepseek");
        state.SetAvailableModels(L"test-claude", claudeModels.GetView(), L"default");

        const auto cachedCopilot = state.AvailableModels(L"custom:test-copilot");
        const auto cachedClaude = state.AvailableModels(L"test-claude");
        VERIFY_ARE_EQUAL(1u, cachedCopilot.Size());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:openrouter:deepseek" }, cachedCopilot.GetAt(0).Id());
        VERIFY_ARE_EQUAL(1u, cachedClaude.Size());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"default" }, cachedClaude.GetAt(0).Id());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:openrouter:deepseek" }, state.CurrentModelId(L"CUSTOM:TEST-COPILOT"));
        VERIFY_ARE_EQUAL(winrt::hstring{ L"default" }, state.CurrentModelId(L"test-claude"));
        VERIFY_ARE_EQUAL(0u, state.AvailableModels(L"test-missing").Size());

        const auto staleRevision = state.Revision(L"custom:test-copilot");
        state.SetAvailableModels(L"custom:test-copilot", claudeModels.GetView(), L"default");
        VERIFY_IS_FALSE(state.TrySetAvailableModels(
            L"custom:test-copilot",
            staleRevision,
            copilotModels.GetView(),
            L"custom:openrouter:deepseek"));
        VERIFY_ARE_EQUAL(winrt::hstring{ L"default" }, state.CurrentModelId(L"custom:test-copilot"));

        VERIFY_IS_FALSE(state.TrySetAvailableModels(
            L"test-missing-write",
            1,
            copilotModels.GetView(),
            L"custom:openrouter:deepseek"));
        VERIFY_ARE_EQUAL(0ull, state.Revision(L"test-missing-write"));
        VERIFY_ARE_EQUAL(winrt::hstring{}, state.CurrentModelId(L"test-missing-write"));
        VERIFY_ARE_EQUAL(0u, state.AvailableModels(L"test-missing-write").Size());
        VERIFY_IS_TRUE(state.TrySetAvailableModels(
            L"test-missing-write",
            0,
            copilotModels.GetView(),
            L"custom:openrouter:deepseek"));
        VERIFY_ARE_EQUAL(1ull, state.Revision(L"test-missing-write"));
        VERIFY_ARE_EQUAL(winrt::hstring{ L"custom:openrouter:deepseek" }, state.CurrentModelId(L"test-missing-write"));
    }

    void CustomAgentAndPolicyTests::AgentPanePositionRoundtripsAndDefaults()
    {
        // Explicit value survives load.
        const auto settings = MakeSettings(R"("agentPanePosition": "right")");
        VERIFY_ARE_EQUAL(winrt::hstring{ L"right" }, settings->GlobalSettings().AgentPanePosition());

        // Absent → falls back to the "bottom" default (MTSMSettings.h).
        const auto defaulted = MakeSettings({});
        VERIFY_ARE_EQUAL(winrt::hstring{ L"bottom" }, defaulted->GlobalSettings().AgentPanePosition());
    }

    void CustomAgentAndPolicyTests::ShowTokenUsageAndCostRoundtripsAndDefaultsOn()
    {
        const auto enabled = MakeSettings(R"("showTokenUsageAndCost": true)");
        VERIFY_IS_TRUE(enabled->GlobalSettings().ShowTokenUsageAndCost());

        const auto disabled = MakeSettings(R"("showTokenUsageAndCost": false)");
        VERIFY_IS_FALSE(disabled->GlobalSettings().ShowTokenUsageAndCost());

        const auto defaulted = MakeSettings({});
        VERIFY_IS_TRUE(defaulted->GlobalSettings().ShowTokenUsageAndCost());
    }

    void CustomAgentAndPolicyTests::AgentSessionManagementRoundtripsDefaultsOnAndHonorsPolicy()
    {
        const auto disabled = MakeSettings(R"("agentSessionManagementEnabled": false)");
        SetPolicy(MakePolicy());
        VERIFY_IS_FALSE(disabled->GlobalSettings().AgentSessionManagementEnabled());
        VERIFY_IS_FALSE(disabled->GlobalSettings().EffectiveAgentSessionManagementEnabled());

        const auto defaulted = MakeSettings({});
        SetPolicy(MakePolicy());
        VERIFY_IS_TRUE(defaulted->GlobalSettings().AgentSessionManagementEnabled());
        VERIFY_IS_TRUE(defaulted->GlobalSettings().EffectiveAgentSessionManagementEnabled());

        const auto blocked = MakeSettings(R"("agentSessionManagementEnabled": true)");
        SetPolicy(MakePolicy(
            std::nullopt,
            AgentPolicy::PolicyState::NotConfigured,
            AgentPolicy::PolicyState::NotConfigured,
            AgentPolicy::PolicyState::NotConfigured,
            AgentPolicy::PolicyState::Blocked));
        VERIFY_IS_TRUE(blocked->GlobalSettings().AgentSessionManagementEnabled());
        VERIFY_IS_FALSE(blocked->GlobalSettings().EffectiveAgentSessionManagementEnabled());
    }

    void CustomAgentAndPolicyTests::AutoErrorSettingsRoundtrip()
    {
        const auto enabled = MakeSettings(R"("autoErrorDetectionEnabled": true, "autoFixEnabled": true)");
        VERIFY_IS_TRUE(enabled->GlobalSettings().AutoErrorDetectionEnabled());
        VERIFY_IS_TRUE(enabled->GlobalSettings().AutoFixEnabled());

        const auto detectionOnly = MakeSettings(R"("autoErrorDetectionEnabled": true, "autoFixEnabled": false)");
        VERIFY_IS_TRUE(detectionOnly->GlobalSettings().AutoErrorDetectionEnabled());
        VERIFY_IS_FALSE(detectionOnly->GlobalSettings().AutoFixEnabled());

        const auto off = MakeSettings(R"("autoErrorDetectionEnabled": false, "autoFixEnabled": false)");
        VERIFY_IS_FALSE(off->GlobalSettings().AutoErrorDetectionEnabled());
        VERIFY_IS_FALSE(off->GlobalSettings().AutoFixEnabled());

        const auto defaulted = MakeSettings({});
        VERIFY_IS_TRUE(defaulted->GlobalSettings().AutoErrorDetectionEnabled());
        VERIFY_IS_FALSE(defaulted->GlobalSettings().AutoFixEnabled());
    }

    void CustomAgentAndPolicyTests::EffectiveAutoFixFalseWhenDetectionOff()
    {
        const auto detectionOff = MakeSettings(
            R"("autoErrorDetectionEnabled": false, "autoFixEnabled": true)");
        SetPolicy(MakePolicy());
        VERIFY_IS_FALSE(detectionOff->GlobalSettings().EffectiveAutoFixEnabled());

        const auto bothOn = MakeSettings(
            R"("autoErrorDetectionEnabled": true, "autoFixEnabled": true)");
        SetPolicy(MakePolicy());
        VERIFY_IS_TRUE(bothOn->GlobalSettings().EffectiveAutoFixEnabled());
    }

    void CustomAgentAndPolicyTests::AutoFixPolicyPreservesErrorDetection()
    {
        const auto settings = MakeSettings(
            R"("autoErrorDetectionEnabled": true, "autoFixEnabled": true)");
        SetPolicy(MakePolicy(
            std::nullopt,
            AgentPolicy::PolicyState::NotConfigured,
            AgentPolicy::PolicyState::NotConfigured,
            AgentPolicy::PolicyState::Blocked));

        VERIFY_IS_TRUE(settings->GlobalSettings().EffectiveAutoErrorDetectionEnabled());
        VERIFY_IS_FALSE(settings->GlobalSettings().EffectiveAutoFixEnabled());
        VERIFY_IS_TRUE(settings->GlobalSettings().IsAutoFixPolicyLocked());
    }

    void CustomAgentAndPolicyTests::AgentPaneYoloModeRoundtripsAndDefaults()
    {
        // Explicit value survives load, and the underlying setting is
        // readable independent of policy (policy NotConfigured → allowed).
        const auto settings = MakeSettings(R"("agentPane.yoloMode": true)");
        SetPolicy(MakePolicy());
        VERIFY_IS_TRUE(settings->GlobalSettings().AgentPaneYoloMode());
        VERIFY_IS_TRUE(settings->GlobalSettings().EffectiveAgentPaneYoloMode());

        // Absent → falls back to the `false` default (MTSMSettings.h).
        const auto defaulted = MakeSettings({});
        SetPolicy(MakePolicy());
        VERIFY_IS_FALSE(defaulted->GlobalSettings().AgentPaneYoloMode());
        VERIFY_IS_FALSE(defaulted->GlobalSettings().EffectiveAgentPaneYoloMode());
    }

    void CustomAgentAndPolicyTests::EffectiveAgentPaneYoloModeFalseForOpenCode()
    {
        const auto openCode = MakeSettings(
            R"("acpAgent": "opencode", "agentPane.yoloMode": true)");
        SetPolicy(MakePolicy());
        VERIFY_IS_TRUE(openCode->GlobalSettings().AgentPaneYoloMode());
        VERIFY_IS_FALSE(openCode->GlobalSettings().EffectiveAgentPaneYoloMode());

        const auto custom = MakeSettings(
            R"("acpAgent": "custom:local", "agentPane.yoloMode": true)");
        VERIFY_IS_TRUE(custom->GlobalSettings().EffectiveAgentPaneYoloMode());
    }

    void CustomAgentAndPolicyTests::EffectiveAgentPaneYoloModeFalseWhenDefaultAgentBlocked()
    {
        const auto builtIn = MakeSettings(
            R"("acpAgent": "copilot", "agentPane.yoloMode": true)");
        SetPolicy(MakePolicy(
            std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{ L"gemini" }));
        VERIFY_ARE_EQUAL(winrt::hstring{}, builtIn->GlobalSettings().EffectiveAcpAgent());
        VERIFY_IS_TRUE(builtIn->GlobalSettings().AgentPaneYoloMode());
        VERIFY_IS_FALSE(builtIn->GlobalSettings().EffectiveAgentPaneYoloMode());

        const auto custom = MakeSettings(
            R"("acpAgent": "custom:local", "agentPane.yoloMode": true)");
        SetPolicy(MakePolicy(
            /*allowedAgents*/ std::nullopt,
            AgentPolicy::PolicyState::Blocked));
        VERIFY_ARE_EQUAL(winrt::hstring{}, custom->GlobalSettings().EffectiveAcpAgent());
        VERIFY_IS_TRUE(custom->GlobalSettings().AgentPaneYoloMode());
        VERIFY_IS_FALSE(custom->GlobalSettings().EffectiveAgentPaneYoloMode());
    }

    void CustomAgentAndPolicyTests::CanEnableAgentPaneYoloModeTracksPolicyAndProvider()
    {
        const auto settings = MakeSettings(R"("acpAgent": "copilot")");
        SetPolicy(MakePolicy());
        const auto globals = settings->GlobalSettings();

        VERIFY_IS_TRUE(globals.CanEnableAgentPaneYoloMode());
        VERIFY_IS_TRUE(globals.CanEnableAgentPaneYoloModeForAgent(L"gemini"));
        VERIFY_IS_TRUE(globals.CanEnableAgentPaneYoloModeForAgent(L"custom:local"));
        VERIFY_IS_FALSE(globals.CanEnableAgentPaneYoloModeForAgent(L"opencode"));
        VERIFY_IS_FALSE(globals.CanEnableAgentPaneYoloModeForAgent(L""));

        SetPolicy(MakePolicy(
            /*allowedAgents*/ std::nullopt,
            AgentPolicy::PolicyState::NotConfigured,
            AgentPolicy::PolicyState::Blocked));
        VERIFY_IS_FALSE(globals.CanEnableAgentPaneYoloMode());
        VERIFY_IS_FALSE(globals.CanEnableAgentPaneYoloModeForAgent(L"gemini"));

        SetPolicy(MakePolicy(
            std::set<std::wstring, AgentPolicy::CaseInsensitiveLess>{ L"gemini" }));
        VERIFY_IS_FALSE(globals.CanEnableAgentPaneYoloMode());
        VERIFY_IS_FALSE(globals.CanEnableAgentPaneYoloModeForAgent(L"copilot"));

        SetPolicy(MakePolicy(
            /*allowedAgents*/ std::nullopt,
            AgentPolicy::PolicyState::Blocked));
        VERIFY_IS_FALSE(globals.CanEnableAgentPaneYoloModeForAgent(L"custom:local"));
    }

    void CustomAgentAndPolicyTests::OpenCodeDefaultClearsStoredAgentPaneYoloMode()
    {
        const auto openCode = MakeSettings(
            R"("acpAgent": "opencode", "agentPane.yoloMode": true)");
        const auto openCodeGlobals = openCode->GlobalSettings();
        const auto openCodeImpl = winrt::get_self<implementation::GlobalAppSettings>(openCodeGlobals);
        VERIFY_IS_TRUE(openCodeImpl->ClearAgentPaneYoloModeIfUnavailableDefault());
        VERIFY_IS_FALSE(openCodeGlobals.AgentPaneYoloMode());
        VERIFY_IS_FALSE(openCodeImpl->ClearAgentPaneYoloModeIfUnavailableDefault());

        const auto custom = MakeSettings(
            R"("acpAgent": "custom:opencode", "agentPane.yoloMode": true)");
        const auto customGlobals = custom->GlobalSettings();
        const auto customImpl = winrt::get_self<implementation::GlobalAppSettings>(customGlobals);
        VERIFY_IS_FALSE(customImpl->ClearAgentPaneYoloModeIfUnavailableDefault());
        VERIFY_IS_TRUE(customGlobals.AgentPaneYoloMode());
    }

    void CustomAgentAndPolicyTests::EffectiveAgentPaneYoloModeFalseWhenPolicyBlocked()
    {
        // The AllowAutomaticApproval admin policy overrides the user's toggle: even
        // with the setting on, a Blocked policy must force the effective
        // value to false, matching the AutoFix policy-gate pattern above.
        const auto settings = MakeSettings(R"("agentPane.yoloMode": true)");
        SetPolicy(MakePolicy(/*allowedAgents*/ std::nullopt,
                             /*customAgents*/ AgentPolicy::PolicyState::NotConfigured,
                             /*yoloMode*/ AgentPolicy::PolicyState::Blocked));
        VERIFY_IS_FALSE(settings->GlobalSettings().EffectiveAgentPaneYoloMode());
        // The raw (non-effective) setting still reflects the user's choice —
        // only the effective/gated accessor is policy-clamped.
        VERIFY_IS_TRUE(settings->GlobalSettings().AgentPaneYoloMode());
    }

    void CustomAgentAndPolicyTests::PolicyBlockClearsStoredAgentPaneYoloMode()
    {
        const auto settings = MakeSettings(R"("agentPane.yoloMode": true)");
        SetPolicy(MakePolicy(/*allowedAgents*/ std::nullopt,
                             /*customAgents*/ AgentPolicy::PolicyState::NotConfigured,
                             /*yoloMode*/ AgentPolicy::PolicyState::Blocked));

        const auto globals = settings->GlobalSettings();
        const auto impl = winrt::get_self<implementation::GlobalAppSettings>(globals);
        VERIFY_IS_TRUE(impl->ClearAgentPaneYoloModeIfPolicyBlocked());
        VERIFY_IS_FALSE(globals.AgentPaneYoloMode());
        VERIFY_IS_FALSE(impl->ClearAgentPaneYoloModeIfPolicyBlocked());
    }

    void CustomAgentAndPolicyTests::YoloSettingsNoticeTracksSelectedProviderAndPreference()
    {
        using namespace ::Microsoft::Terminal::Settings::Model::AgentRegistry;

        VERIFY_ARE_EQUAL(YoloSettingsNotice::None,
                         GetYoloSettingsNotice(L"opencode", true, false, true));
        VERIFY_ARE_EQUAL(YoloSettingsNotice::Conditional,
                         GetYoloSettingsNotice(L"gemini", true, false, true));
        VERIFY_ARE_EQUAL(YoloSettingsNotice::None,
                         GetYoloSettingsNotice(L"gemini", false, false, true));
        VERIFY_ARE_EQUAL(YoloSettingsNotice::None,
                         GetYoloSettingsNotice(L"copilot", true, false, true));
        VERIFY_ARE_EQUAL(YoloSettingsNotice::None,
                         GetYoloSettingsNotice(L"opencode", false, false, true));
        VERIFY_ARE_EQUAL(YoloSettingsNotice::None,
                         GetYoloSettingsNotice(L"opencode", true, true, true));
        VERIFY_ARE_EQUAL(YoloSettingsNotice::None,
                         GetYoloSettingsNotice(L"opencode", true, false, false));
        VERIFY_ARE_EQUAL(YoloSettingsNotice::None,
                         GetYoloSettingsNotice(L"custom:opencode", true, false, true));
    }

    void CustomAgentAndPolicyTests::IsYoloModePolicyLockedTracksBlocked()
    {
        const auto settings = MakeSettings({});

        SetPolicy(MakePolicy(std::nullopt, AgentPolicy::PolicyState::NotConfigured, AgentPolicy::PolicyState::NotConfigured));
        VERIFY_IS_FALSE(settings->GlobalSettings().IsYoloModePolicyLocked());

        SetPolicy(MakePolicy(std::nullopt, AgentPolicy::PolicyState::NotConfigured, AgentPolicy::PolicyState::Allowed));
        VERIFY_IS_FALSE(settings->GlobalSettings().IsYoloModePolicyLocked());

        SetPolicy(MakePolicy(std::nullopt, AgentPolicy::PolicyState::NotConfigured, AgentPolicy::PolicyState::Blocked));
        VERIFY_IS_TRUE(settings->GlobalSettings().IsYoloModePolicyLocked());
    }

    void CustomAgentAndPolicyTests::PolicyChangeWatcherObservesRecursiveMutation()
    {
        const auto keyPath = L"Software\\IntelligentTerminal\\Tests\\PolicyWatcher-" +
                             std::to_wstring(GetCurrentProcessId()) + L"-" +
                             std::to_wstring(GetTickCount64());
        const auto cleanup = wil::scope_exit([&] {
            RegDeleteTreeW(HKEY_CURRENT_USER, keyPath.c_str());
        });

        wil::unique_hkey key;
        VERIFY_ARE_EQUAL(
            static_cast<LSTATUS>(ERROR_SUCCESS),
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                keyPath.c_str(),
                0,
                nullptr,
                0,
                KEY_NOTIFY | KEY_CREATE_SUB_KEY,
                nullptr,
                &key,
                nullptr));
        wil::unique_event changed;
        changed.create();
        std::atomic_uint32_t callbackCount{ 0 };
        auto watcher = AgentPolicy::details::CreatePolicyChangeWatcher(
            std::move(key),
            [&](wil::RegistryChangeKind) {
                callbackCount.fetch_add(1, std::memory_order_relaxed);
                changed.SetEvent();
            });
        VERIFY_IS_TRUE(static_cast<bool>(watcher));

        wil::unique_hkey policyKey;
        const auto policyPath = keyPath + L"\\IntelligentTerminal";
        VERIFY_ARE_EQUAL(
            static_cast<LSTATUS>(ERROR_SUCCESS),
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                policyPath.c_str(),
                0,
                nullptr,
                0,
                KEY_SET_VALUE,
                nullptr,
                &policyKey,
                nullptr));
        constexpr DWORD blocked = 0;
        VERIFY_ARE_EQUAL(
            static_cast<LSTATUS>(ERROR_SUCCESS),
            RegSetValueExW(
                policyKey.get(),
                L"AllowAutomaticApproval",
                0,
                REG_DWORD,
                reinterpret_cast<const BYTE*>(&blocked),
                sizeof(blocked)));

        VERIFY_ARE_EQUAL(WAIT_OBJECT_0, WaitForSingleObject(changed.get(), 5000));
        VERIFY_IS_GREATER_THAN_OR_EQUAL(callbackCount.load(std::memory_order_relaxed), 1u);
    }

    void CustomAgentAndPolicyTests::PolicyChangeWatcherTargetsProductKey()
    {
        VERIFY_ARE_EQUAL(
            std::wstring_view{ AgentPolicy::PolicyRegKey },
            std::wstring_view{ AgentPolicy::PolicyWatchRegKey });
    }

    void CustomAgentAndPolicyTests::PolicyChangeWatcherTracksPolicyCreatedFromMissingAncestors()
    {
        const auto keyPath = L"Software\\IntelligentTerminal\\Tests\\PolicyWatcherAncestors-" +
                             std::to_wstring(GetCurrentProcessId()) + L"-" +
                             std::to_wstring(GetTickCount64());
        const auto cleanup = wil::scope_exit([&] {
            RegDeleteTreeW(HKEY_CURRENT_USER, keyPath.c_str());
        });

        wil::unique_hkey root;
        VERIFY_ARE_EQUAL(
            static_cast<LSTATUS>(ERROR_SUCCESS),
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                keyPath.c_str(),
                0,
                nullptr,
                0,
                KEY_NOTIFY | KEY_CREATE_SUB_KEY,
                nullptr,
                &root,
                nullptr));
        wil::unique_event changed;
        changed.create();
        wil::unique_registry_watcher_nothrow watcher;
        const auto arm = [&] {
            watcher = AgentPolicy::details::CreatePolicyChangeWatcher(
                root.get(),
                L"Policies\\Microsoft",
                [&](wil::RegistryChangeKind) {
                    changed.SetEvent();
                });
            VERIFY_IS_TRUE(static_cast<bool>(watcher));
        };
        const auto createAndObserve = [&](const wchar_t* relativePath) {
            VERIFY_WIN32_BOOL_SUCCEEDED(ResetEvent(changed.get()));
            arm();
            wil::unique_hkey created;
            VERIFY_ARE_EQUAL(
                static_cast<LSTATUS>(ERROR_SUCCESS),
                RegCreateKeyExW(
                    root.get(),
                    relativePath,
                    0,
                    nullptr,
                    0,
                    KEY_NOTIFY | KEY_CREATE_SUB_KEY | KEY_SET_VALUE,
                    nullptr,
                    &created,
                    nullptr));
            VERIFY_ARE_EQUAL(WAIT_OBJECT_0, WaitForSingleObject(changed.get(), 5000));
            return created;
        };

        createAndObserve(L"Policies");
        createAndObserve(L"Policies\\Microsoft");
        auto policyKey = createAndObserve(L"Policies\\Microsoft\\IntelligentTerminal");

        VERIFY_WIN32_BOOL_SUCCEEDED(ResetEvent(changed.get()));
        arm();
        constexpr DWORD blocked = 0;
        VERIFY_ARE_EQUAL(
            static_cast<LSTATUS>(ERROR_SUCCESS),
            RegSetValueExW(
                policyKey.get(),
                L"AllowAutomaticApproval",
                0,
                REG_DWORD,
                reinterpret_cast<const BYTE*>(&blocked),
                sizeof(blocked)));
        VERIFY_ARE_EQUAL(WAIT_OBJECT_0, WaitForSingleObject(changed.get(), 5000));
    }
}
