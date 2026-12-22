// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <charconv>
#include <optional>
#include <string>
#include <string_view>

namespace TerminalApp::Autofix
{
    enum class State
    {
        Idle,
        Detected,
        Pending,
        Review,
    };

    // Only a complete, nonzero OSC 133 exit code can trigger a cold start.
    [[nodiscard]] inline std::optional<int> CommandFailure(std::string_view sequence) noexcept
    {
        constexpr std::string_view prefix{ "osc:133;D;" };
        if (!sequence.starts_with(prefix))
        {
            return std::nullopt;
        }
        auto code = sequence.substr(prefix.size());
        const auto first = code.find_first_not_of(" \t\r\n");
        if (first == std::string_view::npos)
        {
            return std::nullopt;
        }
        code = code.substr(first, code.find_last_not_of(" \t\r\n") - first + 1);
        if (code.front() == '+')
        {
            code.remove_prefix(1);
            if (code.empty() || code.starts_with('-'))
            {
                return std::nullopt;
            }
        }
        int exitCode{};
        const auto [end, error] = std::from_chars(code.data(), code.data() + code.size(), exitCode);
        if (error != std::errc{} || end != code.data() + code.size() || exitCode == 0)
        {
            return std::nullopt;
        }
        return exitCode;
    }

    // Before this tab has a helper, retain only the latest failure identity,
    // never shell text or output. The first prompt after D is its echo.
    struct ColdDiagnostic
    {
        enum class Mode
        {
            Detected,
            Manual,
            Automatic,
        };

        std::string paneId;
        int exitCode;
        Mode mode{ Mode::Detected };
        bool awaitingPrompt{ true };

        [[nodiscard]] bool SupersededBy(std::string_view source, std::string_view sequence) noexcept
        {
            if (source != paneId)
            {
                return false;
            }
            if (sequence == "osc:133;A" && awaitingPrompt)
            {
                awaitingPrompt = false;
                return false;
            }
            return sequence == "osc:133;A" || sequence == "osc:133;C" || sequence.starts_with("osc:133;D;");
        }
    };

    [[nodiscard]] constexpr bool HasDiagnostics(const State state) noexcept
    {
        return state == State::Detected ||
               state == State::Pending ||
               state == State::Review;
    }

    [[nodiscard]] constexpr bool ShouldShowDiagnostics(const State state, const bool detectionEnabled) noexcept
    {
        return detectionEnabled && HasDiagnostics(state);
    }
}
