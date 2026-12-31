// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"

#include <winrt/Microsoft.Terminal.Settings.Editor.h>

#include "../inc/AgentYoloPolicy.h"
#include "../inc/AgentHooksRestore.h"
#include "../TerminalApp/TerminalPage.h"
#include "../inc/AgentAvailability.h"
#include "../UnitTests_SettingsModel/TestUtils.h"
#include "../TerminalSettingsAppAdapterLib/TerminalSettings.h"
#include "CppWinrtTailored.h"

using namespace Microsoft::Console;
using namespace WEX::Logging;
using namespace WEX::TestExecution;
using namespace WEX::Common;
using namespace winrt::TerminalApp;
using namespace winrt::Microsoft::Terminal::Settings;
using namespace winrt::Microsoft::Terminal::Settings::Model;
using namespace winrt::Microsoft::Terminal::Control;

namespace TerminalAppLocalTests
{
    static constexpr std::wstring_view inboxSettings{ LR"({
        "schemes": [{
            "name": "Campbell",
            "foreground": "#CCCCCC",
            "background": "#0C0C0C",
            "cursorColor": "#FFFFFF",
            "black": "#0C0C0C",
            "red": "#C50F1F",
            "green": "#13A10E",
            "yellow": "#C19C00",
            "blue": "#0037DA",
            "purple": "#881798",
            "cyan": "#3A96DD",
            "white": "#CCCCCC",
            "brightBlack": "#767676",
            "brightRed": "#E74856",
            "brightGreen": "#16C60C",
            "brightYellow": "#F9F1A5",
            "brightBlue": "#3B78FF",
            "brightPurple": "#B4009E",
            "brightCyan": "#61D6D6",
            "brightWhite": "#F2F2F2"
        }]
    })" };

    // TODO:microsoft/terminal#3838:
    // Unfortunately, these tests _WILL NOT_ work in our CI. We're waiting for
    // an updated TAEF that will let us install framework packages when the test
    // package is deployed. Until then, these tests won't deploy in CI.

    class SettingsTests
    {
        // Use a custom AppxManifest to ensure that we can activate winrt types
        // from our test. This property will tell taef to manually use this as
        // the AppxManifest for this test class.
        // This does not yet work for anything XAML-y. See TabTests.cpp for more
        // details on that.
        BEGIN_TEST_CLASS(SettingsTests)
            TEST_CLASS_PROPERTY(L"RunAs", L"UAP")
            TEST_CLASS_PROPERTY(L"UAP:AppXManifest", L"TestHostAppXManifest.xml")
        END_TEST_CLASS()

        TEST_METHOD(TestIterateCommands);
        TEST_METHOD(TestIterateOnGeneratedNamedCommands);
        TEST_METHOD(TestIterateOnBadJson);
        TEST_METHOD(TestNestedCommands);
        TEST_METHOD(TestNestedInNestedCommand);
        TEST_METHOD(TestNestedInIterableCommand);
        TEST_METHOD(TestIterableInNestedCommand);
        TEST_METHOD(TestMixedNestedAndIterableCommand);

        TEST_METHOD(TestIterableColorSchemeCommands);
        TEST_METHOD(TestNewTabMenuExcludesInternalAgentPaneProfile);
        TEST_METHOD(TestAgentSettingsReloadReusesUnchangedViewModel);
        TEST_METHOD(TestAgentSettingsReloadRejectsAgentConfigurationChanges);
        TEST_METHOD(TestAgentSettingsReloadNormalizesLegacyCommands);
        TEST_METHOD(CustomAcpCaseCollisionIsReported);
        TEST_METHOD(CustomAcpDefaultPreservesBoundAlias);
        TEST_METHOD(TestAgentSettingsReloadReconcilesStaleModel);

        TEST_METHOD(TestElevateArg);
        TEST_METHOD(TestAgentSettingsChangeClassification);
        TEST_METHOD(TestAgentHooksReconciliationClassification);
        TEST_METHOD(TestSessionsHookRestoreRequiresCommittedOffToOn);
        TEST_METHOD(TestSessionsHookRestoreOnlyNamesVerifiedChanges);
        TEST_METHOD(TestSessionsHookRestoreReportRespectsCancellationAndSaveRetry);
        TEST_METHOD(TestSessionsHookMaintenanceWaitsForPublishedRestore);
        TEST_METHOD(TestSessionsHookMaintenanceWaitsForReplacementRestore);
        TEST_METHOD(TestHostAgentSnapshotParsing);
        TEST_METHOD(TestHostAgentSnapshotRejectsInvalidPayload);
        TEST_METHOD(TestFreAgentCandidatesFromKnownSnapshot);
        TEST_METHOD(TestFreAgentCandidatesFromUnknownProbe);
        TEST_METHOD(TestFreAgentSelectionDecision);
        TEST_METHOD(TestAgentSettingsFocusGate);
        TEST_METHOD(TestAgentPaneRebindCapability);
        TEST_METHOD(TestAgentPaneSwitchCapability);
        TEST_METHOD(TestDefaultProviderYoloInheritance);
        TEST_METHOD(TestHotDefaultProviderYoloUsesOutgoingBinding);
        TEST_METHOD(TestAgentPaneSettingsRebindRouting);
        TEST_METHOD(TestAgentPaneModelHotUpdateRouting);

        TEST_CLASS_SETUP(ClassSetup)
        {
            return true;
        }

    private:
        void _logCommandNames(winrt::Windows::Foundation::Collections::IMapView<winrt::hstring, Command> commands, const int indentation = 1)
        {
            if (indentation == 1)
            {
                Log::Comment((commands.Size() == 0) ? L"Commands:\n  <none>" : L"Commands:");
            }
            for (const auto& nameAndCommand : commands)
            {
                Log::Comment(fmt::format(L"{0:>{1}}* {2}->{3}",
                                         L"",
                                         indentation,
                                         nameAndCommand.Key(),
                                         nameAndCommand.Value().Name())
                                 .c_str());

                if (nameAndCommand.Value().HasNestedCommands())
                {
                    _logCommandNames(nameAndCommand.Value().NestedCommands(), indentation + 2);
                }
            }
        }
        void _logCommands(winrt::Windows::Foundation::Collections::IVector<Command> commands, const int indentation = 1)
        {
            if (indentation == 1)
            {
                Log::Comment((commands.Size() == 0) ? L"Commands:\n  <none>" : L"Commands:");
            }
            for (const auto& cmd : commands)
            {
                Log::Comment(fmt::format(L"{0:>{1}}* {2}",
                                         L"",
                                         indentation,
                                         cmd.Name())
                                 .c_str());

                if (cmd.HasNestedCommands())
                {
                    _logCommandNames(cmd.NestedCommands(), indentation + 2);
                }
            }
        }
    };

    void SettingsTests::TestNewTabMenuExcludesInternalAgentPaneProfile()
    {
        static constexpr std::wstring_view settingsJson{ LR"({
            "defaultProfile": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
            "profiles": [
                {
                    "guid": "{fd19208a-412b-4857-8a2d-9ca592b4b16e}",
                    "name": "Renamed internal helper",
                    "hidden": true
                },
                {
                    "guid": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
                    "name": "Agent Pane",
                    "commandline": "cmd.exe"
                },
                {
                    "guid": "{6239a42c-1111-49a3-80bd-e8fdd045185c}",
                    "name": "Hidden user profile",
                    "commandline": "pwsh.exe",
                    "hidden": true
                }
            ],
            "newTabMenu": []
        })" };
        CascadiaSettings settings{ settingsJson, inboxSettings };
        const Editor::NewTabMenuViewModel viewModel{ settings };
        const auto allProfiles = settings.AllProfiles();

        VERIFY_ARE_EQUAL(3u, allProfiles.Size());
        VERIFY_ARE_EQUAL(2u, viewModel.AvailableProfiles().Size());
        VERIFY_ARE_EQUAL(allProfiles.GetAt(1), viewModel.AvailableProfiles().GetAt(0));
        VERIFY_ARE_EQUAL(allProfiles.GetAt(2), viewModel.AvailableProfiles().GetAt(1));
        VERIFY_ARE_EQUAL(allProfiles.GetAt(1), viewModel.SelectedProfile());
        VERIFY_IS_NOT_NULL(viewModel.RequestAddSelectedProfileEntry());
        VERIFY_ARE_EQUAL(allProfiles.GetAt(1), viewModel.CurrentView().GetAt(0).as<Editor::ProfileEntryViewModel>().ProfileEntry().Profile());

        bool profilesChanged = false;
        const auto token = viewModel.PropertyChanged([&](auto&&, const auto& args) {
            if (args.PropertyName() == L"AvailableProfiles")
            {
                profilesChanged = true;
            }
        });
        allProfiles.RemoveAtEnd();
        VERIFY_IS_TRUE(profilesChanged);
        VERIFY_ARE_EQUAL(1u, viewModel.AvailableProfiles().Size());
        viewModel.PropertyChanged(token);
        allProfiles.RemoveAtEnd();
        viewModel.UpdateSettings(settings);
        VERIFY_ARE_EQUAL(1u, allProfiles.Size());
        VERIFY_ARE_EQUAL(0u, viewModel.AvailableProfiles().Size());
        VERIFY_IS_NULL(viewModel.SelectedProfile());
        VERIFY_IS_NULL(viewModel.RequestAddSelectedProfileEntry());
    }

    void SettingsTests::CustomAcpDefaultPreservesBoundAlias()
    {
        VERIFY_SUCCEEDED(RunOnUIThread([&]() {
            for (const auto id : { L"custom:local", L"custom:other" })
            {
                const CascadiaSettings source{ LR"({"acpCustomCommand":"qwen --acp","acpCustomCommands":["other --acp"]})", {} };
                const auto globals = source.GlobalSettings();
                globals.AcpAgent(id);
                const Editor::AIAgentsViewModel view{ globals };
                VERIFY_IS_TRUE(globals.AcpAgent() == id);
                VERIFY_IS_TRUE(globals.AcpCustomCommand() == L"qwen --acp");
                VERIFY_IS_TRUE(view.CurrentAcpAgent().Id() == id);
                VERIFY_IS_TRUE(view.CurrentAcpAgent().CustomCommand() == L"qwen --acp");
                view.EditCustomAcpAgent();
                view.CustomAcpCommand(L"other --duplicate");
                view.SaveCustomAcpAgent();
                VERIFY_IS_FALSE(view.CustomAcpConflict().empty());
                VERIFY_IS_TRUE(globals.AcpCustomCommand() == L"qwen --acp");
                for (const auto command : { L"qwen --updated", L"renamed --acp" })
                {
                    view.CustomAcpCommand(command);
                    view.SaveCustomAcpAgent();
                    VERIFY_IS_TRUE(view.CustomAcpConflict().empty());
                    VERIFY_IS_TRUE(globals.AcpAgent() == id);
                    VERIFY_IS_TRUE(view.CurrentAcpAgent().CustomCommand() == command);
                    VERIFY_ARE_EQUAL(2u, globals.AcpCustomCommands().Size());
                    VERIFY_IS_TRUE(globals.AcpCustomCommands().GetAt(0) == L"other --acp");
                    VERIFY_IS_TRUE(globals.AcpCustomCommands().GetAt(1) == command);
                    view.EditCustomAcpAgent();
                }
                view.CancelCustomAcpAgent();
                for (const auto& entry : view.AcpAgentList())
                {
                    if (entry.CustomCommand() == L"other --acp")
                    {
                        entry.Remove();
                        break;
                    }
                }
                VERIFY_ARE_EQUAL(1u, globals.AcpCustomCommands().Size());
                VERIFY_IS_TRUE(view.CurrentAcpAgent().Id() == id);
                VERIFY_IS_TRUE(view.CurrentAcpAgent().CustomCommand() == L"renamed --acp");
            }
        }));
    }

    void SettingsTests::CustomAcpCaseCollisionIsReported()
    {
        VERIFY_SUCCEEDED(RunOnUIThread([&]() {
            constexpr std::wstring_view inbox{ LR"({"profiles":[{"name":"Test"}]})" };
            const CascadiaSettings repeated{ LR"({"acpAgent":"custom:QWEN","acpCustomCommands":["qwen --first","other","qwen --last"],"acpCustomCommand":""})", inbox };
            const auto repeatedGlobals = repeated.GlobalSettings();
            const Editor::AIAgentsViewModel repeatedView{ repeatedGlobals };
            VERIFY_IS_TRUE(repeatedView.CustomAcpConflict().empty());
            VERIFY_ARE_EQUAL(2u, repeatedGlobals.AcpCustomCommands().Size());
            VERIFY_IS_TRUE(repeatedGlobals.AcpCustomCommands().GetAt(1) == L"qwen --last");
            VERIFY_IS_TRUE(repeatedGlobals.HasAcpCustomCommand() && repeatedGlobals.AcpCustomCommand().empty());

            const CascadiaSettings cleared{ LR"({"acpAgent":"custom:other","acpCustomCommands":["QWEN --first","qwen --last","other --acp"],"acpCustomCommand":""})", inbox };
            const auto clearedGlobals = cleared.GlobalSettings();
            const Editor::AIAgentsViewModel clearedView{ clearedGlobals };
            VERIFY_IS_FALSE(clearedView.CustomAcpConflict().empty());
            VERIFY_IS_TRUE(clearedGlobals.HasAcpCustomCommand() && clearedGlobals.AcpCustomCommand().empty());

            const CascadiaSettings settings{ LR"({"acpAgent":"custom:QWEN","acpCustomCommands":["QWEN --first","qwen --last"]})", inbox };
            const auto globals = settings.GlobalSettings();
            const Editor::AIAgentsViewModel viewModel{ globals };
            VERIFY_IS_FALSE(viewModel.CustomAcpConflict().empty());
            VERIFY_ARE_EQUAL(2u, globals.AcpCustomCommands().Size());
            VERIFY_IS_TRUE(viewModel.CurrentAcpAgent().CustomCommand() == L"qwen --last");
            VERIFY_IS_TRUE(globals.AcpCustomCommand() == L"qwen --last");
            size_t variants = 0;
            for (const auto& entry : viewModel.AcpAgentList())
            {
                if (entry.Id() == L"custom:QWEN" || entry.Id() == L"custom:qwen") ++variants;
            }
            VERIFY_ARE_EQUAL(size_t{ 2 }, variants);
            const auto storedConflict = viewModel.CustomAcpConflict();
            viewModel.EditCustomAcpAgent();
            viewModel.CustomAcpCommand(L"renamed --edited");
            VERIFY_ARE_EQUAL(storedConflict, viewModel.CustomAcpConflict());
            viewModel.CancelCustomAcpAgent();
            VERIFY_ARE_EQUAL(storedConflict, viewModel.CustomAcpConflict());
            viewModel.EditCustomAcpAgent();
            viewModel.CustomAcpCommand(L"QWEN --edited");
            viewModel.SaveCustomAcpAgent();
            VERIFY_IS_FALSE(viewModel.CustomAcpConflict().empty());
            VERIFY_IS_TRUE(globals.AcpCustomCommands().GetAt(0) == L"QWEN --first");
            VERIFY_IS_TRUE(globals.AcpCustomCommands().GetAt(1) == L"qwen --last");
            viewModel.CancelCustomAcpAgent();
            VERIFY_ARE_EQUAL(storedConflict, viewModel.CustomAcpConflict());
            for (const auto& entry : viewModel.AcpAgentList())
            {
                if (entry.Id() == L"custom:QWEN")
                {
                    entry.Remove();
                    break;
                }
            }
            VERIFY_IS_TRUE(viewModel.CustomAcpConflict().empty());
            VERIFY_ARE_EQUAL(1u, globals.AcpCustomCommands().Size());
            VERIFY_IS_TRUE(globals.AcpCustomCommands().GetAt(0) == L"qwen --last");

            const CascadiaSettings unrelated{ LR"({"acpAgent":"custom:other","acpCustomCommands":["QWEN --first","qwen --last","other --acp"],"acpCustomCommand":"QWEN --first"})", inbox };
            const auto otherGlobals = unrelated.GlobalSettings();
            const Editor::AIAgentsViewModel otherViewModel{ otherGlobals };
            VERIFY_IS_FALSE(otherViewModel.CustomAcpConflict().empty());
            VERIFY_IS_TRUE(otherGlobals.AcpCustomCommand() == L"QWEN --first");
            VERIFY_IS_TRUE(otherViewModel.CurrentAcpAgent().CustomCommand() == L"QWEN --first");
            VERIFY_IS_TRUE(otherGlobals.AcpCustomCommands().GetAt(2) == L"QWEN --first");

            const CascadiaSettings mismatched{ LR"({"acpAgent":"custom:qwen","acpCustomCommands":["QWEN --first","qwen --last"],"acpCustomCommand":"other --acp"})", inbox };
            const auto mismatchedGlobals = mismatched.GlobalSettings();
            const Editor::AIAgentsViewModel mismatchedView{ mismatchedGlobals };
            VERIFY_IS_TRUE(mismatchedView.CurrentAcpAgent().CustomCommand() == L"other --acp");
            VERIFY_IS_TRUE(mismatchedGlobals.AcpCustomCommand() == L"other --acp");
            VERIFY_IS_TRUE(mismatchedGlobals.AcpCustomCommands().GetAt(2) == L"other --acp");

            const CascadiaSettings shadowed{ LR"({"acpAgent":"custom:qwen","acpCustomCommands":["qwen --working","qwen --old","QWEN --alternate"],"acpCustomCommand":"qwen --working"})", inbox };
            const auto shadowedGlobals = shadowed.GlobalSettings();
            const Editor::AIAgentsViewModel shadowedView{ shadowedGlobals };
            VERIFY_IS_FALSE(shadowedView.CustomAcpConflict().empty());
            VERIFY_ARE_EQUAL(2u, shadowedGlobals.AcpCustomCommands().Size());
            VERIFY_IS_TRUE(shadowedGlobals.AcpCustomCommands().GetAt(0) == L"QWEN --alternate");
            VERIFY_IS_TRUE(shadowedGlobals.AcpCustomCommands().GetAt(1) == L"qwen --working");

            const CascadiaSettings orphaned{ LR"({"acpAgent":"custom:removed","acpCustomCommands":["QWEN --first","qwen --last"]})", inbox };
            const auto orphanedGlobals = orphaned.GlobalSettings();
            const Editor::AIAgentsViewModel orphanedView{ orphanedGlobals };
            VERIFY_IS_TRUE(orphanedGlobals.AcpAgent() != L"custom:removed");
            VERIFY_ARE_EQUAL(orphanedView.CurrentAcpAgent().Id(), orphanedGlobals.AcpAgent());
            VERIFY_ARE_EQUAL(2u, orphanedGlobals.AcpCustomCommands().Size());

            const CascadiaSettings clean{ LR"({"acpAgent":"custom:other","acpCustomCommands":["qwen --acp","other --acp"]})", inbox };
            const Editor::AIAgentsViewModel cleanViewModel{ clean.GlobalSettings() };
            cleanViewModel.EditCustomAcpAgent();
            cleanViewModel.CustomAcpCommand(L"QWEN --duplicate");
            cleanViewModel.SaveCustomAcpAgent();
            VERIFY_IS_FALSE(cleanViewModel.CustomAcpConflict().empty());
            cleanViewModel.CustomAcpCommand(L"renamed --edited");
            VERIFY_IS_TRUE(cleanViewModel.CustomAcpConflict().empty());
            cleanViewModel.CustomAcpCommand(L"QWEN --duplicate");
            cleanViewModel.SaveCustomAcpAgent();
            VERIFY_IS_FALSE(cleanViewModel.CustomAcpConflict().empty());
            for (const auto& entry : cleanViewModel.AcpAgentList())
            {
                if (entry.Id() == L"custom:qwen")
                {
                    cleanViewModel.CurrentAcpAgent(entry);
                    break;
                }
            }
            VERIFY_IS_FALSE(cleanViewModel.IsAddingCustomAcpAgent());
            VERIFY_IS_TRUE(cleanViewModel.CustomAcpConflict().empty());
        }));
    }

    void SettingsTests::TestAgentSettingsReloadReusesUnchangedViewModel()
    {
        VERIFY_SUCCEEDED(RunOnUIThread([&]() {
            const CascadiaSettings settings{ LR"({"acpAgent":"","delegateAgent":"","profiles":[]})", {} };
            const CustomModelProvider provider{ L"provider", L"Provider", L"http://localhost:1234" };
            provider.ApiKeyRequired(false);
            provider.Models(winrt::single_threaded_vector<CustomModel>({ CustomModel{ L"model", L"Model" } }));
            settings.GlobalSettings().CustomModelProviders(winrt::single_threaded_vector<CustomModelProvider>({ provider }));
            settings.GlobalSettings().AcpCustomCommands(winrt::single_threaded_vector<winrt::hstring>({ L"custom-agent --acp" }));
            const auto editing = settings.Copy();
            const Editor::AIAgentsViewModel viewModel{ editing.GlobalSettings() };
            const auto agents = viewModel.AcpAgentList();
            const auto models = viewModel.AcpModelList();
            const Editor::AcpModelEntry model{ L"retained-model", L"Retained model", L"" };
            models.Append(model);
            uint32_t preparationChanges = 0;
            const auto token = viewModel.PropertyChanged([&](auto&&, const auto& args) {
                if (args.PropertyName() == L"IsAcpPreparing")
                {
                    ++preparationChanges;
                }
            });
            const auto revoke = wil::scope_exit([&]() { viewModel.PropertyChanged(token); });

            for (const auto agentsOnly : { false, true, false })
            {
                const auto reloaded = settings.Copy();
                reloaded.GlobalSettings().SidebarShowAgentsOnly(agentsOnly);
                reloaded.GlobalSettings().SidebarShowRecentAgentSessions(!agentsOnly);
                VERIFY_IS_TRUE(viewModel.TryUpdateSettings(reloaded.GlobalSettings()));
                VERIFY_ARE_EQUAL(agents, viewModel.AcpAgentList());
                VERIFY_ARE_EQUAL(models, viewModel.AcpModelList());
                VERIFY_ARE_EQUAL(model, models.GetAt(0));
                VERIFY_ARE_EQUAL(0u, preparationChanges);

                viewModel.RenderAgentMarkdown(false);
                VERIFY_IS_FALSE(reloaded.GlobalSettings().RenderAgentMarkdown());
                VERIFY_IS_TRUE(settings.GlobalSettings().RenderAgentMarkdown());
                reloaded.GlobalSettings().ClearRenderAgentMarkdown();
            }
        }));
    }

    void SettingsTests::TestAgentSettingsReloadRejectsAgentConfigurationChanges()
    {
        VERIFY_SUCCEEDED(RunOnUIThread([&]() {
            const CascadiaSettings settings{ LR"({"acpAgent":"","delegateAgent":"","profiles":[]})", {} };
            const CustomModelProvider provider{ L"provider", L"Provider", L"http://localhost:1234" };
            provider.ApiKeyRequired(false);
            provider.Models(winrt::single_threaded_vector<CustomModel>({ CustomModel{ L"model", L"Model" } }));
            settings.GlobalSettings().CustomModelProviders(winrt::single_threaded_vector<CustomModelProvider>({ provider }));
            settings.GlobalSettings().AcpCustomCommands(winrt::single_threaded_vector<winrt::hstring>({ L"custom-agent --acp" }));
            const auto editing = settings.Copy();
            const Editor::AIAgentsViewModel viewModel{ editing.GlobalSettings() };
            const auto checkChanged = [&](const auto& change) {
                const auto reloaded = settings.Copy();
                change(reloaded.GlobalSettings());
                VERIFY_IS_FALSE(viewModel.TryUpdateSettings(reloaded.GlobalSettings()));
            };
            checkChanged([](const auto& globals) { globals.AcpAgent(L"copilot"); });
            checkChanged([](const auto& globals) { globals.AcpModel(L"changed-model"); });
            checkChanged([](const auto& globals) { globals.AcpCustomCommand(L"custom-agent --changed-command"); });
            checkChanged([](const auto& globals) { globals.DelegateAgent(L"claude"); });
            checkChanged([](const auto& globals) { globals.AgentSessionManagementEnabled(false); });
            checkChanged([](const auto& globals) {
                globals.AcpCustomCommands(winrt::single_threaded_vector<winrt::hstring>({ L"different-agent --acp" }));
            });
            checkChanged([](const auto& globals) { globals.CustomModelProviders().GetAt(0).BaseUrl(L"http://localhost:5678"); });
            checkChanged([](const auto& globals) { globals.CustomModelProviders().GetAt(0).ApiKeyCredential(L"different-credential-reference"); });
            checkChanged([](const auto& globals) { globals.CustomModelProviders().GetAt(0).Models().GetAt(0).Name(L"Renamed model"); });
            checkChanged([](const auto& globals) { globals.RenderAgentMarkdown(true); });
        }));
    }

    void SettingsTests::TestAgentSettingsReloadNormalizesLegacyCommands()
    {
        VERIFY_SUCCEEDED(RunOnUIThread([&]() {
            for (const auto acp : { true, false })
            {
                const CascadiaSettings source{ LR"({"acpAgent":"","delegateAgent":"","profiles":[]})", {} };
                const auto original = source.GlobalSettings();
                const winrt::hstring command{ L"legacy-agent --acp" };
                if (acp)
                {
                    original.AcpCustomCommand(command);
                }
                else
                {
                    original.DelegateCustomCommand(command);
                }

                const auto verifyRawSource = [&]() {
                    VERIFY_IS_FALSE(original.HasAcpCustomCommands());
                    VERIFY_IS_FALSE(original.HasDelegateCustomCommands());
                    VERIFY_IS_TRUE(acp ? original.HasAcpCustomCommand() : original.HasDelegateCustomCommand());
                    VERIFY_ARE_EQUAL(command, acp ? original.AcpCustomCommand() : original.DelegateCustomCommand());
                };
                const auto verifyNormalized = [&](const auto& globals) {
                    const auto commands = acp ? globals.AcpCustomCommands() : globals.DelegateCustomCommands();
                    VERIFY_IS_TRUE(acp ? globals.HasAcpCustomCommands() : globals.HasDelegateCustomCommands());
                    VERIFY_ARE_EQUAL(1u, commands.Size());
                    VERIFY_ARE_EQUAL(command, commands.GetAt(0));
                    VERIFY_IS_FALSE(acp ? globals.HasAcpCustomCommand() : globals.HasDelegateCustomCommand());
                };

                const auto editing = source.Copy();
                const Editor::AIAgentsViewModel viewModel{ editing.GlobalSettings() };
                verifyRawSource();
                verifyNormalized(editing.GlobalSettings());
                const auto agents = acp ? viewModel.AcpAgentList() : viewModel.DelegateAgentList();
                const auto firstAgent = agents.GetAt(0);
                uint32_t preparationChanges = 0;
                const auto token = viewModel.PropertyChanged([&](auto&&, const auto& args) {
                    if (args.PropertyName() == L"IsAcpPreparing")
                    {
                        ++preparationChanges;
                    }
                });
                const auto revoke = wil::scope_exit([&]() { viewModel.PropertyChanged(token); });

                for (const auto agentsOnly : { false, true, false })
                {
                    const auto reloaded = source.Copy();
                    reloaded.GlobalSettings().SidebarShowAgentsOnly(agentsOnly);
                    VERIFY_IS_TRUE(viewModel.TryUpdateSettings(reloaded.GlobalSettings()));
                    verifyRawSource();
                    verifyNormalized(reloaded.GlobalSettings());
                    VERIFY_ARE_EQUAL(agents, acp ? viewModel.AcpAgentList() : viewModel.DelegateAgentList());
                    VERIFY_ARE_EQUAL(firstAgent, agents.GetAt(0));
                    VERIFY_ARE_EQUAL(0u, preparationChanges);
                    viewModel.RenderAgentMarkdown(false);
                    VERIFY_IS_FALSE(reloaded.GlobalSettings().RenderAgentMarkdown());
                    VERIFY_IS_TRUE(original.RenderAgentMarkdown());
                    reloaded.GlobalSettings().ClearRenderAgentMarkdown();
                }

                const auto changed = source.Copy();
                if (acp)
                {
                    changed.GlobalSettings().AcpCustomCommand(L"legacy-agent --different-command");
                }
                else
                {
                    changed.GlobalSettings().DelegateCustomCommand(L"legacy-agent --different-command");
                }
                VERIFY_IS_FALSE(viewModel.TryUpdateSettings(changed.GlobalSettings()));
                verifyRawSource();
            }
        }));
    }

    void SettingsTests::TestAgentSettingsReloadReconcilesStaleModel()
    {
        VERIFY_SUCCEEDED(RunOnUIThread([&]() {
            const auto state = AcpRuntimeState::Current();
            const auto savedModels = state.AvailableModels(L"");
            const auto savedCurrent = state.CurrentModelId(L"");
            const auto restore = wil::scope_exit([&]() {
                state.SetAvailableModels(L"", savedModels, savedCurrent);
            });
            const auto catalog = winrt::single_threaded_vector<AcpModelInfo>({ AcpModelInfo{ L"available-model", L"Available model", L"" } });
            state.SetAvailableModels(L"", catalog.GetView(), L"available-model");

            const CascadiaSettings source{ LR"({"acpAgent":"","delegateAgent":"","acpModel":"obsolete-model","profiles":[]})", {} };
            const auto editing = source.Copy();
            const Editor::AIAgentsViewModel viewModel{ editing.GlobalSettings() };
            VERIFY_IS_TRUE(editing.GlobalSettings().AcpModel().empty());
            VERIFY_ARE_EQUAL(winrt::hstring{ L"obsolete-model" }, source.GlobalSettings().AcpModel());
            const auto models = viewModel.AcpModelList();
            const auto firstModel = models.GetAt(0);

            for (const auto agentsOnly : { false, true, false })
            {
                const auto reloaded = source.Copy();
                reloaded.GlobalSettings().SidebarShowAgentsOnly(agentsOnly);
                VERIFY_IS_TRUE(viewModel.TryUpdateSettings(reloaded.GlobalSettings()));
                VERIFY_IS_TRUE(reloaded.GlobalSettings().AcpModel().empty());
                VERIFY_ARE_EQUAL(winrt::hstring{ L"obsolete-model" }, source.GlobalSettings().AcpModel());
                VERIFY_ARE_EQUAL(models, viewModel.AcpModelList());
                VERIFY_ARE_EQUAL(firstModel, models.GetAt(0));
                VERIFY_IS_FALSE(viewModel.IsAcpPreparing());
            }

            for (const auto model : { L"available-model", L"different-obsolete-model" })
            {
                const auto changed = source.Copy();
                changed.GlobalSettings().AcpModel(model);
                VERIFY_IS_FALSE(viewModel.TryUpdateSettings(changed.GlobalSettings()));
            }
            const auto custom = source.Copy();
            custom.GlobalSettings().CustomModelSelection(L"custom:provider:model");
            VERIFY_IS_FALSE(viewModel.TryUpdateSettings(custom.GlobalSettings()));
        }));
    }

    void SettingsTests::TestIterateCommands()
    {
        // For this test, put an iterable command with a given `name`,
        // containing a ${profile.name} to replace. When we expand it, it should
        // have created one command for each profile.

        static constexpr std::wstring_view settingsJson{ LR"(
        {
            "defaultProfile": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
            "profiles": [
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
            "actions": [
                {
                    "name": "iterable command ${profile.name}",
                    "iterateOn": "profiles",
                    "command": { "action": "splitPane", "profile": "${profile.name}" }
                },
            ]
        })" };

        CascadiaSettings settings{ settingsJson, inboxSettings };

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());

        VERIFY_ARE_EQUAL(3u, settings.ActiveProfiles().Size());

        auto nameMap{ settings.ActionMap().NameMap() };
        VERIFY_ARE_EQUAL(1u, nameMap.Size());

        {
            auto command = nameMap.TryLookup(L"iterable command ${profile.name}");
            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"${profile.name}", terminalArgs.Profile());
        }

        const auto& expandedCommands{ settings.GlobalSettings().ActionMap().ExpandedCommands() };
        _logCommands(expandedCommands);

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());
        VERIFY_ARE_EQUAL(3u, expandedCommands.Size());

        {
            auto command = expandedCommands.GetAt(0);
            VERIFY_ARE_EQUAL(L"iterable command profile0", command.Name());
            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile0", terminalArgs.Profile());
        }

        {
            auto command = expandedCommands.GetAt(1);
            VERIFY_ARE_EQUAL(L"iterable command profile1", command.Name());
            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile1", terminalArgs.Profile());
        }

        {
            auto command = expandedCommands.GetAt(2);
            VERIFY_ARE_EQUAL(L"iterable command profile2", command.Name());
            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile2", terminalArgs.Profile());
        }
    }

    void SettingsTests::TestIterateOnGeneratedNamedCommands()
    {
        // For this test, put an iterable command without a given `name` to
        // replace. When we expand it, it should still work.

        static constexpr std::wstring_view settingsJson{ LR"(
        {
            "defaultProfile": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
            "profiles": [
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
            "actions": [
                {
                    "iterateOn": "profiles",
                    "command": { "action": "splitPane", "profile": "${profile.name}" }
                },
            ]
        })" };

        CascadiaSettings settings{ settingsJson, inboxSettings };

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());

        VERIFY_ARE_EQUAL(3u, settings.ActiveProfiles().Size());

        auto nameMap{ settings.ActionMap().NameMap() };
        VERIFY_ARE_EQUAL(1u, nameMap.Size());

        {
            auto command = nameMap.TryLookup(L"Split pane, profile: ${profile.name}");
            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"${profile.name}", terminalArgs.Profile());
        }

        const auto& expandedCommands{ settings.GlobalSettings().ActionMap().ExpandedCommands() };
        _logCommands(expandedCommands);

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());
        VERIFY_ARE_EQUAL(3u, expandedCommands.Size());

        {
            auto command = expandedCommands.GetAt(0);
            VERIFY_ARE_EQUAL(L"Split pane, profile: profile0", command.Name());

            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile0", terminalArgs.Profile());
        }

        {
            auto command = expandedCommands.GetAt(1);
            VERIFY_ARE_EQUAL(L"Split pane, profile: profile1", command.Name());

            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile1", terminalArgs.Profile());
        }

        {
            auto command = expandedCommands.GetAt(2);
            VERIFY_ARE_EQUAL(L"Split pane, profile: profile2", command.Name());

            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile2", terminalArgs.Profile());
        }
    }

    void SettingsTests::TestIterateOnBadJson()
    {
        // For this test, put an iterable command with a profile name that would
        // cause bad json to be filled in. Something like a profile with a name
        // of "Foo\"", so the trailing '"' might break the json parsing.

        static constexpr std::wstring_view settingsJson{ LR"(
        {
            "defaultProfile": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
            "profiles": [
                {
                    "name": "profile0",
                    "guid": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
                    "historySize": 1,
                    "commandline": "cmd.exe"
                },
                {
                    "name": "profile1\"",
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
            "actions": [
                {
                    "name": "iterable command ${profile.name}",
                    "iterateOn": "profiles",
                    "command": { "action": "splitPane", "profile": "${profile.name}" }
                },
            ]
        })" };

        CascadiaSettings settings{ settingsJson, inboxSettings };

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());

        VERIFY_ARE_EQUAL(3u, settings.ActiveProfiles().Size());

        auto nameMap{ settings.ActionMap().NameMap() };
        VERIFY_ARE_EQUAL(1u, nameMap.Size());

        {
            auto command = nameMap.TryLookup(L"iterable command ${profile.name}");
            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"${profile.name}", terminalArgs.Profile());
        }

        const auto& expandedCommands{ settings.GlobalSettings().ActionMap().ExpandedCommands() };
        _logCommands(expandedCommands);

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());
        VERIFY_ARE_EQUAL(3u, expandedCommands.Size());

        {
            auto command = expandedCommands.GetAt(0);
            VERIFY_ARE_EQUAL(L"iterable command profile0", command.Name());

            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile0", terminalArgs.Profile());
        }

        {
            auto command = expandedCommands.GetAt(1);
            VERIFY_ARE_EQUAL(L"iterable command profile1\"", command.Name());

            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile1\"", terminalArgs.Profile());
        }

        {
            auto command = expandedCommands.GetAt(2);
            VERIFY_ARE_EQUAL(L"iterable command profile2", command.Name());

            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile2", terminalArgs.Profile());
        }
    }

    void SettingsTests::TestNestedCommands()
    {
        // This test checks a nested command.
        // The commands should look like:
        //
        // <Command Palette>
        // └─ Connect to ssh...
        //    ├─ first.com
        //    └─ second.com

        static constexpr std::wstring_view settingsJson{ LR"(
        {
            "defaultProfile": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
            "profiles": [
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
            "actions": [
                {
                    "name": "Connect to ssh...",
                    "commands": [
                        {
                            "name": "first.com",
                            "command": { "action": "newTab", "commandline": "ssh me@first.com" }
                        },
                        {
                            "name": "second.com",
                            "command": { "action": "newTab", "commandline": "ssh me@second.com" }
                        }
                    ]
                },
            ]
        })" };

        CascadiaSettings settings{ settingsJson, inboxSettings };

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());
        VERIFY_ARE_EQUAL(3u, settings.ActiveProfiles().Size());

        const auto& expandedCommands{ settings.GlobalSettings().ActionMap().ExpandedCommands() };
        _logCommands(expandedCommands);

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());
        VERIFY_ARE_EQUAL(1u, expandedCommands.Size());

        auto rootCommand = expandedCommands.GetAt(0);
        VERIFY_IS_NOT_NULL(rootCommand);
        VERIFY_ARE_EQUAL(L"Connect to ssh...", rootCommand.Name());
        auto rootActionAndArgs = rootCommand.ActionAndArgs();
        VERIFY_IS_NOT_NULL(rootActionAndArgs);
        VERIFY_ARE_EQUAL(ShortcutAction::Invalid, rootActionAndArgs.Action());

        VERIFY_ARE_EQUAL(2u, rootCommand.NestedCommands().Size());

        {
            winrt::hstring commandName{ L"first.com" };
            auto command = rootCommand.NestedCommands().Lookup(commandName);
            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);

            VERIFY_IS_FALSE(command.HasNestedCommands());
        }
        {
            winrt::hstring commandName{ L"second.com" };
            auto command = rootCommand.NestedCommands().Lookup(commandName);
            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);

            VERIFY_IS_FALSE(command.HasNestedCommands());
        }
    }

    void SettingsTests::TestNestedInNestedCommand()
    {
        // This test checks a nested command that includes nested commands.
        // The commands should look like:
        //
        // <Command Palette>
        // └─ grandparent
        //    └─ parent
        //       ├─ child1
        //       └─ child2

        static constexpr std::wstring_view settingsJson{ LR"(
        {
            "defaultProfile": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
            "profiles": [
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
            "actions": [
                {
                    "name": "grandparent",
                    "commands": [
                        {
                            "name": "parent",
                            "commands": [
                                {
                                    "name": "child1",
                                    "command": { "action": "newTab", "commandline": "ssh me@first.com" }
                                },
                                {
                                    "name": "child2",
                                    "command": { "action": "newTab", "commandline": "ssh me@second.com" }
                                }
                            ]
                        },
                    ]
                },
            ]
        })" };

        CascadiaSettings settings{ settingsJson, inboxSettings };

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());
        VERIFY_ARE_EQUAL(3u, settings.ActiveProfiles().Size());

        const auto& expandedCommands{ settings.GlobalSettings().ActionMap().ExpandedCommands() };
        _logCommands(expandedCommands);

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());
        VERIFY_ARE_EQUAL(1u, expandedCommands.Size());

        auto grandparentCommand = expandedCommands.GetAt(0);
        VERIFY_IS_NOT_NULL(grandparentCommand);
        VERIFY_ARE_EQUAL(L"grandparent", grandparentCommand.Name());

        auto grandparentActionAndArgs = grandparentCommand.ActionAndArgs();
        VERIFY_IS_NOT_NULL(grandparentActionAndArgs);
        VERIFY_ARE_EQUAL(ShortcutAction::Invalid, grandparentActionAndArgs.Action());

        VERIFY_ARE_EQUAL(1u, grandparentCommand.NestedCommands().Size());

        winrt::hstring parentName{ L"parent" };
        auto parent = grandparentCommand.NestedCommands().Lookup(parentName);
        VERIFY_IS_NOT_NULL(parent);
        auto parentActionAndArgs = parent.ActionAndArgs();
        VERIFY_IS_NOT_NULL(parentActionAndArgs);
        VERIFY_ARE_EQUAL(ShortcutAction::Invalid, parentActionAndArgs.Action());

        VERIFY_ARE_EQUAL(2u, parent.NestedCommands().Size());
        {
            winrt::hstring childName{ L"child1" };
            auto child = parent.NestedCommands().Lookup(childName);
            VERIFY_IS_NOT_NULL(child);
            auto childActionAndArgs = child.ActionAndArgs();
            VERIFY_IS_NOT_NULL(childActionAndArgs);

            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, childActionAndArgs.Action());
            const auto& realArgs = childActionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_FALSE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_TRUE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"ssh me@first.com", terminalArgs.Commandline());

            VERIFY_IS_FALSE(child.HasNestedCommands());
        }
        {
            winrt::hstring childName{ L"child2" };
            auto child = parent.NestedCommands().Lookup(childName);
            VERIFY_IS_NOT_NULL(child);
            auto childActionAndArgs = child.ActionAndArgs();
            VERIFY_IS_NOT_NULL(childActionAndArgs);

            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, childActionAndArgs.Action());
            const auto& realArgs = childActionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_FALSE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_TRUE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"ssh me@second.com", terminalArgs.Commandline());

            VERIFY_IS_FALSE(child.HasNestedCommands());
        }
    }

    void SettingsTests::TestNestedInIterableCommand()
    {
        // This test checks an iterable command that includes a nested command.
        // The commands should look like:
        //
        // <Command Palette>
        //  ├─ profile0...
        //  |  ├─ Split pane, profile: profile0
        //  |  ├─ Split pane, direction: right, profile: profile0
        //  |  └─ Split pane, direction: down, profile: profile0
        //  ├─ profile1...
        //  |  ├─Split pane, profile: profile1
        //  |  ├─Split pane, direction: right, profile: profile1
        //  |  └─Split pane, direction: down, profile: profile1
        //  └─ profile2...
        //     ├─ Split pane, profile: profile2
        //     ├─ Split pane, direction: right, profile: profile2
        //     └─ Split pane, direction: down, profile: profile2

        static constexpr std::wstring_view settingsJson{ LR"(
        {
            "defaultProfile": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
            "profiles": [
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
            "actions": [
                {
                    "iterateOn": "profiles",
                    "name": "${profile.name}...",
                    "commands": [
                        { "command": { "action": "splitPane", "profile": "${profile.name}", "split": "auto" } },
                        { "command": { "action": "splitPane", "profile": "${profile.name}", "split": "right" } },
                        { "command": { "action": "splitPane", "profile": "${profile.name}", "split": "down" } }
                    ]
                }
            ]
        })" };

        CascadiaSettings settings{ settingsJson, inboxSettings };

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());
        VERIFY_ARE_EQUAL(3u, settings.ActiveProfiles().Size());

        const auto& expandedCommands{ settings.GlobalSettings().ActionMap().ExpandedCommands() };
        _logCommands(expandedCommands);

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());

        VERIFY_ARE_EQUAL(3u, expandedCommands.Size());

        const std::vector<std::wstring> profileNames{ L"profile0", L"profile1", L"profile2" };
        for (auto i = 0u; i < profileNames.size(); i++)
        {
            const auto& name{ profileNames[i] };
            winrt::hstring commandName{ profileNames[i] + L"..." };

            auto command = expandedCommands.GetAt(i);
            VERIFY_ARE_EQUAL(commandName, command.Name());

            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::Invalid, actionAndArgs.Action());

            VERIFY_IS_TRUE(command.HasNestedCommands());
            VERIFY_ARE_EQUAL(3u, command.NestedCommands().Size());
            _logCommandNames(command.NestedCommands());
            {
                const auto childCommandName = fmt::format(FMT_COMPILE(L"Split pane, profile: {}"), name);
                auto childCommand = command.NestedCommands().Lookup(childCommandName);
                VERIFY_IS_NOT_NULL(childCommand);
                auto childActionAndArgs = childCommand.ActionAndArgs();
                VERIFY_IS_NOT_NULL(childActionAndArgs);

                VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, childActionAndArgs.Action());
                const auto& realArgs = childActionAndArgs.Args().try_as<SplitPaneArgs>();
                VERIFY_IS_NOT_NULL(realArgs);
                // Verify the args have the expected value
                VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
                auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
                VERIFY_IS_NOT_NULL(terminalArgs);
                VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
                VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
                VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
                VERIFY_IS_FALSE(terminalArgs.Profile().empty());
                VERIFY_ARE_EQUAL(name, terminalArgs.Profile());

                VERIFY_IS_FALSE(childCommand.HasNestedCommands());
            }
            {
                const auto childCommandName = fmt::format(FMT_COMPILE(L"Split pane, split: down, profile: {}"), name);
                auto childCommand = command.NestedCommands().Lookup(childCommandName);
                VERIFY_IS_NOT_NULL(childCommand);
                auto childActionAndArgs = childCommand.ActionAndArgs();
                VERIFY_IS_NOT_NULL(childActionAndArgs);

                VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, childActionAndArgs.Action());
                const auto& realArgs = childActionAndArgs.Args().try_as<SplitPaneArgs>();
                VERIFY_IS_NOT_NULL(realArgs);
                // Verify the args have the expected value
                VERIFY_ARE_EQUAL(SplitDirection::Down, realArgs.SplitDirection());
                auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
                VERIFY_IS_NOT_NULL(terminalArgs);
                VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
                VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
                VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
                VERIFY_IS_FALSE(terminalArgs.Profile().empty());
                VERIFY_ARE_EQUAL(name, terminalArgs.Profile());

                VERIFY_IS_FALSE(childCommand.HasNestedCommands());
            }
            {
                const auto childCommandName = fmt::format(FMT_COMPILE(L"Split pane, split: right, profile: {}"), name);
                auto childCommand = command.NestedCommands().Lookup(childCommandName);
                VERIFY_IS_NOT_NULL(childCommand);
                auto childActionAndArgs = childCommand.ActionAndArgs();
                VERIFY_IS_NOT_NULL(childActionAndArgs);

                VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, childActionAndArgs.Action());
                const auto& realArgs = childActionAndArgs.Args().try_as<SplitPaneArgs>();
                VERIFY_IS_NOT_NULL(realArgs);
                // Verify the args have the expected value
                VERIFY_ARE_EQUAL(SplitDirection::Right, realArgs.SplitDirection());
                auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
                VERIFY_IS_NOT_NULL(terminalArgs);
                VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
                VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
                VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
                VERIFY_IS_FALSE(terminalArgs.Profile().empty());
                VERIFY_ARE_EQUAL(name, terminalArgs.Profile());

                VERIFY_IS_FALSE(childCommand.HasNestedCommands());
            }
        }
    }

    void SettingsTests::TestIterableInNestedCommand()
    {
        // This test checks a nested command that includes an iterable command.
        // The commands should look like:
        //
        // <Command Palette>
        // └─ New Tab With Profile...
        //    ├─ Profile 1
        //    ├─ Profile 2
        //    └─ Profile 3

        static constexpr std::wstring_view settingsJson{ LR"(
        {
            "defaultProfile": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
            "profiles": [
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
            "actions": [
                {
                    "name": "New Tab With Profile...",
                    "commands": [
                        {
                            "iterateOn": "profiles",
                            "command": { "action": "newTab", "profile": "${profile.name}" }
                        }
                    ]
                }
            ]
        })" };

        CascadiaSettings settings{ settingsJson, inboxSettings };

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());
        VERIFY_ARE_EQUAL(3u, settings.ActiveProfiles().Size());

        const auto& expandedCommands{ settings.GlobalSettings().ActionMap().ExpandedCommands() };
        _logCommands(expandedCommands);

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());
        VERIFY_ARE_EQUAL(1u, expandedCommands.Size());

        auto rootCommand = expandedCommands.GetAt(0);
        VERIFY_IS_NOT_NULL(rootCommand);
        VERIFY_ARE_EQUAL(L"New Tab With Profile...", rootCommand.Name());

        auto rootActionAndArgs = rootCommand.ActionAndArgs();
        VERIFY_IS_NOT_NULL(rootActionAndArgs);
        VERIFY_ARE_EQUAL(ShortcutAction::Invalid, rootActionAndArgs.Action());

        VERIFY_ARE_EQUAL(3u, rootCommand.NestedCommands().Size());

        for (auto name : std::vector<std::wstring>({ L"profile0", L"profile1", L"profile2" }))
        {
            const auto childCommandName = fmt::format(FMT_COMPILE(L"New tab, profile: {}"), name);
            auto command = rootCommand.NestedCommands().Lookup(childCommandName);
            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);

            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(name, terminalArgs.Profile());

            VERIFY_IS_FALSE(command.HasNestedCommands());
        }
    }
    void SettingsTests::TestMixedNestedAndIterableCommand()
    {
        // This test checks a nested commands that includes an iterable command
        // that includes a nested command.
        // The commands should look like:
        //
        // <Command Palette>
        // └─ New Pane...
        //    ├─ profile0...
        //    |  ├─ Split automatically
        //    |  ├─ Split right
        //    |  └─ Split down
        //    ├─ profile1...
        //    |  ├─ Split automatically
        //    |  ├─ Split right
        //    |  └─ Split down
        //    └─ profile2...
        //       ├─ Split automatically
        //       ├─ Split right
        //       └─ Split down

        static constexpr std::wstring_view settingsJson{ LR"(
        {
            "defaultProfile": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
            "profiles": [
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
            "actions": [
                {
                    "name": "New Pane...",
                    "commands": [
                        {
                            "iterateOn": "profiles",
                            "name": "${profile.name}...",
                            "commands": [
                                { "command": { "action": "splitPane", "profile": "${profile.name}", "split": "auto" } },
                                { "command": { "action": "splitPane", "profile": "${profile.name}", "split": "right" } },
                                { "command": { "action": "splitPane", "profile": "${profile.name}", "split": "down" } }
                            ]
                        }
                    ]
                }
            ]
        })" };

        CascadiaSettings settings{ settingsJson, inboxSettings };

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());
        VERIFY_ARE_EQUAL(3u, settings.ActiveProfiles().Size());

        const auto& expandedCommands{ settings.GlobalSettings().ActionMap().ExpandedCommands() };
        _logCommands(expandedCommands);

        VERIFY_ARE_EQUAL(0u, settings.Warnings().Size());
        VERIFY_ARE_EQUAL(1u, expandedCommands.Size());

        auto rootCommand = expandedCommands.GetAt(0);
        VERIFY_IS_NOT_NULL(rootCommand);
        VERIFY_ARE_EQUAL(L"New Pane...", rootCommand.Name());

        VERIFY_IS_NOT_NULL(rootCommand);
        auto rootActionAndArgs = rootCommand.ActionAndArgs();
        VERIFY_IS_NOT_NULL(rootActionAndArgs);
        VERIFY_ARE_EQUAL(ShortcutAction::Invalid, rootActionAndArgs.Action());

        VERIFY_ARE_EQUAL(3u, rootCommand.NestedCommands().Size());

        for (auto name : std::vector<std::wstring>({ L"profile0", L"profile1", L"profile2" }))
        {
            winrt::hstring commandName{ name + L"..." };
            auto command = rootCommand.NestedCommands().Lookup(commandName);
            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::Invalid, actionAndArgs.Action());

            VERIFY_IS_TRUE(command.HasNestedCommands());
            VERIFY_ARE_EQUAL(3u, command.NestedCommands().Size());

            _logCommandNames(command.NestedCommands());
            {
                const auto childCommandName = fmt::format(FMT_COMPILE(L"Split pane, profile: {}"), name);
                auto childCommand = command.NestedCommands().Lookup(childCommandName);
                VERIFY_IS_NOT_NULL(childCommand);
                auto childActionAndArgs = childCommand.ActionAndArgs();
                VERIFY_IS_NOT_NULL(childActionAndArgs);

                VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, childActionAndArgs.Action());
                const auto& realArgs = childActionAndArgs.Args().try_as<SplitPaneArgs>();
                VERIFY_IS_NOT_NULL(realArgs);
                // Verify the args have the expected value
                VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
                auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
                VERIFY_IS_NOT_NULL(terminalArgs);
                VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
                VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
                VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
                VERIFY_IS_FALSE(terminalArgs.Profile().empty());
                VERIFY_ARE_EQUAL(name, terminalArgs.Profile());

                VERIFY_IS_FALSE(childCommand.HasNestedCommands());
            }
            {
                const auto childCommandName = fmt::format(FMT_COMPILE(L"Split pane, split: down, profile: {}"), name);
                auto childCommand = command.NestedCommands().Lookup(childCommandName);
                VERIFY_IS_NOT_NULL(childCommand);
                auto childActionAndArgs = childCommand.ActionAndArgs();
                VERIFY_IS_NOT_NULL(childActionAndArgs);

                VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, childActionAndArgs.Action());
                const auto& realArgs = childActionAndArgs.Args().try_as<SplitPaneArgs>();
                VERIFY_IS_NOT_NULL(realArgs);
                // Verify the args have the expected value
                VERIFY_ARE_EQUAL(SplitDirection::Down, realArgs.SplitDirection());
                auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
                VERIFY_IS_NOT_NULL(terminalArgs);
                VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
                VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
                VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
                VERIFY_IS_FALSE(terminalArgs.Profile().empty());
                VERIFY_ARE_EQUAL(name, terminalArgs.Profile());

                VERIFY_IS_FALSE(childCommand.HasNestedCommands());
            }
            {
                const auto childCommandName = fmt::format(FMT_COMPILE(L"Split pane, split: right, profile: {}"), name);
                auto childCommand = command.NestedCommands().Lookup(childCommandName);
                VERIFY_IS_NOT_NULL(childCommand);
                auto childActionAndArgs = childCommand.ActionAndArgs();
                VERIFY_IS_NOT_NULL(childActionAndArgs);

                VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, childActionAndArgs.Action());
                const auto& realArgs = childActionAndArgs.Args().try_as<SplitPaneArgs>();
                VERIFY_IS_NOT_NULL(realArgs);
                // Verify the args have the expected value
                VERIFY_ARE_EQUAL(SplitDirection::Right, realArgs.SplitDirection());
                auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
                VERIFY_IS_NOT_NULL(terminalArgs);
                VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
                VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
                VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
                VERIFY_IS_FALSE(terminalArgs.Profile().empty());
                VERIFY_ARE_EQUAL(name, terminalArgs.Profile());

                VERIFY_IS_FALSE(childCommand.HasNestedCommands());
            }
        }
    }

    void SettingsTests::TestIterableColorSchemeCommands()
    {
        // For this test, put an iterable command with a given `name`,
        // containing a ${profile.name} to replace. When we expand it, it should
        // have created one command for each profile.

        static constexpr std::wstring_view settingsJson{ LR"(
        {
            "defaultProfile": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
            "profiles": [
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
            "schemes": [
                {
                    "name": "Campbell",
                    "foreground": "#CCCCCC",
                    "background": "#0C0C0C",
                    "cursorColor": "#FFFFFF",
                    "black": "#0C0C0C",
                    "red": "#C50F1F",
                    "green": "#13A10E",
                    "yellow": "#C19C00",
                    "blue": "#0037DA",
                    "purple": "#881798",
                    "cyan": "#3A96DD",
                    "white": "#CCCCCC",
                    "brightBlack": "#767676",
                    "brightRed": "#E74856",
                    "brightGreen": "#16C60C",
                    "brightYellow": "#F9F1A5",
                    "brightBlue": "#3B78FF",
                    "brightPurple": "#B4009E",
                    "brightCyan": "#61D6D6",
                    "brightWhite": "#F2F2F2"
                },
                {
                    "name": "Campbell PowerShell",
                    "foreground": "#CCCCCC",
                    "background": "#012456",
                    "cursorColor": "#FFFFFF",
                    "black": "#0C0C0C",
                    "red": "#C50F1F",
                    "green": "#13A10E",
                    "yellow": "#C19C00",
                    "blue": "#0037DA",
                    "purple": "#881798",
                    "cyan": "#3A96DD",
                    "white": "#CCCCCC",
                    "brightBlack": "#767676",
                    "brightRed": "#E74856",
                    "brightGreen": "#16C60C",
                    "brightYellow": "#F9F1A5",
                    "brightBlue": "#3B78FF",
                    "brightPurple": "#B4009E",
                    "brightCyan": "#61D6D6",
                    "brightWhite": "#F2F2F2"
                },
                {
                    "name": "Vintage",
                    "foreground": "#C0C0C0",
                    "background": "#000000",
                    "cursorColor": "#FFFFFF",
                    "black": "#000000",
                    "red": "#800000",
                    "green": "#008000",
                    "yellow": "#808000",
                    "blue": "#000080",
                    "purple": "#800080",
                    "cyan": "#008080",
                    "white": "#C0C0C0",
                    "brightBlack": "#808080",
                    "brightRed": "#FF0000",
                    "brightGreen": "#00FF00",
                    "brightYellow": "#FFFF00",
                    "brightBlue": "#0000FF",
                    "brightPurple": "#FF00FF",
                    "brightCyan": "#00FFFF",
                    "brightWhite": "#FFFFFF"
                }
            ],
            "actions": [
                {
                    "name": "iterable command ${scheme.name}",
                    "iterateOn": "schemes",
                    "command": { "action": "splitPane", "profile": "${scheme.name}" }
                },
            ]
        })" };

        CascadiaSettings settings{ settingsJson, {} };

        VERIFY_ARE_EQUAL(3u, settings.ActiveProfiles().Size());

        auto nameMap{ settings.ActionMap().NameMap() };
        VERIFY_ARE_EQUAL(1u, nameMap.Size());

        {
            auto command = nameMap.TryLookup(L"iterable command ${scheme.name}");
            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"${scheme.name}", terminalArgs.Profile());
        }

        const auto& expandedCommands{ settings.GlobalSettings().ActionMap().ExpandedCommands() };
        _logCommands(expandedCommands);

        VERIFY_ARE_EQUAL(3u, expandedCommands.Size());

        // Yes, this test is testing splitPane with profiles named after each
        // color scheme. These would obviously not work in real life, they're
        // just easy tests to write.

        {
            auto command = expandedCommands.GetAt(0);
            VERIFY_ARE_EQUAL(L"iterable command Campbell", command.Name());

            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"Campbell", terminalArgs.Profile());
        }

        {
            auto command = expandedCommands.GetAt(1);
            VERIFY_ARE_EQUAL(L"iterable command Campbell PowerShell", command.Name());

            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"Campbell PowerShell", terminalArgs.Profile());
        }

        {
            auto command = expandedCommands.GetAt(2);
            VERIFY_ARE_EQUAL(L"iterable command Vintage", command.Name());

            VERIFY_IS_NOT_NULL(command);
            auto actionAndArgs = command.ActionAndArgs();
            VERIFY_IS_NOT_NULL(actionAndArgs);
            VERIFY_ARE_EQUAL(ShortcutAction::SplitPane, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<SplitPaneArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            VERIFY_ARE_EQUAL(SplitDirection::Automatic, realArgs.SplitDirection());
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"Vintage", terminalArgs.Profile());
        }
    }

    void SettingsTests::TestElevateArg()
    {
        static constexpr std::wstring_view settingsJson{ LR"(
        {
            "defaultProfile": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
            "profiles": [
                {
                    "name": "profile0",
                    "guid": "{6239a42c-0000-49a3-80bd-e8fdd045185c}",
                    "commandline": "cmd.exe"
                },
                {
                    "name": "profile1",
                    "guid": "{6239a42c-1111-49a3-80bd-e8fdd045185c}",
                    "elevate": true,
                    "commandline": "pwsh.exe"
                },
                {
                    "name": "profile2",
                    "guid": "{6239a42c-2222-49a3-80bd-e8fdd045185c}",
                    "elevate": false,
                    "commandline": "wsl.exe"
                }
            ],
            "keybindings": [
                { "keys": ["ctrl+a"], "command": { "action": "newTab", "profile": "profile0" } },
                { "keys": ["ctrl+b"], "command": { "action": "newTab", "profile": "profile1" } },
                { "keys": ["ctrl+c"], "command": { "action": "newTab", "profile": "profile2" } },

                { "keys": ["ctrl+d"], "command": { "action": "newTab", "profile": "profile0", "elevate": false } },
                { "keys": ["ctrl+e"], "command": { "action": "newTab", "profile": "profile1", "elevate": false } },
                { "keys": ["ctrl+f"], "command": { "action": "newTab", "profile": "profile2", "elevate": false } },

                { "keys": ["ctrl+g"], "command": { "action": "newTab", "profile": "profile0", "elevate": true } },
                { "keys": ["ctrl+h"], "command": { "action": "newTab", "profile": "profile1", "elevate": true } },
                { "keys": ["ctrl+i"], "command": { "action": "newTab", "profile": "profile2", "elevate": true } },
            ]
        })" };

        const winrt::guid guid0{ ::Microsoft::Console::Utils::GuidFromString(L"{6239a42c-0000-49a3-80bd-e8fdd045185c}") };
        const winrt::guid guid1{ ::Microsoft::Console::Utils::GuidFromString(L"{6239a42c-1111-49a3-80bd-e8fdd045185c}") };
        const winrt::guid guid2{ ::Microsoft::Console::Utils::GuidFromString(L"{6239a42c-2222-49a3-80bd-e8fdd045185c}") };

        CascadiaSettings settings{ settingsJson, {} };

        auto keymap = settings.GlobalSettings().ActionMap();
        VERIFY_ARE_EQUAL(3u, settings.ActiveProfiles().Size());

        const auto profile2Guid = settings.ActiveProfiles().GetAt(2).Guid();
        VERIFY_ARE_NOT_EQUAL(winrt::guid{}, profile2Guid);

        VERIFY_ARE_EQUAL(9u, keymap.KeyBindings().Size());

        {
            Log::Comment(L"profile.elevate=omitted, action.elevate=nullopt: don't auto elevate");

            KeyChord kc{ true, false, false, false, static_cast<int32_t>('A'), 0 };
            auto actionAndArgs = TestUtils::GetActionAndArgs(keymap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile0", terminalArgs.Profile());
            VERIFY_IS_NULL(terminalArgs.Elevate());

            const auto termSettingsResult = TerminalSettings::CreateWithNewTerminalArgs(settings, terminalArgs);
            const auto termSettings = termSettingsResult.DefaultSettings();
            VERIFY_ARE_EQUAL(L"cmd.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(false, termSettings->Elevate());
        }
        {
            Log::Comment(L"profile.elevate=true, action.elevate=nullopt: DO auto elevate");

            KeyChord kc{ true, false, false, false, static_cast<int32_t>('B'), 0 };
            auto actionAndArgs = TestUtils::GetActionAndArgs(keymap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile1", terminalArgs.Profile());
            VERIFY_IS_NULL(terminalArgs.Elevate());

            const auto termSettingsResult = TerminalSettings::CreateWithNewTerminalArgs(settings, terminalArgs);
            const auto termSettings = termSettingsResult.DefaultSettings();
            VERIFY_ARE_EQUAL(L"pwsh.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(true, termSettings->Elevate());
        }
        {
            Log::Comment(L"profile.elevate=false, action.elevate=nullopt: don't auto elevate");

            KeyChord kc{ true, false, false, false, static_cast<int32_t>('C'), 0 };
            auto actionAndArgs = TestUtils::GetActionAndArgs(keymap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile2", terminalArgs.Profile());
            VERIFY_IS_NULL(terminalArgs.Elevate());

            const auto termSettingsResult = TerminalSettings::CreateWithNewTerminalArgs(settings, terminalArgs);
            const auto termSettings = termSettingsResult.DefaultSettings();
            VERIFY_ARE_EQUAL(L"wsl.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(false, termSettings->Elevate());
        }

        {
            Log::Comment(L"profile.elevate=omitted, action.elevate=false: don't auto elevate");

            KeyChord kc{ true, false, false, false, static_cast<int32_t>('D'), 0 };
            auto actionAndArgs = TestUtils::GetActionAndArgs(keymap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile0", terminalArgs.Profile());
            VERIFY_IS_NOT_NULL(terminalArgs.Elevate());
            VERIFY_IS_FALSE(terminalArgs.Elevate().Value());

            const auto termSettingsResult = TerminalSettings::CreateWithNewTerminalArgs(settings, terminalArgs);
            const auto termSettings = termSettingsResult.DefaultSettings();
            VERIFY_ARE_EQUAL(L"cmd.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(false, termSettings->Elevate());
        }
        {
            Log::Comment(L"profile.elevate=true, action.elevate=false: don't auto elevate");

            KeyChord kc{ true, false, false, false, static_cast<int32_t>('E'), 0 };
            auto actionAndArgs = TestUtils::GetActionAndArgs(keymap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile1", terminalArgs.Profile());
            VERIFY_IS_NOT_NULL(terminalArgs.Elevate());
            VERIFY_IS_FALSE(terminalArgs.Elevate().Value());

            const auto termSettingsResult = TerminalSettings::CreateWithNewTerminalArgs(settings, terminalArgs);
            const auto termSettings = termSettingsResult.DefaultSettings();
            VERIFY_ARE_EQUAL(L"pwsh.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(false, termSettings->Elevate());
        }
        {
            Log::Comment(L"profile.elevate=false, action.elevate=false: don't auto elevate");

            KeyChord kc{ true, false, false, false, static_cast<int32_t>('F'), 0 };
            auto actionAndArgs = TestUtils::GetActionAndArgs(keymap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile2", terminalArgs.Profile());
            VERIFY_IS_NOT_NULL(terminalArgs.Elevate());
            VERIFY_IS_FALSE(terminalArgs.Elevate().Value());

            const auto termSettingsResult = TerminalSettings::CreateWithNewTerminalArgs(settings, terminalArgs);
            const auto termSettings = termSettingsResult.DefaultSettings();
            VERIFY_ARE_EQUAL(L"wsl.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(false, termSettings->Elevate());
        }

        {
            Log::Comment(L"profile.elevate=omitted, action.elevate=true: DO auto elevate");

            KeyChord kc{ true, false, false, false, static_cast<int32_t>('G'), 0 };
            auto actionAndArgs = TestUtils::GetActionAndArgs(keymap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile0", terminalArgs.Profile());
            VERIFY_IS_NOT_NULL(terminalArgs.Elevate());
            VERIFY_IS_TRUE(terminalArgs.Elevate().Value());

            const auto termSettingsResult = TerminalSettings::CreateWithNewTerminalArgs(settings, terminalArgs);
            const auto termSettings = termSettingsResult.DefaultSettings();
            VERIFY_ARE_EQUAL(L"cmd.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(true, termSettings->Elevate());
        }
        {
            Log::Comment(L"profile.elevate=true, action.elevate=true: DO auto elevate");
            KeyChord kc{ true, false, false, false, static_cast<int32_t>('H'), 0 };
            auto actionAndArgs = TestUtils::GetActionAndArgs(keymap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile1", terminalArgs.Profile());
            VERIFY_IS_NOT_NULL(terminalArgs.Elevate());
            VERIFY_IS_TRUE(terminalArgs.Elevate().Value());

            const auto termSettingsResult = TerminalSettings::CreateWithNewTerminalArgs(settings, terminalArgs);
            const auto termSettings = termSettingsResult.DefaultSettings();
            VERIFY_ARE_EQUAL(L"pwsh.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(true, termSettings->Elevate());
        }
        {
            Log::Comment(L"profile.elevate=false, action.elevate=true: DO auto elevate");

            KeyChord kc{ true, false, false, false, static_cast<int32_t>('I'), 0 };
            auto actionAndArgs = TestUtils::GetActionAndArgs(keymap, kc);
            VERIFY_ARE_EQUAL(ShortcutAction::NewTab, actionAndArgs.Action());
            const auto& realArgs = actionAndArgs.Args().try_as<NewTabArgs>();
            VERIFY_IS_NOT_NULL(realArgs);
            // Verify the args have the expected value
            auto terminalArgs{ realArgs.ContentArgs().try_as<NewTerminalArgs>() };
            VERIFY_IS_NOT_NULL(terminalArgs);
            VERIFY_IS_TRUE(terminalArgs.Commandline().empty());
            VERIFY_IS_TRUE(terminalArgs.StartingDirectory().empty());
            VERIFY_IS_TRUE(terminalArgs.TabTitle().empty());
            VERIFY_IS_FALSE(terminalArgs.Profile().empty());
            VERIFY_ARE_EQUAL(L"profile2", terminalArgs.Profile());
            VERIFY_IS_NOT_NULL(terminalArgs.Elevate());
            VERIFY_IS_TRUE(terminalArgs.Elevate().Value());

            const auto termSettingsResult = TerminalSettings::CreateWithNewTerminalArgs(settings, terminalArgs);
            const auto termSettings = termSettingsResult.DefaultSettings();
            VERIFY_ARE_EQUAL(L"wsl.exe", termSettings->Commandline());
            VERIFY_ARE_EQUAL(true, termSettings->Elevate());
        }
    }

    void SettingsTests::TestAgentSettingsChangeClassification()
    {
        using Page = winrt::TerminalApp::implementation::TerminalPage;
        using ChangeKind = Page::AgentSettingsChangeKind;

        const Page::AgentSettingsSnapshot native{
            L"copilot", L"", L"gpt-5.4", std::nullopt, {}
        };
        VERIFY_ARE_EQUAL(ChangeKind::None, Page::_ClassifyAgentSettingsChange(native, native));

        auto nativeHotUpdate = native;
        nativeHotUpdate.acpModel = L"gpt-5.5";
        VERIFY_ARE_EQUAL(
            ChangeKind::ModelHotUpdate,
            Page::_ClassifyAgentSettingsChange(native, nativeHotUpdate));

        auto restricted = native;
        restricted.allowedAgentIds = { L"copilot" };
        auto expanded = restricted;
        expanded.allowedAgentIds.push_back(L"claude");
        VERIFY_ARE_EQUAL(ChangeKind::RecreatePane, Page::_ClassifyAgentSettingsChange(restricted, expanded));
        VERIFY_ARE_EQUAL(ChangeKind::RecreatePane, Page::_ClassifyAgentSettingsChange(expanded, restricted));
        VERIFY_ARE_NOT_EQUAL(Page::_AgentSettingsRequestIdentity(restricted), Page::_AgentSettingsRequestIdentity(expanded));
        auto customBlocked = expanded;
        customBlocked.customAgentsAllowed = false;
        VERIFY_ARE_EQUAL(ChangeKind::RecreatePane, Page::_ClassifyAgentSettingsChange(expanded, customBlocked));
        VERIFY_ARE_NOT_EQUAL(Page::_AgentSettingsRequestIdentity(expanded), Page::_AgentSettingsRequestIdentity(customBlocked));
        nativeHotUpdate.allowedAgentIds = { L"copilot" };
        VERIFY_ARE_EQUAL(ChangeKind::RecreatePane, Page::_ClassifyAgentSettingsChange(native, nativeHotUpdate));

        auto nativeReset = native;
        nativeReset.acpModel.clear();
        VERIFY_ARE_EQUAL(
            ChangeKind::AgentRebind,
            Page::_ClassifyAgentSettingsChange(native, nativeReset));

        auto builtInAgentChange = native;
        builtInAgentChange.acpAgent = L"codex";
        VERIFY_ARE_EQUAL(
            ChangeKind::AgentRebind,
            Page::_ClassifyAgentSettingsChange(native, builtInAgentChange));

        auto gemini = native;
        gemini.acpAgent = L"gemini";
        auto geminiModelChange = gemini;
        geminiModelChange.acpModel = L"gemini-2.5-pro";
        VERIFY_ARE_EQUAL(
            ChangeKind::AgentRebind,
            Page::_ClassifyAgentSettingsChange(gemini, geminiModelChange));

        auto byok = native;
        byok.acpModel.clear();
        byok.customModelLaunch =
            ::Microsoft::Terminal::CustomModels::MakeLaunchConfiguration(
                L"custom:provider:model-a",
                L"https://example.invalid/v1",
                L"model-a",
                L"credential-a",
                true);
        auto changedByok = byok;
        changedByok.customModelLaunch->modelId = L"model-b";
        VERIFY_ARE_EQUAL(
            ChangeKind::AgentRebind,
            Page::_ClassifyAgentSettingsChange(byok, changedByok));

        auto changedByokEndpoint = byok;
        changedByokEndpoint.customModelLaunch->endpoint = L"https://new.example.invalid/v1";
        VERIFY_ARE_EQUAL(
            ChangeKind::AgentRebind,
            Page::_ClassifyAgentSettingsChange(byok, changedByokEndpoint));

        auto changedByokCredential = byok;
        changedByokCredential.customModelLaunch->credentialId = L"credential-b";
        VERIFY_ARE_EQUAL(
            ChangeKind::AgentRebind,
            Page::_ClassifyAgentSettingsChange(byok, changedByokCredential));

        VERIFY_ARE_EQUAL(
            ChangeKind::AgentRebind,
            Page::_ClassifyAgentSettingsChange(native, byok));
        VERIFY_ARE_EQUAL(
            ChangeKind::AgentRebind,
            Page::_ClassifyAgentSettingsChange(byok, native));

        auto customCommand = native;
        customCommand.acpAgent = L"custom:local";
        customCommand.acpCustomCommand = L"agent.exe --acp";
        VERIFY_ARE_EQUAL(
            ChangeKind::RecreatePane,
            Page::_ClassifyAgentSettingsChange(native, customCommand));

        auto customModelChange = customCommand;
        customModelChange.acpAgent = L"custom:test";
        customModelChange.acpModel = L"model-a";
        auto changedCustomModel = customModelChange;
        changedCustomModel.acpModel = L"model-b";
        VERIFY_ARE_EQUAL(
            ChangeKind::RecreatePane,
            Page::_ClassifyAgentSettingsChange(customModelChange, changedCustomModel));
    }

    void SettingsTests::TestAgentHooksReconciliationClassification()
    {
        using Page = winrt::TerminalApp::implementation::TerminalPage;
        using Scope = Page::AgentHooksReconciliationScope;

        const Page::AgentSettingsSnapshot enabled{
            L"copilot", L"", L"", std::nullopt, {}, true
        };
        VERIFY_ARE_EQUAL(
            Scope::None,
            Page::_ClassifyAgentHooksReconciliation(enabled, enabled));

        auto turnedOff = enabled;
        turnedOff.agentSessionManagementEnabled = false;
        VERIFY_ARE_EQUAL(
            Scope::None,
            Page::_ClassifyAgentHooksReconciliation(enabled, turnedOff));
        VERIFY_ARE_EQUAL(
            Scope::All,
            Page::_ClassifyAgentHooksReconciliation(turnedOff, enabled));

        auto switchedAgent = enabled;
        switchedAgent.acpAgent = L"claude";
        VERIFY_ARE_EQUAL(
            Scope::SelectedAgent,
            Page::_ClassifyAgentHooksReconciliation(enabled, switchedAgent));

        auto switchedCustomAgent = enabled;
        switchedCustomAgent.acpAgent = L"custom:local";
        VERIFY_ARE_EQUAL(
            Scope::None,
            Page::_ClassifyAgentHooksReconciliation(enabled, switchedCustomAgent));

        auto switchedWhileDisabled = turnedOff;
        switchedWhileDisabled.acpAgent = L"claude";
        VERIFY_ARE_EQUAL(
            Scope::None,
            Page::_ClassifyAgentHooksReconciliation(turnedOff, switchedWhileDisabled));
    }

    void SettingsTests::TestSessionsHookRestoreRequiresCommittedOffToOn()
    {
        using namespace ::Microsoft::Terminal::AgentHooksRestore;
        const auto off = ReadCommittedSessionsSetting(R"({ /* settings */ "agentSessionManagementEnabled": false })");
        const auto on = ReadCommittedSessionsSetting(R"({ "agentSessionManagementEnabled": true })");
        const auto absent = ReadCommittedSessionsSetting("{}");
        VERIFY_IS_TRUE(ShouldRestoreAfterSave(off, true, true, true));
        VERIFY_IS_FALSE(ShouldRestoreAfterSave(off, true, false, true));
        VERIFY_IS_FALSE(ShouldRestoreAfterSave(off, true, true, false));
        VERIFY_IS_FALSE(ShouldRestoreAfterSave(off, false, true, true));
        VERIFY_IS_FALSE(ShouldRestoreAfterSave(on, true, true, true));
        VERIFY_IS_FALSE(ShouldRestoreAfterSave(absent, true, true, true));
    }

    void SettingsTests::TestSessionsHookRestoreOnlyNamesVerifiedChanges()
    {
        using namespace ::Microsoft::Terminal::AgentHooksRestore;
        const auto result = ParseRestoreReport(R"({
            "schema_version": 1,
            "clis": [
                {"name": "claude", "outcome": "re_enabled"},
                {"name": "copilot", "outcome": "unverified"},
                {"name": "gemini", "outcome": "unchanged"},
                {"name": "antigravity", "outcome": "blocked"}
            ]
        })");
        VERIFY_IS_TRUE(result.has_value());
        VERIFY_ARE_EQUAL(size_t{ 1 }, result->reEnabled.size());
        VERIFY_ARE_EQUAL(std::string{ "claude" }, result->reEnabled.front());
        VERIFY_ARE_EQUAL(size_t{ 2 }, result->notRestored.size());
        VERIFY_IS_FALSE(ParseRestoreReport(R"({"schema_version":1,"clis":[{"name":"claude","outcome":"installed"}]})").has_value());
    }

    void SettingsTests::TestSessionsHookRestoreReportRespectsCancellationAndSaveRetry()
    {
        using namespace ::Microsoft::Terminal::AgentHooksRestore;
        const wil::unique_handle cancellation{ CreateEventW(nullptr, TRUE, FALSE, nullptr) };
        VERIFY_IS_NOT_NULL(cancellation.get());

        VERIFY_IS_TRUE(CanShowRestoreReport(cancellation.get(), false, false));
        VERIFY_IS_FALSE(CanShowRestoreReport(cancellation.get(), false, true));

        VERIFY_IS_TRUE(!!SetEvent(cancellation.get()));
        // A different window signals the event without changing the local flag.
        VERIFY_IS_FALSE(CanShowRestoreReport(cancellation.get(), false, false));
    }

    void SettingsTests::TestSessionsHookMaintenanceWaitsForPublishedRestore()
    {
        using namespace ::Microsoft::Terminal::AgentHooksRestore;
        GUID id{};
        VERIFY_SUCCEEDED(CoCreateGuid(&id));
        const std::wstring name = L"Local\\Terminal.Settings.Tests." + std::wstring{ winrt::to_hstring(winrt::guid{ id }) };
        const wil::unique_handle completed{ CreateEventW(nullptr, TRUE, FALSE, name.c_str()) };
        VERIFY_IS_NOT_NULL(completed.get());

        VERIFY_IS_TRUE(WaitForPendingRestore(name, 1000));
        wil::unique_handle registration;
        VERIFY_IS_TRUE(PublishPendingRestore(name, name, &registration));
        VERIFY_IS_FALSE(WaitForPendingRestore(name, 20));
        VERIFY_IS_TRUE(!!SetEvent(completed.get()));
        VERIFY_IS_TRUE(WaitForPendingRestore(name, 1000));
    }

    void SettingsTests::TestSessionsHookMaintenanceWaitsForReplacementRestore()
    {
        using namespace ::Microsoft::Terminal::AgentHooksRestore;
        GUID id{};
        VERIFY_SUCCEEDED(CoCreateGuid(&id));
        const std::wstring name = L"Local\\Terminal.Settings.Tests." + std::wstring{ winrt::to_hstring(winrt::guid{ id }) };
        const auto replacementName = name + L".replacement";
        const wil::unique_handle original{ CreateEventW(nullptr, TRUE, FALSE, name.c_str()) };
        const wil::unique_handle replacement{ CreateEventW(nullptr, TRUE, FALSE, replacementName.c_str()) };
        VERIFY_IS_NOT_NULL(original.get());
        VERIFY_IS_NOT_NULL(replacement.get());
        wil::unique_handle originalRegistration;
        wil::unique_handle replacementRegistration;
        VERIFY_IS_TRUE(PublishPendingRestore(name, name, originalRegistration.put()));

        int waits = 0;
        const auto wait = [&](HANDLE event, DWORD) {
            if (++waits == 1)
            {
                const wil::unique_handle mutex{ CreateMutexW(nullptr, FALSE, SettingsCommitMutexName) };
                const auto acquired = WaitForSingleObject(mutex.get(), 1000);
                VERIFY_IS_TRUE(acquired == WAIT_OBJECT_0 || acquired == WAIT_ABANDONED);
                const auto unlock = wil::scope_exit([&]() noexcept { ReleaseMutex(mutex.get()); });
                VERIFY_IS_TRUE(PublishPendingRestore(name, replacementName, replacementRegistration.put()));
                VERIFY_ARE_EQUAL(DWORD{ WAIT_OBJECT_0 }, WaitForSingleObject(event, 0));
            }
            return WaitForSingleObject(event, 0);
        };
        VERIFY_IS_FALSE(WaitForPendingRestore(name, 2000, wait));
        VERIFY_ARE_EQUAL(2, waits);
        VERIFY_IS_TRUE(!!SetEvent(replacement.get()));
        VERIFY_IS_TRUE(WaitForPendingRestore(name, 1000));
    }

    void SettingsTests::TestHostAgentSnapshotParsing()
    {
        using namespace ::Microsoft::Terminal::AgentAvailability;

        constexpr std::string_view payload = R"({
            "agents": [
                { "id": "copilot", "display_name": "GitHub Copilot" }
            ],
            "availability": [
                {
                    "id": "copilot",
                    "display_name": "GitHub Copilot",
                    "native_cli_found": true,
                    "launch_ready": true,
                    "requires_npx": false
                },
                {
                    "id": "claude",
                    "display_name": "Claude",
                    "native_cli_found": true,
                    "launch_ready": false,
                    "requires_npx": true
                },
                {
                    "id": "codex",
                    "display_name": "Codex",
                    "native_cli_found": false,
                    "launch_ready": false,
                    "requires_npx": true
                },
                {
                    "id": "gemini",
                    "display_name": "Gemini",
                    "native_cli_found": false,
                    "launch_ready": false,
                    "requires_npx": false
                },
                {
                    "id": "opencode",
                    "display_name": "OpenCode",
                    "native_cli_found": false,
                    "launch_ready": false,
                    "requires_npx": false
                },
                {
                    "id": "antigravity",
                    "display_name": "Google Antigravity",
                    "native_cli_found": false,
                    "launch_ready": false,
                    "requires_npx": false
                }
            ],
            "npx_found": false
        })";

        const auto snapshot = ParseHostAgentSnapshot(payload);
        VERIFY_IS_TRUE(snapshot.has_value());
        VERIFY_IS_FALSE(snapshot->npxFound);
        VERIFY_ARE_EQUAL(
            ::Microsoft::Terminal::Settings::Model::AgentRegistry::BuiltinAcpAgents.size(),
            snapshot->availability.size());

        const auto copilot = snapshot->availability.find(L"copilot");
        VERIFY_IS_TRUE(copilot != snapshot->availability.end());
        VERIFY_IS_TRUE(copilot->second.nativeCliFound);
        VERIFY_IS_TRUE(copilot->second.launchReady);
        VERIFY_IS_FALSE(copilot->second.requiresNpx);

        const auto claude = snapshot->availability.find(L"claude");
        VERIFY_IS_TRUE(claude != snapshot->availability.end());
        VERIFY_IS_TRUE(claude->second.nativeCliFound);
        VERIFY_IS_FALSE(claude->second.launchReady);
        VERIFY_IS_TRUE(claude->second.requiresNpx);

        const auto strictIds = ParseHostAgentIds(payload);
        VERIFY_ARE_EQUAL(static_cast<size_t>(1), strictIds.size());
        VERIFY_IS_TRUE(strictIds.contains(L"copilot"));
    }

    void SettingsTests::TestHostAgentSnapshotRejectsInvalidPayload()
    {
        using namespace ::Microsoft::Terminal::AgentAvailability;

        VERIFY_IS_FALSE(ParseHostAgentSnapshot("{}").has_value());
        VERIFY_IS_FALSE(ParseHostAgentSnapshot(R"({
            "availability": [{
                "id": "copilot",
                "native_cli_found": true,
                "launch_ready": true,
                "requires_npx": false
            }],
            "npx_found": false
        })")
                            .has_value());
        VERIFY_IS_FALSE(ParseHostAgentSnapshot(R"({
            "availability": [
                { "id": "copilot", "native_cli_found": true, "launch_ready": true, "requires_npx": false },
                { "id": "copilot", "native_cli_found": true, "launch_ready": true, "requires_npx": false },
                { "id": "claude", "native_cli_found": true, "launch_ready": false, "requires_npx": true },
                { "id": "codex", "native_cli_found": false, "launch_ready": false, "requires_npx": true },
                { "id": "gemini", "native_cli_found": false, "launch_ready": false, "requires_npx": false },
                { "id": "opencode", "native_cli_found": false, "launch_ready": false, "requires_npx": false },
                { "id": "antigravity", "native_cli_found": false, "launch_ready": false, "requires_npx": false }
            ],
            "npx_found": false
        })")
                            .has_value());
        VERIFY_IS_FALSE(ParseHostAgentSnapshot(R"({
            "availability": [
                { "id": "copilot", "native_cli_found": false, "launch_ready": true, "requires_npx": false },
                { "id": "claude", "native_cli_found": true, "launch_ready": false, "requires_npx": true },
                { "id": "codex", "native_cli_found": false, "launch_ready": false, "requires_npx": true },
                { "id": "gemini", "native_cli_found": false, "launch_ready": false, "requires_npx": false },
                { "id": "opencode", "native_cli_found": false, "launch_ready": false, "requires_npx": false },
                { "id": "antigravity", "native_cli_found": false, "launch_ready": false, "requires_npx": false }
            ],
            "npx_found": false
        })")
                            .has_value());
    }

    void SettingsTests::TestFreAgentCandidatesFromKnownSnapshot()
    {
        using namespace ::Microsoft::Terminal::AgentAvailability;
        namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;

        HostAgentSnapshot snapshot;
        snapshot.availability.emplace(L"copilot", HostAgentAvailability{ false, false, false });
        snapshot.availability.emplace(L"claude", HostAgentAvailability{ true, false, true });
        snapshot.availability.emplace(L"codex", HostAgentAvailability{ false, false, true });
        snapshot.availability.emplace(L"gemini", HostAgentAvailability{ true, true, false });
        snapshot.availability.emplace(L"opencode", HostAgentAvailability{ false, false, false });

        const std::vector<Reg::BuiltinAgent> allowed{ Reg::BuiltinAcpAgents.begin(), Reg::BuiltinAcpAgents.end() };
        const auto candidates = BuildFreAgentCandidates(allowed, snapshot, L"codex", L"codex");

        VERIFY_ARE_EQUAL(static_cast<size_t>(3), candidates.size());
        VERIFY_IS_TRUE(Reg::AgentIdEquals(candidates[0].id, L"copilot"));
        VERIFY_IS_TRUE(Reg::AgentIdEquals(candidates[1].id, L"claude"));
        VERIFY_IS_TRUE(Reg::AgentIdEquals(candidates[2].id, L"gemini"));
    }

    void SettingsTests::TestFreAgentCandidatesFromUnknownProbe()
    {
        using namespace ::Microsoft::Terminal::AgentAvailability;
        namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;

        const std::vector<Reg::BuiltinAgent> allowed{ Reg::BuiltinAcpAgents.begin(), Reg::BuiltinAcpAgents.end() };
        const auto preferred = BuildFreAgentCandidates(allowed, std::nullopt, L"CoDeX", L"claude");
        VERIFY_ARE_EQUAL(static_cast<size_t>(3), preferred.size());
        VERIFY_IS_TRUE(Reg::AgentIdEquals(preferred[0].id, L"codex"));
        VERIFY_IS_TRUE(Reg::AgentIdEquals(preferred[1].id, L"claude"));
        VERIFY_IS_TRUE(Reg::AgentIdEquals(preferred[2].id, L"copilot"));

        const std::vector<Reg::BuiltinAgent> geminiOnly{ Reg::BuiltinAcpAgents[3] };
        const auto policyFallback = BuildFreAgentCandidates(geminiOnly, std::nullopt, L"codex", L"custom:local");
        VERIFY_ARE_EQUAL(static_cast<size_t>(1), policyFallback.size());
        VERIFY_IS_TRUE(Reg::AgentIdEquals(policyFallback[0].id, L"gemini"));

        const std::vector<Reg::BuiltinAgent> none;
        VERIFY_IS_TRUE(BuildFreAgentCandidates(none, std::nullopt, L"copilot", L"copilot").empty());
    }

    void SettingsTests::TestFreAgentSelectionDecision()
    {
        using namespace ::Microsoft::Terminal::AgentAvailability;
        namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;

        const std::vector<Reg::BuiltinAgent> allowed{ Reg::BuiltinAcpAgents.begin(), Reg::BuiltinAcpAgents.end() };

        const auto untouchedBuiltin = DecideFreAgentSelection(allowed, L"claude", L"CLAUDE", false);
        VERIFY_IS_FALSE(untouchedBuiltin.persistSelection);
        VERIFY_ARE_EQUAL(std::wstring{ L"claude" }, untouchedBuiltin.setupAgentId);

        const auto untouchedCustomFallback = DecideFreAgentSelection(allowed, L"copilot", L"custom:local", false);
        VERIFY_IS_FALSE(untouchedCustomFallback.persistSelection);
        VERIFY_IS_TRUE(untouchedCustomFallback.setupAgentId.empty());

        const auto explicitFallback = DecideFreAgentSelection(allowed, L"copilot", L"custom:local", true);
        VERIFY_IS_TRUE(explicitFallback.persistSelection);
        VERIFY_ARE_EQUAL(std::wstring{ L"copilot" }, explicitFallback.setupAgentId);

        const std::vector<Reg::BuiltinAgent> geminiOnly{ Reg::BuiltinAcpAgents[3] };
        const auto blocked = DecideFreAgentSelection(geminiOnly, L"copilot", L"", true);
        VERIFY_IS_FALSE(blocked.persistSelection);
        VERIFY_IS_TRUE(blocked.setupAgentId.empty());

        VERIFY_IS_FALSE(NeedsFreNodeBootstrap(std::nullopt, L"claude"));
        HostAgentSnapshot snapshot;
        snapshot.npxFound = false;
        snapshot.availability.emplace(L"claude", HostAgentAvailability{ true, false, true });
        VERIFY_IS_TRUE(NeedsFreNodeBootstrap(snapshot, L"CLAUDE"));
        snapshot.npxFound = true;
        VERIFY_IS_FALSE(NeedsFreNodeBootstrap(snapshot, L"claude"));
    }

    void SettingsTests::TestAgentSettingsFocusGate()
    {
        using Page = winrt::TerminalApp::implementation::TerminalPage;
        using ChangeKind = Page::AgentSettingsChangeKind;

        VERIFY_IS_FALSE(Page::_ShouldDeferAgentSettingsChange(ChangeKind::None, false, false));
        VERIFY_IS_FALSE(Page::_ShouldDeferAgentSettingsChange(ChangeKind::ModelHotUpdate, false, false));
        VERIFY_IS_FALSE(Page::_ShouldDeferAgentSettingsChange(ChangeKind::AgentRebind, false, false));
        VERIFY_IS_TRUE(Page::_ShouldDeferAgentSettingsChange(ChangeKind::RecreatePane, false, false));
        VERIFY_IS_FALSE(Page::_ShouldDeferAgentSettingsChange(ChangeKind::RecreatePane, true, false));
        VERIFY_IS_FALSE(Page::_ShouldDeferAgentSettingsChange(ChangeKind::RecreatePane, false, true));
    }

    void SettingsTests::TestAgentPaneRebindCapability()
    {
        using Page = winrt::TerminalApp::implementation::TerminalPage;
        using State = winrt::Microsoft::Terminal::TerminalConnection::ConnectionState;

        VERIFY_IS_FALSE(Page::_CanRebindAgentPane(State::NotConnected, false));
        VERIFY_IS_FALSE(Page::_CanRebindAgentPane(State::NotConnected, true));
        VERIFY_IS_FALSE(Page::_CanRebindAgentPane(State::Connecting, false));
        VERIFY_IS_TRUE(Page::_CanRebindAgentPane(State::Connecting, true));
        VERIFY_IS_FALSE(Page::_CanRebindAgentPane(State::Connected, false));
        VERIFY_IS_TRUE(Page::_CanRebindAgentPane(State::Connected, true));
        VERIFY_IS_FALSE(Page::_CanRebindAgentPane(State::Closing, true));
        VERIFY_IS_FALSE(Page::_CanRebindAgentPane(State::Closed, true));
        VERIFY_IS_FALSE(Page::_CanRebindAgentPane(State::Failed, true));

        const auto visibleActive = Page::_GetAgentPaneRecreationOptions(false, true);
        VERIFY_IS_FALSE(visibleActive.autoStash);
        VERIFY_IS_TRUE(visibleActive.focusPane);

        const auto visibleBackground = Page::_GetAgentPaneRecreationOptions(false, false);
        VERIFY_IS_FALSE(visibleBackground.autoStash);
        VERIFY_IS_FALSE(visibleBackground.focusPane);

        const auto stashedActive = Page::_GetAgentPaneRecreationOptions(true, true);
        VERIFY_IS_TRUE(stashedActive.autoStash);
        VERIFY_IS_FALSE(stashedActive.focusPane);

        const auto stashedBackground = Page::_GetAgentPaneRecreationOptions(true, false);
        VERIFY_IS_TRUE(stashedBackground.autoStash);
        VERIFY_IS_FALSE(stashedBackground.focusPane);
    }

    void SettingsTests::TestAgentPaneSettingsRebindRouting()
    {
        using Page = winrt::TerminalApp::implementation::TerminalPage;
        using Request = Page::AgentPaneSettingsBindingRequest;

        struct TestCase
        {
            const wchar_t* name;
            Request request;
            bool globalAgentChanged;
            bool cloudModelChanged;
            bool customModelLaunchChanged;
            bool expectedAffected;
            bool expectedLaunchable;
            const wchar_t* expectedAgent;
            const wchar_t* expectedSource;
            const wchar_t* expectedModel;
            const wchar_t* expectedCustomSelection;
        };

        const Request byokGlobal{
            .globalAgentId = L"copilot",
            .globalModel = L"gpt-cloud",
            .globalAgentCliPath = L"copilot --acp --stdio",
            .customModelSelection = L"custom:provider:model-b",
        };
        const Request cloudGlobal{
            .globalAgentId = L"copilot",
            .globalModel = L"gpt-5.6",
            .globalAgentCliPath = L"copilot --acp --stdio --model gpt-5.6",
        };

        std::vector<TestCase> cases;
        cases.push_back({
            L"global Host Copilot inherits BYOK",
            byokGlobal,
            false,
            false,
            true,
            true,
            true,
            L"copilot",
            L"host",
            L"",
            L"custom:provider:model-b",
        });

        auto hostOpenCodeOverride = byokGlobal;
        hostOpenCodeOverride.hasAgentOverride = true;
        hostOpenCodeOverride.agentIdOverride = L"opencode";
        hostOpenCodeOverride.agentModelOverride = L"override-model";
        hostOpenCodeOverride.agentSourceOverride = L"host";
        cases.push_back({
            L"Host OpenCode override inherits BYOK",
            hostOpenCodeOverride,
            false,
            false,
            true,
            true,
            true,
            L"opencode",
            L"host",
            L"",
            L"custom:provider:model-b",
        });

        auto hostCopilotProfile = byokGlobal;
        hostCopilotProfile.profileBackend = L"host:copilot";
        cases.push_back({
            L"host Copilot profile inherits BYOK",
            hostCopilotProfile,
            false,
            false,
            true,
            true,
            true,
            L"copilot",
            L"host",
            L"",
            L"custom:provider:model-b",
        });

        auto wslOpenCodeOverride = hostOpenCodeOverride;
        wslOpenCodeOverride.agentSourceOverride = L"wsl";
        wslOpenCodeOverride.agentWslDistroOverride = L"Ubuntu";
        cases.push_back({
            L"WSL OpenCode override does not inherit Host BYOK",
            wslOpenCodeOverride,
            false,
            false,
            true,
            false,
            true,
            L"opencode",
            L"wsl",
            L"override-model",
            L"",
        });

        auto wslCopilotProfile = byokGlobal;
        wslCopilotProfile.profileBackend = L"wsl:Ubuntu:copilot";
        wslCopilotProfile.profileActiveShell = L"wsl:Ubuntu";
        cases.push_back({
            L"WSL Copilot profile does not inherit Host BYOK",
            wslCopilotProfile,
            false,
            false,
            true,
            false,
            true,
            L"copilot",
            L"wsl",
            L"",
            L"",
        });

        auto unsupportedOverride = hostOpenCodeOverride;
        unsupportedOverride.agentIdOverride = L"claude";
        cases.push_back({
            L"unsupported Host agent is excluded",
            unsupportedOverride,
            false,
            false,
            true,
            false,
            true,
            L"claude",
            L"host",
            L"override-model",
            L"",
        });

        auto customOverride = hostOpenCodeOverride;
        customOverride.agentIdOverride = L"custom:local";
        customOverride.agentCustomCommandOverride = L"agent.exe --acp";
        cases.push_back({
            L"custom Host agent is excluded",
            customOverride,
            false,
            false,
            true,
            false,
            true,
            L"custom:local",
            L"host",
            L"override-model",
            L"",
        });

        auto nonLaunchableCustomOverride = customOverride;
        nonLaunchableCustomOverride.agentCustomCommandOverride.clear();
        cases.push_back({
            L"non-launchable custom binding is excluded",
            nonLaunchableCustomOverride,
            false,
            false,
            true,
            false,
            false,
            L"custom:local",
            L"host",
            L"override-model",
            L"",
        });

        auto unknownProfile = byokGlobal;
        unknownProfile.profileBackend = L"host:unknown";
        cases.push_back({
            L"unknown profile agent is excluded",
            unknownProfile,
            false,
            false,
            true,
            false,
            false,
            L"unknown",
            L"host",
            L"",
            L"",
        });

        auto invalidProfile = byokGlobal;
        invalidProfile.profileBackend = L"host:";
        cases.push_back({
            L"invalid profile backend is excluded",
            invalidProfile,
            false,
            false,
            true,
            false,
            false,
            L"",
            L"host",
            L"",
            L"",
        });

        cases.push_back({
            L"native cloud model updates global follower",
            cloudGlobal,
            false,
            true,
            false,
            true,
            true,
            L"copilot",
            L"host",
            L"gpt-5.6",
            L"",
        });

        auto cloudOverride = cloudGlobal;
        cloudOverride.hasAgentOverride = true;
        cloudOverride.agentIdOverride = L"opencode";
        cloudOverride.agentModelOverride = L"override-model";
        cloudOverride.agentSourceOverride = L"host";
        cases.push_back({
            L"native cloud model excludes override",
            cloudOverride,
            false,
            true,
            false,
            false,
            true,
            L"opencode",
            L"host",
            L"override-model",
            L"",
        });

        for (const auto backend : { L"host:ANTIGRAVITY", L"wsl:Ubuntu:Antigravity" })
        {
            Request request;
            request.profileBackend = backend;
            const auto binding = Page::_ResolveAgentPaneSettingsBinding(request);
            VERIFY_IS_TRUE(binding.launchable);
        }

        for (const auto& test : cases)
        {
            Log::Comment(test.name);
            const auto binding = Page::_ResolveAgentPaneSettingsBinding(test.request);
            VERIFY_ARE_EQUAL(test.expectedLaunchable, binding.launchable);
            VERIFY_ARE_EQUAL(std::wstring{ test.expectedAgent }, binding.agentId);
            VERIFY_ARE_EQUAL(std::wstring{ test.expectedSource }, binding.agentSource);
            VERIFY_ARE_EQUAL(std::wstring{ test.expectedModel }, binding.acpModel);
            VERIFY_ARE_EQUAL(std::wstring{ test.expectedCustomSelection }, binding.customModelSelection);
            VERIFY_ARE_EQUAL(
                test.expectedAffected,
                Page::_IsAgentPaneSettingsRebindAffected(
                    binding,
                    test.globalAgentChanged,
                    test.cloudModelChanged,
                    test.customModelLaunchChanged));

            if (test.expectedAffected)
            {
                const auto payload = Page::_BuildAgentPaneSettingsRebindPayload(binding);
                VERIFY_ARE_EQUAL(
                    winrt::to_string(winrt::hstring{ test.expectedAgent }),
                    payload["agent_id"].asString());
                VERIFY_ARE_EQUAL(
                    winrt::to_string(winrt::hstring{ test.expectedSource }),
                    payload["agent_source"].asString());
                VERIFY_ARE_EQUAL(
                    winrt::to_string(winrt::hstring{ test.expectedModel }),
                    payload["acp_model"].asString());
                VERIFY_ARE_EQUAL(
                    winrt::to_string(winrt::hstring{ test.expectedCustomSelection }),
                    payload["custom_model_selection"].asString());
            }
        }
    }

    void SettingsTests::TestAgentPaneSwitchCapability()
    {
        using Page = winrt::TerminalApp::implementation::TerminalPage;
        using Binding = Page::AgentPaneSettingsBinding;
        using State = winrt::Microsoft::Terminal::TerminalConnection::ConnectionState;

        Binding hostCopilot{
            .agentId = L"copilot",
            .agentSource = L"host",
            .launchable = true,
        };
        auto hostCodex = hostCopilot;
        hostCodex.agentId = L"codex";
        VERIFY_IS_TRUE(Page::_IsSameAgentPaneBackend(hostCopilot, hostCopilot));
        VERIFY_IS_FALSE(Page::_IsSameAgentPaneBackend(hostCopilot, hostCodex));
        VERIFY_IS_TRUE(Page::_CanSwitchAgentInPlace(hostCopilot, hostCodex, State::Connecting, true));
        VERIFY_IS_TRUE(Page::_CanSwitchAgentInPlace(hostCopilot, hostCodex, State::Connected, true));
        VERIFY_IS_FALSE(Page::_CanSwitchAgentInPlace(hostCopilot, hostCodex, State::Connected, false));
        VERIFY_IS_FALSE(Page::_CanSwitchAgentInPlace(hostCopilot, hostCodex, State::Closed, true));

        auto wslCopilot = hostCopilot;
        wslCopilot.agentSource = L"wsl";
        wslCopilot.agentWslDistro = L"Ubuntu";
        auto wslCodex = wslCopilot;
        wslCodex.agentId = L"codex";
        VERIFY_IS_FALSE(Page::_IsSameAgentPaneBackend(hostCopilot, wslCopilot));
        VERIFY_IS_FALSE(Page::_IsSameAgentPaneBackend(wslCopilot, wslCodex));
        VERIFY_IS_TRUE(Page::_CanSwitchAgentInPlace(wslCopilot, wslCodex, State::Connected, true));
        VERIFY_IS_FALSE(Page::_CanSwitchAgentInPlace(hostCopilot, wslCodex, State::Connected, true));

        auto otherDistro = wslCodex;
        otherDistro.agentWslDistro = L"Debian";
        VERIFY_IS_FALSE(Page::_IsSameAgentPaneBackend(wslCopilot, otherDistro));
        VERIFY_IS_FALSE(Page::_CanSwitchAgentInPlace(wslCopilot, otherDistro, State::Connected, true));

        auto customAgent = hostCopilot;
        customAgent.agentId = L"custom:local";
        VERIFY_IS_FALSE(Page::_CanSwitchAgentInPlace(customAgent, hostCodex, State::Connected, true));
        VERIFY_IS_FALSE(Page::_CanSwitchAgentInPlace(hostCopilot, customAgent, State::Connected, true));

        auto unavailableTarget = hostCodex;
        unavailableTarget.launchable = false;
        VERIFY_IS_FALSE(Page::_CanSwitchAgentInPlace(hostCopilot, unavailableTarget, State::Connected, true));

        VERIFY_IS_TRUE(Page::_CanRetainAgentPaneForMasterRestart(State::Connecting));
        VERIFY_IS_TRUE(Page::_CanRetainAgentPaneForMasterRestart(State::Connected));
        VERIFY_IS_FALSE(Page::_CanRetainAgentPaneForMasterRestart(State::Closed));

        const auto payload = Page::_BuildAgentPaneSettingsRebindPayload(wslCodex);
        VERIFY_ARE_EQUAL(std::string{ "wsl" }, payload["agent_source"].asString());
        VERIFY_ARE_EQUAL(std::string{ "Ubuntu" }, payload["wsl_distro"].asString());
    }

    void SettingsTests::TestDefaultProviderYoloInheritance()
    {
        namespace Policy = ::Microsoft::Terminal::Settings::Model::AgentYoloPolicy;

        VERIFY_IS_TRUE(Policy::CanUserRequestEnable(false));
        VERIFY_IS_FALSE(Policy::CanUserRequestEnable(true));
        VERIFY_IS_TRUE(Policy::IsAutomaticProviderKnownUnsupported(L"opencode"));
        VERIFY_IS_FALSE(Policy::IsAutomaticProviderKnownUnsupported(L"copilot"));
        VERIFY_IS_TRUE(Policy::IsAutomaticEnableAvailable(false, L"copilot"));
        VERIFY_IS_FALSE(Policy::IsAutomaticEnableAvailable(true, L"copilot"));
        VERIFY_IS_FALSE(Policy::IsAutomaticEnableAvailable(false, L"opencode"));
        VERIFY_IS_FALSE(Policy::IsAutomaticEnableAvailable(false, L""));

        const auto automatic = [](const bool configuredEnabled,
                                  const bool policyBlocked,
                                  const std::wstring_view defaultAgentId,
                                  const std::wstring_view currentAgentId) {
            return Policy::ShouldRequestAutomaticEnable(
                configuredEnabled,
                policyBlocked,
                defaultAgentId,
                currentAgentId);
        };

        VERIFY_IS_TRUE(automatic(true, false, L"copilot", L"copilot"));
        VERIFY_IS_TRUE(automatic(true, false, L"CoPiLoT", L"copilot"));
        VERIFY_IS_FALSE(automatic(true, false, L"copilot", L"claude"));
        VERIFY_IS_FALSE(automatic(true, false, L"opencode", L"opencode"));
        VERIFY_IS_FALSE(automatic(true, false, L"", L""));
        VERIFY_IS_FALSE(automatic(false, false, L"copilot", L"copilot"));
        VERIFY_IS_FALSE(automatic(true, true, L"copilot", L"copilot"));
    }

    void SettingsTests::TestHotDefaultProviderYoloUsesOutgoingBinding()
    {
        using Page = winrt::TerminalApp::implementation::TerminalPage;

        Page::AgentRuntimeConfigSnapshot previous;
        previous.defaultAgentId = L"copilot";
        previous.yoloEnabled = false;

        Page::AgentRuntimeConfigSnapshot current;
        current.defaultAgentId = L"gemini";
        current.yoloEnabled = true;

        Page::AgentPaneSettingsBinding globalFollower;
        globalFollower.agentId = L"gemini";
        globalFollower.followsGlobalAgent = true;
        globalFollower.followsGlobalAcpModel = true;
        VERIFY_IS_FALSE(Page::_ResolveHotAutomaticYoloForAgentBinding(
            previous, current, globalFollower, L"copilot"));
        VERIFY_IS_TRUE(Page::_ResolveHotAutomaticYoloForAgentBinding(
            previous, current, globalFollower, L"gemini"));
        VERIFY_IS_FALSE(Page::_ResolveHotAutomaticYoloForAgentBinding(
            previous, current, globalFollower, L""));

        Page::AgentPaneSettingsBinding agentOverride;
        agentOverride.agentId = L"gemini";
        VERIFY_IS_TRUE(Page::_ResolveHotAutomaticYoloForAgentBinding(
            previous, current, agentOverride, L"gemini"));
    }

    void SettingsTests::TestAgentPaneModelHotUpdateRouting()
    {
        using Page = winrt::TerminalApp::implementation::TerminalPage;
        using Request = Page::AgentPaneSettingsBindingRequest;

        const auto globalFollower = Page::_ResolveAgentPaneSettingsBinding(Request{
            .globalAgentId = L"copilot",
            .globalModel = L"gpt-5.6",
            .globalAgentCliPath = L"copilot --acp --stdio --model gpt-5.6",
        });
        const auto perTabModelOverride = Page::_ResolveAgentPaneSettingsBinding(Request{
            .hasAgentOverride = true,
            .agentIdOverride = L"copilot",
            .agentModelOverride = L"gpt-5.5",
            .agentSourceOverride = L"host",
        });
        const auto nonLaunchableGlobalFollower = Page::_ResolveAgentPaneSettingsBinding(Request{
            .globalAgentId = L"copilot",
            .globalModel = L"gpt-5.6",
        });
        Request sameAgentOverrideRequest{
            .hasAgentOverride = true,
            .agentIdOverride = L"copilot",
            .agentSourceOverride = L"host",
            .globalAgentId = L"copilot",
            .globalModel = L"gpt-5.6",
            .globalAgentCliPath = L"copilot --acp --stdio --model gpt-5.6",
        };
        const auto sameAgentOverride = Page::_ResolveAgentPaneSettingsBinding(sameAgentOverrideRequest);
        using State = winrt::Microsoft::Terminal::TerminalConnection::ConnectionState;

        VERIFY_IS_FALSE(sameAgentOverride.followsGlobalAgent);
        VERIFY_IS_TRUE(sameAgentOverride.followsGlobalAcpModel);
        VERIFY_ARE_EQUAL(std::wstring{ L"gpt-5.6" }, sameAgentOverride.acpModel);
        VERIFY_IS_TRUE(Page::_IsAgentPaneModelHotUpdateTarget(sameAgentOverride, State::Connected, true, true));
        VERIFY_IS_TRUE(Page::_IsAgentPaneSettingsRebindAffected(sameAgentOverride, false, true, false));
        VERIFY_IS_FALSE(Page::_IsAgentPaneSettingsRebindAffected(sameAgentOverride, true, false, false));
        const auto firstTarget = Page::_BuildAgentPaneModelHotUpdatePayload(sameAgentOverride, L"restored-tab-a", L"window-1");
        const auto secondTarget = Page::_BuildAgentPaneModelHotUpdatePayload(sameAgentOverride, L"restored-tab-b", L"window-1");
        VERIFY_ARE_EQUAL(std::string{ "restored-tab-a" }, firstTarget["tab_id"].asString());
        VERIFY_ARE_EQUAL(std::string{ "restored-tab-b" }, secondTarget["tab_id"].asString());
        VERIFY_ARE_EQUAL(std::string{ "window-1" }, firstTarget["window_id"].asString());
        VERIFY_ARE_EQUAL(std::string{ "copilot" }, firstTarget["target_agent_id"].asString());
        VERIFY_ARE_EQUAL(std::string{ "gpt-5.6" }, firstTarget["acp_model"].asString());
        VERIFY_IS_TRUE(firstTarget["follows_global_acp_model"].asBool());
        VERIFY_IS_TRUE(Page::_BuildAgentPaneSettingsRebindPayload(sameAgentOverride)["follows_global_acp_model"].asBool());

        auto scopedRequest = sameAgentOverrideRequest;
        scopedRequest.agentModelOverride = L"gpt-5.5";
        VERIFY_IS_FALSE(Page::_ResolveAgentPaneSettingsBinding(scopedRequest).followsGlobalAcpModel);
        scopedRequest = sameAgentOverrideRequest;
        scopedRequest.globalAgentId = L"claude";
        VERIFY_IS_FALSE(Page::_ResolveAgentPaneSettingsBinding(scopedRequest).followsGlobalAcpModel);
        scopedRequest = sameAgentOverrideRequest;
        scopedRequest.agentSourceOverride = L"wsl";
        scopedRequest.agentWslDistroOverride = L"Ubuntu";
        VERIFY_IS_FALSE(Page::_ResolveAgentPaneSettingsBinding(scopedRequest).followsGlobalAcpModel);
        scopedRequest = sameAgentOverrideRequest;
        scopedRequest.hasAgentOverride = false;
        scopedRequest.profileBackend = L"host:copilot";
        VERIFY_IS_FALSE(Page::_ResolveAgentPaneSettingsBinding(scopedRequest).followsGlobalAcpModel);
        scopedRequest = sameAgentOverrideRequest;
        scopedRequest.agentIdOverride = L"custom:local";
        scopedRequest.globalAgentId = L"custom:local";
        scopedRequest.agentCustomCommandOverride = L"custom-agent --acp";
        VERIFY_IS_FALSE(Page::_ResolveAgentPaneSettingsBinding(scopedRequest).followsGlobalAcpModel);

        VERIFY_IS_TRUE(Page::_IsAgentPaneModelHotUpdateTarget(globalFollower, State::Connected, true, true));
        VERIFY_IS_FALSE(Page::_ShouldRecreateAgentPaneForModelHotUpdate(globalFollower, State::Connected, true, true));
        VERIFY_IS_FALSE(Page::_IsAgentPaneModelHotUpdateTarget(globalFollower, State::Connecting, true, false));
        VERIFY_IS_TRUE(Page::_ShouldRecreateAgentPaneForModelHotUpdate(globalFollower, State::Connecting, true, false));
        VERIFY_IS_FALSE(Page::_IsAgentPaneModelHotUpdateTarget(globalFollower, State::Connected, true, false));
        VERIFY_IS_TRUE(Page::_ShouldRecreateAgentPaneForModelHotUpdate(globalFollower, State::Connected, true, false));
        VERIFY_IS_FALSE(Page::_IsAgentPaneModelHotUpdateTarget(globalFollower, State::Connected, false, true));
        VERIFY_IS_TRUE(Page::_ShouldRecreateAgentPaneForModelHotUpdate(globalFollower, State::Connected, false, true));
        VERIFY_IS_FALSE(Page::_IsAgentPaneModelHotUpdateTarget(globalFollower, State::Failed, true, true));
        VERIFY_IS_TRUE(Page::_ShouldRecreateAgentPaneForModelHotUpdate(globalFollower, State::Failed, true, true));
        VERIFY_IS_FALSE(Page::_IsAgentPaneModelHotUpdateTarget(globalFollower, State::NotConnected, true, true));
        VERIFY_IS_TRUE(Page::_ShouldRecreateAgentPaneForModelHotUpdate(globalFollower, State::NotConnected, true, true));
        VERIFY_IS_FALSE(Page::_IsAgentPaneModelHotUpdateTarget(globalFollower, std::nullopt, true, true));
        VERIFY_IS_TRUE(Page::_ShouldRecreateAgentPaneForModelHotUpdate(globalFollower, std::nullopt, true, true));

        VERIFY_IS_FALSE(Page::_IsAgentPaneModelHotUpdateTarget(std::nullopt, State::Connected, true, true));
        VERIFY_IS_FALSE(Page::_ShouldRecreateAgentPaneForModelHotUpdate(std::nullopt, State::Connected, false, false));

        VERIFY_IS_FALSE(Page::_IsAgentPaneModelHotUpdateTarget(perTabModelOverride, State::Connected, true, true));
        VERIFY_IS_FALSE(Page::_ShouldRecreateAgentPaneForModelHotUpdate(perTabModelOverride, State::Connected, false, false));

        VERIFY_IS_FALSE(Page::_IsAgentPaneModelHotUpdateTarget(nonLaunchableGlobalFollower, State::Connected, true, true));
        VERIFY_IS_FALSE(Page::_ShouldRecreateAgentPaneForModelHotUpdate(nonLaunchableGlobalFollower, State::Connected, false, false));
    }
}
