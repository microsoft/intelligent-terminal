// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <algorithm>
#include <array>
#include <cstdint>
#include <wil/resource.h>
#include <memory>
#include "CoreDiagnostics.h"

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

    using Version = std::array<uint16_t, 4>;

    enum class Source : uint8_t
    {
        Unavailable,
        Missing,
        Read,
        Busy,
        Unsupported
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

    struct Run
    {
        Version version{};
        Trail trail;
        uint64_t started{};
        bool shutdown{};
        bool degraded{};
        std::shared_ptr<const CoreDiagnostics::History> core;
    };

    struct Snapshot
    {
        Version version{};
        Trail current;
        std::array<Run, 20> history{};
        uint32_t count{};
        uint32_t invalidSlots{};
        uint32_t omitted{};
        Source source{ Source::Unavailable };
        bool recording{};
    };

    // One exclusive package-local writer. A concurrent host keeps live events
    // only; it must not interpret an active writer as a terminated process.
    class Journal
    {
    public:
        static uint64_t Now() noexcept
        {
            FILETIME time{};
            GetSystemTimeAsFileTime(&time);
            return (static_cast<uint64_t>(time.dwHighDateTime) << 32 | time.dwLowDateTime) / 10000000;
        }

        void Start(const wchar_t* path, const Version version, const uint64_t now = Now()) noexcept
        {
            const auto lock = _lock.lock_exclusive();
            if (_started)
            {
                return;
            }
            _started = true;
            _state.version = version;
            _frame.version = version;
            _frame.started = now;
            _file.reset(CreateFileW(path, GENERIC_READ | GENERIC_WRITE, 0, nullptr, OPEN_ALWAYS, FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
            if (!_file)
            {
                if (GetLastError() == ERROR_SHARING_VIOLATION)
                {
                    _state.source = Source::Busy;
                }
                return;
            }
            BY_HANDLE_FILE_INFORMATION info{};
            if (!GetFileInformationByHandle(_file.get(), &info) || info.nNumberOfLinks != 1 ||
                (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT))
            {
                _file.reset();
                return;
            }
            std::unique_ptr<Slots> slots{ new (std::nothrow) Slots{} };
            if (!slots)
            {
                _file.reset();
                return;
            }
            if (info.nFileSizeHigh || info.nFileSizeLow > sizeof(Slots))
            {
                _state.source = Source::Unsupported;
                _file.reset();
                return;
            }
            DWORD bytes{};
            if (!ReadFile(_file.get(), slots->data(), sizeof(Slots), &bytes, nullptr) || bytes != info.nFileSizeLow)
            {
                _file.reset();
                return;
            }
            _state.source = bytes ? Source::Read : Source::Missing;
            if (!_restore(*slots, bytes))
            {
                _file.reset();
                return;
            }
            // Seed both copies so even the first interrupted observation has a fallback.
            _save(false);
            _save(false);
        }

        uint32_t OpenPage() noexcept
        {
            const auto lock = _lock.lock_exclusive();
            if (!_file)
            {
                return 0;
            }
            if (_pages < _frame.core.pages.size())
            {
                return ++_pages;
            }
            if (_frame.core.omitted != UINT32_MAX)
            {
                ++_frame.core.omitted;
                _save(false);
            }
            return 0;
        }

        void Checkpoint(uint32_t page, const CoreDiagnostics::Page& snapshot) noexcept
        {
            const auto lock = _lock.lock_exclusive();
            if (_file && page && page <= _pages && snapshot.Valid() && _frame.core.pages[page - 1] != snapshot)
            {
                _frame.core.pages[page - 1] = snapshot;
                _save(false);
            }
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

        Snapshot Read(const uint64_t now = Now()) noexcept
        {
            const auto lock = _lock.lock_shared();
            auto result = _state;
            result.count = 0;
            for (uint32_t i = 0; i < _state.count; ++i)
            {
                const auto& run = _state.history[i];
                if (_recent(now, run.started))
                {
                    result.history[result.count++] = run;
                }
                else
                {
                    ++result.omitted;
                }
            }
            return result;
        }

    private:
        struct Frame
        {
            uint64_t order{};
            uint64_t started{};
            CoreDiagnostics::History core{};
            Version version{};
            uint32_t revision{};
            uint32_t shutdown{};
            Trail trail{};
            uint32_t format{};
            uint32_t reserved{};
            uint32_t checksum{};

            // Detect interrupted writes. Never export the checksum or raw frame.
            uint32_t Compute() const noexcept
            {
                uint32_t result = 0;
                const auto data = reinterpret_cast<const unsigned char*>(this);
                for (size_t i = 0; i < offsetof(Frame, checksum); ++i)
                {
                    result = result * 31 + data[i];
                }
                return result;
            }

            bool Valid() const noexcept
            {
                if (format != 3 || !core.Valid() || reserved || !order || order == UINT64_MAX || !started || !revision ||
                    shutdown > 1 || checksum != Compute() || (trail.dropped && trail.events.back() == Event{}))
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
        static_assert(sizeof(Frame) == 3304 && offsetof(Frame, checksum) == 3300);
        using Slot = std::array<Frame, 2>;
        using Slots = std::array<Slot, 21>;

        static bool _recent(uint64_t now, uint64_t started) noexcept
        {
            return started <= now && now - started < 7 * 86400;
        }

        bool _write(const void* data, DWORD size, uint32_t offset) noexcept
        {
            LARGE_INTEGER position{};
            position.QuadPart = offset;
            DWORD bytes{};
            return SetFilePointerEx(_file.get(), position, nullptr, FILE_BEGIN) &&
                   WriteFile(_file.get(), data, size, &bytes, nullptr) && bytes == size;
        }

        // Each pair holds alternate revisions of one writer. Never order by
        // package version or wall clock: both can go backwards.
        bool _restore(Slots& slots, DWORD bytes) noexcept
        {
            // Check compatibility before changing any slot, even an invalid one.
            for (const auto& pair : slots)
            {
                for (const auto& frame : pair)
                {
                    if (frame.format > 3 && frame.checksum == frame.Compute())
                    {
                        _state.source = Source::Unsupported;
                        return false;
                    }
                }
            }
            std::array<size_t, std::tuple_size_v<Slots>> order{};
            std::array<bool, std::tuple_size_v<Slots>> degraded{};
            size_t count = 0;
            for (size_t i = 0; i * sizeof(Slot) < bytes; ++i)
            {
                auto& pair = slots[i];
                const auto remaining = bytes - i * sizeof(Slot);
                const auto complete = remaining >= sizeof(Slot);
                if (complete && std::all_of(pair.begin(), pair.end(), [](const Frame& f) {
                        const auto data = reinterpret_cast<const unsigned char*>(&f);
                        return std::all_of(data, data + sizeof(f), [](auto b) { return b == 0; });
                    }))
                {
                    continue;
                }
                const auto valid = [&](const Frame& f) {
                    return f.Valid() && (f.order - 1) % slots.size() == i;
                };
                const bool a = remaining >= sizeof(Frame) && valid(pair[0]);
                const bool b = complete && valid(pair[1]);
                if (!a || !b || pair[0].order != pair[1].order || pair[0].version != pair[1].version ||
                    pair[0].started != pair[1].started || std::max(pair[0].revision, pair[1].revision) - std::min(pair[0].revision, pair[1].revision) != 1)
                {
                    ++_state.invalidSlots;
                    degraded[i] = true;
                }
                if (!a && !b)
                {
                    // Discard only an unusable slot, never an unrecognized format.
                    const Slot empty{};
                    if (!_write(&empty, sizeof(empty), static_cast<uint32_t>(i * sizeof(Slot))))
                    {
                        return false;
                    }
                    continue;
                }
                if (!a || (b && (pair[1].order > pair[0].order ||
                                 (pair[1].order == pair[0].order && pair[1].revision > pair[0].revision))))
                {
                    pair[0] = pair[1];
                }
                order[count++] = i;
            }
            std::sort(order.begin(), order.begin() + count, [&](auto a, auto b) { return slots[a][0].order > slots[b][0].order; });
            _frame.order = count ? slots[order[0]][0].order + 1 : 1;
            _offset = static_cast<uint32_t>(((_frame.order - 1) % slots.size()) * sizeof(Slot));
            std::array<Version, 3> versions{ _frame.version };
            size_t used = 1;
            for (size_t n = 0; n < count; ++n)
            {
                const auto i = order[n];
                const auto& f = slots[i][0];
                if (f.started > _frame.started)
                {
                    // A clock correction is not evidence that a run expired.
                    ++_state.omitted;
                    continue;
                }
                const auto end = versions.begin() + used;
                const auto unseen = std::find(versions.begin(), end, f.version) == end;
                if (!_recent(_frame.started, f.started) || (unseen && used == versions.size()) ||
                    i * sizeof(Slot) == _offset || _state.count == _state.history.size())
                {
                    ++_state.omitted;
                    const Slot empty{};
                    if (!_write(&empty, sizeof(empty), static_cast<uint32_t>(i * sizeof(Slot))))
                    {
                        return false;
                    }
                    continue;
                }
                if (unseen)
                {
                    versions[used++] = f.version;
                }
                try
                {
                    _state.history[_state.count++] = { f.version, f.trail, f.started, f.shutdown != 0, degraded[i],
                                                       std::make_shared<const CoreDiagnostics::History>(f.core) };
                }
                catch (const std::bad_alloc&)
                {
                    ++_state.omitted;
                    return false;
                }
            }
            return true;
        }

        void _save(bool shutdown) noexcept
        {
            if (_file)
            {
                _frame.format = 3;
                _frame.trail = _state.current;
                _frame.shutdown = shutdown;
                ++_frame.revision;
                _frame.checksum = _frame.Compute();
                _state.recording = _frame.revision && _write(&_frame, sizeof(Frame), _offset + (_frame.revision % 2 ? 0u : static_cast<uint32_t>(sizeof(Frame))));
                if (!_state.recording)
                {
                    _file.reset();
                }
            }
        }

        wil::srwlock _lock;
        wil::unique_hfile _file;
        Snapshot _state;
        Frame _frame;
        uint32_t _offset{};
        uint32_t _pages{};
        bool _started{};
    };

    inline Journal journal;
}
