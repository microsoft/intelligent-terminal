// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <json/json.h>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <vector>

namespace Microsoft::Terminal::AgentHooksRestore
{
    inline std::optional<Json::Value> ReadObject(std::string_view text)
    {
        if (text.empty())
        {
            return std::nullopt;
        }
        Json::CharReaderBuilder builder;
        builder["failIfExtra"] = true;
        const std::unique_ptr<Json::CharReader> reader{ builder.newCharReader() };
        Json::Value root;
        std::string errors;
        if (!reader->parse(text.data(), text.data() + text.size(), &root, &errors) || !root.isObject())
        {
            return std::nullopt;
        }
        return root;
    }

    inline std::optional<bool> ReadCommittedSessionsSetting(std::string_view text)
    {
        const auto root = ReadObject(text);
        if (root)
        {
            const auto& sessions = (*root)["agentSessionManagementEnabled"];
            if (sessions.isBool())
            {
                return sessions.asBool();
            }
        }
        return std::nullopt;
    }

    inline constexpr bool ShouldRestoreAfterSave(std::optional<bool> previous,
                                                 bool next,
                                                 bool saved,
                                                 bool allowed) noexcept
    {
        return previous == false && next && saved && allowed;
    }

    struct RestoreReport
    {
        std::vector<std::string> reEnabled;
        std::vector<std::string> notRestored;
    };

    inline std::optional<RestoreReport> ParseRestoreReport(std::string_view text)
    {
        const auto root = ReadObject(text);
        if (!root || (*root)["schema_version"] != 1 || !(*root)["clis"].isArray())
        {
            return std::nullopt;
        }

        RestoreReport result;
        for (const auto& cli : (*root)["clis"])
        {
            if (!cli.isObject() || !cli["name"].isString() || !cli["outcome"].isString())
            {
                return std::nullopt;
            }
            auto name = cli["name"].asString();
            const auto outcome = cli["outcome"].asString();
            if (outcome == "re_enabled")
            {
                result.reEnabled.emplace_back(std::move(name));
            }
            else if (outcome == "blocked" || outcome == "failed" || outcome == "unverified")
            {
                result.notRestored.emplace_back(std::move(name));
            }
            else if (outcome != "unchanged")
            {
                return std::nullopt;
            }
        }
        return result;
    }
}
