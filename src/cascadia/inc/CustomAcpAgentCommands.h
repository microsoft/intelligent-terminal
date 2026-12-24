// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include "CustomAgentId.h"
#include <algorithm>
#include <json/json.h>
#include <stdexcept>

namespace Microsoft::Terminal::Settings::Model
{
    inline std::string CanonicalCustomAcpAgentId(std::wstring_view id)
    {
        auto result = winrt::to_string(id);
        std::ranges::transform(result, result.begin(), [](const unsigned char ch) { return static_cast<char>(ch >= 'A' && ch <= 'Z' ? ch + ('a' - 'A') : ch); });
        return result;
    }

    inline Json::Value ProjectCustomAcpAgentCommands(const Json::Value& settings)
    {
        if (!settings.isObject())
        {
            throw std::invalid_argument("custom ACP settings root must be an object");
        }
        Json::Value commands{ Json::objectValue };
        const auto append = [&](const Json::Value& value) {
            if (!value.isNull() && !value.isString())
            {
                throw std::invalid_argument("custom ACP command must be a string or null");
            }
            if (value.isNull() || value.asString().empty())
            {
                return;
            }
            const auto command = winrt::to_hstring(value.asString());
            const auto name = DeriveCustomAgentId(command);
            // Match the helper's trim/control checks without rejecting unrelated entries.
            const auto isSpace = [](const wchar_t ch) {
                return (ch >= 0x2000 && ch <= 0x200a) || std::wstring_view{ L" \u00a0\u1680\u2028\u2029\u202f\u205f\u3000" }.find(ch) != std::wstring_view::npos;
            };
            if (name.empty() || isSpace(name.front()) || isSpace(name.back()) ||
                std::wstring_view{ command }.find(L'\0') != std::wstring_view::npos ||
                std::ranges::any_of(name, [](const wchar_t ch) { return ch < 0x20 || (ch >= 0x7f && ch <= 0x9f); }))
            {
                return;
            }
            // Settings keeps the last duplicate, then overlays the singular command.
            commands["custom:" + CanonicalCustomAcpAgentId(name)] = value;
        };
        const auto& plural = settings["acpCustomCommands"];
        if (plural.isArray())
        {
            for (const auto& command : plural)
            {
                append(command);
            }
        }
        else
        {
            append(plural);
        }
        append(settings["acpCustomCommand"]);
        return commands;
    }
}
