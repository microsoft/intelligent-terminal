// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <atomic>
#include <chrono>
#include <optional>
#include <string>
#include <string_view>
#include <utility>

namespace TerminalApp
{
    // Native presentation policy only. The update engine and installer are Rust.
    // One instance belongs to the app process, not to an individual window.
    class SelfUpdateNoticeState
    {
    public:
        enum class State
        {
            Idle,
            Checking,
            Unavailable,
            Available,
            Preparing,
            PreparingFromReminderMenu,
            Dismissed,
        };

        enum class InstallSource
        {
            Sidebar,
            ReminderMenu,
        };

        using UtcTime = std::chrono::sys_time<std::chrono::milliseconds>;
        struct Reminder
        {
            std::wstring version;
            UtcTime expires;
        };
        enum class SnoozeResult
        {
            Ignored,
            Saved,
            SaveFailed,
        };

        explicit SelfUpdateNoticeState(UtcTime (*now)() = _SystemUtcNow) noexcept :
            _now{ now } {}

        State Get() const noexcept { return _state.load(); }
        bool BeginCheck() noexcept { return _transition(State::Idle, State::Checking); }
        void CompleteCheck(const bool available) noexcept { _transition(State::Checking, available ? State::Available : State::Unavailable); }
        bool BeginPreparation(const InstallSource source = InstallSource::Sidebar, const bool snoozed = false) noexcept
        {
            const auto fromReminderMenu = source == InstallSource::ReminderMenu;
            return fromReminderMenu == snoozed &&
                   _transition(State::Available, fromReminderMenu ? State::PreparingFromReminderMenu : State::Preparing);
        }
        bool IsPreparing() const noexcept
        {
            const auto state = Get();
            return state == State::Preparing || state == State::PreparingFromReminderMenu;
        }
        void EndPreparation() noexcept
        {
            if (!_transition(State::Preparing, State::Available))
            {
                _transition(State::PreparingFromReminderMenu, State::Available);
            }
        }
        void Dismiss() noexcept { _state.store(State::Dismissed); }

        bool IsSnoozed(const bool automatic, const std::wstring_view version, const std::optional<Reminder>& reminder) const noexcept
        {
            return !automatic && !version.empty() && reminder && reminder->version == version &&
                   reminder->expires > UtcTime{} && _now() < reminder->expires;
        }

        template<typename Save>
        SnoozeResult Snooze(const bool automatic, const std::wstring_view version, std::optional<Reminder>& reminder, Save&& save)
        {
            if (automatic || Get() != State::Available || version.empty() || IsSnoozed(false, version, reminder))
            {
                return SnoozeResult::Ignored;
            }
            Reminder record{ std::wstring{ version }, _now() + std::chrono::days{ 30 } };
            if (!save(record))
            {
                return SnoozeResult::SaveFailed;
            }
            reminder = std::move(record);
            return SnoozeResult::Saved;
        }

    private:
        static UtcTime _SystemUtcNow() noexcept { return std::chrono::floor<std::chrono::milliseconds>(std::chrono::system_clock::now()); }
        UtcTime (*_now)();
        // Late asynchronous completion cannot move a dismissed notice back to
        // Available; every non-dismiss transition names its expected old state.
        bool _transition(State from, const State to) noexcept { return _state.compare_exchange_strong(from, to); }
        std::atomic<State> _state{ State::Idle };
    };
}
