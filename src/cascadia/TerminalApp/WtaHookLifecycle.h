// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <atomic>
#include <string>
#include <string_view>
#include <wil/resource.h>
#include <wil/result.h>

namespace winrt::TerminalApp::implementation
{
    // Dispatch runs on the host thread, before the first master and at graceful
    // process exit. Master recovery may read the startup result on another thread.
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
                      const decltype(&CreateProcessW) createProcess = CreateProcessW) noexcept
        try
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
            }
            else
            {
                _shutdown = true;
            }

            FILETIME creation{}, exit{}, kernel{}, user{};
            THROW_IF_WIN32_BOOL_FALSE(GetProcessTimes(GetCurrentProcess(), &creation, &exit, &kernel, &user));
            const auto start = (static_cast<uint64_t>(creation.dwHighDateTime) << 32) | creation.dwLowDateTime;
            std::wstring commandline = L"\"" + wtaPath + L"\" hooks lifecycle --action ";
            commandline.append(startup ? L"startup" : L"shutdown");
            commandline.append(L" --owner-pid ").append(std::to_wstring(GetCurrentProcessId()));
            commandline.append(L" --owner-start ").append(std::to_wstring(start));
            // Only built-in registry IDs, never settings or agent command strings.
            commandline.append(L" --allowed-agent-ids=").append(allowedAgentIds);
            if (!sessionManagement)
            {
                commandline.append(L" --no-session-management");
            }

            // A sibling of the master, not a member of its kill-on-close job.
            // Do not connect stdio, pass handles, or wait for provider work.
            STARTUPINFOW si{};
            si.cb = sizeof(si);
            si.dwFlags = STARTF_USESHOWWINDOW;
            si.wShowWindow = SW_HIDE;
            PROCESS_INFORMATION pi{};
            if (!createProcess(wtaPath.c_str(), commandline.data(), nullptr, nullptr, FALSE,
                               CREATE_NO_WINDOW, nullptr, nullptr, &si, &pi))
            {
                LOG_LAST_ERROR_MSG("Failed to launch WTA hook lifecycle worker: %ls", startup ? L"startup" : L"shutdown");
                return;
            }
            wil::unique_handle process{ pi.hProcess };
            wil::unique_handle thread{ pi.hThread };
            if (startup)
            {
                _detached = true;
            }
        }
        CATCH_LOG()

    private:
        bool _startup{ false };
        bool _shutdown{ false };
        std::atomic<bool> _detached{ false };
    };
}
