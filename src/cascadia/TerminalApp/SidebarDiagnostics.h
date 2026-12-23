// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <array>
#include <cstdint>
#include <string_view>

namespace TerminalApp::Diagnostics
{
    // UI-thread only. The activation serial is page-local, not a session or receipt ID.
    struct Sidebar
    {
        enum class Event
        {
            TabAdded, TabRemoved, PaneClosed, PaneFailed, DuplicateEnd,
            ActivationRequested, ReceiptQuery, CliLaunched, AgentAccepted, FocusAccepted,
            OtherAccepted, Rejected, Pending, Unknown, StaleActivation,
            RefreshDiscarded, Loading, Ready, Error, Timeout, InvalidResponse, Cancelled, MasterUnavailable,
            Idle, Working, Attention, Ended, Historical, OtherStatus,
            ResumeAlreadyInProgress, LaunchedButNotAccepted
        };

        struct Record
        {
            Event event;
            uint64_t operation;
            uint64_t elapsedMs;
        };

        void Observe(Event event, uint64_t operation = 0) noexcept
        {
            records[total % records.size()] = { event, operation, GetTickCount64() - started };
            ++total;
        }

        void Status(std::string_view status) noexcept
        {
            Observe(status == "Idle" ? Event::Idle :
                    status == "Working" ? Event::Working :
                    status == "Attention" ? Event::Attention :
                    status == "Ended" ? Event::Ended :
                    status == "Historical" ? Event::Historical : Event::OtherStatus);
        }

        uint64_t started{ GetTickCount64() };
        uint64_t total{};
        std::array<Record, 64> records{};
        uint32_t tabs{}, stripTabs{}, listTabs{}, visibleContainers{}, collapsedContainers{};
        uint32_t historyRows{}, projectedRows{}, idle{}, working{}, attention{}, ended{}, historical{};
        bool vertical{}, switching{}, search{}, agentsOnly{}, historyEnabled{}, expanded{}, ready{}, refreshing{};
    };
}
