// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <deque>
#include <vector>
#include <string>
#include <wil/resource.h>

namespace TerminalApp::StartupDiagnostics
{
    using MappedView = wil::unique_any<LONG64*, decltype(&UnmapViewOfFile), UnmapViewOfFile>;
    // One page-owned channel per helper. See tools/wta/src/diagnostics/startup.rs.
    // The first two words are the clock origin and reservation count. Each
    // remaining word is published atomically once; zero means not yet published.
    struct Channel
    {
        static constexpr size_t Capacity = 64;
        static constexpr DWORD Bytes = (Capacity + 2) * sizeof(LONG64);
        wil::unique_handle mapping;
        std::wstring id;
        bool acquired{};
        uint64_t lastDirectoryReport{};
    };

    struct Snapshot
    {
        bool acquired{};
        bool available{};
        uint64_t missing{};
        std::vector<uint64_t> words;
    };

    class Timeline
    {
    public:
        Channel& Begin(const GUID* pane = nullptr)
        {
            if (_channels.size() == 16)
            {
                _channels.pop_front();
                ++_evicted;
            }
            auto& channel = _channels.emplace_back();
            GUID guid{};
            wchar_t text[39]{};
            if ((pane || SUCCEEDED(CoCreateGuid(&guid))) && StringFromGUID2(pane ? *pane : guid, text, ARRAYSIZE(text)))
            {
                const auto name = std::wstring{ pane ? L"Local\\IT.Provider.1." : L"Local\\IT.Startup.1." } + text;
                wil::unique_handle mapping{ CreateFileMappingW(INVALID_HANDLE_VALUE, nullptr, PAGE_READWRITE, 0, Channel::Bytes, name.c_str()) };
                if (mapping && GetLastError() != ERROR_ALREADY_EXISTS)
                {
                    MappedView view{ static_cast<LONG64*>(MapViewOfFile(mapping.get(), FILE_MAP_WRITE, 0, 0, Channel::Bytes)) };
                    if (view)
                    {
                        InterlockedExchange64(view.get(), static_cast<LONG64>(GetTickCount64()));
                        channel.mapping = std::move(mapping);
                        channel.id = text;
                    }

                }
            }
            return channel;
        }

        // UI thread only. Compare successive content requests, not metadata probes.
        // Only the relation (tag 253 in diagnostics/provider.rs) crosses the mapping.
        void ObserveContext(const GUID& pane, const uint64_t generation) noexcept
        {
            wchar_t text[39]{};
            if (!StringFromGUID2(pane, text, ARRAYSIZE(text)))
            {
                return;
            }
            for (auto& channel : _channels)
            {
                if (!channel.mapping || channel.id != text)
                {
                    continue;
                }
                MappedView view{ static_cast<LONG64*>(MapViewOfFile(channel.mapping.get(), FILE_MAP_WRITE, 0, 0, Channel::Bytes)) };
                if (view)
                {
                    const auto previous = std::exchange(channel.lastDirectoryReport, generation);
                    const auto report = !generation ? 0u : !previous ? 1u : previous == generation ? 2u : 3u;
                    const auto slot = InterlockedIncrement64(view.get() + 1);
                    const auto elapsed = GetTickCount64() - static_cast<uint64_t>(InterlockedCompareExchange64(view.get(), 0, 0));
                    if (slot > 0 && slot <= static_cast<LONG64>(Channel::Capacity) && elapsed <= UINT32_MAX)
                    {
                        InterlockedExchange64(view.get() + slot + 1, static_cast<LONG64>((elapsed << 32) | (report << 8) | 253u));
                    }
                }
                return;
            }
        }

        void ForgetPane(const GUID& pane)
        {
            wchar_t text[39]{};
            if (StringFromGUID2(pane, text, ARRAYSIZE(text)))
            {
                _evicted += std::erase_if(_channels, [&](const auto& channel) { return channel.id == text; });
            }
        }

        uint64_t Evicted() const noexcept { return _evicted; }

        std::vector<Snapshot> Read() const
        {
            std::vector<Snapshot> result;
            for (const auto& channel : _channels)
            {
                auto& item = result.emplace_back();
                item.acquired = channel.acquired;
                if (!channel.mapping)
                {
                    continue;
                }
                MappedView view{ static_cast<LONG64*>(MapViewOfFile(channel.mapping.get(), FILE_MAP_WRITE, 0, 0, Channel::Bytes)) };
                if (view)
                {
                    item.available = true;
                    const auto count = static_cast<uint64_t>(InterlockedCompareExchange64(view.get() + 1, 0, 0));
                    for (size_t i = 0; i < Channel::Capacity && i < count; ++i)
                    {
                        const auto word = InterlockedCompareExchange64(view.get() + 2 + i, 0, 0);
                        if (word)
                        {
                            item.words.push_back(static_cast<uint64_t>(word));
                        }
                    }
                    item.missing = count - item.words.size();
                }
            }
            return result;
        }

    private:
        std::deque<Channel> _channels;
        uint64_t _evicted{};
    };
}
