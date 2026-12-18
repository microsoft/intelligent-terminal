// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"

#include "../TerminalSettingsModel/ApplicationState.h"
#include "../TerminalSettingsModel/CascadiaSettings.h"
#include "../TerminalSettingsModel/Profile.h"
#include <til/io.h>

using namespace Microsoft::Console;
using namespace WEX::Logging;
using namespace WEX::TestExecution;
using namespace WEX::Common;
using namespace winrt::Microsoft::Terminal::Settings::Model;

namespace SettingsModelUnitTests
{
    // Covers the workspace-persistence APIs added to ApplicationState:
    //   SaveWorkspace / RemoveWorkspace / RenameWorkspace / TakeWorkspace /
    //   AllPersistedWorkspaces.
    // All tests operate on a throw-away ApplicationState instance pointed at
    // a temp directory, so they don't touch the real user state.
    class ApplicationStateTests
    {
        TEST_CLASS(ApplicationStateTests);

        TEST_METHOD(SaveAndLookupWorkspace);
        TEST_METHOD(RemoveWorkspaceReturnsFalseWhenMissing);
        TEST_METHOD(RenameWorkspaceMigratesEntry);
        TEST_METHOD(RenameWorkspaceNoOpForEmptyOrEqualNames);
        TEST_METHOD(RenameWorkspaceNoOpForMissingEntry);
        TEST_METHOD(TakeWorkspaceRemovesAndReturns);
        TEST_METHOD(TakeWorkspaceReturnsNullWhenMissing);
        TEST_METHOD(WindowLayoutSidebarCollapsedRoundtrip);
        TEST_METHOD(RecentSessionsExpansionPersistsAcrossInstances);
        TEST_METHOD(RecentSessionsExpansionSurvivesStaleStateWrites);
        TEST_METHOD(RecentSessionsExpansionRetriesFailedWrite);
        TEST_METHOD(SidebarMigrationPersistsAndRespectsLaterHorizontal);
        TEST_METHOD(SidebarMigrationFailedSaveDoesNotComplete);
        TEST_METHOD(SidebarMigrationFailedStateSaveRestoresLayout);
        TEST_METHOD(SidebarMigrationFreshAndAlreadySidebar);
        TEST_METHOD(SidebarIntroductionDeferralAndDuplicateWindows);
        TEST_METHOD(SidebarIntroductionDoesNotBlockSettingsStateLock);
        TEST_METHOD(SidebarStaleStateCannotEraseCompletion);
        TEST_METHOD(SidebarIntroductionFailedPersistenceRemainsEligible);
        TEST_METHOD(SidebarFlagsAreSharedNotElevatedLocal);
        TEST_METHOD(SidebarIntroductionPersistenceFailureAfterPresentation);
        TEST_METHOD(SidebarMigrationStateFailureWarnsAndRollsBackRealSettings);
        TEST_METHOD(SidebarMigrationRollbackFailureWarnsAndKeepsLastSavedLayout);
        TEST_METHOD(SidebarIntroductionCloseRetriesPendingDurability);
        TEST_METHOD(SidebarIntroductionFlushCompletesPendingDurability);
        TEST_METHOD(SidebarRolloutBucketsAreStableAndEightyTwenty);
        TEST_METHOD(SidebarRolloutAssignmentPersistsAcrossInstances);
        TEST_METHOD(SidebarRolloutMigratesBothGroupsAfterLegacyMigration);
        TEST_METHOD(SidebarRolloutFailedSaveKeepsIdentity);
        TEST_METHOD(SidebarRolloutIdentityFailureDoesNotChangeLayout);
        TEST_METHOD(FeatureRolloutBucketsAreFeatureScoped);
        TEST_METHOD(SidebarRolloutNameRequiresValidEnrollment);
        TEST_METHOD(SidebarMalformedRolloutStateSkipsMigration);
        TEST_METHOD(AgentProfilesIntroductionDeferralAndDuplicateWindows);
        TEST_METHOD(AgentProfilesIntroductionStaleStatePreservesSharedDismissal);
        TEST_METHOD(AgentProfilesIntroductionFailedPreflightRemainsEligible);
        TEST_METHOD(AgentProfilesIntroductionFailedDismissalRetriesOnFlush);
        TEST_METHOD(AgentProfilesIntroductionFailedPresentationRetriesOnClose);
        TEST_METHOD(DeletedAgentProfilesAreRegenerated);

    private:
        static std::filesystem::path _tempRoot()
        {
            auto root = std::filesystem::temp_directory_path() / L"WT_ApplicationStateTests";
            std::error_code ec;
            std::filesystem::create_directories(root, ec);
            // Best-effort clean of any leftover state.json from a prior run so
            // tests see an empty starting point.
            std::filesystem::remove(root / L"state.json", ec);
            std::filesystem::remove(root / L"elevated-state.json", ec);
            return root;
        }

        static winrt::com_ptr<implementation::ApplicationState> _make()
        {
            return winrt::make_self<implementation::ApplicationState>(_tempRoot());
        }

        static WindowLayout _makeLayout()
        {
            WindowLayout layout;
            layout.TabLayout(winrt::single_threaded_vector<ActionAndArgs>());
            return layout;
        }

        static std::filesystem::path _sidebarRoot()
        {
            GUID guid{};
            THROW_IF_FAILED(CoCreateGuid(&guid));
            wchar_t name[39]{};
            VERIFY_IS_TRUE(StringFromGUID2(guid, name, ARRAYSIZE(name)) > 0);
            const auto root = std::filesystem::current_path() / L"SidebarStateUnitTests" / name;
            std::filesystem::create_directories(root);
            return root;
        }

        static winrt::com_ptr<implementation::CascadiaSettings> _sidebarSettings(std::string_view layout)
        {
            auto json = std::string{ R"({"profiles":[{"guid":"{6239a42c-0000-49a3-80bd-e8fdd045185c}"}])" };
            if (!layout.empty())
            {
                json += R"(,"tabLayout":")";
                json += layout;
                json += '"';
            }
            json += '}';
            return winrt::make_self<implementation::CascadiaSettings>(std::string_view{ json }, std::string_view{ "{}" });
        }

        static winrt::com_ptr<implementation::ApplicationState> _sidebarState(const std::filesystem::path& root, bool sidebar = true)
        {
            til::io::write_utf8_string_to_file_atomic(root / L"state.json",
                                                      sidebar ? R"({"featureRolloutId":"{00000000-0000-0000-0000-000000000001}"})" :
                                                                R"({"featureRolloutId":"{00000000-0000-0000-0000-000000000002}"})");
            return winrt::make_self<implementation::ApplicationState>(root);
        }

        static wil::unique_handle _denyReplacement(const std::filesystem::path& path)
        {
            wil::unique_handle handle{ CreateFileW(path.c_str(), GENERIC_READ, FILE_SHARE_READ, nullptr, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr) };
            THROW_LAST_ERROR_IF(!handle);
            return handle;
        }

        static Json::Value _readFixture(const std::filesystem::path& path)
        {
            const auto data = til::io::read_file_as_utf8_string_if_exists(path);
            Json::Value root;
            std::string errors;
            const std::unique_ptr<Json::CharReader> reader{ Json::CharReaderBuilder{}.newCharReader() };
            VERIFY_IS_TRUE(reader->parse(data.data(), data.data() + data.size(), &root, &errors));
            return root;
        }

        static bool _saveFixture(const implementation::CascadiaSettings& settings, const std::filesystem::path& path)
        {
            try
            {
                til::io::write_utf8_string_to_file_atomic(path, Json::writeString(Json::StreamWriterBuilder{}, settings.ToJson()));
                return true;
            }
            catch (...)
            {
                LOG_CAUGHT_EXCEPTION();
                return false;
            }
        }

        static bool _hasSaveWarning(const implementation::CascadiaSettings& settings)
        {
            uint32_t index = 0;
            return settings.Warnings().IndexOf(SettingsLoadWarnings::FailedToWriteToSettings, index);
        }
    };

    void ApplicationStateTests::DeletedAgentProfilesAreRegenerated()
    {
        const auto state = winrt::make_self<implementation::ApplicationState>(_sidebarRoot());
        const winrt::guid agentId{ L"{00000000-0000-0000-0000-000000000002}" };
        const winrt::guid customId{ L"{00000000-0000-0000-0000-000000000003}" };
        const winrt::guid shellId{ L"{00000000-0000-0000-0000-000000000004}" };
        const winrt::guid paneId{ L"{fd19208a-412b-4857-8a2d-9ca592b4b16e}" };
        state->GeneratedProfiles({ agentId, customId, shellId, paneId });
        static constexpr std::string_view generated{ R"({"profiles":[
            {"guid":"{00000000-0000-0000-0000-000000000002}","name":"Claude","source":"IntelligentTerminal.AgentProfiles","agentProfile.id":"claude"},
            {"guid":"{00000000-0000-0000-0000-000000000003}","name":"Custom","source":"IntelligentTerminal.AgentProfiles","agentProfile.id":"custom:fixture"},
            {"guid":"{00000000-0000-0000-0000-000000000004}","name":"Shell","source":"Windows.Terminal.Wsl"},
            {"guid":"{fd19208a-412b-4857-8a2d-9ca592b4b16e}","name":"Agent Pane","hidden":true}]})" };
        implementation::SettingsLoader loader{ R"({"profiles":[]})", generated };
        loader.MergeInboxIntoUserSettings();
        loader.FinalizeLayering();
        VERIFY_IS_TRUE(loader.DisableDeletedProfiles(*state));
        auto settings = winrt::make_self<implementation::CascadiaSettings>(std::move(loader));
        for (const auto id : { agentId, customId, paneId })
        {
            const auto profile = settings->FindProfile(id);
            VERIFY_IS_FALSE(profile.IsDeletable());
            VERIFY_IS_FALSE(winrt::get_self<implementation::Profile>(profile)->Deleted());
            VERIFY_ARE_EQUAL(id == paneId, profile.Hidden());
        }
        VERIFY_IS_TRUE(settings->FindProfile(shellId).Hidden());
        VERIFY_IS_TRUE(settings->FindProfile(shellId).IsDeletable());

        implementation::SettingsLoader hidden{ R"({"profiles":[
            {"guid":"{00000000-0000-0000-0000-000000000002}","hidden":true}]})",
                                               generated };
        hidden.MergeInboxIntoUserSettings();
        hidden.FinalizeLayering();
        hidden.DisableDeletedProfiles(*state);
        settings = winrt::make_self<implementation::CascadiaSettings>(std::move(hidden));
        VERIFY_IS_TRUE(settings->FindProfile(agentId).Hidden());
        VERIFY_IS_FALSE(settings->FindProfile(agentId).IsDeletable());
    }

    void ApplicationStateTests::SaveAndLookupWorkspace()
    {
        auto state = _make();
        const auto layout = _makeLayout();
        state->SaveWorkspace(L"win1", layout);

        const auto all = state->AllPersistedWorkspaces();
        VERIFY_IS_NOT_NULL(all);
        VERIFY_IS_TRUE(all.HasKey(L"win1"));
    }

    void ApplicationStateTests::RemoveWorkspaceReturnsFalseWhenMissing()
    {
        auto state = _make();
        VERIFY_IS_FALSE(state->RemoveWorkspace(L"does-not-exist"));

        state->SaveWorkspace(L"win1", _makeLayout());
        VERIFY_IS_TRUE(state->RemoveWorkspace(L"win1"));
        VERIFY_IS_FALSE(state->RemoveWorkspace(L"win1"));
    }

    void ApplicationStateTests::RenameWorkspaceMigratesEntry()
    {
        auto state = _make();
        state->SaveWorkspace(L"oldName", _makeLayout());

        VERIFY_IS_TRUE(state->RenameWorkspace(L"oldName", L"newName"));

        const auto all = state->AllPersistedWorkspaces();
        VERIFY_IS_NOT_NULL(all);
        VERIFY_IS_FALSE(all.HasKey(L"oldName"));
        VERIFY_IS_TRUE(all.HasKey(L"newName"));
    }

    void ApplicationStateTests::RenameWorkspaceNoOpForEmptyOrEqualNames()
    {
        auto state = _make();
        state->SaveWorkspace(L"win1", _makeLayout());

        VERIFY_IS_FALSE(state->RenameWorkspace(L"win1", L"win1"));
        VERIFY_IS_FALSE(state->RenameWorkspace(L"", L"win2"));

        // Renaming to an empty name removes the stale entry under the old name.
        VERIFY_IS_TRUE(state->RenameWorkspace(L"win1", L""));
        const auto all = state->AllPersistedWorkspaces();
        if (all)
        {
            VERIFY_IS_FALSE(all.HasKey(L"win1"));
            VERIFY_IS_FALSE(all.HasKey(L""));
        }

        // Calling again is now a no-op because the entry is gone.
        VERIFY_IS_FALSE(state->RenameWorkspace(L"win1", L""));
    }

    void ApplicationStateTests::RenameWorkspaceNoOpForMissingEntry()
    {
        auto state = _make();
        VERIFY_IS_FALSE(state->RenameWorkspace(L"missing", L"newName"));
    }

    void ApplicationStateTests::TakeWorkspaceRemovesAndReturns()
    {
        auto state = _make();
        state->SaveWorkspace(L"win1", _makeLayout());

        const auto taken = state->TakeWorkspace(L"win1");
        VERIFY_IS_NOT_NULL(taken);

        // Subsequent Take for the same name must return null — this is the
        // atomicity guarantee the startup path relies on.
        VERIFY_IS_NULL(state->TakeWorkspace(L"win1"));
    }

    void ApplicationStateTests::TakeWorkspaceReturnsNullWhenMissing()
    {
        auto state = _make();
        VERIFY_IS_NULL(state->TakeWorkspace(L"missing"));
    }

    void ApplicationStateTests::WindowLayoutSidebarCollapsedRoundtrip()
    {
        const auto oldLayout = WindowLayout::FromJson(L"{\"tabLayout\":[]}");
        VERIFY_IS_NULL(oldLayout.SidebarCollapsed());

        for (const auto collapsed : { false, true })
        {
            const auto layout = _makeLayout();
            layout.SidebarCollapsed({ collapsed });
            const auto restored = WindowLayout::FromJson(WindowLayout::ToJson(layout));
            VERIFY_IS_NOT_NULL(restored.SidebarCollapsed());
            VERIFY_ARE_EQUAL(collapsed, restored.SidebarCollapsed().Value());
            VERIFY_IS_NOT_NULL(restored.TabLayout());
        }
    }

    void ApplicationStateTests::RecentSessionsExpansionPersistsAcrossInstances()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto state = winrt::make_self<implementation::ApplicationState>(root);
        VERIFY_IS_FALSE(state->SidebarRecentSessionsExpanded());
        for (const auto expanded : { true, false })
        {
            state->SidebarRecentSessionsExpanded(expanded);
            state->Flush();
            auto restarted = winrt::make_self<implementation::ApplicationState>(root);
            VERIFY_ARE_EQUAL(expanded, restarted->SidebarRecentSessionsExpanded());
            state = std::move(restarted);
        }
    }

    void ApplicationStateTests::RecentSessionsExpansionSurvivesStaleStateWrites()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        const auto writer = winrt::make_self<implementation::ApplicationState>(root);
        for (const auto expanded : { true, false })
        {
            writer->SidebarRecentSessionsExpanded(!expanded);
            writer->Flush();
            const auto stale = winrt::make_self<implementation::ApplicationState>(root);
            writer->SidebarRecentSessionsExpanded(expanded);
            writer->Flush();

            stale->SettingsHash(L"unrelated-save");
            stale->Flush();
            auto restarted = winrt::make_self<implementation::ApplicationState>(root);
            VERIFY_ARE_EQUAL(expanded, restarted->SidebarRecentSessionsExpanded());
            VERIFY_ARE_EQUAL(expanded, stale->SidebarRecentSessionsExpanded());

            stale->SidebarRecentSessionsExpanded(!expanded);
            stale->Flush();
            restarted = winrt::make_self<implementation::ApplicationState>(root);
            VERIFY_ARE_EQUAL(!expanded, restarted->SidebarRecentSessionsExpanded());
        }
    }

    void ApplicationStateTests::RecentSessionsExpansionRetriesFailedWrite()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        const auto state = winrt::make_self<implementation::ApplicationState>(root);
        state->SidebarRecentSessionsExpanded(false);
        state->Flush();
        auto locked = _denyReplacement(root / L"state.json");
        state->SidebarRecentSessionsExpanded(true);
        state->Flush();
        VERIFY_IS_FALSE(_readFixture(root / L"state.json")["sidebarRecentSessionsExpanded"].asBool());

        locked.reset();
        state->SettingsHash(L"retry-pending-preference");
        state->Flush();
        const auto restarted = winrt::make_self<implementation::ApplicationState>(root);
        VERIFY_IS_TRUE(restarted->SidebarRecentSessionsExpanded());
    }

    void ApplicationStateTests::SidebarMigrationPersistsAndRespectsLaterHorizontal()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto state = _sidebarState(root);
        auto settings = _sidebarSettings("horizontal");
        auto lock = state->LockSidebarState();
        auto saves = 0;
        VERIFY_IS_TRUE(settings->MigrateSidebarLayout(*state, [&]() {
            ++saves;
            VERIFY_ARE_EQUAL(TabLayout::Vertical, settings->GlobalSettings().TabLayout());
            VERIFY_ARE_EQUAL(std::string{ "vertical" }, settings->ToJson()["tabLayout"].asString());
            return true;
        }));
        VERIFY_ARE_EQUAL(1, saves);
        VERIFY_IS_TRUE(state->SidebarLayoutMigrationCompleted());
        VERIFY_IS_FALSE(state->SidebarIntroductionShown());
        lock.reset();

        // A new process reads completion from state.json, not a startup flag.
        auto restarted = winrt::make_self<implementation::ApplicationState>(root);
        auto laterHorizontal = _sidebarSettings("horizontal");
        lock = restarted->LockSidebarState();
        VERIFY_IS_TRUE(laterHorizontal->MigrateSidebarLayout(*restarted, [&]() { ++saves; return true; }));
        VERIFY_ARE_EQUAL(1, saves);
        VERIFY_ARE_EQUAL(TabLayout::Horizontal, laterHorizontal->GlobalSettings().TabLayout());
    }

    void ApplicationStateTests::SidebarMigrationFailedSaveDoesNotComplete()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto state = _sidebarState(root);
        auto settings = _sidebarSettings("horizontal");
        const auto lock = state->LockSidebarState();
        VERIFY_IS_FALSE(settings->MigrateSidebarLayout(*state, []() { return false; }));
        VERIFY_IS_TRUE(_hasSaveWarning(*settings));
        VERIFY_IS_FALSE(state->SidebarLayoutMigrationCompleted());
        VERIFY_ARE_EQUAL(TabLayout::Horizontal, settings->GlobalSettings().TabLayout());
        VERIFY_IS_TRUE(settings->MigrateSidebarLayout(*state, []() { return true; }));
        VERIFY_IS_TRUE(state->SidebarLayoutMigrationCompleted());
    }

    void ApplicationStateTests::SidebarMigrationFailedStateSaveRestoresLayout()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto state = _sidebarState(root);
        auto settings = _sidebarSettings("horizontal");
        const auto lock = state->LockSidebarState();
        // A directory at the file path deterministically makes persistence fail.
        std::filesystem::remove(root / L"state.json");
        std::filesystem::create_directory(root / L"state.json");
        auto saves = 0;
        VERIFY_IS_FALSE(settings->MigrateSidebarLayout(*state, [&]() { ++saves; return true; }));
        VERIFY_ARE_EQUAL(2, saves);
        VERIFY_IS_FALSE(state->SidebarLayoutMigrationCompleted());
        VERIFY_ARE_EQUAL(TabLayout::Horizontal, settings->GlobalSettings().TabLayout());
    }

    void ApplicationStateTests::SidebarMigrationFreshAndAlreadySidebar()
    {
        for (const auto layout : { "", "vertical" })
        {
            const auto root = _sidebarRoot();
            const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
            auto state = _sidebarState(root);
            auto settings = _sidebarSettings(layout);
            const auto lock = state->LockSidebarState();
            VERIFY_IS_TRUE(settings->MigrateSidebarLayout(*state, []() { return true; }));
            VERIFY_IS_TRUE(state->SidebarLayoutMigrationCompleted());
            VERIFY_IS_FALSE(state->SidebarIntroductionShown());
            VERIFY_ARE_EQUAL(TabLayout::Vertical, settings->GlobalSettings().TabLayout());
        }
    }

    void ApplicationStateTests::AgentProfilesIntroductionDeferralAndDuplicateWindows()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto first = winrt::make_self<implementation::ApplicationState>(root);
        auto second = winrt::make_self<implementation::ApplicationState>(root);
        const auto deferred = first->TryBeginAgentProfilesIntroduction();
        VERIFY_IS_TRUE(deferred != 0);
        VERIFY_IS_FALSE(first->AgentProfilesIntroductionShown());
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, first->TryBeginAgentProfilesIntroduction());
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginAgentProfilesIntroduction());
        first->EndAgentProfilesIntroduction(deferred + 1, true);
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginAgentProfilesIntroduction());
        const auto sidebar = second->TryBeginSidebarIntroduction();
        VERIFY_IS_TRUE(sidebar != 0);
        second->EndSidebarIntroduction(sidebar, true);
        first->EndAgentProfilesIntroduction(deferred, false);
        VERIFY_IS_FALSE(first->AgentProfilesIntroductionShown());
        const auto dismissed = second->TryBeginAgentProfilesIntroduction();
        VERIFY_IS_TRUE(dismissed != 0);
        second->EndAgentProfilesIntroduction(dismissed, true);
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, first->TryBeginAgentProfilesIntroduction());
        auto restarted = winrt::make_self<implementation::ApplicationState>(root);
        VERIFY_IS_TRUE(restarted->AgentProfilesIntroductionShown());
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, restarted->TryBeginAgentProfilesIntroduction());
    }

    void ApplicationStateTests::AgentProfilesIntroductionStaleStatePreservesSharedDismissal()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto stale = winrt::make_self<implementation::ApplicationState>(root);
        auto first = winrt::make_self<implementation::ApplicationState>(root);
        const auto claim = first->TryBeginAgentProfilesIntroduction();
        VERIFY_IS_TRUE(claim != 0);
        first->EndAgentProfilesIntroduction(claim, true);
        VERIFY_IS_TRUE(first->ToJson(implementation::FileSource::Shared)["agentProfilesIntroductionShown"].asBool());
        VERIFY_IS_FALSE(first->ToJson(implementation::FileSource::Local).isMember("agentProfilesIntroductionShown"));
        stale->AgentWelcomeShown(true);
        stale->Flush();
        auto restarted = winrt::make_self<implementation::ApplicationState>(root);
        VERIFY_IS_TRUE(restarted->AgentProfilesIntroductionShown());
        VERIFY_IS_FALSE(restarted->SidebarIntroductionShown());
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, stale->TryBeginAgentProfilesIntroduction());
    }

    void ApplicationStateTests::AgentProfilesIntroductionFailedPreflightRemainsEligible()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto state = winrt::make_self<implementation::ApplicationState>(root);
        std::filesystem::create_directory(root / L"state.json");
        VERIFY_THROWS(state->TryBeginAgentProfilesIntroduction(), std::exception);
        VERIFY_IS_FALSE(state->AgentProfilesIntroductionShown());
        std::filesystem::remove(root / L"state.json");
        const auto claim = state->TryBeginAgentProfilesIntroduction();
        VERIFY_IS_TRUE(claim != 0);
        state->EndAgentProfilesIntroduction(claim, false);
        VERIFY_IS_FALSE(state->AgentProfilesIntroductionShown());
    }

    void ApplicationStateTests::AgentProfilesIntroductionFailedDismissalRetriesOnFlush()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto first = winrt::make_self<implementation::ApplicationState>(root);
        auto second = winrt::make_self<implementation::ApplicationState>(root);
        const auto claim = first->TryBeginAgentProfilesIntroduction();
        VERIFY_IS_TRUE(claim != 0);
        auto denyStateWrite = _denyReplacement(root / L"state.json");
        VERIFY_THROWS(first->EndAgentProfilesIntroduction(claim, true), std::exception);
        first->Flush();
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginAgentProfilesIntroduction());
        VERIFY_THROWS(first->EndAgentProfilesIntroduction(claim, false), std::exception);
        denyStateWrite.reset();
        first->Flush();
        VERIFY_IS_TRUE(_readFixture(root / L"state.json")["agentProfilesIntroductionShown"].asBool());
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginAgentProfilesIntroduction());
        auto restarted = winrt::make_self<implementation::ApplicationState>(root);
        VERIFY_IS_TRUE(restarted->AgentProfilesIntroductionShown());
        first->EndAgentProfilesIntroduction(claim, false);
    }

    void ApplicationStateTests::AgentProfilesIntroductionFailedPresentationRetriesOnClose()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto first = winrt::make_self<implementation::ApplicationState>(root);
        auto second = winrt::make_self<implementation::ApplicationState>(root);
        const auto claim = first->TryBeginAgentProfilesIntroduction();
        VERIFY_IS_TRUE(claim != 0);
        auto denyStateWrite = _denyReplacement(root / L"state.json");
        VERIFY_THROWS(first->EndAgentProfilesIntroduction(claim, true), std::exception);
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginAgentProfilesIntroduction());
        denyStateWrite.reset();
        first->EndAgentProfilesIntroduction(claim, false);
        VERIFY_IS_TRUE(_readFixture(root / L"state.json")["agentProfilesIntroductionShown"].asBool());
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginAgentProfilesIntroduction());
        auto restarted = winrt::make_self<implementation::ApplicationState>(root);
        VERIFY_IS_TRUE(restarted->AgentProfilesIntroductionShown());
    }

    void ApplicationStateTests::SidebarIntroductionDeferralAndDuplicateWindows()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto first = winrt::make_self<implementation::ApplicationState>(root);
        auto second = winrt::make_self<implementation::ApplicationState>(root);
        const auto deferred = first->TryBeginSidebarIntroduction();
        VERIFY_IS_TRUE(deferred != 0);
        VERIFY_IS_FALSE(first->SidebarIntroductionShown());
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, first->TryBeginSidebarIntroduction());
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginSidebarIntroduction());
        first->EndSidebarIntroduction(deferred + 1, false);
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginSidebarIntroduction());
        first->EndSidebarIntroduction(deferred, false);
        VERIFY_IS_FALSE(first->SidebarIntroductionShown());
        const auto presented = second->TryBeginSidebarIntroduction();
        VERIFY_IS_TRUE(presented != 0);
        second->EndSidebarIntroduction(presented, true);
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, first->TryBeginSidebarIntroduction());
        auto restarted = winrt::make_self<implementation::ApplicationState>(root);
        VERIFY_IS_TRUE(restarted->SidebarIntroductionShown());
        VERIFY_IS_FALSE(restarted->SidebarLayoutMigrationCompleted());
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, restarted->TryBeginSidebarIntroduction());
    }

    void ApplicationStateTests::SidebarIntroductionDoesNotBlockSettingsStateLock()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto first = winrt::make_self<implementation::ApplicationState>(root);
        auto second = winrt::make_self<implementation::ApplicationState>(root);
        const auto claim = first->TryBeginSidebarIntroduction();
        VERIFY_IS_TRUE(claim != 0);
        {
            const auto settingsLock = second->LockSidebarState(false);
            VERIFY_IS_TRUE(static_cast<bool>(settingsLock));
            second->RefreshSidebarState();
            VERIFY_IS_FALSE(second->SidebarIntroductionShown());
        }
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginSidebarIntroduction());
        first->EndSidebarIntroduction(claim, true);
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginSidebarIntroduction());
    }

    void ApplicationStateTests::SidebarStaleStateCannotEraseCompletion()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto stale = winrt::make_self<implementation::ApplicationState>(root);
        auto first = winrt::make_self<implementation::ApplicationState>(root);
        {
            const auto lock = first->LockSidebarState();
            VERIFY_IS_TRUE(first->CompleteSidebarLayoutMigration());
        }
        const auto claim = first->TryBeginSidebarIntroduction();
        first->EndSidebarIntroduction(claim, true);
        first->Flush();
        stale->AgentWelcomeShown(true);
        stale->Flush();
        auto restarted = winrt::make_self<implementation::ApplicationState>(root);
        VERIFY_IS_TRUE(restarted->SidebarLayoutMigrationCompleted());
        VERIFY_IS_TRUE(restarted->SidebarIntroductionShown());
    }

    void ApplicationStateTests::SidebarIntroductionFailedPersistenceRemainsEligible()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto state = winrt::make_self<implementation::ApplicationState>(root);
        std::filesystem::create_directory(root / L"state.json");
        VERIFY_THROWS(state->TryBeginSidebarIntroduction(), std::exception);
        VERIFY_IS_FALSE(state->SidebarIntroductionShown());
        std::filesystem::remove(root / L"state.json");
        const auto claim = state->TryBeginSidebarIntroduction();
        VERIFY_IS_TRUE(claim != 0);
        state->EndSidebarIntroduction(claim, false);
        VERIFY_IS_FALSE(state->SidebarIntroductionShown());
    }

    void ApplicationStateTests::SidebarFlagsAreSharedNotElevatedLocal()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto state = winrt::make_self<implementation::ApplicationState>(root);
        state->SidebarLayoutMigrationCompleted(true);
        state->SidebarIntroductionShown(true);
        const auto shared = state->ToJson(implementation::FileSource::Shared);
        const auto local = state->ToJson(implementation::FileSource::Local);
        VERIFY_IS_TRUE(shared["sidebarLayoutMigrationCompleted"].asBool());
        VERIFY_IS_TRUE(shared["sidebarIntroductionShown"].asBool());
        VERIFY_IS_FALSE(local.isMember("sidebarLayoutMigrationCompleted"));
        VERIFY_IS_FALSE(local.isMember("sidebarIntroductionShown"));
    }

    void ApplicationStateTests::SidebarIntroductionPersistenceFailureAfterPresentation()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto state = winrt::make_self<implementation::ApplicationState>(root);
        auto second = winrt::make_self<implementation::ApplicationState>(root);
        const auto claim = state->TryBeginSidebarIntroduction();
        VERIFY_IS_TRUE(claim != 0);
        auto denyStateWrite = _denyReplacement(root / L"state.json");
        VERIFY_THROWS(state->EndSidebarIntroduction(claim, true), std::exception);
        VERIFY_IS_TRUE(state->SidebarIntroductionShown());
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, state->TryBeginSidebarIntroduction());
        // Consume the ordinary writer's queued attempt while storage remains
        // unavailable. It must neither deadlock on itself nor release exclusion.
        state->Flush();
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginSidebarIntroduction());
        denyStateWrite.reset();
        VERIFY_IS_FALSE(_readFixture(root / L"state.json")["sidebarIntroductionShown"].asBool());
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginSidebarIntroduction());
        VERIFY_IS_TRUE(static_cast<bool>(second->LockSidebarState(false)));
        state->EndSidebarIntroduction(claim, true);
        VERIFY_IS_TRUE(_readFixture(root / L"state.json")["sidebarIntroductionShown"].asBool());
        VERIFY_IS_TRUE(static_cast<bool>(second->LockSidebarState(false)));
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginSidebarIntroduction());
        auto restarted = winrt::make_self<implementation::ApplicationState>(root);
        VERIFY_IS_TRUE(restarted->SidebarIntroductionShown());
    }

    void ApplicationStateTests::SidebarMigrationStateFailureWarnsAndRollsBackRealSettings()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        const auto path = root / L"settings.json";
        til::io::write_utf8_string_to_file_atomic(root / L"state.json", "{}");
        auto state = _sidebarState(root);
        auto settings = _sidebarSettings("horizontal");
        VERIFY_IS_TRUE(_saveFixture(*settings, path));
        const auto transactionLock = state->LockSidebarState();
        auto denyStateWrite = _denyReplacement(root / L"state.json");
        auto saves = 0;
        VERIFY_IS_FALSE(settings->MigrateSidebarLayout(*state, [&]() { ++saves; return _saveFixture(*settings, path); }));
        VERIFY_ARE_EQUAL(2, saves);
        VERIFY_IS_TRUE(_hasSaveWarning(*settings));
        VERIFY_ARE_EQUAL(TabLayout::Horizontal, settings->GlobalSettings().TabLayout());
        VERIFY_ARE_EQUAL(std::string{ "horizontal" }, _readFixture(path)["tabLayout"].asString());
        VERIFY_IS_FALSE(state->SidebarLayoutMigrationCompleted());
        VERIFY_IS_FALSE(_readFixture(root / L"state.json")["sidebarLayoutMigrationCompleted"].asBool());
    }

    void ApplicationStateTests::SidebarMigrationRollbackFailureWarnsAndKeepsLastSavedLayout()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        const auto path = root / L"settings.json";
        til::io::write_utf8_string_to_file_atomic(root / L"state.json", "{}");
        auto state = _sidebarState(root);
        auto settings = _sidebarSettings("horizontal");
        VERIFY_IS_TRUE(_saveFixture(*settings, path));
        const auto transactionLock = state->LockSidebarState();
        auto denyStateWrite = _denyReplacement(root / L"state.json");
        wil::unique_handle denyRollback;
        auto saves = 0;
        VERIFY_IS_FALSE(settings->MigrateSidebarLayout(*state, [&]() {
            ++saves;
            const auto saved = _saveFixture(*settings, path);
            if (saves == 1 && saved)
            {
                denyRollback = _denyReplacement(path);
            }
            return saved;
        }));
        VERIFY_ARE_EQUAL(2, saves);
        VERIFY_IS_TRUE(_hasSaveWarning(*settings));
        VERIFY_ARE_EQUAL(TabLayout::Vertical, settings->GlobalSettings().TabLayout());
        VERIFY_ARE_EQUAL(std::string{ "vertical" }, _readFixture(path)["tabLayout"].asString());
        VERIFY_IS_FALSE(state->SidebarLayoutMigrationCompleted());
        VERIFY_IS_FALSE(_readFixture(root / L"state.json")["sidebarLayoutMigrationCompleted"].asBool());
    }

    void ApplicationStateTests::SidebarIntroductionCloseRetriesPendingDurability()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto first = winrt::make_self<implementation::ApplicationState>(root);
        auto second = winrt::make_self<implementation::ApplicationState>(root);
        const auto claim = first->TryBeginSidebarIntroduction();
        auto denyStateWrite = _denyReplacement(root / L"state.json");
        VERIFY_THROWS(first->EndSidebarIntroduction(claim, true), std::exception);
        first->Flush();
        // Closing cannot turn an already-presented tip into a cancellation.
        VERIFY_THROWS(first->EndSidebarIntroduction(claim, false), std::exception);
        first->EndSidebarIntroduction(claim + 1, false);
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginSidebarIntroduction());
        denyStateWrite.reset();
        first->EndSidebarIntroduction(claim, false);
        VERIFY_IS_TRUE(_readFixture(root / L"state.json")["sidebarIntroductionShown"].asBool());
        VERIFY_IS_TRUE(static_cast<bool>(second->LockSidebarState(false)));
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginSidebarIntroduction());
    }

    void ApplicationStateTests::SidebarIntroductionFlushCompletesPendingDurability()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto first = winrt::make_self<implementation::ApplicationState>(root);
        auto second = winrt::make_self<implementation::ApplicationState>(root);
        const auto claim = first->TryBeginSidebarIntroduction();
        auto denyStateWrite = _denyReplacement(root / L"state.json");
        VERIFY_THROWS(first->EndSidebarIntroduction(claim, true), std::exception);
        first->Flush();
        denyStateWrite.reset();
        VERIFY_IS_FALSE(_readFixture(root / L"state.json")["sidebarIntroductionShown"].asBool());
        first->RefreshSidebarState();
        VERIFY_IS_FALSE(first->SidebarIntroductionShown());
        VERIFY_IS_TRUE(static_cast<bool>(second->LockSidebarState(false)));
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginSidebarIntroduction());
        first->Flush();
        VERIFY_IS_TRUE(_readFixture(root / L"state.json")["sidebarIntroductionShown"].asBool());
        VERIFY_IS_TRUE(first->SidebarIntroductionShown());
        VERIFY_IS_TRUE(static_cast<bool>(second->LockSidebarState(false)));
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, second->TryBeginSidebarIntroduction());
        auto restarted = winrt::make_self<implementation::ApplicationState>(root);
        VERIFY_IS_TRUE(restarted->SidebarIntroductionShown());
        // A page retaining the token can acknowledge writer completion safely.
        first->EndSidebarIntroduction(claim, false);
    }

    void ApplicationStateTests::SidebarRolloutBucketsAreStableAndEightyTwenty()
    {
        using State = implementation::ApplicationState;
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto state = winrt::make_self<State>(root);
        VERIFY_ARE_EQUAL(uint32_t{ 1495 }, State::FeatureRolloutBucket(winrt::guid{ L"{00000000-0000-0000-0000-000000000001}" }, State::CurrentSidebarRolloutName));
        VERIFY_ARE_EQUAL(uint32_t{ 9114 }, State::FeatureRolloutBucket(winrt::guid{ L"{00000000-0000-0000-0000-000000000002}" }, State::CurrentSidebarRolloutName));
        uint32_t sidebar = 0;
        uint32_t horizontal = 0;
        bool validBuckets = true;
        bool saw7999 = false;
        bool saw8000 = false;
        for (uint32_t i = 0; i < 100000; ++i)
        {
            winrt::guid id{};
            id.Data1 = i;
            const auto bucket = State::FeatureRolloutBucket(id, State::CurrentSidebarRolloutName);
            validBuckets &= bucket < 10000;
            saw7999 |= bucket == 7999;
            saw8000 |= bucket == 8000;
            if (bucket == 7999 || bucket == 8000)
            {
                state->FeatureRolloutId(id);
                VERIFY_ARE_EQUAL(bucket == 7999 ? TabLayout::Vertical : TabLayout::Horizontal, state->SidebarRolloutLayout());
            }
            bucket < 8000 ? ++sidebar : ++horizontal;
        }
        VERIFY_IS_TRUE(validBuckets);
        VERIFY_IS_TRUE(saw7999 && saw8000);
        VERIFY_IS_TRUE(sidebar > 79000 && sidebar < 81000);
        VERIFY_ARE_EQUAL(uint32_t{ 100000 }, sidebar + horizontal);
    }

    void ApplicationStateTests::SidebarRolloutAssignmentPersistsAcrossInstances()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto stale = winrt::make_self<implementation::ApplicationState>(root);
        auto first = winrt::make_self<implementation::ApplicationState>(root);
        winrt::guid id;
        TabLayout layout;
        {
            const auto lock = first->LockSidebarState();
            VERIFY_IS_TRUE(first->PrepareSidebarRollout());
            id = first->FeatureRolloutId();
            layout = first->SidebarRolloutLayout();
            VERIFY_IS_TRUE(id != winrt::guid{});
            VERIFY_IS_TRUE(first->CompleteSidebarLayoutMigration());
        }
        stale->AgentWelcomeShown(true);
        stale->Flush();
        auto restarted = winrt::make_self<implementation::ApplicationState>(root);
        VERIFY_ARE_EQUAL(id, restarted->FeatureRolloutId());
        const ApplicationState projected = *restarted;
        VERIFY_ARE_EQUAL(id, projected.FeatureRolloutId());
        VERIFY_ARE_EQUAL(layout, restarted->SidebarRolloutLayout());
        VERIFY_ARE_EQUAL(winrt::hstring{ L"sidebar-upgrade-v1" }, restarted->SidebarRolloutName());
        VERIFY_ARE_EQUAL(first->SidebarRolloutAssignment(), restarted->SidebarRolloutAssignment());
        const auto shared = restarted->ToJson(implementation::FileSource::Shared);
        const auto local = restarted->ToJson(implementation::FileSource::Local);
        VERIFY_IS_TRUE(shared.isMember("featureRolloutId"));
        VERIFY_IS_TRUE(shared.isMember("sidebarRolloutVersion"));
        VERIFY_IS_TRUE(shared.isMember("sidebarRolloutAssignment"));
        VERIFY_IS_FALSE(local.isMember("featureRolloutId"));
        VERIFY_IS_FALSE(local.isMember("sidebarRolloutVersion"));
        VERIFY_IS_FALSE(local.isMember("sidebarRolloutAssignment"));
        const auto lock = stale->LockSidebarState();
        stale->RefreshSidebarState();
        VERIFY_IS_TRUE(stale->PrepareSidebarRollout());
        VERIFY_ARE_EQUAL(id, stale->FeatureRolloutId());
        VERIFY_ARE_EQUAL(first->SidebarRolloutAssignment(), stale->SidebarRolloutAssignment());
    }

    void ApplicationStateTests::SidebarRolloutMigratesBothGroupsAfterLegacyMigration()
    {
        for (const auto sidebar : { false, true })
        {
            const auto root = _sidebarRoot();
            const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
            auto state = _sidebarState(root, sidebar);
            auto json = state->ToJson(implementation::FileSource::Shared);
            json["sidebarLayoutMigrationCompleted"] = true;
            til::io::write_utf8_string_to_file_atomic(root / L"state.json", Json::writeString(Json::StreamWriterBuilder{}, json));
            auto settings = _sidebarSettings(sidebar ? "horizontal" : "vertical");
            auto lock = state->LockSidebarState();
            state->RefreshSidebarState();
            auto saves = 0;
            const auto assigned = sidebar ? TabLayout::Vertical : TabLayout::Horizontal;
            VERIFY_IS_TRUE(settings->MigrateSidebarLayout(*state, [&]() { ++saves; return true; }));
            VERIFY_ARE_EQUAL(1, saves);
            VERIFY_ARE_EQUAL(assigned, settings->GlobalSettings().TabLayout());
            VERIFY_ARE_EQUAL(winrt::hstring{ sidebar ? L"Sidebar" : L"Horizontal" }, state->SidebarRolloutAssignment());
            VERIFY_ARE_EQUAL(uint32_t{ 1 }, state->SidebarRolloutVersion());
            lock.reset();
            auto restarted = winrt::make_self<implementation::ApplicationState>(root);
            auto changed = _sidebarSettings(sidebar ? "horizontal" : "vertical");
            lock = restarted->LockSidebarState();
            VERIFY_IS_TRUE(changed->MigrateSidebarLayout(*restarted, [&]() { ++saves; return true; }));
            VERIFY_ARE_EQUAL(1, saves);
            VERIFY_ARE_EQUAL(sidebar ? TabLayout::Horizontal : TabLayout::Vertical, changed->GlobalSettings().TabLayout());
            VERIFY_ARE_EQUAL(state->SidebarRolloutAssignment(), restarted->SidebarRolloutAssignment());
        }
    }

    void ApplicationStateTests::SidebarRolloutFailedSaveKeepsIdentity()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto state = winrt::make_self<implementation::ApplicationState>(root);
        auto settings = _sidebarSettings("horizontal");
        auto lock = state->LockSidebarState();
        VERIFY_IS_FALSE(settings->MigrateSidebarLayout(*state, []() { return false; }));
        const auto id = state->FeatureRolloutId();
        VERIFY_IS_TRUE(id != winrt::guid{});
        VERIFY_ARE_EQUAL(uint32_t{ 0 }, state->SidebarRolloutVersion());
        VERIFY_IS_TRUE(state->SidebarRolloutName().empty());
        VERIFY_IS_TRUE(_hasSaveWarning(*settings));
        VERIFY_ARE_EQUAL(TabLayout::Horizontal, settings->GlobalSettings().TabLayout());
        lock.reset();
        auto restarted = winrt::make_self<implementation::ApplicationState>(root);
        VERIFY_ARE_EQUAL(id, restarted->FeatureRolloutId());
        lock = restarted->LockSidebarState();
        VERIFY_IS_TRUE(settings->MigrateSidebarLayout(*restarted, []() { return true; }));
        VERIFY_ARE_EQUAL(id, restarted->FeatureRolloutId());
        VERIFY_ARE_EQUAL(restarted->SidebarRolloutLayout(), settings->GlobalSettings().TabLayout());
        VERIFY_ARE_EQUAL(uint32_t{ 1 }, restarted->SidebarRolloutVersion());
    }

    void ApplicationStateTests::SidebarRolloutIdentityFailureDoesNotChangeLayout()
    {
        const auto root = _sidebarRoot();
        const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
        auto state = winrt::make_self<implementation::ApplicationState>(root);
        auto settings = _sidebarSettings("horizontal");
        const auto lock = state->LockSidebarState();
        std::filesystem::create_directory(root / L"state.json");
        auto saves = 0;
        VERIFY_IS_FALSE(settings->MigrateSidebarLayout(*state, [&]() { ++saves; return true; }));
        VERIFY_ARE_EQUAL(0, saves);
        VERIFY_IS_TRUE(_hasSaveWarning(*settings));
        VERIFY_ARE_EQUAL(TabLayout::Horizontal, settings->GlobalSettings().TabLayout());
        VERIFY_ARE_EQUAL(winrt::guid{}, state->FeatureRolloutId());
        VERIFY_ARE_EQUAL(uint32_t{ 0 }, state->SidebarRolloutVersion());
        std::filesystem::remove(root / L"state.json");
        VERIFY_IS_TRUE(settings->MigrateSidebarLayout(*state, [&]() { ++saves; return true; }));
        VERIFY_ARE_EQUAL(1, saves);
        VERIFY_IS_TRUE(state->FeatureRolloutId() != winrt::guid{});
        VERIFY_ARE_EQUAL(uint32_t{ 1 }, state->SidebarRolloutVersion());
    }

    void ApplicationStateTests::FeatureRolloutBucketsAreFeatureScoped()
    {
        using State = implementation::ApplicationState;
        const auto id = winrt::guid{ L"{00000000-0000-0000-0000-000000000001}" };
        VERIFY_ARE_EQUAL(uint32_t{ 1495 }, State::FeatureRolloutBucket(id, State::CurrentSidebarRolloutName));
        VERIFY_ARE_EQUAL(uint32_t{ 5087 }, State::FeatureRolloutBucket(id, "test-feature-v1"));
    }

    void ApplicationStateTests::SidebarMalformedRolloutStateSkipsMigration()
    {
        for (const auto json : {
                 R"({"settingsHash":"preserved","featureRolloutId":"not-a-guid"})",
                 R"({"settingsHash":"preserved","featureRolloutId":"{zzzzzzzz-0000-0000-0000-000000000001}"})",
                 R"({"settingsHash":"preserved","featureRolloutId":42})",
                 R"({"settingsHash":"preserved","featureRolloutId":{}})",
                 R"({"settingsHash":"preserved","featureRolloutId":"{00000000-0000-0000-0000-000000000001}","sidebarRolloutVersion":"1"})",
                 R"({"settingsHash":"preserved","featureRolloutId":"{00000000-0000-0000-0000-000000000001}","sidebarRolloutVersion":true})",
                 R"({"settingsHash":"preserved","featureRolloutId":"{00000000-0000-0000-0000-000000000001}","sidebarRolloutVersion":-1})",
                 R"({"settingsHash":"preserved","featureRolloutId":"{00000000-0000-0000-0000-000000000001}","sidebarRolloutVersion":{}})",
                 R"({"settingsHash":"preserved","featureRolloutId":"{00000000-0000-0000-0000-000000000001}","sidebarRolloutVersion":1,"sidebarRolloutAssignment":42})",
                 R"({"settingsHash":"preserved","featureRolloutId":"{00000000-0000-0000-0000-000000000001}","sidebarRolloutVersion":1,"sidebarRolloutAssignment":[]})",
             })
        {
            for (const auto layout : { "horizontal", "vertical" })
            {
                const auto root = _sidebarRoot();
                const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
                const auto statePath = root / L"state.json";
                til::io::write_utf8_string_to_file_atomic(statePath, json);

                // Exercise the constructor/_read boundary that formerly terminated.
                auto state = winrt::make_self<implementation::ApplicationState>(root);
                VERIFY_ARE_EQUAL(winrt::hstring{ L"preserved" }, state->SettingsHash());
                VERIFY_IS_TRUE(state->SidebarRolloutName().empty());

                auto settings = _sidebarSettings(layout);
                const auto settingsPath = root / L"settings.json";
                VERIFY_IS_TRUE(_saveFixture(*settings, settingsPath));
                const auto savedSettings = til::io::read_file_as_utf8_string_if_exists(settingsPath);
                const auto expectedLayout = settings->GlobalSettings().TabLayout();

                // Mirror LoadAll's failure gate without touching the user's singleton state.
                wil::unique_handle sidebarLock;
                bool lockAcquired = false;
                bool sidebarStateFailed = false;
                try
                {
                    sidebarLock = state->LockSidebarState();
                    lockAcquired = static_cast<bool>(sidebarLock);
                    state->RefreshSidebarState();
                }
                catch (...)
                {
                    LOG_CAUGHT_EXCEPTION();
                    sidebarLock.reset();
                    sidebarStateFailed = true;
                }

                auto migrations = 0;
                auto saves = 0;
                if (sidebarStateFailed)
                {
                    settings->WarnSidebarPersistenceFailure();
                }
                else if (sidebarLock)
                {
                    ++migrations;
                    settings->MigrateSidebarLayout(*state, [&]() {
                        ++saves;
                        return _saveFixture(*settings, settingsPath);
                    });
                }
                VERIFY_IS_TRUE(lockAcquired);
                VERIFY_IS_TRUE(sidebarStateFailed);
                VERIFY_IS_FALSE(static_cast<bool>(sidebarLock));
                VERIFY_ARE_EQUAL(0, migrations);
                VERIFY_ARE_EQUAL(0, saves);
                VERIFY_IS_TRUE(_hasSaveWarning(*settings));
                VERIFY_ARE_EQUAL(expectedLayout, settings->GlobalSettings().TabLayout());
                VERIFY_ARE_EQUAL(savedSettings, til::io::read_file_as_utf8_string_if_exists(settingsPath));
                VERIFY_ARE_EQUAL(std::string{ json }, til::io::read_file_as_utf8_string_if_exists(statePath));
            }
        }
    }

    void ApplicationStateTests::SidebarRolloutNameRequiresValidEnrollment()
    {
        struct TestCase
        {
            std::string_view json;
            bool enrolled;
            bool canPrepare;
        };
        for (const auto& test : {
                 TestCase{ R"({})", false, true },
                 TestCase{ R"({"featureRolloutId":"{00000000-0000-0000-0000-000000000001}"})", false, true },
                 TestCase{ R"({"sidebarRolloutVersion":1,"sidebarRolloutAssignment":"Sidebar"})", false, false },
                 TestCase{ R"({"featureRolloutId":"{00000000-0000-0000-0000-000000000000}","sidebarRolloutVersion":1,"sidebarRolloutAssignment":"Sidebar"})", false, false },
                 TestCase{ R"({"featureRolloutId":"{00000000-0000-0000-0000-000000000001}","sidebarRolloutVersion":1})", false, false },
                 TestCase{ R"({"featureRolloutId":"{00000000-0000-0000-0000-000000000001}","sidebarRolloutVersion":1,"sidebarRolloutAssignment":""})", false, false },
                 TestCase{ R"({"featureRolloutId":"{00000000-0000-0000-0000-000000000001}","sidebarRolloutVersion":1,"sidebarRolloutAssignment":"arbitrary"})", false, false },
                 TestCase{ R"({"featureRolloutId":"{00000000-0000-0000-0000-000000000001}","sidebarRolloutVersion":1,"sidebarRolloutAssignment":"Horizontal"})", false, false },
                 TestCase{ R"({"featureRolloutId":"{00000000-0000-0000-0000-000000000002}","sidebarRolloutVersion":1,"sidebarRolloutAssignment":"Sidebar"})", false, false },
                 TestCase{ R"({"featureRolloutId":"{00000000-0000-0000-0000-000000000001}","sidebarRolloutVersion":2,"sidebarRolloutAssignment":"Sidebar"})", false, false },
                 TestCase{ R"({"featureRolloutId":"{00000000-0000-0000-0000-000000000001}","sidebarRolloutVersion":1,"sidebarRolloutAssignment":"Sidebar"})", true, true },
                 TestCase{ R"({"featureRolloutId":"{00000000-0000-0000-0000-000000000002}","sidebarRolloutVersion":1,"sidebarRolloutAssignment":"Horizontal"})", true, true },
             })
        {
            const auto root = _sidebarRoot();
            const auto cleanup = wil::scope_exit([&]() { std::filesystem::remove_all(root); });
            const auto path = root / L"state.json";
            til::io::write_utf8_string_to_file_atomic(path, test.json);
            auto state = winrt::make_self<implementation::ApplicationState>(root);
            const auto before = state->ToJson(implementation::FileSource::Shared);
            const auto expectedName = winrt::hstring{ test.enrolled ? L"sidebar-upgrade-v1" : L"" };
            VERIFY_ARE_EQUAL(expectedName, state->SidebarRolloutName());
            VERIFY_IS_TRUE(before == state->ToJson(implementation::FileSource::Shared));
            VERIFY_ARE_EQUAL(std::string{ test.json }, til::io::read_file_as_utf8_string_if_exists(path));
            const auto lock = state->LockSidebarState();
            VERIFY_ARE_EQUAL(test.canPrepare, state->PrepareSidebarRollout());
            VERIFY_ARE_EQUAL(expectedName, state->SidebarRolloutName());
            if (!test.canPrepare || test.enrolled)
            {
                auto settings = _sidebarSettings("vertical");
                auto saves = 0;
                VERIFY_ARE_EQUAL(test.enrolled, settings->MigrateSidebarLayout(*state, [&]() { ++saves; return true; }));
                VERIFY_ARE_EQUAL(0, saves);
                VERIFY_ARE_EQUAL(TabLayout::Vertical, settings->GlobalSettings().TabLayout());
                VERIFY_IS_TRUE(before == state->ToJson(implementation::FileSource::Shared));
                VERIFY_ARE_EQUAL(std::string{ test.json }, til::io::read_file_as_utf8_string_if_exists(path));
            }
        }
    }

}
