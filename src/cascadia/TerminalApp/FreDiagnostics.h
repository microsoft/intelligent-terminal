// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <cstdint>

namespace TerminalApp::Diagnostics
{
    // UI thread only. Keep the last observed failure across Save retries.
    struct FirstRun
    {
        enum class Phase
        {
            Unknown,
            NotRequired,
            Required,
            Welcome,
            Settings,
            Saving,
            AgentSetup,
            ShellIntegration,
            Hooks,
            Blocked,
            Saved,
            Dismissed
        };
        enum class Problem
        {
            None,
            Prerequisite,
            Policy,
            ShellIntegration,
            Hooks
        };
        enum class Policy
        {
            Unobserved,
            NotNeeded,
            Remediated,
            Failed
        };

        Phase phase{ Phase::Unknown };
        Problem lastProblem{ Problem::None };
        Policy lastPolicy{ Policy::Unobserved };
        uint32_t saves{};
        bool completionHandled{};
        bool settingsWriteFailed{};

        void Blocked(Problem problem) noexcept
        {
            phase = Phase::Blocked;
            lastProblem = problem;
        }
    };
}
