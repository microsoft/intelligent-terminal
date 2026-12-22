// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <json/json.h>
#include <wil/resource.h>
#include <functional>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <vector>

namespace Microsoft::Terminal::AgentHooksRestore
{
    inline constexpr wchar_t SettingsCommitMutexName[] = L"Local\\Microsoft.WindowsTerminal.SessionHooksSettingsCommit";
    inline constexpr DWORD RestoreProcessTimeoutMs = 120'000;
    inline constexpr size_t RestoreEventNameCapacity = 128;
    inline constexpr DWORD RestoreEventMappingBytes = RestoreEventNameCapacity * sizeof(wchar_t);

    inline std::wstring RestoreRequestMappingName(std::wstring_view settingsPath)
    {
        return L"Local\\Microsoft.WindowsTerminal.SessionHooksRequest." +
               std::to_wstring(std::hash<std::wstring_view>{}(settingsPath));
    }

    // The caller holds the Settings commit mutex while publishing or cancelling a request.
    inline bool PublishPendingRestore(std::wstring_view settingsPath, std::wstring_view next, HANDLE* registration)
    {
        const auto mappingName = RestoreRequestMappingName(settingsPath);
        wil::unique_handle mapping{ registration ?
                                        CreateFileMappingW(INVALID_HANDLE_VALUE, nullptr, PAGE_READWRITE, 0, RestoreEventMappingBytes, mappingName.c_str()) :
                                        OpenFileMappingW(FILE_MAP_WRITE, FALSE, mappingName.c_str()) };
        if (!mapping)
        {
            return !registration;
        }
        const auto eventName = static_cast<wchar_t*>(MapViewOfFile(mapping.get(), FILE_MAP_WRITE, 0, 0, RestoreEventMappingBytes));
        if (!eventName)
        {
            return false;
        }
        const auto unmap = wil::scope_exit([&]() noexcept { UnmapViewOfFile(eventName); });
        eventName[RestoreEventNameCapacity - 1] = L'\0';
        if (*eventName)
        {
            const wil::unique_handle previous{ OpenEventW(EVENT_MODIFY_STATE, FALSE, eventName) };
            if (previous)
            {
                SetEvent(previous.get());
            }
        }
        *eventName = L'\0';
        if (registration)
        {
            if (next.empty() || next.size() >= RestoreEventNameCapacity)
            {
                return false;
            }
            next.copy(eventName, next.size());
            eventName[next.size()] = L'\0';
            *registration = mapping.release();
        }
        return true;
    }

    template<typename WaitForEvent = decltype(&WaitForSingleObject)>
    inline bool WaitForPendingRestore(std::wstring_view settingsPath, DWORD timeoutMs, WaitForEvent waitForEvent = WaitForSingleObject)
    {
        const auto started = GetTickCount64();
        const auto remaining = [&]() noexcept -> DWORD {
            const auto elapsed = GetTickCount64() - started;
            return elapsed < timeoutMs ? timeoutMs - static_cast<DWORD>(elapsed) : 0;
        };
        const wil::unique_handle commitMutex{ CreateMutexW(nullptr, FALSE, SettingsCommitMutexName) };
        if (!commitMutex)
        {
            return false;
        }
        const auto mappingName = RestoreRequestMappingName(settingsPath);
        for (;;)
        {
            wil::unique_handle pending;
            {
                // A reload can observe the write before Save publishes the request.
                const auto wait = WaitForSingleObject(commitMutex.get(), remaining());
                if (wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED)
                {
                    return false;
                }
                const auto unlock = wil::scope_exit([&]() noexcept { ReleaseMutex(commitMutex.get()); });
                const wil::unique_handle mapping{ OpenFileMappingW(FILE_MAP_READ, FALSE, mappingName.c_str()) };
                if (!mapping)
                {
                    return GetLastError() == ERROR_FILE_NOT_FOUND;
                }
                const auto eventName = static_cast<const wchar_t*>(MapViewOfFile(mapping.get(), FILE_MAP_READ, 0, 0, RestoreEventMappingBytes));
                if (!eventName)
                {
                    return false;
                }
                const auto unmap = wil::scope_exit([&]() noexcept { UnmapViewOfFile(eventName); });
                const auto length = std::wstring_view{ eventName, RestoreEventNameCapacity }.find(L'\0');
                if (length == 0)
                {
                    return true;
                }
                if (length == std::wstring_view::npos)
                {
                    return false;
                }
                pending.reset(OpenEventW(SYNCHRONIZE, FALSE, eventName));
                if (!pending)
                {
                    return GetLastError() == ERROR_FILE_NOT_FOUND;
                }
                const auto state = WaitForSingleObject(pending.get(), 0);
                if (state != WAIT_TIMEOUT)
                {
                    return state == WAIT_OBJECT_0;
                }
            }

            const auto budget = remaining();
            if (budget == 0 || waitForEvent(pending.get(), budget) != WAIT_OBJECT_0)
            {
                return false;
            }
            // A replacement also signals the old event. Re-read the publication after waking.
        }
    }

    inline bool CanShowRestoreReport(HANDLE cancellation, bool locallyCancelled, bool saveRetryPending) noexcept
    {
        return !locallyCancelled && !saveRetryPending &&
               (!cancellation || WaitForSingleObject(cancellation, 0) == WAIT_TIMEOUT);
    }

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
