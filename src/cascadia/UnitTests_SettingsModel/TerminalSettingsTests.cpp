// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"

#include <til/io.h>
#include <til/rand.h>
#include <pcg_random.hpp>

#include "../TerminalSettingsModel/CascadiaSettings.h"
#include "../TerminalSettingsModel/ModelSerializationHelpers.h"
#include "../inc/AgentProfileUtils.h"
#include "../TerminalSettingsModel/DynamicProfileUtils.h"
#include "../TerminalSettingsModel/AutomaticUpdateDefaults.h"
#include "../TerminalSettingsModel/FileUtils.h"
#include <shlobj.h>
#include "TestUtils.h"

using namespace Microsoft::Console;
using namespace WEX::Logging;
using namespace WEX::TestExecution;
using namespace WEX::Common;
using namespace winrt::Microsoft::Terminal::Settings;
using namespace winrt::Microsoft::Terminal::Settings::Model;
using namespace winrt::Microsoft::Terminal::Control;

// This test **does not** link the adapter library, because the adapter will
// activate things in the Terminal.Settings.Model WinRT namespace. However,
// because we are a static library consumer of the settings model (so we can
// poke at the innards), we don't actually contain any activatable classes in
// the Model namespace.
//
// Usually, we don't need to activate classes from our own library using
// RoGetActivationFactory since we set CppWinRTOptimized=true[1]. The adapter
// doesn't know this.
//
// Including the cpp file in this project pulls in the local C++/WinRT headers
// for the adapter which *do* resolve to the optimized local component
// activator, rather than the ones the adapter is linked to.
//
// [1] https://web.archive.org/web/20250823030814/https://kennykerrca.wordpress.com/2019/06/07/cppwinrt-optimizing-components/
//
// Ideally, we would move this entire test suite to UnitTests_TerminalApp;
// however, it relies on some of CascadiaSettings, ActionMap and
// GlobalSettings' implementation details. Ugh.
#include "../TerminalSettingsAppAdapterLib/TerminalSettings.h"
#include "../TerminalApp/SelfUpdateStartupChoice.h"

namespace SettingsModelUnitTests
{
    class TerminalSettingsTests
    {
        TEST_CLASS(TerminalSettingsTests);

        TEST_METHOD(TestTerminalArgsForBinding);
        TEST_METHOD(CommandLineToArgvW);
        TEST_METHOD(NormalizeCommandLine);
        TEST_METHOD(GetProfileForArgsWithCommandline);
        TEST_METHOD(MakeSettingsForProfile);
        TEST_METHOD(AcrylicSettingsReachTerminal);
        TEST_METHOD(MakeSettingsForDefaultProfileThatDoesntExist);
        TEST_METHOD(TestLayerProfileOnColorScheme);
        TEST_METHOD(TestCommandlineToTitlePromotion);
        TEST_METHOD(TestInitialPositionParsing);
        TEST_METHOD(StartupLayoutRestoreModes);
        TEST_METHOD(AutomaticUpdatesRequireExplicitOptInAndRoundTrip);
        TEST_METHOD(AutomaticUpdateFreshPackageRequiresOriginalProvisioning);
        TEST_METHOD(AutomaticUpdateFreshSetupRejectsPriorFilesAndMigration);
        TEST_METHOD(AutomaticUpdateFreshWriteNeverOverwritesSavedChoice);
        TEST_METHOD(AutomaticUpdateLegacyUnpackagedPathIsUnredirected);
        TEST_METHOD(AutomaticUpdateResetDoesNotDropAnAmbiguousSavedChoice);
        TEST_METHOD(UpdateStartupChoiceRequiresConsentAndSuccessfulWrite);
        TEST_METHOD(UpdateStartupChoicePersistsBeforeQuit);
        TEST_METHOD(AgentProfileDirectCommandPrecedence);
        TEST_METHOD(AgentProfileCommandlineOverrides);
        TEST_METHOD(AgentProfileAppendRejectsEmbeddedNul);
        TEST_METHOD(AgentProfileAppendPreservesRawCommandline);
        TEST_METHOD(AgentProfileManagedLayoutOrphan);
    };

    void TerminalSettingsTests::UpdateStartupChoiceRequiresConsentAndSuccessfulWrite()
    {
        using Preference = FirstWindowPreference;
        using ::TerminalApp::CompleteUpdateStartupChoice;
        for (const auto& [confirmed, current, selection, writeSucceeds, expectedWrite, expectedQuit] :
             std::array{
                 std::tuple{ true, Preference::DefaultProfile, Preference::DefaultProfile, true, false, true },
                 std::tuple{ true, Preference::DefaultProfile, Preference::PersistedLayout, true, true, true },
                 std::tuple{ true, Preference::DefaultProfile, Preference::PersistedLayoutAndContent, true, true, true },
                 std::tuple{ false, Preference::DefaultProfile, Preference::PersistedLayout, true, false, false },
                 std::tuple{ true, Preference::PersistedLayout, Preference::PersistedLayoutAndContent, true, false, true },
                 std::tuple{ true, Preference::PersistedLayoutAndContent, Preference::PersistedLayout, true, false, true },
                 std::tuple{ true, Preference::DefaultProfile, Preference::PersistedLayout, false, true, false },
             })
        {
            std::vector<std::string_view> operations;
            std::optional<Preference> saved;
            const auto result = CompleteUpdateStartupChoice(
                confirmed, current, selection,
                [&](const auto preference) {
                    operations.emplace_back("save");
                    if (writeSucceeds)
                    {
                        saved = preference;
                    }
                    return writeSucceeds;
                },
                [&](const auto preference) {
                    operations.emplace_back("commit and quit");
                    VERIFY_IS_TRUE(preference == saved);
                });
            VERIFY_IS_TRUE(result == (!expectedWrite || writeSucceeds));
            const auto expected = expectedWrite ?
                                      (expectedQuit ? std::vector<std::string_view>{ "save", "commit and quit" } :
                                                      std::vector<std::string_view>{ "save" }) :
                                      (expectedQuit ? std::vector<std::string_view>{ "commit and quit" } :
                                                      std::vector<std::string_view>{});
            VERIFY_IS_TRUE(operations == expected);
        }
    }

    void TerminalSettingsTests::UpdateStartupChoicePersistsBeforeQuit()
    {
        using Preference = FirstWindowPreference;
        using Model = implementation::CascadiaSettings;
        GUID id{};
        THROW_IF_FAILED(CoCreateGuid(&id));
        const auto root = std::filesystem::temp_directory_path() / std::wstring{ winrt::to_hstring(winrt::guid{ id }) };
        VERIFY_IS_TRUE(std::filesystem::create_directory(root));
        const auto cleanup = wil::scope_exit([&] {
            std::error_code ignored;
            std::filesystem::remove_all(root, ignored);
        });
        const auto path = root / L"settings.json";
        const std::string original{ R"({
            "firstWindowPreference": "defaultProfile",
            "profiles": [{"name": "Private test"}],
            "unrelated": "preserve this"
        })" };
        for (const auto& [preference, token] :
             std::array{ std::pair{ Preference::PersistedLayout, "\"persistedLayout\"" },
                         std::pair{ Preference::PersistedLayoutAndContent, "\"persistedLayoutAndContent\"" } })
        {
            til::io::write_utf8_string_to_file_atomic(path, original);
            VERIFY_IS_TRUE(::TerminalApp::CompleteUpdateStartupChoice(
                true, Preference::DefaultProfile, preference,
                [&](const auto chosen) { return Model::TryEnableStartupLayoutRestoreForFile(path, chosen); },
                [&](const auto saved) {
                    VERIFY_IS_TRUE(saved == preference);
                    const auto onDisk = til::io::read_file_as_utf8_string_if_exists(path);
                    VERIFY_IS_TRUE(onDisk.find(token) != std::string::npos);
                    VERIFY_IS_TRUE(onDisk.find("\"preserve this\"") != std::string::npos);
                    const auto reloaded = winrt::make_self<Model>(std::string_view{ onDisk });
                    VERIFY_IS_TRUE(reloaded->GlobalSettings().ShouldUsePersistedLayout());
                    VERIFY_IS_TRUE(reloaded->GlobalSettings().FirstWindowPreference() == preference);
                }));
            const auto saved = til::io::read_file_as_utf8_string_if_exists(path);
            VERIFY_IS_FALSE(Model::TryEnableStartupLayoutRestoreForFile(path, Preference::PersistedLayout));
            VERIFY_IS_TRUE(til::io::read_file_as_utf8_string_if_exists(path) == saved);
        }

        til::io::write_utf8_string_to_file_atomic(path, original);
        for (const auto consent : { false, true })
        {
            const auto selection = consent ? Preference::DefaultProfile : Preference::PersistedLayout;
            VERIFY_IS_TRUE(::TerminalApp::CompleteUpdateStartupChoice(
                consent, Preference::DefaultProfile, selection,
                [&](const auto chosen) { return Model::TryEnableStartupLayoutRestoreForFile(path, chosen); },
                [&](const auto saved) { VERIFY_IS_FALSE(saved.has_value()); }));
            VERIFY_IS_TRUE(til::io::read_file_as_utf8_string_if_exists(path) == original);
        }
        bool quit = false;
        // A directory cannot be read or replaced as a settings file.
        VERIFY_IS_FALSE(::TerminalApp::CompleteUpdateStartupChoice(
            true, Preference::DefaultProfile, Preference::PersistedLayout,
            [&](const auto chosen) { return Model::TryEnableStartupLayoutRestoreForFile(root, chosen); },
            [&](const auto) { quit = true; }));
        VERIFY_IS_FALSE(quit);
    }

    void TerminalSettingsTests::StartupLayoutRestoreModes()
    {
        const auto settings = winrt::make_self<implementation::CascadiaSettings>(std::string_view{ R"({
            "profiles": [{"name": "Default"}]
        })" });
        const auto globals = settings->GlobalSettings();
        globals.FirstWindowPreference(FirstWindowPreference::DefaultProfile);
        VERIFY_IS_FALSE(globals.ShouldUsePersistedLayout());
        globals.FirstWindowPreference(FirstWindowPreference::PersistedLayout);
        VERIFY_IS_TRUE(globals.ShouldUsePersistedLayout());
        globals.FirstWindowPreference(FirstWindowPreference::PersistedLayoutAndContent);
        VERIFY_IS_TRUE(globals.ShouldUsePersistedLayout());
    }

    void TerminalSettingsTests::AutomaticUpdatesRequireExplicitOptInAndRoundTrip()
    {
        using Model = implementation::CascadiaSettings;
        const auto defaults = winrt::make_self<Model>(std::string_view{ R"({
            "checkForUpdates": true,
            "profiles": [{"name": "Default"}]
        })" });
        VERIFY_IS_FALSE(defaults->ToJson().get("automaticallyInstallUpdates", false).asBool());

        for (const auto& [text, enabled] : std::array{
                 std::pair{ R"({"profiles":[{"name":"Default"}],"automaticallyInstallUpdates":true})", true },
                 std::pair{ R"({"profiles":[{"name":"Default"}],"automaticallyInstallUpdates":false})", false },
             })
        {
            const auto loaded = winrt::make_self<Model>(std::string_view{ text });
            const auto saved = loaded->ToJson();
            VERIFY_IS_TRUE(saved.isMember("automaticallyInstallUpdates"));
            VERIFY_IS_TRUE(saved["automaticallyInstallUpdates"].isBool());
            VERIFY_ARE_EQUAL(enabled, saved["automaticallyInstallUpdates"].asBool());
            const auto serialized = Json::writeString(Json::StreamWriterBuilder{}, saved);
            const auto reopened = winrt::make_self<Model>(std::string_view{ serialized });
            VERIFY_ARE_EQUAL(enabled, reopened->ToJson()["automaticallyInstallUpdates"].asBool());
        }
    }

    void TerminalSettingsTests::AutomaticUpdateFreshPackageRequiresOriginalProvisioning()
    {
        using implementation::MatchesNewPackageData;
        const uint64_t installed = 1'000'000'000;
        const auto created = installed + 8'000'000;
        VERIFY_IS_TRUE(MatchesNewPackageData(installed, created, created));
        VERIFY_IS_FALSE(MatchesNewPackageData(installed, installed - 1, installed - 1)); // upgrade
        VERIFY_IS_FALSE(MatchesNewPackageData(installed, created, created + 1)); // reset LocalState
        VERIFY_IS_FALSE(MatchesNewPackageData(installed, installed + 60'000'000, installed + 60'000'000)); // reset all data after registration
        VERIFY_IS_FALSE(MatchesNewPackageData(0, created, created)); // unknown provenance
    }

    void TerminalSettingsTests::AutomaticUpdateFreshSetupRejectsPriorFilesAndMigration()
    {
        using implementation::HasPristineUpdateSettings;
        GUID id{};
        THROW_IF_FAILED(CoCreateGuid(&id));
        const auto root = std::filesystem::temp_directory_path() / std::wstring{ winrt::to_hstring(winrt::guid{ id }) };
        const auto localState = root / L"LocalState";
        const auto legacy = root / L"legacy";
        const auto unpackaged = root / L"unpackaged";
        const auto cache = root / L"cache";
        VERIFY_IS_TRUE(std::filesystem::create_directories(localState));
        const auto cleanup = wil::scope_exit([&] {
            std::error_code ignored;
            std::filesystem::remove_all(root, ignored);
        });
        const auto check = [&](bool locked = false) { return HasPristineUpdateSettings(localState, legacy, unpackaged, cache, locked); };
        VERIFY_IS_TRUE(check());
        VERIFY_IS_FALSE(check(true)); // no installation lock yet
        const auto lockfile = localState / L"state.json.sidebar.lock";
        til::io::write_utf8_string_to_file(lockfile, "");
        VERIFY_IS_TRUE(check(true)); // only this startup's lock
        VERIFY_IS_FALSE(check()); // a previous startup already created its lock
        for (const auto& file : { localState / L"settings.json", localState / L"state.json", localState / L"elevated-state.json", legacy / L"settings.json", unpackaged / L"state.json", cache / L"history" })
        {
            std::filesystem::create_directories(file.parent_path());
            til::io::write_utf8_string_to_file(file, "");
            VERIFY_IS_FALSE(check(true)); // presence counts even if empty or invalid
            VERIFY_IS_TRUE(std::filesystem::remove(file));
        }
    }

    void TerminalSettingsTests::AutomaticUpdateFreshWriteNeverOverwritesSavedChoice()
    {
        using implementation::PublishInitialUpdateSettings;
        GUID id{};
        THROW_IF_FAILED(CoCreateGuid(&id));
        const auto root = std::filesystem::temp_directory_path() / std::wstring{ winrt::to_hstring(winrt::guid{ id }) };
        VERIFY_IS_TRUE(std::filesystem::create_directory(root));
        const auto cleanup = wil::scope_exit([&] {
            std::error_code ignored;
            std::filesystem::remove_all(root, ignored);
        });
        const auto path = root / L"settings.json";
        const auto staged = root / L"new-settings.json";
        const auto fresh = R"({"automaticallyInstallUpdates":true,"profiles":[{"name":"Default"}]})";
        const auto existing = R"({"automaticallyInstallUpdates":false,"profiles":[{"name":"Default"}]})";
        til::io::write_utf8_string_to_file(staged, fresh);
        til::io::write_utf8_string_to_file(path, existing);
        VERIFY_IS_FALSE(PublishInitialUpdateSettings(staged, path));
        VERIFY_ARE_EQUAL(std::string{ existing }, til::io::read_file_as_utf8_string_if_exists(path));
        VERIFY_IS_TRUE(std::filesystem::remove(path));
        VERIFY_IS_TRUE(PublishInitialUpdateSettings(staged, path));
        const auto contents = til::io::read_file_as_utf8_string_if_exists(path);
        const auto reopened = winrt::make_self<implementation::CascadiaSettings>(std::string_view{ contents });
        VERIFY_IS_TRUE(reopened->GlobalSettings().HasAutomaticallyInstallUpdates());
        VERIFY_IS_TRUE(reopened->GlobalSettings().AutomaticallyInstallUpdates());
    }

    void TerminalSettingsTests::AutomaticUpdateLegacyUnpackagedPathIsUnredirected()
    {
        wil::unique_cotaskmem_string localAppData;
        THROW_IF_FAILED(SHGetKnownFolderPath(FOLDERID_LocalAppData, KF_FLAG_NO_PACKAGE_REDIRECTION, nullptr, &localAppData));
        const auto expected = std::filesystem::path{ localAppData.get() } / L"Microsoft\\Windows Terminal";
        VERIFY_IS_TRUE(GetUnpackagedSettingsPath() / L"settings.json" == expected / L"settings.json");
    }

    void TerminalSettingsTests::AutomaticUpdateResetDoesNotDropAnAmbiguousSavedChoice()
    {
        using implementation::ComposeAutomaticUpdateReset;
        const std::string_view defaults{ R"({"profiles":[{"name":"Default"}]})" };
        for (const auto choice : { true, false })
        {
            const auto prior = choice ? R"({"automaticallyInstallUpdates":true,"theme":"dark"})" :
                                        R"({"automaticallyInstallUpdates":false,"theme":"dark"})";
            const auto reset = ComposeAutomaticUpdateReset(defaults, prior);
            VERIFY_IS_TRUE(reset.has_value());
            const auto reopened = winrt::make_self<implementation::CascadiaSettings>(std::string_view{ *reset });
            VERIFY_IS_TRUE(reopened->GlobalSettings().HasAutomaticallyInstallUpdates());
            VERIFY_ARE_EQUAL(choice, reopened->GlobalSettings().AutomaticallyInstallUpdates());
        }
        VERIFY_IS_FALSE(ComposeAutomaticUpdateReset(defaults, R"({"theme":"dark","automaticallyInstallUpdates":true,"theme":"light"})").has_value());
        VERIFY_IS_FALSE(ComposeAutomaticUpdateReset(defaults, R"({"automaticallyInstallUpdates":true,"automaticallyInstallUpdates":false})").has_value());
    }

    void TerminalSettingsTests::AcrylicSettingsReachTerminal()
    {
        const auto settings = winrt::make_self<implementation::CascadiaSettings>(std::string_view{ R"({
            "profiles": [
                {"name": "Inherited"},
                {"name": "Disabled", "useAcrylic": false, "opacity": 80}
            ]
        })" });
        const auto inherited = TerminalSettings::CreateWithProfile(*settings, settings->GetProfileByName(L"Inherited")).DefaultSettings();
        VERIFY_IS_TRUE(inherited->UseAcrylic());
        VERIFY_IS_TRUE(inherited->EnableUnfocusedAcrylic());
        const auto disabled = TerminalSettings::CreateWithProfile(*settings, settings->GetProfileByName(L"Disabled")).DefaultSettings();
        VERIFY_IS_FALSE(disabled->UseAcrylic());
        VERIFY_ARE_EQUAL(0.8f, disabled->Opacity());

        settings->GlobalSettings().EnableUnfocusedAcrylic(false);
        VERIFY_IS_FALSE(TerminalSettings::CreateWithProfile(*settings, settings->GetProfileByName(L"Inherited")).DefaultSettings()->EnableUnfocusedAcrylic());
    }

    void TerminalSettingsTests::AgentProfileDirectCommandPrecedence()
    {
        const auto settings = winrt::make<implementation::CascadiaSettings>(std::string_view{ R"({
            "defaultProfile":"{00000000-0000-0000-0000-000000000001}",
            "profiles":[{"guid":"{00000000-0000-0000-0000-000000000001}","name":"My native agent",
                         "startingDirectory":"C:\\Project with spaces",
                         "agentProfile.id":"antigravity","agentProfile.model":"chosen",
                         "agentProfile.arguments":"--new-option \"two words\" --model \"user model\""}]})" });
        const auto profile = settings.ActiveProfiles().GetAt(0);
        const auto direct = TerminalSettings::CreateWithProfile(settings, profile).DefaultSettings();
        VERIFY_IS_TRUE(direct->UsesManagedAgentCommand());
        VERIFY_IS_TRUE(std::wstring_view{ direct->Commandline() }.find(L"wta.exe") == std::wstring_view::npos);
        VERIFY_IS_TRUE(std::wstring_view{ direct->Commandline() }.find(L"launch-agent") == std::wstring_view::npos);
        VERIFY_IS_TRUE(std::wstring_view{ direct->Commandline() }.find(L"--model") != std::wstring_view::npos);
        const auto command = direct->Commandline();
        int argc{};
        wil::unique_hlocal_ptr<PWSTR[]> argv{ ::CommandLineToArgvW(command.c_str(), &argc) };
        VERIFY_IS_NOT_NULL(argv);
        VERIFY_ARE_EQUAL(7, argc);
        VERIFY_ARE_EQUAL(std::wstring{ L"agy.exe" }, std::filesystem::path{ argv[0] }.filename().native());
        VERIFY_ARE_EQUAL(std::wstring{ L"--model" }, std::wstring{ argv[1] });
        VERIFY_ARE_EQUAL(std::wstring{ L"chosen" }, std::wstring{ argv[2] });
        VERIFY_ARE_EQUAL(std::wstring{ L"--new-option" }, std::wstring{ argv[3] });
        VERIFY_ARE_EQUAL(std::wstring{ L"two words" }, std::wstring{ argv[4] });
        VERIFY_ARE_EQUAL(std::wstring{ L"--model" }, std::wstring{ argv[5] });
        VERIFY_ARE_EQUAL(std::wstring{ L"user model" }, std::wstring{ argv[6] });
        VERIFY_ARE_EQUAL(winrt::hstring{ L"C:\\Project with spaces" }, direct->StartingDirectory());
        VERIFY_ARE_EQUAL(profile.Name(), direct->StartingTitle());
        direct->UsesManagedAgentCommand(false);
        VERIFY_IS_FALSE(direct->UsesManagedAgentCommand());
        NewTerminalArgs args;
        args.Profile(Utils::GuidToString(profile.Guid()));
        args.Commandline(L"cmd.exe /d /c echo explicit");
        const auto explicitSettings = TerminalSettings::CreateWithNewTerminalArgs(settings, args).DefaultSettings();
        VERIFY_IS_FALSE(explicitSettings->UsesManagedAgentCommand());
        VERIFY_ARE_EQUAL(args.Commandline(), explicitSettings->Commandline());
        args.AppendCommandLine(true);
        const auto appended = TerminalSettings::CreateWithNewTerminalArgs(settings, args).DefaultSettings();
        VERIFY_IS_FALSE(appended->UsesManagedAgentCommand());
        VERIFY_ARE_EQUAL(command + L" " + args.Commandline(), appended->Commandline());
        profile.Commandline(L"cmd.exe /d /k");
        const auto custom = TerminalSettings::CreateWithProfile(settings, profile).DefaultSettings();
        VERIFY_IS_FALSE(custom->UsesManagedAgentCommand());
        VERIFY_ARE_EQUAL(profile.Commandline(), custom->Commandline());
        profile.ClearCommandline();
        VERIFY_IS_TRUE(TerminalSettings::CreateForPreview(settings, profile)->UsesManagedAgentCommand());
        profile.AgentProfileId(L"unknown-agent");
        VERIFY_IS_FALSE(TerminalSettings::CreateForPreview(settings, profile)->UsesManagedAgentCommand());
        profile.AgentProfileId(L"antigravity");
        VERIFY_IS_TRUE(TerminalSettings::CreateForPreview(settings, profile)->UsesManagedAgentCommand());
        const auto previewCommand = TerminalSettings::CreateForPreview(settings, profile)->Commandline();
        int previewArgc{};
        wil::unique_hlocal_ptr<PWSTR[]> previewArgv{ ::CommandLineToArgvW(previewCommand.c_str(), &previewArgc) };
        VERIFY_IS_NOT_NULL(previewArgv);
        VERIFY_ARE_EQUAL(7, previewArgc);
        VERIFY_ARE_EQUAL(std::wstring{ L"agy.exe" }, std::filesystem::path{ previewArgv[0] }.filename().native());
        const std::vector<std::wstring> expectedPreview{
            L"--model", L"chosen", L"--new-option", L"two words", L"--model", L"user model"
        };
        for (size_t i = 0; i < expectedPreview.size(); ++i)
        {
            VERIFY_ARE_EQUAL(expectedPreview[i], std::wstring{ previewArgv[i + 1] });
        }
    }

    void TerminalSettingsTests::AgentProfileCommandlineOverrides()
    {
        static constexpr std::string_view generated{ R"({"profiles":[{"guid":"{00000000-0000-0000-0000-000000000001}",
            "name":"Claude","source":"IntelligentTerminal.AgentProfiles","agentProfile.id":"claude",
            "agentProfile.permissionMode":"plan","agentProfile.arguments":"--continue","defaultSplitProfile":"Shell",
            "commandline":"C:\\Native\\claude.exe"}]})" };
        const auto settings = winrt::make<implementation::CascadiaSettings>(
            std::string_view{ R"({"defaultProfile":"{00000000-0000-0000-0000-000000000001}",
                "profiles":[{"guid":"{00000000-0000-0000-0000-000000000001}","name":"Claude",
                             "source":"IntelligentTerminal.AgentProfiles","agentProfile.model":"chosen"}]})" },
            generated);
        const auto profile = settings.ActiveProfiles().GetAt(0);
        winrt::get_self<implementation::Profile>(profile.CommandlineOverrideSource())->Origin(OriginTag::Generated);
        VERIFY_IS_TRUE(TerminalSettings::CreateWithProfile(settings, profile).DefaultSettings()->UsesManagedAgentCommand());
        VERIFY_IS_FALSE(profile.HasAgentProfileId());
        const auto inheritedCommand = profile.Commandline();
        profile.Commandline(inheritedCommand);
        const auto sameCommandOverride = TerminalSettings::CreateWithProfile(settings, profile).DefaultSettings();
        VERIFY_IS_FALSE(sameCommandOverride->UsesManagedAgentCommand());
        VERIFY_ARE_EQUAL(inheritedCommand, sameCommandOverride->Commandline());
        profile.ClearCommandline();
        const winrt::hstring edited{ L"claude --model handwritten --custom-option" };
        profile.Commandline(edited);
        const auto custom = TerminalSettings::CreateWithProfile(settings, profile).DefaultSettings();
        VERIFY_IS_FALSE(custom->UsesManagedAgentCommand());
        VERIFY_ARE_EQUAL(edited, custom->Commandline());
        const auto reloaded = winrt::make<implementation::CascadiaSettings>(Json::writeString(
            Json::StreamWriterBuilder{}, winrt::get_self<implementation::CascadiaSettings>(settings)->ToJson()), generated);
        VERIFY_ARE_EQUAL(edited, TerminalSettings::CreateWithProfile(reloaded, reloaded.FindProfile(profile.Guid())).DefaultSettings()->Commandline());
        profile.ClearCommandline();
        VERIFY_IS_TRUE(TerminalSettings::CreateWithProfile(settings, profile).DefaultSettings()->UsesManagedAgentCommand());
    }

    void TerminalSettingsTests::AgentProfileAppendRejectsEmbeddedNul()
    {
        const auto settings = winrt::make<implementation::CascadiaSettings>(std::string_view{ R"({
            "defaultProfile":"{00000000-0000-0000-0000-000000000001}",
            "profiles":[{"guid":"{00000000-0000-0000-0000-000000000001}","name":"Native",
                         "agentProfile.id":"antigravity","agentProfile.model":"chosen",
                         "agentProfile.permissionMode":"plan"}]})" });
        const auto profile = settings.ActiveProfiles().GetAt(0);
        NewTerminalArgs args;
        args.Profile(Utils::GuidToString(profile.Guid()));
        const winrt::hstring nul{ std::wstring_view{ L"before\0after", 12 } };
        for (const auto field : { 0, 1 })
        {
            profile.AgentProfileModel(field == 0 ? nul : winrt::hstring{ L"chosen" });
            const auto preview = TerminalSettings::CreateForPreview(settings, profile);
            VERIFY_IS_TRUE(preview->UsesManagedAgentCommand());
            const auto managed = TerminalSettings::CreateWithProfile(settings, profile).DefaultSettings();
            VERIFY_IS_TRUE(managed->UsesManagedAgentCommand());
            if (field == 0)
            {
                VERIFY_IS_TRUE(std::wstring_view{ preview->Commandline() }.find(L'\0') != std::wstring_view::npos);
            }
            args.AppendCommandLine(false);
            args.Commandline(L"cmd.exe /d /c echo replacement");
            const auto replacement = TerminalSettings::CreateWithNewTerminalArgs(settings, args).DefaultSettings();
            VERIFY_IS_FALSE(replacement->UsesManagedAgentCommand());
            VERIFY_ARE_EQUAL(args.Commandline(), replacement->Commandline());
            args.AppendCommandLine(true);
            args.Commandline(field == 1 ? nul : winrt::hstring{ L"--version" });
            VERIFY_THROWS(TerminalSettings::CreateWithNewTerminalArgs(settings, args), wil::ResultException);
        }
        profile.AgentProfileModel(L"chosen");
        args.Commandline(L"--new-option \"two words\"");
        const auto appended = TerminalSettings::CreateWithNewTerminalArgs(settings, args).DefaultSettings();
        VERIFY_IS_FALSE(appended->UsesManagedAgentCommand());
        const auto command = appended->Commandline();
        int argc{};
        wil::unique_hlocal_ptr<PWSTR[]> argv{ ::CommandLineToArgvW(command.c_str(), &argc) };
        VERIFY_IS_NOT_NULL(argv);
        VERIFY_ARE_EQUAL(5, argc);
        VERIFY_ARE_EQUAL(std::wstring{ L"agy.exe" }, std::filesystem::path{ argv[0] }.filename().native());
        const std::vector<std::wstring> expected{ L"--model", L"chosen", L"--new-option", L"two words" };
        for (size_t i = 0; i < expected.size(); ++i)
        {
            VERIFY_ARE_EQUAL(expected[i], std::wstring{ argv[i + 1] });
        }
    }

    void TerminalSettingsTests::AgentProfileAppendPreservesRawCommandline()
    {
        const auto settings = winrt::make<implementation::CascadiaSettings>(std::string_view{ R"({
            "defaultProfile":"{00000000-0000-0000-0000-000000000001}",
            "profiles":[{"guid":"{00000000-0000-0000-0000-000000000001}","name":"Shell","commandline":"cmd.exe"}]})" });
        const auto profile = settings.ActiveProfiles().GetAt(0);
        NewTerminalArgs args;
        args.Profile(Utils::GuidToString(profile.Guid()));
        args.AppendCommandLine(true);
        for (const auto suffix : { winrt::hstring{ L"/d /c echo ordinary" }, winrt::hstring{ std::wstring_view{ L"before\0after", 12 } } })
        {
            args.Commandline(suffix);
            const auto appended = TerminalSettings::CreateWithNewTerminalArgs(settings, args).DefaultSettings();
            VERIFY_IS_FALSE(appended->UsesManagedAgentCommand());
            VERIFY_ARE_EQUAL(profile.Commandline() + L" " + suffix, appended->Commandline());
        }
        profile.Commandline(winrt::hstring{ std::wstring_view{ L"cmd.exe\0retained", 16 } });
        args.Commandline(L"suffix");
        VERIFY_ARE_EQUAL(profile.Commandline() + L" suffix", TerminalSettings::CreateWithNewTerminalArgs(settings, args).DefaultSettings()->Commandline());
    }

    void TerminalSettingsTests::AgentProfileManagedLayoutOrphan()
    {
        const auto settings = winrt::make<implementation::CascadiaSettings>(
            std::string_view{ R"({"defaultProfile":"{00000000-0000-0000-0000-000000000001}",
                "profiles":[{"guid":"{00000000-0000-0000-0000-000000000001}","name":"Shell","commandline":"cmd.exe"},
                            {"guid":"{00000000-0000-0000-0000-000000000002}","name":"Claude",
                             "source":"IntelligentTerminal.AgentProfiles","agentProfile.model":"chosen",
                             "startingDirectory":"C:\\Project"}]})" },
            std::string_view{ R"({"profiles":[]})" });
        NewTerminalArgs saved;
        saved.Profile(L"{00000000-0000-0000-0000-000000000002}");
        saved.NativeAgentProviderId(L"claude");
        const auto orphan = settings.FindProfile(winrt::guid{ saved.Profile() });
        VERIFY_IS_TRUE(orphan.Orphaned());
        VERIFY_IS_TRUE(orphan.AgentProfileId().empty());
        const auto restored = settings.GetProfileForArgs(saved);
        VERIFY_ARE_EQUAL(winrt::hstring{ L"claude" }, restored.AgentProfileId());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"chosen" }, restored.AgentProfileModel());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"C:\\Project" }, restored.StartingDirectory());
        VERIFY_IS_TRUE(TerminalSettings::CreateWithNewTerminalArgs(settings, saved).DefaultSettings()->UsesManagedAgentCommand());
        VERIFY_THROWS(::Microsoft::Terminal::AgentProfiles::Command(restored, true, L""), wil::ResultException);
        VERIFY_IS_TRUE(orphan.AgentProfileId().empty());
        for (const auto provider : { L"unknown-agent", L"custom:fixture" })
        {
            saved.NativeAgentProviderId(provider);
            VERIFY_THROWS(winrt::get_self<implementation::CascadiaSettings>(settings)->GetProfileForArgs(saved), wil::ResultException);
        }
        saved.NativeAgentProviderId(L"");
        VERIFY_THROWS(winrt::get_self<implementation::CascadiaSettings>(settings)->GetProfileForArgs(saved), wil::ResultException);
        const auto generatedGuid = ::Microsoft::Terminal::AgentProfiles::GeneratedGuid(L"claude");
        orphan.Guid(generatedGuid);
        saved.Profile(Utils::GuidToString(generatedGuid));
        const auto recovered = settings.GetProfileForArgs(saved);
        VERIFY_ARE_EQUAL(winrt::hstring{ L"claude" }, recovered.AgentProfileId());
        VERIFY_IS_TRUE(TerminalSettings::CreateWithProfile(settings, recovered).DefaultSettings()->UsesManagedAgentCommand());
        saved.NativeAgentProviderId(L"copilot");
        VERIFY_THROWS(winrt::get_self<implementation::CascadiaSettings>(settings)->GetProfileForArgs(saved), wil::ResultException);
        saved.NativeAgentProviderId(L"CLAUDE");
        VERIFY_ARE_EQUAL(winrt::hstring{ L"claude" }, settings.GetProfileForArgs(saved).AgentProfileId());
        for (const auto profileId : { L"unknown-agent", L"custom:fixture", L"copilot", L"antigravity" })
        {
            orphan.AgentProfileId(profileId);
            VERIFY_THROWS(winrt::get_self<implementation::CascadiaSettings>(settings)->GetProfileForArgs(saved), wil::ResultException);
        }
        orphan.AgentProfileId(L"claude");
        saved.NativeAgentProviderId(L"");
        VERIFY_ARE_EQUAL(winrt::hstring{ L"claude" }, settings.GetProfileForArgs(saved).AgentProfileId());
        orphan.ClearAgentProfileId();
        const auto antigravityGuid = ::Microsoft::Terminal::AgentProfiles::GeneratedGuid(L"antigravity");
        orphan.Guid(antigravityGuid);
        saved.Profile(Utils::GuidToString(antigravityGuid));
        const auto restoredAntigravity = settings.GetProfileForArgs(saved);
        VERIFY_ARE_EQUAL(winrt::hstring{ L"antigravity" }, restoredAntigravity.AgentProfileId());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"agy.exe" }, restoredAntigravity.Commandline());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"chosen" }, restoredAntigravity.AgentProfileModel());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"C:\\Project" }, restoredAntigravity.StartingDirectory());
        VERIFY_IS_TRUE(TerminalSettings::CreateForPreview(settings, restoredAntigravity)->UsesManagedAgentCommand());
        VERIFY_THROWS(::Microsoft::Terminal::AgentProfiles::Command(restoredAntigravity, true, L""), wil::ResultException);
        const std::wstring unsupportedIdentity{ L"IntelligentTerminal.AgentProfiles:unknown-agent" };
        const auto unsupportedGuid = Utils::CreateV5Uuid(TERMINAL_PROFILE_NAMESPACE_GUID, std::as_bytes(std::span{ unsupportedIdentity }));
        orphan.Guid(unsupportedGuid);
        saved.Profile(Utils::GuidToString(unsupportedGuid));
        VERIFY_THROWS(winrt::get_self<implementation::CascadiaSettings>(settings)->GetProfileForArgs(saved), wil::ResultException);
        orphan.Guid(generatedGuid);
        saved.Profile(Utils::GuidToString(generatedGuid));
        saved.NativeAgentProviderId(L"custom:fixture");
        saved.Commandline(L"cmd.exe /d /c echo explicit");
        const auto explicitSettings = TerminalSettings::CreateWithNewTerminalArgs(settings, saved).DefaultSettings();
        VERIFY_IS_FALSE(explicitSettings->UsesManagedAgentCommand());
        VERIFY_ARE_EQUAL(saved.Commandline(), explicitSettings->Commandline());
        saved.Commandline(L"");
        orphan.Commandline(L"cmd.exe /d /k explicit");
        VERIFY_ARE_EQUAL(orphan.Commandline(), TerminalSettings::CreateWithNewTerminalArgs(settings, saved).DefaultSettings()->Commandline());
        orphan.ClearCommandline();
        saved.Profile(L"{00000000-0000-0000-0000-000000000001}");
        VERIFY_ARE_EQUAL(winrt::hstring{ L"cmd.exe" }, TerminalSettings::CreateWithNewTerminalArgs(settings, saved).DefaultSettings()->Commandline());
        const auto shell = settings.GetProfileForArgs(saved);
        shell.AgentProfileId(L"custom:fixture");
        const auto customSettings = TerminalSettings::CreateWithNewTerminalArgs(settings, saved).DefaultSettings();
        VERIFY_IS_TRUE(customSettings->UsesManagedAgentCommand());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"\"cmd.exe\"" }, customSettings->Commandline());
        shell.ClearAgentProfileId();
        saved.NativeAgentProviderId(L"claude");
        saved.Profile(L"{00000000-0000-0000-0000-000000000003}");
        VERIFY_THROWS(winrt::get_self<implementation::CascadiaSettings>(settings)->GetProfileForArgs(saved), wil::ResultException);
        saved.NativeAgentProviderId(L"custom:fixture");
        VERIFY_IS_TRUE(saved.NativeAgentSessionId().empty());
        try
        {
            winrt::get_self<implementation::CascadiaSettings>(settings)->GetProfileForArgs(saved);
            VERIFY_FAIL(L"Missing managed custom profile must not select the default shell");
        }
        catch (const wil::ResultException& error)
        {
            VERIFY_ARE_EQUAL(HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND), error.GetErrorCode());
        }
        saved.Commandline(L"cmd.exe /d /c echo explicit");
        VERIFY_ARE_EQUAL(saved.Commandline(), TerminalSettings::CreateWithNewTerminalArgs(settings, saved).DefaultSettings()->Commandline());
        saved.Commandline(L"");
        saved.NativeAgentProviderId(L"custom:");
        VERIFY_ARE_EQUAL(winrt::hstring{ L"cmd.exe" }, TerminalSettings::CreateWithNewTerminalArgs(settings, saved).DefaultSettings()->Commandline());
        saved.NativeAgentProviderId(L"");
        VERIFY_ARE_EQUAL(winrt::hstring{ L"cmd.exe" }, TerminalSettings::CreateWithNewTerminalArgs(settings, saved).DefaultSettings()->Commandline());
    }

    // CascadiaSettings::_normalizeCommandLine abuses some aspects from CommandLineToArgvW
    // to simplify the implementation. It assumes that all arguments returned by
    // CommandLineToArgvW are returned back to back in memory as "arg1\0arg2\0arg3\0...".
    // This test ensures CommandLineToArgvW doesn't change just to be sure.
    void TerminalSettingsTests::CommandLineToArgvW()
    {
        pcg_engines::oneseq_dxsm_64_32 rng{ til::gen_random<uint64_t>() };

        const auto expectedArgc = static_cast<int>(rng(16) + 1);
        std::wstring expectedArgv;
        std::wstring input;

        // We generate up to 16 arguments. Each argument is up to 64 chars long, is quoted
        // (2 chars, only applies to the input) and separated by a whitespace (1 char).
        expectedArgv.reserve(expectedArgc * 65);
        input.reserve(expectedArgc * 67);

        for (auto i = 0; i < expectedArgc; ++i)
        {
            const auto useQuotes = static_cast<bool>(rng(2));
            // We need to ensure there is at least one character
            const auto count = static_cast<size_t>(rng(64) + 1);
            const auto ch = static_cast<wchar_t>(rng('z' - 'a' + 1) + 'a');

            if (i != 0)
            {
                expectedArgv.push_back(L'\0');
                input.push_back(L' ');
            }

            if (useQuotes)
            {
                input.push_back(L'"');
            }

            expectedArgv.append(count, ch);
            input.append(count, ch);

            if (useQuotes)
            {
                input.push_back(L'"');
            }
        }
        Log::Comment(NoThrowString().Format(input.c_str()));

        int argc;
        wil::unique_hlocal_ptr<PWSTR[]> argv{ ::CommandLineToArgvW(input.c_str(), &argc) };
        VERIFY_ARE_EQUAL(expectedArgc, argc);
        VERIFY_IS_NOT_NULL(argv);

        const auto lastArg = argv[argc - 1];
        const auto beg = argv[0];
        const auto end = lastArg + wcslen(lastArg);
        VERIFY_IS_GREATER_THAN(end, beg);
        VERIFY_ARE_EQUAL(expectedArgv.size(), static_cast<size_t>(end - beg));
        VERIFY_ARE_EQUAL(0, memcmp(beg, expectedArgv.data(), expectedArgv.size()));
    }

    // This unit test covers GH#12345.
    // * paths with more than 1 whitespace
    // * paths sharing a common prefix with another directory
    void TerminalSettingsTests::NormalizeCommandLine()
    {
        using namespace std::string_literals;

        static constexpr auto touch = [](const auto& path) {
            std::ofstream file{ path };
        };

        std::wstring guid;
        {
            GUID g{};
            THROW_IF_FAILED(CoCreateGuid(&g));
            guid = fmt::format(
                L"{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                g.Data1,
                g.Data2,
                g.Data3,
                g.Data4[0],
                g.Data4[1],
                g.Data4[2],
                g.Data4[3],
                g.Data4[4],
                g.Data4[5],
                g.Data4[6],
                g.Data4[7]);
        }

        const auto tmpdir = std::filesystem::canonical(std::filesystem::temp_directory_path());
        const auto dir1 = tmpdir / guid;
        const auto dir2 = tmpdir / (guid + L" two");
        const auto file1 = dir1 / L"file 1.exe";
        const auto file2 = dir2 / L"file 2.exe";

        const auto cleanup = wil::scope_exit([&]() {
            std::error_code ec;
            remove_all(dir1, ec);
            remove_all(dir2, ec);
        });

        create_directory(dir1);
        create_directory(dir2);
        touch(file1);
        touch(file2);

        {
            const auto commandLine = file2.native() + LR"( -foo "bar1 bar2" -baz)"s;
            const auto expected = file2.native() + L"\0-foo\0bar1 bar2\0-baz"s;
            const auto actual = implementation::Profile::NormalizeCommandLine(commandLine.c_str());
            VERIFY_ARE_EQUAL(expected, actual);
        }
        {
            const auto commandLine = L"C:\\";
            const auto expected = L"C:\\";
            const auto actual = implementation::Profile::NormalizeCommandLine(commandLine);
            VERIFY_ARE_EQUAL(expected, actual);
        }
    }

    void TerminalSettingsTests::GetProfileForArgsWithCommandline()
    {
        // I'm exclusively using cmd.exe as I know exactly where it resides at.
        static constexpr std::string_view settingsJson{ R"({
            "profiles": {
                "defaults": {
                    "historySize": 123
                },
                "list": [
                    {
                        "guid": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
                        "commandline": "%SystemRoot%\\System32\\cmd.exe"
                    },
                    {
                        "guid": "{6239a42c-1111-49a3-80bd-e8fdd045185c}",
                        "commandline": "cmd.exe /A"
                    },
                    {
                        "guid": "{6239a42c-2222-49a3-80bd-e8fdd045185c}",
                        "commandline": "cmd.exe /A /B"
                    },
                    {
                        "guid": "{6239a42c-3333-49a3-80bd-e8fdd045185c}",
                        "commandline": "cmd.exe /A /C",
                        "connectionType": "{9a9977a7-1fe0-49c0-b6c0-13a0cd1c98a1}"
                    },
                    {
                        "guid": "{6239a42c-4444-49a3-80bd-e8fdd045185c}",
                        "commandline": "C:\\invalid.exe",
                    }
                ]
            }
        })" };

        const auto settings = winrt::make_self<implementation::CascadiaSettings>(settingsJson);

        struct TestCase
        {
            std::wstring_view input;
            int expected;
        };

        static constexpr std::array testCases{
            // Base test.
            TestCase{ L"cmd.exe", 0 },
            // SearchPathW() normalization + case-insensitive matching.
            TestCase{ L"cmd.exe /a", 1 },
            TestCase{ L"%SystemRoot%\\System32\\cmd.exe /A", 1 },
            // Test that we don't pick the equally long but different "/A /B" variant.
            TestCase{ L"C:\\Windows\\System32\\cmd.exe /A /C", 1 },
            // Test that we don't pick the shorter "/A" variant,
            // but do pick the shorter "/A /B" variant for longer inputs.
            TestCase{ L"cmd.exe /A /B", 2 },
            TestCase{ L"cmd.exe /A /B /C", 2 },
            // Ignore profiles with a connection type, like the Azure cloud shell.
            // Instead it should pick any other prefix.
            TestCase{ L"C:\\Windows\\System32\\cmd.exe /A /C", 1 },
            // Failure to normalize a path (e.g. because the path doesn't exist)
            // should yield the unmodified input string (see NormalizeCommandLine).
            TestCase{ L"C:\\invalid.exe /A /B", 4 },
            // Return base layer profile for missing profiles.
            TestCase{ L"C:\\Windows\\regedit.exe", -1 },
        };

        for (const auto& testCase : testCases)
        {
            NewTerminalArgs args;
            args.Commandline(testCase.input);

            const auto profile = settings->GetProfileForArgs(args);
            VERIFY_IS_NOT_NULL(profile);

            if (testCase.expected < 0)
            {
                VERIFY_ARE_EQUAL(123, profile.HistorySize());
            }
            else
            {
                GUID expectedGUID{ 0x6239a42c, static_cast<uint16_t>(0x1111 * testCase.expected), 0x49a3, { 0x80, 0xbd, 0xe8, 0xfd, 0xd0, 0x45, 0x18, 0x5c } };
                VERIFY_ARE_EQUAL(expectedGUID, static_cast<const GUID&>(profile.Guid()));
            }
        }
    }

    void TerminalSettingsTests::TestTerminalArgsForBinding()
    {
        static constexpr std::string_view settingsJson{ R"(
        {
            "defaultProfile": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
            "profiles": { "list": [
                {
                    "name": "profile0",
                    "guid": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
                    "historySize": 1,
                    "commandline": "cmd.exe"
                },
                {
                    "name": "profile1",
                    "guid": "{6239a42c-1111-49a3-80bd-e8fdd045185c}",
                    "historySize": 2,
                    "commandline": "pwsh.exe"
                },
                {
                    "name": "profile2",
                    "historySize": 3,
                    "commandline": "wsl.exe"
                }
            ],
            "defaults": {
                "historySize": 29
            } },
            "keybindings": [
                { "keys": ["ctrl+a"], "command": { "action": "splitPane", "split": "vertical" } },
                { "keys": ["ctrl+b"], "command": { "action": "splitPane", "split": "vertical", "profile": "{6239a42c-1111-49a3-80bd-e8fdd045185c}" } },
                { "keys": ["ctrl+c"], "command": { "action": "splitPane", "split": "vertical", "profile": "profile1" } },
                { "keys": ["ctrl+d"], "command": { "action": "splitPane", "split": "vertical", "profile": "profile2" } },
                { "keys": ["ctrl+e"], "command": { "action": "splitPane", "split": "horizontal", "commandline": "foo.exe" } },
                { "keys": ["ctrl+f"], "command": { "action": "splitPane", "split": "horizontal", "profile": "profile1", "commandline": "foo.exe" } },
                { "keys": ["ctrl+g"], "command": { "action": "newTab" } },
                { "keys": ["ctrl+h"], "command": { "action": "newTab", "startingDirectory": "c:\\foo" } },
                { "keys": ["ctrl+i"], "command": { "action": "newTab", "profile": "profile2", "startingDirectory": "c:\\foo" } },
                { "keys": ["ctrl+j"], "command": { "action": "newTab", "tabTitle": "bar" } },
                { "keys": ["ctrl+k"], "command": { "action": "newTab", "profile": "profile2", "tabTitle": "bar" } },
                { "keys": ["ctrl+l"], "command": { "action": "newTab", "profile": "profile1", "tabTitle": "bar", "startingDirectory": "c:\\foo", "commandline":"foo.exe" } }
            ]
        })" };

        const winrt::guid guid0{ ::Microsoft::Console::Utils::GuidFromString(L"{6239a42c-0000-49a3-80bd-e8fdd045185c}") };
        const winrt::guid guid1{ ::Microsoft::Console::Utils::GuidFromString(L"{6239a42c-1111-49a3-80bd-e8fdd045185c}") };

        const auto settings = winrt::make_self<implementation::CascadiaSettings>(settingsJson);

        auto actionMap = settings->GlobalSettings().ActionMap();
        VERIFY_ARE_EQUAL(3u, settings->ActiveProfiles().Size());

        const auto profile2Guid = settings->ActiveProfiles().GetAt(2).Guid();
        VERIFY_ARE_NOT_EQUAL(winrt::guid{}, profile2Guid);

        const auto& actionMapImpl{ winrt::get_self<implementation::ActionMap>(actionMap) };
        VERIFY_ARE_EQUAL(12u, actionMapImpl->_KeyMap.size());

        {
            KeyChord kc{ true, false, false, false, static_cast<int32_t>('A'), 0 };
            auto actionAndArgs = ::TestUtils::GetActionAndArgs(actionMap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Right, realArgs.SplitDirection());
            VERIFY_IS_NOT_NULL(realArgs.ContentArgs());
            const auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_TRUE(terminalArgs.Profile().empty());

            const auto profile{ settings->GetProfileForArgs(terminalArgs) };
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, terminalArgs) };
            const auto termSettings = settingsStruct.DefaultSettings();
            VERIFY_ARE_EQUAL(guid0, profile.Guid());
            VERIFY_ARE_EQUAL(L"cmd.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(1, termSettings->HistorySize());
        }
        {
            KeyChord kc{ true, false, false, false, static_cast<int32_t>('B'), 0 };
            auto actionAndArgs = ::TestUtils::GetActionAndArgs(actionMap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Right, realArgs.SplitDirection());
            VERIFY_IS_NOT_NULL(realArgs.ContentArgs());
            const auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"{6239a42c-1111-49a3-80bd-e8fdd045185c}", terminalArgs.Profile());

            const auto profile{ settings->GetProfileForArgs(terminalArgs) };
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, terminalArgs) };
            const auto termSettings = settingsStruct.DefaultSettings();
            VERIFY_ARE_EQUAL(guid1, profile.Guid());
            VERIFY_ARE_EQUAL(L"pwsh.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(2, termSettings->HistorySize());
        }
        {
            KeyChord kc{ true, false, false, false, static_cast<int32_t>('C'), 0 };
            auto actionAndArgs = ::TestUtils::GetActionAndArgs(actionMap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Right, realArgs.SplitDirection());
            VERIFY_IS_NOT_NULL(realArgs.ContentArgs());
            const auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile1", terminalArgs.Profile());

            const auto profile{ settings->GetProfileForArgs(terminalArgs) };
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, terminalArgs) };
            const auto termSettings = settingsStruct.DefaultSettings();
            VERIFY_ARE_EQUAL(guid1, profile.Guid());
            VERIFY_ARE_EQUAL(L"pwsh.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(2, termSettings->HistorySize());
        }
        {
            KeyChord kc{ true, false, false, false, static_cast<int32_t>('D'), 0 };
            auto actionAndArgs = ::TestUtils::GetActionAndArgs(actionMap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Right, realArgs.SplitDirection());
            VERIFY_IS_NOT_NULL(realArgs.ContentArgs());
            const auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile2", terminalArgs.Profile());

            const auto profile{ settings->GetProfileForArgs(terminalArgs) };
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, terminalArgs) };
            const auto termSettings = settingsStruct.DefaultSettings();
            VERIFY_ARE_EQUAL(profile2Guid, profile.Guid());
            VERIFY_ARE_EQUAL(L"wsl.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(3, termSettings->HistorySize());
        }
        {
            KeyChord kc{ true, false, false, false, static_cast<int32_t>('E'), 0 };
            auto actionAndArgs = ::TestUtils::GetActionAndArgs(actionMap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Down, realArgs.SplitDirection());
            VERIFY_IS_NOT_NULL(realArgs.ContentArgs());
            const auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_FALSE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_TRUE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"foo.exe", terminalArgs.Commandline());

            const auto profile{ settings->GetProfileForArgs(terminalArgs) };
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, terminalArgs) };
            const auto termSettings = settingsStruct.DefaultSettings();
            // This action specified a command but no profile; it gets reassigned to the base profile
            VERIFY_ARE_EQUAL(settings->ProfileDefaults(), profile);
            VERIFY_ARE_EQUAL(29, termSettings->HistorySize());
            VERIFY_ARE_EQUAL(L"foo.exe", termSettings->Commandline());
        }
        {
            KeyChord kc{ true, false, false, false, static_cast<int32_t>('F'), 0 };
            auto actionAndArgs = ::TestUtils::GetActionAndArgs(actionMap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Down, realArgs.SplitDirection());
            VERIFY_IS_NOT_NULL(realArgs.ContentArgs());
            const auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_FALSE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile1", terminalArgs.Profile());
            VERIFY_ARE_EQUAL(L"foo.exe", terminalArgs.Commandline());

            const auto profile{ settings->GetProfileForArgs(terminalArgs) };
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, terminalArgs) };
            const auto termSettings = settingsStruct.DefaultSettings();
            VERIFY_ARE_EQUAL(guid1, profile.Guid());
            VERIFY_ARE_EQUAL(L"foo.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(2, termSettings->HistorySize());
        }
        {
            KeyChord kc{ true, false, false, false, static_cast<int32_t>('G'), 0 };
            auto actionAndArgs = ::TestUtils::GetActionAndArgs(actionMap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_IS_NOT_NULL(realArgs.ContentArgs());
            const auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_TRUE(terminalArgs.Profile().empty());

            const auto profile{ settings->GetProfileForArgs(terminalArgs) };
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, terminalArgs) };
            const auto termSettings = settingsStruct.DefaultSettings();
            VERIFY_ARE_EQUAL(guid0, profile.Guid());
            VERIFY_ARE_EQUAL(L"cmd.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(1, termSettings->HistorySize());
        }
        {
            KeyChord kc{ true, false, false, false, static_cast<int32_t>('H'), 0 };
            auto actionAndArgs = ::TestUtils::GetActionAndArgs(actionMap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_IS_NOT_NULL(realArgs.ContentArgs());
            const auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_FALSE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_TRUE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"c:\\foo", terminalArgs.StartingDirectory());

            const auto profile{ settings->GetProfileForArgs(terminalArgs) };
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, terminalArgs) };
            const auto termSettings = settingsStruct.DefaultSettings();
            VERIFY_ARE_EQUAL(guid0, profile.Guid());
            VERIFY_ARE_EQUAL(L"cmd.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(L"c:\\foo", termSettings->StartingDirectory());
            VERIFY_ARE_EQUAL(1, termSettings->HistorySize());
        }
        {
            KeyChord kc{ true, false, false, false, static_cast<int32_t>('I'), 0 };
            auto actionAndArgs = ::TestUtils::GetActionAndArgs(actionMap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_IS_NOT_NULL(realArgs.ContentArgs());
            const auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_FALSE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"c:\\foo", terminalArgs.StartingDirectory());
            VERIFY_ARE_EQUAL(L"profile2", terminalArgs.Profile());

            const auto profile{ settings->GetProfileForArgs(terminalArgs) };
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, terminalArgs) };
            const auto termSettings = settingsStruct.DefaultSettings();
            VERIFY_ARE_EQUAL(profile2Guid, profile.Guid());
            VERIFY_ARE_EQUAL(L"wsl.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(L"c:\\foo", termSettings->StartingDirectory());
            VERIFY_ARE_EQUAL(3, termSettings->HistorySize());
        }
        {
            KeyChord kc{ true, false, false, false, static_cast<int32_t>('J'), 0 };
            auto actionAndArgs = ::TestUtils::GetActionAndArgs(actionMap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_IS_NOT_NULL(realArgs.ContentArgs());
            const auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_FALSE(terminalArgs.TabTitle().empty());
            VERIFY_IS_TRUE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"bar", terminalArgs.TabTitle());

            const auto profile{ settings->GetProfileForArgs(terminalArgs) };
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, terminalArgs) };
            const auto termSettings = settingsStruct.DefaultSettings();
            VERIFY_ARE_EQUAL(guid0, profile.Guid());
            VERIFY_ARE_EQUAL(L"cmd.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(L"bar", termSettings->StartingTitle());
            VERIFY_ARE_EQUAL(1, termSettings->HistorySize());
        }
        {
            KeyChord kc{ true, false, false, false, static_cast<int32_t>('K'), 0 };
            auto actionAndArgs = ::TestUtils::GetActionAndArgs(actionMap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_IS_NOT_NULL(realArgs.ContentArgs());
            const auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_FALSE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"bar", terminalArgs.TabTitle());
            VERIFY_ARE_EQUAL(L"profile2", terminalArgs.Profile());

            const auto profile{ settings->GetProfileForArgs(terminalArgs) };
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, terminalArgs) };
            const auto termSettings = settingsStruct.DefaultSettings();
            VERIFY_ARE_EQUAL(profile2Guid, profile.Guid());
            VERIFY_ARE_EQUAL(L"wsl.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(L"bar", termSettings->StartingTitle());
            VERIFY_ARE_EQUAL(3, termSettings->HistorySize());
        }
        {
            KeyChord kc{ true, false, false, false, static_cast<int32_t>('L'), 0 };
            auto actionAndArgs = ::TestUtils::GetActionAndArgs(actionMap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_IS_NOT_NULL(realArgs.ContentArgs());
            const auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_FALSE(terminalArgs.Commandline().empty());
            VERIFY_IS_FALSE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_FALSE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"foo.exe", terminalArgs.Commandline());
            VERIFY_ARE_EQUAL(L"c:\\foo", terminalArgs.StartingDirectory());
            VERIFY_ARE_EQUAL(L"bar", terminalArgs.TabTitle());
            VERIFY_ARE_EQUAL(L"profile1", terminalArgs.Profile());

            const auto profile{ settings->GetProfileForArgs(terminalArgs) };
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, terminalArgs) };
            const auto termSettings = settingsStruct.DefaultSettings();
            VERIFY_ARE_EQUAL(guid1, profile.Guid());
            VERIFY_ARE_EQUAL(L"foo.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(L"bar", termSettings->StartingTitle());
            VERIFY_ARE_EQUAL(L"c:\\foo", termSettings->StartingDirectory());
            VERIFY_ARE_EQUAL(2, termSettings->HistorySize());
        }
    }

    void TerminalSettingsTests::MakeSettingsForProfile()
    {
        // Test that making settings generally works.
        static constexpr std::string_view settingsString{ R"(
        {
            "defaultProfile": "{6239a42c-1111-49a3-80bd-e8fdd045185c}",
            "profiles": [
                {
                    "name" : "profile0",
                    "guid": "{6239a42c-1111-49a3-80bd-e8fdd045185c}",
                    "historySize": 1
                },
                {
                    "name" : "profile1",
                    "guid": "{6239a42c-2222-49a3-80bd-e8fdd045185c}",
                    "historySize": 2
                }
            ]
        })" };
        const auto settings = winrt::make_self<implementation::CascadiaSettings>(settingsString);

        const auto guid1 = ::Microsoft::Console::Utils::GuidFromString(L"{6239a42c-1111-49a3-80bd-e8fdd045185c}");
        const auto guid2 = ::Microsoft::Console::Utils::GuidFromString(L"{6239a42c-2222-49a3-80bd-e8fdd045185c}");

        const auto profile1 = settings->FindProfile(guid1);
        const auto profile2 = settings->FindProfile(guid2);

        try
        {
            auto settingsStruct{ TerminalSettings::CreateWithProfile(*settings, profile1) };
            VERIFY_ARE_EQUAL(1, settingsStruct.DefaultSettings()->HistorySize());
        }
        catch (...)
        {
            VERIFY_IS_TRUE(false, L"This call to CreateWithProfile should succeed");
        }

        try
        {
            auto settingsStruct{ TerminalSettings::CreateWithProfile(*settings, profile2) };
            VERIFY_ARE_EQUAL(2, settingsStruct.DefaultSettings()->HistorySize());
        }
        catch (...)
        {
            VERIFY_IS_TRUE(false, L"This call to CreateWithProfile should succeed");
        }

        try
        {
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, nullptr) };
            VERIFY_ARE_EQUAL(1, settingsStruct.DefaultSettings()->HistorySize());
        }
        catch (...)
        {
            VERIFY_IS_TRUE(false, L"This call to CreateWithNewTerminalArgs should succeed");
        }
    }

    void TerminalSettingsTests::MakeSettingsForDefaultProfileThatDoesntExist()
    {
        // Test that MakeSettings _doesnt_ throw when we load settings with a
        // defaultProfile that's not in the list, we validate the settings, and
        // then call MakeSettings(nullopt). The validation should ensure that
        // the default profile is something reasonable
        static constexpr std::string_view settingsString{ R"(
        {
            "defaultProfile": "{6239a42c-3333-49a3-80bd-e8fdd045185c}",
            "profiles": [
                {
                    "name" : "profile0",
                    "guid": "{6239a42c-1111-49a3-80bd-e8fdd045185c}",
                    "historySize": 1
                },
                {
                    "name" : "profile1",
                    "guid": "{6239a42c-2222-49a3-80bd-e8fdd045185c}",
                    "historySize": 2
                }
            ]
        })" };
        const auto settings = winrt::make_self<implementation::CascadiaSettings>(settingsString);

        VERIFY_ARE_EQUAL(2u, settings->Warnings().Size());
        VERIFY_ARE_EQUAL(2u, settings->ActiveProfiles().Size());
        VERIFY_ARE_EQUAL(settings->GlobalSettings().DefaultProfile(), settings->ActiveProfiles().GetAt(0).Guid());
        try
        {
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, nullptr) };
            VERIFY_ARE_EQUAL(1, settingsStruct.DefaultSettings()->HistorySize());
        }
        catch (...)
        {
            VERIFY_IS_TRUE(false, L"This call to CreateWithNewTerminalArgs should succeed");
        }
    }

    void TerminalSettingsTests::TestLayerProfileOnColorScheme()
    {
        Log::Comment(NoThrowString().Format(
            L"Ensure that setting (or not) a property in the profile that should override a property of the color scheme works correctly."));

        static constexpr std::string_view settings0String{ R"(
        {
            "defaultProfile": "profile5",
            "profiles": [
                {
                    "name" : "profile0",
                    "colorScheme": "schemeWithCursorColor"
                },
                {
                    "name" : "profile1",
                    "colorScheme": "schemeWithoutCursorColor"
                },
                {
                    "name" : "profile2",
                    "colorScheme": "schemeWithCursorColor",
                    "cursorColor": "#234567"
                },
                {
                    "name" : "profile3",
                    "colorScheme": "schemeWithoutCursorColor",
                    "cursorColor": "#345678"
                },
                {
                    "name" : "profile4",
                    "cursorColor": "#456789"
                },
                {
                    "name" : "profile5"
                }
            ],
            "schemes": [
                {
                    "name": "schemeWithCursorColor",
                    "cursorColor": "#123456",
                    "black": "#121314",
                    "red": "#121314",
                    "green": "#121314",
                    "yellow": "#121314",
                    "blue": "#121314",
                    "purple": "#121314",
                    "cyan": "#121314",
                    "white": "#121314",
                    "brightBlack": "#121314",
                    "brightRed": "#121314",
                    "brightGreen": "#121314",
                    "brightYellow": "#121314",
                    "brightBlue": "#121314",
                    "brightPurple": "#121314",
                    "brightCyan": "#121314",
                    "brightWhite": "#121314"
                },
                {
                    "name": "schemeWithoutCursorColor",
                    "black": "#121314",
                    "red": "#121314",
                    "green": "#121314",
                    "yellow": "#121314",
                    "blue": "#121314",
                    "purple": "#121314",
                    "cyan": "#121314",
                    "white": "#121314",
                    "brightBlack": "#121314",
                    "brightRed": "#121314",
                    "brightGreen": "#121314",
                    "brightYellow": "#121314",
                    "brightBlue": "#121314",
                    "brightPurple": "#121314",
                    "brightCyan": "#121314",
                    "brightWhite": "#121314"
                }
            ]
        })" };

        const auto settings = winrt::make_self<implementation::CascadiaSettings>(settings0String);

        VERIFY_ARE_EQUAL(6u, settings->ActiveProfiles().Size());
        VERIFY_ARE_EQUAL(2u, settings->GlobalSettings().ColorSchemes().Size());

        auto createTerminalSettings = [&](const auto& profile, const auto& schemes, const auto& Theme) {
            auto terminalSettings{ winrt::make_self<TerminalSettings>() };
            terminalSettings->_ApplyProfileSettings(profile);
            terminalSettings->_ApplyAppearanceSettings(profile.DefaultAppearance(), schemes, Theme);
            return terminalSettings;
        };

        const auto activeProfiles = settings->ActiveProfiles();
        const auto colorSchemes = settings->GlobalSettings().ColorSchemes();
        const auto currentTheme = settings->GlobalSettings().CurrentTheme();
        const auto terminalSettings0 = createTerminalSettings(activeProfiles.GetAt(0), colorSchemes, currentTheme);
        const auto terminalSettings1 = createTerminalSettings(activeProfiles.GetAt(1), colorSchemes, currentTheme);
        const auto terminalSettings2 = createTerminalSettings(activeProfiles.GetAt(2), colorSchemes, currentTheme);
        const auto terminalSettings3 = createTerminalSettings(activeProfiles.GetAt(3), colorSchemes, currentTheme);
        const auto terminalSettings4 = createTerminalSettings(activeProfiles.GetAt(4), colorSchemes, currentTheme);
        const auto terminalSettings5 = createTerminalSettings(activeProfiles.GetAt(5), colorSchemes, currentTheme);

        VERIFY_ARE_EQUAL(til::color(0x12, 0x34, 0x56), terminalSettings0->CursorColor()); // from color scheme
        VERIFY_ARE_EQUAL(DEFAULT_CURSOR_COLOR, terminalSettings1->CursorColor()); // default
        VERIFY_ARE_EQUAL(til::color(0x23, 0x45, 0x67), terminalSettings2->CursorColor()); // from profile (trumps color scheme)
        VERIFY_ARE_EQUAL(til::color(0x34, 0x56, 0x78), terminalSettings3->CursorColor()); // from profile (not set in color scheme)
        VERIFY_ARE_EQUAL(til::color(0x45, 0x67, 0x89), terminalSettings4->CursorColor()); // from profile (no color scheme)
        VERIFY_ARE_EQUAL(DEFAULT_CURSOR_COLOR, terminalSettings5->CursorColor()); // default
    }

    void TerminalSettingsTests::TestCommandlineToTitlePromotion()
    {
        static constexpr std::string_view settingsJson{ R"(
        {
            "defaultProfile": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
            "profiles": { "list": [
                {
                    "name": "profile0",
                    "guid": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
                    "historySize": 1,
                    "commandline": "cmd.exe"
                },
            ],
            "defaults": {
                "historySize": 29
            } }
        })" };

        const auto settings = winrt::make_self<implementation::CascadiaSettings>(settingsJson);

        { // just a profile (profile wins)
            NewTerminalArgs args{};
            args.Profile(L"profile0");
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, args) };
            VERIFY_ARE_EQUAL(L"profile0", settingsStruct.DefaultSettings()->StartingTitle());
        }
        { // profile and command line -> no promotion (profile wins)
            NewTerminalArgs args{};
            args.Profile(L"profile0");
            args.Commandline(L"foo.exe");
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, args) };
            VERIFY_ARE_EQUAL(L"profile0", settingsStruct.DefaultSettings()->StartingTitle());
        }
        { // just a title -> it is propagated
            NewTerminalArgs args{};
            args.TabTitle(L"Analog Kid");
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, args) };
            VERIFY_ARE_EQUAL(L"Analog Kid", settingsStruct.DefaultSettings()->StartingTitle());
        }
        { // title and command line -> no promotion
            NewTerminalArgs args{};
            args.TabTitle(L"Digital Man");
            args.Commandline(L"foo.exe");
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, args) };
            VERIFY_ARE_EQUAL(L"Digital Man", settingsStruct.DefaultSettings()->StartingTitle());
        }
        { // just a commandline -> promotion
            NewTerminalArgs args{};
            args.Commandline(L"foo.exe");
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, args) };
            VERIFY_ARE_EQUAL(L"foo.exe", settingsStruct.DefaultSettings()->StartingTitle());
        }
        // various typesof commandline follow
        {
            NewTerminalArgs args{};
            args.Commandline(L"foo.exe bar");
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, args) };
            VERIFY_ARE_EQUAL(L"foo.exe", settingsStruct.DefaultSettings()->StartingTitle());
        }
        {
            NewTerminalArgs args{};
            args.Commandline(L"\"foo exe.exe\" bar");
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, args) };
            VERIFY_ARE_EQUAL(L"foo exe.exe", settingsStruct.DefaultSettings()->StartingTitle());
        }
        {
            NewTerminalArgs args{};
            args.Commandline(L"\"\" grand designs");
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, args) };
            VERIFY_ARE_EQUAL(L"", settingsStruct.DefaultSettings()->StartingTitle());
        }
        {
            NewTerminalArgs args{};
            args.Commandline(L" imagine a man");
            const auto settingsStruct{ TerminalSettings::CreateWithNewTerminalArgs(*settings, args) };
            VERIFY_ARE_EQUAL(L"", settingsStruct.DefaultSettings()->StartingTitle());
        }
    }
    void TerminalSettingsTests::TestInitialPositionParsing()
    {
        {
            const auto pos = LaunchPositionFromString("50");
            VERIFY_IS_TRUE(pos.X.Value());
            VERIFY_IS_TRUE(pos.Y.Value());
            VERIFY_ARE_EQUAL(50, static_cast<int32_t>(pos.X.Value()));
            VERIFY_ARE_EQUAL(50, static_cast<int32_t>(pos.Y.Value()));
        }

        {
            const auto pos = LaunchPositionFromString("100,");
            VERIFY_IS_TRUE(pos.X.Value());
            VERIFY_ARE_EQUAL(100, static_cast<int32_t>(pos.X.Value()));
            VERIFY_IS_TRUE(pos.Y == nullptr);
        }

        {
            const auto pos = LaunchPositionFromString(",100");
            VERIFY_IS_TRUE(pos.X == nullptr);
            VERIFY_IS_TRUE(pos.Y.Value());
            VERIFY_ARE_EQUAL(100, static_cast<int32_t>(pos.Y.Value()));
        }

        {
            const auto pos = LaunchPositionFromString("50,50");
            VERIFY_IS_TRUE(pos.X.Value());
            VERIFY_ARE_EQUAL(50, static_cast<int32_t>(pos.X.Value()));
            VERIFY_IS_TRUE(pos.Y.Value());
            VERIFY_ARE_EQUAL(50, static_cast<int32_t>(pos.Y.Value()));
        }

        {
            const auto pos = LaunchPositionFromString("abc,100");
            VERIFY_IS_TRUE(pos.X == nullptr);
            VERIFY_IS_TRUE(pos.Y.Value());
            VERIFY_ARE_EQUAL(100, static_cast<int32_t>(pos.Y.Value()));
        }

        {
            const auto pos = LaunchPositionFromString("abc");
            VERIFY_IS_TRUE(pos.X == nullptr);
            VERIFY_IS_TRUE(pos.Y == nullptr);
        }
    }
}
