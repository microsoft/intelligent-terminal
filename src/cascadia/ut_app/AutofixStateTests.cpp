// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "precomp.h"

#include "../TerminalApp/AutofixState.h"
#include "../TerminalApp/ShellDiagnostics.h"
#include "../TerminalApp/StartupDiagnostics.h"

using namespace WEX::TestExecution;

namespace TerminalAppUnitTests
{
    class AutofixStateTests
    {
        TEST_CLASS(AutofixStateTests);

        TEST_METHOD(IdleHasNoDiagnostics);
        TEST_METHOD(ActionableStatesHaveDiagnostics);
        TEST_METHOD(DetectionVisibilityDoesNotRequireConnectionState);
        TEST_METHOD(DisabledDetectionHidesAllDiagnosticStates);
        TEST_METHOD(CompletionEvidenceIsContentFree);
        TEST_METHOD(RecentEvidenceIsBoundedAndOrdered);
        TEST_METHOD(VisibilityRequiresAnExactCompletion);
        TEST_METHOD(StartupSnapshotSkipsUnpublishedReservations);
    };

    void AutofixStateTests::StartupSnapshotSkipsUnpublishedReservations()
    {
        using namespace TerminalApp::StartupDiagnostics;
        Timeline timeline;
        auto& channel = timeline.Begin();
        VERIFY_IS_TRUE(channel.mapping.is_valid());
        MappedView view{ static_cast<LONG64*>(MapViewOfFile(channel.mapping.get(), FILE_MAP_WRITE, 0, 0, Channel::Bytes)) };
        VERIFY_IS_TRUE(view.is_valid());
        InterlockedExchange64(view.get() + 1, 2);
        InterlockedExchange64(view.get() + 3, 42);
        const auto snapshot = timeline.Read();
        VERIFY_ARE_EQUAL(uint64_t{ 1 }, snapshot.front().missing);
        VERIFY_ARE_EQUAL(size_t{ 1 }, snapshot.front().words.size());
        VERIFY_ARE_EQUAL(uint64_t{ 42 }, snapshot.front().words.front());
        InterlockedExchange64(view.get() + 2, 17);
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, timeline.Read().front().missing);
        for (size_t i = 0; i < 16; ++i)
        {
            timeline.Begin();
        }
        VERIFY_ARE_EQUAL(uint64_t{ 1 }, timeline.Evicted());
        VERIFY_IS_TRUE(timeline.Read().front().words.empty());
    }

    void AutofixStateTests::CompletionEvidenceIsContentFree()
    {
        using namespace TerminalApp::ShellDiagnostics;
        Timeline timeline;
        const auto id = timeline.Observe("private-pane", "D;0");
        timeline.Observe("other-pane", "D;-1");
        timeline.Published(id, true);
        timeline.Observe("private-pane", "D;0;private-command");
        timeline.Observe("private-pane", "D");
        timeline.Observe("private-pane", "Data;42");
        wil::unique_handle reply{ OpenEventW(EVENT_MODIFY_STATE, FALSE, (L"Local\\IT.Shell." + id + L".informational").c_str()) };
        VERIFY_IS_TRUE(SetEvent(reply.get()) != FALSE);
        const auto records = timeline.Snapshot();
        VERIFY_ARE_EQUAL(size_t{ 4 }, records.size());
        VERIFY_IS_TRUE(records[0].status == Status::Zero);
        VERIFY_IS_TRUE(records[0].published);
        VERIFY_IS_TRUE(records[0].helper == Helper::Informational);
        VERIFY_IS_TRUE(records[1].helper == Helper::Unknown);
        VERIFY_IS_TRUE(records[1].status == Status::Nonzero);
        VERIFY_IS_FALSE(records[1].published);
        VERIFY_IS_TRUE(records[2].status == Status::Unknown);
        VERIFY_IS_TRUE(records[3].status == Status::Unknown);
        VERIFY_ARE_EQUAL(records[0].pane, records[2].pane);
        VERIFY_ARE_NOT_EQUAL(records[0].pane, records[1].pane);
    }

    void AutofixStateTests::RecentEvidenceIsBoundedAndOrdered()
    {
        using namespace TerminalApp::ShellDiagnostics;
        Timeline timeline;
        for (size_t i = 0; i < Timeline::Capacity + 3; ++i)
        {
            timeline.Observe("pane", "D;0");
        }
        const auto records = timeline.Snapshot();
        VERIFY_ARE_EQUAL(Timeline::Capacity, records.size());
        VERIFY_ARE_EQUAL(uint64_t{ 4 }, records.front().sequence);
        VERIFY_ARE_EQUAL(records.front().sequence + records.size() - 1, records.back().sequence);
    }

    void AutofixStateTests::VisibilityRequiresAnExactCompletion()
    {
        using namespace TerminalApp::ShellDiagnostics;
        Timeline timeline;
        const auto first = timeline.Observe("pane", "D;1");
        timeline.Observe("pane", "D;2");
        timeline.DetectedGroup("pane", true, first);
        timeline.DetectedGroup("other", true, first);
        timeline.DetectedGroup("pane", true, {});
        const auto records = timeline.Snapshot();
        VERIFY_ARE_EQUAL(size_t{ 5 }, records.size());
        VERIFY_ARE_EQUAL(records[0].sequence, records[2].completion);
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, records[3].completion);
        VERIFY_ARE_EQUAL(uint64_t{ 0 }, records[4].completion);
    }

    void AutofixStateTests::IdleHasNoDiagnostics()
    {
        VERIFY_IS_FALSE(TerminalApp::Autofix::HasDiagnostics(TerminalApp::Autofix::State::Idle));
    }

    void AutofixStateTests::ActionableStatesHaveDiagnostics()
    {
        using State = TerminalApp::Autofix::State;

        VERIFY_IS_TRUE(TerminalApp::Autofix::HasDiagnostics(State::Detected));
        VERIFY_IS_TRUE(TerminalApp::Autofix::HasDiagnostics(State::Pending));
        VERIFY_IS_TRUE(TerminalApp::Autofix::HasDiagnostics(State::Review));
    }

    void AutofixStateTests::DetectionVisibilityDoesNotRequireConnectionState()
    {
        using State = TerminalApp::Autofix::State;

        VERIFY_IS_FALSE(TerminalApp::Autofix::ShouldShowDiagnostics(State::Idle, true));
        VERIFY_IS_TRUE(TerminalApp::Autofix::ShouldShowDiagnostics(State::Detected, true));
        VERIFY_IS_TRUE(TerminalApp::Autofix::ShouldShowDiagnostics(State::Pending, true));
        VERIFY_IS_TRUE(TerminalApp::Autofix::ShouldShowDiagnostics(State::Review, true));
    }

    void AutofixStateTests::DisabledDetectionHidesAllDiagnosticStates()
    {
        using State = TerminalApp::Autofix::State;

        VERIFY_IS_FALSE(TerminalApp::Autofix::ShouldShowDiagnostics(State::Idle, false));
        VERIFY_IS_FALSE(TerminalApp::Autofix::ShouldShowDiagnostics(State::Detected, false));
        VERIFY_IS_FALSE(TerminalApp::Autofix::ShouldShowDiagnostics(State::Pending, false));
        VERIFY_IS_FALSE(TerminalApp::Autofix::ShouldShowDiagnostics(State::Review, false));
    }
}
