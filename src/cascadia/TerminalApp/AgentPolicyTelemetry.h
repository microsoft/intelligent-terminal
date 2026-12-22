// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include "../inc/AgentPolicy.h"
#include "AutofixState.h"
#include <string_view>

namespace TerminalApp::AgentPolicyTelemetry
{
    inline bool ShouldRecordBlockedCommandFailure(
        const bool detectionEnabled,
        const ::Microsoft::Terminal::Settings::Model::AgentPolicy::PolicyState policy,
        const std::string_view sequence) noexcept
    {
        using ::Microsoft::Terminal::Settings::Model::AgentPolicy::PolicyState;
        return detectionEnabled && policy == PolicyState::Blocked && Autofix::CommandFailure(sequence).has_value();
    }

    constexpr const char* AutoFixPolicyName(const ::Microsoft::Terminal::Settings::Model::AgentPolicy::PolicyState state) noexcept
    {
        using ::Microsoft::Terminal::Settings::Model::AgentPolicy::PolicyState;
        switch (state)
        {
        case PolicyState::NotConfigured:
            return "notConfigured";
        case PolicyState::Allowed:
            return "enabled";
        case PolicyState::Blocked:
            return "disabled";
        default:
            return "unknown";
        }
    }
}
