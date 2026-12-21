// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <charconv>
#include <deque>
#include <string_view>
#include <vector>
#include <wil/resource.h>

namespace TerminalApp::ShellDiagnostics
{
    enum class Status { Unknown, Zero, Nonzero };
    enum class Helper { Unknown, Informational, Trigger, Conflict };

    struct Record
    {
        uint64_t sequence;
        uint64_t completion;
        uint64_t elapsedMs;
        uint32_t pane;
        Status status;
        bool published;
        Helper helper;
        bool isGroup;
        bool visible;
    };

    // Owned by one page on the UI thread. Only Record crosses the snapshot
    // boundary. The pane lookup and single-use reply handles expire on eviction.
    class Timeline
    {
    public:
        static constexpr size_t Capacity = 128;

        std::wstring Observe(std::string_view pane, std::string_view mark)
        {
            if (pane.empty() || !(mark == "D" || mark.starts_with("D;")))
            {
                return {};
            }
            auto& entry = _append(pane);
            entry.record.status = _parse(mark);
            GUID guid{};
            wchar_t text[40]{};
            if (FAILED(CoCreateGuid(&guid)) || !StringFromGUID2(guid, text, ARRAYSIZE(text)))
            {
                return {};
            }
            const std::wstring id{ text + 1, 36 };
            entry.id = id;
            const auto prefix = L"Local\\IT.Shell." + id;
            entry.trigger.reset(CreateEventW(nullptr, TRUE, FALSE, (prefix + L".trigger").c_str()));
            entry.informational.reset(CreateEventW(nullptr, TRUE, FALSE, (prefix + L".informational").c_str()));
            return id;
        }

        void Published(std::wstring_view id, bool published) noexcept
        {
            for (auto it = _entries.rbegin(); it != _entries.rend(); ++it)
            {
                if (!id.empty() && it->id == id)
                {
                    it->record.published = published;
                    break;
                }
            }
        }

        void DetectedGroup(std::string_view pane, bool visible, std::wstring_view id)
        {
            if (pane.empty())
            {
                return;
            }
            uint64_t completion = 0;
            if (!id.empty())
            {
                for (const auto& entry : _entries)
                {
                    if (entry.id == id && entry.key == pane)
                    {
                        completion = entry.record.sequence;
                        break;
                    }
                }
            }
            if (!_entries.empty())
            {
                const auto& last = _entries.back();
                if (last.record.isGroup && last.key == pane && last.record.visible == visible && last.record.completion == completion)
                {
                    return;
                }
            }
            auto& entry = _append(pane);
            entry.record.isGroup = true;
            entry.record.completion = completion;
            entry.record.visible = visible;
        }

        std::vector<Record> Snapshot() const
        {
            std::vector<Record> result;
            result.reserve(_entries.size());
            for (const auto& entry : _entries)
            {
                auto record = entry.record;
                const bool trigger = entry.trigger && WaitForSingleObject(entry.trigger.get(), 0) == WAIT_OBJECT_0;
                const bool info = entry.informational && WaitForSingleObject(entry.informational.get(), 0) == WAIT_OBJECT_0;
                record.helper = trigger ? (info ? Helper::Conflict : Helper::Trigger) :
                                          (info ? Helper::Informational : Helper::Unknown);
                result.push_back(record);
            }
            return result;
        }

    private:
        struct Entry
        {
            Record record{};
            std::string key;
            std::wstring id;
            wil::unique_handle trigger;
            wil::unique_handle informational;
        };

        std::deque<Entry> _entries;
        uint64_t _sequence{};
        uint32_t _nextPane{};
        const uint64_t _start{ GetTickCount64() };

        Entry& _append(std::string_view pane)
        {
            uint32_t alias = 0;
            for (const auto& previous : _entries)
            {
                if (previous.key == pane)
                {
                    alias = previous.record.pane;
                    break;
                }
            }
            if (_entries.size() == Capacity)
            {
                _entries.pop_front();
            }
            auto& entry = _entries.emplace_back();
            entry.key = pane;
            entry.record.pane = alias ? alias : ++_nextPane;
            entry.record.sequence = ++_sequence;
            entry.record.elapsedMs = GetTickCount64() - _start;
            return entry;
        }

        static Status _parse(std::string_view mark) noexcept
        {
            if (mark.size() <= 2)
            {
                return Status::Unknown;
            }
            int32_t value{};
            const auto end = mark.data() + mark.size();
            const auto [ptr, ec] = std::from_chars(mark.data() + 2, end, value);
            if (ec != std::errc{} || ptr != end)
            {
                return Status::Unknown;
            }
            return value == 0 ? Status::Zero : Status::Nonzero;
        }
    };
}
