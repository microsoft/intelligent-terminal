// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <array>
#include <wil/resource.h>

namespace TerminalApp::UiDiagnostics
{
    // Append only. Values are private wire ordinals, not window or control IDs.
    enum class Event : uint8_t
    {
        MoveBackward = 1,
        MoveForward,
        SelectionCleared,
        ReorderSynced,
        SelectionStarted,
        SelectionApplied,
        SelectionMenuRequested,
        PlainMenuRequested,
        MenuRejected,
        MenuAccepted,
        PlainFlyoutOpened,
        PlainFlyoutClosed,
        SelectionFlyoutOpened,
        SelectionFlyoutClosed
    };

    enum class Prior : uint8_t
    {
        Unavailable,
        Missing,
        Invalid,
        ShutdownObserved,
        ShutdownNotObserved
    };

    struct Trail
    {
        uint32_t dropped{};
        std::array<Event, 16> events{};

        void Add(Event event) noexcept
        {
            if (events.back() != Event{})
            {
                std::move(events.begin() + 1, events.end(), events.begin());
                events.back() = event;
                if (dropped != UINT32_MAX)
                {
                    ++dropped;
                }
            }
            else
            {
                *std::find(events.begin(), events.end(), Event{}) = event;
            }
        }
    };

    struct Snapshot
    {
        Trail current;
        Trail previous;
        Prior prior{ Prior::Unavailable };
        bool recording{};
    };

    // One exclusive package-local writer. A concurrent host keeps live events
    // only; it must not interpret an active writer as a terminated process.
    class Journal
    {
    public:
        void Start(const wchar_t* path) noexcept
        {
            const auto lock = _lock.lock_exclusive();
            if (_started)
            {
                return;
            }
            _started = true;
            _file.reset(CreateFileW(path, GENERIC_READ | GENERIC_WRITE, 0, nullptr, OPEN_ALWAYS, FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
            BY_HANDLE_FILE_INFORMATION info{};
            if (!_file || !GetFileInformationByHandle(_file.get(), &info) || info.nNumberOfLinks != 1 ||
                (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) || info.nFileSizeHigh || info.nFileSizeLow > sizeof(Frame))
            {
                _file.reset();
                return;
            }
            if (!info.nFileSizeLow)
            {
                _state.prior = Prior::Missing;
            }
            else
            {
                Frame frame{};
                DWORD bytes{};
                if (!ReadFile(_file.get(), &frame, sizeof(frame), &bytes, nullptr))
                {
                    _file.reset();
                    return;
                }
                _state.prior = Prior::Invalid;
                if (bytes == sizeof(frame) && frame.Valid())
                {
                    _state.previous = frame.trail;
                    _state.prior = frame.shutdown ? Prior::ShutdownObserved : Prior::ShutdownNotObserved;
                }
            }
            _save(false);
        }

        void Observe(Event event) noexcept
        {
            const auto lock = _lock.lock_exclusive();
            _state.current.Add(event);
            _save(false);
        }

        void Shutdown() noexcept
        {
            const auto lock = _lock.lock_exclusive();
            _save(true);
            _file.reset();
            _state.recording = false;
        }

        Snapshot Read() noexcept
        {
            const auto lock = _lock.lock_shared();
            return _state;
        }

    private:
        struct Frame
        {
            uint32_t version{ 1 };
            uint32_t shutdown{};
            Trail trail{};
            uint32_t checksum{};

            // Detect interrupted writes. Never export the checksum or raw frame.
            uint32_t Compute() const noexcept
            {
                uint32_t result = (version * 31 + shutdown) * 31 + trail.dropped;
                for (const auto event : trail.events)
                {
                    result = result * 31 + static_cast<uint8_t>(event);
                }
                return result;
            }

            bool Valid() const noexcept
            {
                if (version != 1 || shutdown > 1 || checksum != Compute() || (trail.dropped && trail.events.back() == Event{}))
                {
                    return false;
                }
                bool end = false;
                for (const auto event : trail.events)
                {
                    if (event > Event::SelectionFlyoutClosed || (end && event != Event{}))
                    {
                        return false;
                    }
                    end = event == Event{};
                }
                return true;
            }
        };
        static_assert(sizeof(Frame) == 32);

        void _save(bool shutdown) noexcept
        {
            if (_file)
            {
                Frame frame;
                frame.trail = _state.current;
                frame.shutdown = shutdown;
                frame.checksum = frame.Compute();
                DWORD bytes{};
                _state.recording = SetFilePointerEx(_file.get(), {}, nullptr, FILE_BEGIN) &&
                                   WriteFile(_file.get(), &frame, sizeof(frame), &bytes, nullptr) && bytes == sizeof(frame);
                if (!_state.recording)
                {
                    _file.reset();
                }
            }
        }

        wil::srwlock _lock;
        wil::unique_hfile _file;
        Snapshot _state;
        bool _started{};
    };

    inline Journal journal;
}
