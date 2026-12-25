// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include "ProgramStatusPresentation.h"

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <span>
#include <vector>

// Value-only policy shared by pane chrome, the tab menu and both tab layouts.
// Never hold a control or sample a terminal buffer to draw a layout icon.
namespace Microsoft::Terminal::PanePresentation
{
    enum class Hidden : uint8_t
    {
        No,
        Manual,
        RunningBatch,
    };

    enum class Action : uint8_t
    {
        Hide,
        HideRunning,
        Restore,
        ShowOnly,
        RestoreBatch,
        RestoreAll,
    };

    enum class Activity : uint8_t
    {
        None,
        Idle,
        Working,
        Attention,
        Error,
        Done,
        Paused,
        Exited,
    };

    constexpr bool NeedsAttention(const Activity activity) noexcept
    {
        return activity == Activity::Attention || activity == Activity::Error;
    }

    // The caller supplies the *admitted* agent state for this connection (not
    // the label displayed by a provider). Never infer activity from a spinner:
    // the same pane may contain a working task and a blocked descendant.
    inline Activity Resolve(const ProgramStatusPresentation::PaneStatus& status,
                            const std::string_view agent,
                            const uint64_t legacyState)
    {
        using namespace ProgramStatusPresentation;
        const auto category = Reduce(std::span{ &status, 1 }).category;
        switch (category)
        {
        case Category::InputRequest:
        case Category::Blocked:
        case Category::Attention:
            return Activity::Attention;
        case Category::Working:
            return Activity::Working;
        case Category::Error:
            return Activity::Error;
        default:
            break;
        }
        // Observed remains true after Clear. Only a lease/authority, not that
        // historical fact, can suppress a *new* legacy progress receipt.
        if (!status.nativeLeaseActive && !status.SuppressesLegacyBadge())
        {
            if (agent == "Attention")
            {
                return Activity::Attention;
            }
            if (agent == "Error")
            {
                return Activity::Error;
            }
            if (agent == "Working")
            {
                return Activity::Working;
            }
            switch (legacyState)
            {
            case 1:
            case 3:
                return Activity::Working;
            case 2:
                return Activity::Error;
            case 4:
                return Activity::Paused;
            }
        }
        if (category == Category::Done || agent == "Complete")
        {
            return Activity::Done;
        }
        return status.canonicalIdle || status.taskState == "idle" || agent == "Idle" ? Activity::Idle : Activity::None;
    }

    struct Entry
    {
        uint32_t id;
        Hidden hidden;
        Activity activity;
    };

    // Changes are computed against the original set, before changing XAML or
    // focus. The caller resolves preferred to a visible MRU leaf, not a group.
    inline size_t Plan(const std::span<Entry> entries, const Action action, const uint32_t target, const uint32_t preferred)
    {
        const auto shown = std::ranges::count(entries, Hidden::No, &Entry::hidden);
        const auto running = std::ranges::count_if(entries, [](const auto& e) {
            return e.hidden == Hidden::No && e.activity == Activity::Working;
        });
        const auto requested = std::ranges::find(entries, target, &Entry::id);
        if ((action == Action::ShowOnly || action == Action::Restore || action == Action::Hide) && requested == entries.end())
        {
            return 0;
        }
        auto keep = std::ranges::find(entries, preferred, &Entry::id);
        if (keep == entries.end() || keep->hidden != Hidden::No)
        {
            keep = std::ranges::find(entries, Hidden::No, &Entry::hidden);
        }
        size_t changes = 0;
        for (auto& e : entries)
        {
            const auto old = e.hidden;
            switch (action)
            {
            case Action::Hide:
                if (e.id == target && shown > 1 && old == Hidden::No)
                {
                    e.hidden = Hidden::Manual;
                }
                break;
            case Action::HideRunning:
                if (old == Hidden::No && e.activity == Activity::Working && (running != shown || e.id != keep->id))
                {
                    e.hidden = Hidden::RunningBatch;
                }
                break;
            case Action::ShowOnly:
                if (old == Hidden::No && e.id != target)
                {
                    e.hidden = Hidden::Manual;
                }
                [[fallthrough]];
            case Action::Restore:
                if (e.id == target)
                {
                    e.hidden = Hidden::No;
                }
                break;
            case Action::RestoreBatch:
                if (old == Hidden::RunningBatch)
                {
                    e.hidden = Hidden::No;
                }
                break;
            case Action::RestoreAll:
                e.hidden = Hidden::No;
                break;
            }
            changes += e.hidden != old;
        }
        return changes;
    }

    // Postorder. A leaf carries a pane content ID. A branch splits the first
    // child's fraction off the left (columns) or top (rows) of its rectangle.
    struct Node
    {
        uint32_t id{};
        size_t first{};
        size_t second{};
        bool columns{};
        float fraction{};
        bool operator==(const Node&) const = default;
    };

    struct Rect
    {
        int x;
        int y;
        int width;
        int height;
        bool operator==(const Rect&) const = default;
    };

    struct Tile
    {
        uint32_t id;
        Rect rect;
        bool operator==(const Tile&) const = default;
    };

    inline std::vector<Tile> Arrange(const std::span<const Node> tree, const int width, const int height, const int minimum = 3, const int gap = 1)
    {
        std::vector<Tile> result;
        if (tree.empty() || width <= 0 || height <= 0)
        {
            return result;
        }
        const auto count = (tree.size() + 1) / 2;
        result.reserve(count);
        std::vector<Rect> boxes(tree.size());
        // Each attempt is two linear passes, even for a very unbalanced tree.
        for (const auto [cell, space] : { std::pair{ minimum, gap }, { 2, 1 }, { 2, 0 }, { 1, 0 } })
        {
            for (size_t i = 0; i < tree.size(); ++i)
            {
                const auto& n = tree[i];
                const auto a = boxes[n.first];
                const auto b = boxes[n.second];
                boxes[i] = n.id      ? Rect{ 0, 0, cell, cell } :
                           n.columns ? Rect{ 0, 0, a.width + b.width + space, std::max(a.height, b.height) } :
                                       Rect{ 0, 0, std::max(a.width, b.width), a.height + b.height + space };
            }
            if (boxes.back().width > width || boxes.back().height > height)
            {
                continue;
            }
            boxes.back() = { 0, 0, width, height };
            for (size_t i = tree.size(); i-- > 0;)
            {
                const auto& n = tree[i];
                const auto r = boxes[i];
                if (n.id)
                {
                    result.push_back({ n.id, r });
                    continue;
                }
                const auto dimension = n.columns ? &Rect::width : &Rect::height;
                const auto offset = n.columns ? &Rect::x : &Rect::y;
                const auto span = r.*dimension - space;
                const auto fraction = std::isfinite(n.fraction) && n.fraction > 0 && n.fraction < 1 ? n.fraction : 0.5f;
                const auto split = std::clamp(static_cast<int>(std::lround(static_cast<double>(span) * fraction)),
                                              boxes[n.first].*dimension, span - boxes[n.second].*dimension);
                auto& a = boxes[n.first];
                auto& b = boxes[n.second];
                a = b = r;
                a.*dimension = split;
                b.*dimension = span - split;
                b.*offset += split + space;
            }
            std::ranges::reverse(result);
            return result;
        }

        // A long chain may exhaust one axis even when we have enough pixels.
        // Only share a pixel once the entire surface is full. Keep every ID in
        // the result so the renderer can preserve attention in a shared tile.
        const auto slots = std::min(count, static_cast<size_t>(width) * height);
        const auto columns = std::clamp(static_cast<int>(std::ceil(std::sqrt(static_cast<double>(slots) * width / height))), 1, width);
        const auto rows = (static_cast<int>(slots) + columns - 1) / columns;
        for (const auto& n : tree)
        {
            if (n.id)
            {
                const auto index = static_cast<int>(result.size() * slots / count);
                const auto x = index % columns;
                const auto y = index / columns;
                result.push_back({ n.id, { x * width / columns, y * height / rows,
                                           (x + 1) * width / columns - x * width / columns,
                                           (y + 1) * height / rows - y * height / rows } });
            }
        }
        return result;
    }
}
