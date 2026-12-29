// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include "FreDiagnostics.h"
#include "ShellDiagnostics.h"
#include "StartupDiagnostics.h"
#include <array>

namespace TerminalApp::CoreDiagnostics
{
    // The first 73 append-only startup tags end at HelperClosedUnboundPane.
    // Later tags can carry unrelated flags instead of a connection ordinal.
    inline bool ValidStartup(uint64_t word) noexcept
    {
        const auto tag = static_cast<uint8_t>(word);
        const auto attempt = static_cast<uint8_t>(word >> 8);
        if (tag == 3 || tag == 4)
        {
            return attempt != 0;
        }
        return tag >= 1 && tag <= 73 && attempt <= (tag >= 34 && tag <= 37 ? 3 : 0);
    }

    struct Channel
    {
        std::array<uint64_t, 64> words{};
        uint32_t count{}, missing{}, acquired{}, available{};
        bool operator==(const Channel&) const = default;
    };

    struct Shell
    {
        uint32_t pane{}, status{}, helper{}, published{}, group{}, visible{}, completion{}, elapsedMs{};
        bool operator==(const Shell&) const = default;
    };

    struct Page
    {
        std::array<Channel, 2> channels{};
        std::array<Shell, 16> shell{};
        uint32_t checkpoint{}, phase{}, problem{}, policy{}, saves{}, handled{}, failed{};
        uint32_t helpers{}, evicted{}, records{}, dropped{}, reserved{};
        bool operator==(const Page&) const = default;

        bool Valid() const noexcept
        {
            if (!checkpoint || checkpoint > 2 || phase > 11 || problem > 4 || policy > 3 || handled > 1 || failed > 1 ||
                helpers > channels.size() || records > shell.size() || reserved)
            {
                return false;
            }
            for (size_t i = 0; i < channels.size(); ++i)
            {
                const auto& c = channels[i];
                if (c.acquired > 1 || c.available > 1 || c.count > c.words.size() || (i >= helpers && c != Channel{}))
                {
                    return false;
                }
                for (size_t j = 0; j < c.words.size(); ++j)
                {
                    if (j < c.count ? !ValidStartup(c.words[j]) : c.words[j] != 0)
                    {
                        return false;
                    }
                }
            }
            for (size_t i = 0; i < shell.size(); ++i)
            {
                const auto& s = shell[i];
                if (s.status > 2 || s.helper > 3 || s.published > 1 || s.group > 1 || s.visible > 1 ||
                    (i >= records && s != Shell{}) || (s.group ? (s.status || s.helper || s.published) : (s.visible || s.completion)) ||
                    s.completion > i || (s.completion && (shell[s.completion - 1].group || shell[s.completion - 1].pane != s.pane)))
                {
                    return false;
                }
            }
            return true;
        }
    };

    struct History
    {
        std::array<Page, 2> pages{};
        uint32_t omitted{}, reserved{};

        bool Valid() const noexcept
        {
            return !reserved && std::all_of(pages.begin(), pages.end(), [](const Page& p) { return p.checkpoint ? p.Valid() : p == Page{}; });
        }
    };
    static_assert(sizeof(History) == 3240);

    inline uint32_t Bound(uint64_t value) noexcept
    {
        return static_cast<uint32_t>(std::min<uint64_t>(value, UINT32_MAX));
    }

    inline Page Capture(const Diagnostics::FirstRun& fre, const std::vector<ShellDiagnostics::Record>& records,
                        const std::vector<StartupDiagnostics::Snapshot>& channels, uint64_t evicted, bool closing) noexcept
    {
        Page page{};
        page.checkpoint = closing ? 2u : 1u;
        page.phase = static_cast<uint32_t>(fre.phase);
        page.problem = static_cast<uint32_t>(fre.lastProblem);
        page.policy = static_cast<uint32_t>(fre.lastPolicy);
        page.saves = fre.saves;
        page.handled = fre.completionHandled;
        page.failed = fre.settingsWriteFailed;
        const auto skip = channels.size() - std::min(channels.size(), page.channels.size());
        page.evicted = Bound(Bound(evicted) + skip);
        for (size_t i = skip; i < channels.size(); ++i)
        {
            const auto& source = channels[i];
            auto& c = page.channels[page.helpers++];
            c.acquired = source.acquired;
            c.available = source.available;
            c.missing = Bound(source.missing);
            for (const auto word : source.words)
            {
                if (static_cast<uint8_t>(word) > 73)
                {
                    continue;
                }
                if (ValidStartup(word) && c.count < c.words.size())
                {
                    c.words[c.count++] = word;
                }
                else if (c.missing != UINT32_MAX)
                {
                    ++c.missing;
                }
            }
        }
        const auto start = records.size() - std::min(records.size(), page.shell.size());
        for (size_t i = start; i < records.size(); ++i)
        {
            const auto& r = records[i];
            const auto base = records[start].sequence - 1;
            page.dropped = Bound(base);
            auto& s = page.shell[page.records++];
            s.pane = r.pane;
            s.elapsedMs = Bound(r.elapsedMs);
            s.group = r.isGroup;
            if (r.isGroup)
            {
                s.visible = r.visible;
                s.completion = r.completion > base ? Bound(r.completion - base) : 0;
            }
            else
            {
                s.status = static_cast<uint32_t>(r.status);
                s.helper = static_cast<uint32_t>(r.helper);
                s.published = r.published;
            }
        }
        return page;
    }
}
