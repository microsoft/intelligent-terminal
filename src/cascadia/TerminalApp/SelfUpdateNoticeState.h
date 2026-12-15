// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <atomic>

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
            Dismissed,
        };

        State Get() const noexcept { return _state.load(); }
        bool BeginCheck() noexcept { return _transition(State::Idle, State::Checking); }
        void CompleteCheck(const bool available) noexcept { _transition(State::Checking, available ? State::Available : State::Unavailable); }
        bool BeginPreparation() noexcept { return _transition(State::Available, State::Preparing); }
        void EndPreparation() noexcept { _transition(State::Preparing, State::Available); }
        void Dismiss() noexcept { _state.store(State::Dismissed); }

    private:
        // Late asynchronous completion cannot move a dismissed notice back to
        // Available; every non-dismiss transition names its expected old state.
        bool _transition(State from, const State to) noexcept { return _state.compare_exchange_strong(from, to); }
        std::atomic<State> _state{ State::Idle };
    };
}
