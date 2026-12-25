// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <algorithm>
#include <array>
#include <cstdint>
#include <optional>
#include <span>
#include <string>
#include <string_view>

namespace Microsoft::Terminal::ProgramStatusPresentation
{
    enum class Category
    {
        None,
        Idle,
        Done,
        Working,
        Attention,
        Error,
        Blocked,
        InputRequest,
    };

    enum class DescriptionSource
    {
        None,
        Message,
        Title,
        InputMessage,
    };

    struct PaneStatus
    {
        bool observed{};
        bool nativeLeaseActive{};
        uint32_t working{};
        uint32_t blocked{};
        uint32_t unseenDone{};
        uint32_t unseenError{};
        bool canonicalInput{};
        bool canonicalAttention{};
        bool connectionError{};
        std::optional<uint32_t> progress;
        bool canonicalWorking{};
        std::string taskState;
        std::string blockKind;
        std::wstring title;
        std::wstring message;
        std::wstring inputMessage;
        uint32_t error{};
        bool oscOwned{};
        bool suppressLegacyProgress{};
        bool canonicalIdle{};
        std::string agentActivity; // Admitted, connection-scoped fallback, never display text.

        bool SuppressesLegacyBadge() const noexcept { return oscOwned || suppressLegacyProgress; }

        bool operator==(const PaneStatus&) const = default;
    };

    struct Summary
    {
        Category category{ Category::None };
        uint32_t workingPanes{};
        uint32_t blockedPanes{};
        uint32_t completedPanes{};
        uint32_t errorPanes{};
        std::optional<uint32_t> progress;
        std::string blockKind;
        std::wstring description;
        DescriptionSource source{};
        bool representsTask{};
    };

    inline std::wstring DisplayText(const std::wstring_view text)
    {
        std::wstring result;
        result.reserve(text.size());
        for (const auto ch : text)
        {
            // Remove bidi controls, not language-shaping joiners or natural RTL text.
            if (ch >= 0x20 && !(ch >= 0x7f && ch <= 0x9f) && ch != 0x2028 && ch != 0x2029 &&
                ch != 0x061c && ch != 0x200e && ch != 0x200f &&
                !(ch >= 0x202a && ch <= 0x202e) && !(ch >= 0x2066 && ch <= 0x2069))
            {
                result.push_back(ch);
            }
        }
        return result;
    }

    inline bool SameDisplayText(const std::wstring_view left, const std::wstring_view right)
    {
        const auto trim = [](std::wstring_view text) {
            constexpr std::wstring_view spaces{ L" \u00a0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u202f\u205f\u3000" };
            const auto first = text.find_first_not_of(spaces);
            return first == text.npos ? std::wstring_view{} : text.substr(first, text.find_last_not_of(spaces) - first + 1);
        };
        return trim(DisplayText(left)) == trim(DisplayText(right));
    }

    inline Summary Reduce(const std::span<const PaneStatus> panes)
    {
        Summary result;
        bool observed = false;
        bool input = false;
        bool attention = false;
        bool connectionError = false;
        bool unreportedWorking = false;
        uint32_t workingRecords = 0;
        for (const auto& pane : panes)
        {
            observed = observed || pane.observed;
            input = input || pane.canonicalInput;
            attention = attention || pane.canonicalAttention;
            connectionError = connectionError || pane.connectionError;
            unreportedWorking = unreportedWorking || (pane.canonicalWorking && pane.working == 0);
            result.workingPanes += pane.working != 0 || pane.canonicalWorking;
            result.blockedPanes += pane.blocked != 0;
            result.completedPanes += pane.unseenDone != 0;
            result.errorPanes += pane.error != 0 || pane.taskState == "error" || pane.unseenError != 0 || pane.connectionError;
            workingRecords += pane.working;
            if (pane.working == 1 && pane.progress && *pane.progress <= 100)
            {
                result.progress = pane.progress;
            }
        }
        if (workingRecords != 1 || unreportedWorking || result.blockedPanes != 0 || input || attention || connectionError || result.errorPanes != 0)
        {
            result.progress.reset();
        }
        result.category = input                 ? Category::InputRequest :
                          connectionError       ? Category::Error :
                          result.blockedPanes   ? Category::Blocked :
                          attention             ? Category::Attention :
                          result.workingPanes   ? Category::Working :
                          result.errorPanes     ? Category::Error :
                          result.completedPanes ? Category::Done :
                          observed              ? Category::Idle :
                                                  Category::None;
        for (const auto& pane : panes)
        {
            const auto request = result.category == Category::InputRequest && pane.canonicalInput;
            const auto genericAttention = result.category == Category::Attention && pane.canonicalAttention;
            if (request || genericAttention)
            {
                result.description = DisplayText(pane.inputMessage);
                result.source = result.description.empty() ? DescriptionSource::None : DescriptionSource::InputMessage;
                break;
            }
            const auto matches = (result.category == Category::Blocked && pane.taskState == "blocked") ||
                                 (result.category == Category::Working && pane.taskState == "working") ||
                                 (result.category == Category::Error && !connectionError && pane.taskState == "error") ||
                                 (result.category == Category::Done && pane.taskState == "done") ||
                                 (result.category == Category::Idle && pane.taskState == "idle");
            if (matches)
            {
                result.blockKind = pane.blockKind;
                result.representsTask = true;
                result.description = DisplayText(pane.message.empty() ? pane.title : pane.message);
                if (!result.description.empty())
                {
                    result.source = pane.message.empty() ? DescriptionSource::Title : DescriptionSource::Message;
                }
                break;
            }
        }
        return result;
    }

    inline std::wstring FormatPaneCounts(const std::span<const PaneStatus> panes, const auto& label)
    {
        constexpr std::array order{ Category::Working, Category::InputRequest, Category::Blocked, Category::Attention, Category::Error, Category::Done, Category::Idle };
        std::array<size_t, order.size()> counts{};
        for (const auto& pane : panes)
        {
            auto category = Reduce(std::span{ &pane, 1 }).category;
            if (category == Category::None || category == Category::Idle)
            {
                // Reduce also reports Idle after a clear, which isn't an explicit pane status.
                if (pane.taskState != "idle" && !pane.canonicalIdle)
                {
                    continue;
                }
                category = Category::Idle;
            }
            ++counts[std::ranges::find(order, category) - order.begin()];
        }
        std::array<std::wstring, order.size()> labels;
        for (size_t i = 0; i < order.size(); ++i)
        {
            if (counts[i])
            {
                labels[i] = label(order[i]);
                const auto previous = std::find(labels.begin(), labels.begin() + i, labels[i]);
                if (previous != labels.begin() + i)
                {
                    counts[previous - labels.begin()] += counts[i];
                    counts[i] = 0;
                }
            }
        }
        std::wstring result;
        for (size_t i = 0; i < order.size(); ++i)
        {
            if (!counts[i])
            {
                continue;
            }
            if (!result.empty())
            {
                result.append(L" \u00b7 ");
            }
            result.append(std::to_wstring(counts[i])).append(L" ").append(labels[i]);
        }
        return result;
    }

    inline std::wstring FormatText(const Summary& summary, const std::wstring_view label, const std::wstring_view progress = {})
    {
        std::wstring text{ label };
        if (!progress.empty())
        {
            text.append(L" ");
            text.append(progress);
        }
        if (!summary.description.empty())
        {
            text.append(L" \u00b7 \u2068");
            text.append(summary.description);
            text.append(L"\u2069");
        }
        return text;
    }

    inline std::string_view StatusId(const Category category) noexcept
    {
        return category == Category::InputRequest || category == Category::Blocked || category == Category::Attention ? "Attention" :
               category == Category::Error                                                                            ? "Error" :
               category == Category::Working                                                                          ? "Working" :
                                                                                                                        "Idle";
    }
}
