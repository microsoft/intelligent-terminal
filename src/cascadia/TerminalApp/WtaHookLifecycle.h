// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <atomic>
#include <string>
#include <string_view>
#include <objbase.h>
#include <wil/resource.h>
#include <wil/result.h>
#include <wil/win32_helpers.h>

#include "../inc/WtaProcess.h"

namespace winrt::TerminalApp::implementation
{
    // Dispatch runs on the host thread. Master recovery reads the startup result.
    class WtaHookLifecycle
    {
    public:
        bool Detached() const noexcept
        {
            return _detached.load();
        }

        void Dispatch(const bool startup,
                      const std::wstring& wtaPath,
                      const std::wstring_view allowedAgentIds,
                      const bool sessionManagement,
                      const std::wstring_view settingsPath,
                      const decltype(&CreateProcessW) createProcess = CreateProcessW,
                      const bool servicing = false) noexcept
        {
            // A confirmed WM_ENDSESSION can be followed by normal message-loop
            // teardown. Never dispatch twice, or start after shutdown.
            if (_shutdown || (startup && _startup))
            {
                return;
            }
            if (startup)
            {
                _startup = true;
                _detached = _LaunchStartup(wtaPath, allowedAgentIds, sessionManagement, settingsPath, false, createProcess);
            }
            else
            {
                _shutdown = true;
                if (servicing && _servicing)
                {
                    // A signaled event does not mean a worker is listening.
                    // Ordinary cleanup remains independently eligible.
                    LOG_IF_WIN32_BOOL_FALSE(SetEvent(_servicing.get()));
                }
                _Launch(L"shutdown", wtaPath, allowedAgentIds, sessionManagement, settingsPath, false, createProcess);
            }
        }

        void DispatchSessionsEnabled(const std::wstring& wtaPath,
                                    const std::wstring_view allowedAgentIds,
                                    const std::wstring_view settingsPath,
                                    const decltype(&CreateProcessW) createProcess = CreateProcessW) noexcept
        {
            if (!_shutdown)
            {
                _LaunchStartup(wtaPath, allowedAgentIds, true, settingsPath, true, createProcess);
            }
        }

    private:
        bool _LaunchStartup(const std::wstring& wtaPath,
                            const std::wstring_view allowedAgentIds,
                            const bool sessionManagement,
                            const std::wstring_view settingsPath,
                            const bool reconcileSessions,
                            const decltype(&CreateProcessW) createProcess) noexcept
        {
            std::wstring name;
            wil::unique_handle signal;
            if (sessionManagement && !settingsPath.empty() && !_servicing)
            {
                signal = _CreateServicingSignal(name);
            }
            // The startup worker prepares the continuation only after recording
            // this startup's intent and completing normal recovery.
            if (!_Launch(L"startup", wtaPath, allowedAgentIds, sessionManagement, settingsPath,
                         reconcileSessions, createProcess, signal ? std::wstring_view{ name } : std::wstring_view{}))
            {
                return false;
            }
            if (signal)
            {
                _servicing = std::move(signal);
            }
            return true;
        }

        static wil::unique_handle _CreateServicingSignal(std::wstring& name) noexcept
        try
        {
            GUID id{};
            THROW_IF_FAILED(CoCreateGuid(&id));
            wchar_t guid[39]{};
            THROW_HR_IF(E_FAIL, !StringFromGUID2(id, guid, ARRAYSIZE(guid)));
            name = std::wstring{ L"Local\\wta-hook-servicing-" } + guid;
            wil::unique_handle event{ CreateEventW(nullptr, TRUE, FALSE, name.c_str()) };
            if (!event || GetLastError() == ERROR_ALREADY_EXISTS)
            {
                return {};
            }
            return event;
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
            return {};
        }

        static bool _Launch(const wchar_t* action,
                            const std::wstring& wtaPath,
                            const std::wstring_view allowedAgentIds,
                            const bool sessionManagement,
                            const std::wstring_view settingsPath,
                            const bool reconcileSessions,
                            const decltype(&CreateProcessW) createProcess,
                            const std::wstring_view servicingEvent = {}) noexcept
        try
        {
            FILETIME creation{}, exit{}, kernel{}, user{};
            THROW_IF_WIN32_BOOL_FALSE(GetProcessTimes(GetCurrentProcess(), &creation, &exit, &kernel, &user));
            const auto start = (static_cast<uint64_t>(creation.dwHighDateTime) << 32) | creation.dwLowDateTime;
            std::wstring commandline = L"\"" + wtaPath + L"\" hooks lifecycle --action ";
            commandline.append(action);
            commandline.append(L" --owner-pid ").append(std::to_wstring(GetCurrentProcessId()));
            commandline.append(L" --owner-start ").append(std::to_wstring(start));
            // Only built-in registry IDs, never agent command strings.
            commandline.append(L" --allowed-agent-ids=").append(allowedAgentIds);
            if (!sessionManagement)
            {
                commandline.append(L" --no-session-management");
            }
            if (!settingsPath.empty())
            {
                commandline.append(reconcileSessions ? L" --settings-path \"" : L" --host-settings-path \"")
                    .append(settingsPath)
                    .append(L"\"");
            }
            if (!servicingEvent.empty())
            {
                commandline.append(L" --servicing-event ").append(servicingEvent);
            }

            // Startup precedes the master's PATH refresh. Keep inherited profile
            // overrides and fall back to inheritance if enrichment fails.
            std::wstring environment;
            try
            {
                ::Microsoft::Terminal::WtaProcess::RefreshProcessPath();
                environment = ::Microsoft::Terminal::WtaProcess::BuildExtendedPathEnvBlock();
            }
            CATCH_LOG()

            // A sibling of the master, not a member of its kill-on-close job.
            // Do not connect stdio, pass handles, or wait for provider work.
            STARTUPINFOW si{};
            si.cb = sizeof(si);
            si.dwFlags = STARTF_USESHOWWINDOW;
            si.wShowWindow = SW_HIDE;
            PROCESS_INFORMATION pi{};
            if (!createProcess(wtaPath.c_str(), commandline.data(), nullptr, nullptr, FALSE,
                               CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                               environment.empty() ? nullptr : environment.data(), nullptr, &si, &pi))
            {
                LOG_LAST_ERROR_MSG("Failed to launch WTA hook lifecycle worker: %ls", action);
                return false;
            }
            wil::unique_handle process{ pi.hProcess };
            wil::unique_handle thread{ pi.hThread };
            return true;
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
            return false;
        }

        bool _startup{ false };
        bool _shutdown{ false };
        std::atomic<bool> _detached{ false };
        wil::unique_handle _servicing;
    };
}
