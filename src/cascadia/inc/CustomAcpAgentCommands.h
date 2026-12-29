// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include "CustomAgentId.h"
#include <algorithm>
#include <json/json.h>

namespace Microsoft::Terminal::Settings::Model
{
    inline Json::Value AppliedCustomAcpCommands(const auto& globals)
    {
        Json::Value commands{ Json::objectValue };
        if (globals.IsCustomAgentPolicyLocked())
        {
            return commands;
        }
        const auto append = [&](const winrt::hstring& command) {
            const auto name = DeriveCustomAgentId(command);
            // Match the helper's trim/control checks without rejecting unrelated entries.
            if (TrimCustomAcpAgentId(name).empty() ||
                std::wstring_view{ command }.find(L'\0') != std::wstring_view::npos ||
                std::ranges::any_of(name, [](const wchar_t ch) { return ch < 0x20 || (ch >= 0x7f && ch <= 0x9f); }))
            {
                return;
            }
            // Settings keeps the last duplicate, then overlays the singular command.
            commands[CanonicalCustomAcpAgentId(name)] = winrt::to_string(command);
        };
        for (const auto& command : globals.AcpCustomCommands())
        {
            append(command);
        }
        append(globals.AcpCustomCommand());
        return commands;
    }
}
