// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include "CustomAgentId.h"
#include <algorithm>
#include <json/json.h>
#include <stdexcept>

namespace Microsoft::Terminal::Settings::Model
{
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
            if (TrimCustomAcpAgentId(name).empty() ||
                std::wstring_view{ command }.find(L'\0') != std::wstring_view::npos ||
                std::ranges::any_of(name, [](const wchar_t ch) { return ch < 0x20 || (ch >= 0x7f && ch <= 0x9f); }))
            {
                return;
            }
            // Settings keeps the last duplicate, then overlays the singular command.
            commands[CanonicalCustomAcpAgentId(name)] = value;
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

    inline Json::Value AppliedCustomAcpCommands(const auto& globals)
    {
        if (globals.IsCustomAgentPolicyLocked())
        {
            return Json::Value{ Json::objectValue };
        }
        Json::Value settings{ Json::objectValue };
        for (const auto& command : globals.AcpCustomCommands())
        {
            settings["acpCustomCommands"].append(winrt::to_string(command));
        }
        settings["acpCustomCommand"] = winrt::to_string(globals.AcpCustomCommand());
        return ProjectCustomAcpAgentCommands(settings);
    }
}
