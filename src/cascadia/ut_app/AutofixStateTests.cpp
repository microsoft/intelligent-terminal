// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "precomp.h"

#include "../TerminalApp/AutofixState.h"

using namespace WEX::TestExecution;

namespace TerminalAppUnitTests
{
    class AutofixStateTests
    {
        TEST_CLASS(AutofixStateTests);

        TEST_METHOD(ColdDiagnosticTracksOnlyTheFailingShell);
        TEST_METHOD(IdleHasNoDiagnostics);
        TEST_METHOD(ActionableStatesHaveDiagnostics);
        TEST_METHOD(DetectionVisibilityDoesNotRequireConnectionState);
        TEST_METHOD(DisabledDetectionHidesAllDiagnosticStates);
    };

    void AutofixStateTests::ColdDiagnosticTracksOnlyTheFailingShell()
    {
        using namespace TerminalApp::Autofix;
        VERIFY_IS_FALSE(CommandFailure("osc:133;D;0").has_value());
        VERIFY_IS_FALSE(CommandFailure("osc:133;D;1;untrusted").has_value());
        VERIFY_ARE_EQUAL(-2, CommandFailure("osc:133;D;-2").value());
        ColdDiagnostic diagnostic{ "shell", 1 };
        VERIFY_IS_FALSE(diagnostic.SupersededBy("other", "osc:133;D;0"));
        VERIFY_IS_FALSE(diagnostic.SupersededBy("other", "osc:133;A"));
        VERIFY_IS_FALSE(diagnostic.SupersededBy("shell", "osc:133;A"));
        VERIFY_IS_FALSE(diagnostic.SupersededBy("shell", "osc:133;B"));
        VERIFY_IS_TRUE(diagnostic.SupersededBy("shell", "osc:133;A"));
        VERIFY_IS_TRUE(diagnostic.SupersededBy("shell", "osc:133;C"));
        VERIFY_IS_TRUE(diagnostic.SupersededBy("shell", "osc:133;D;0"));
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
