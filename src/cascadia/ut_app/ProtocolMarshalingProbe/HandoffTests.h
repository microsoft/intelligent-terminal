// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <appmodel.h>
#include <objidl.h>
#include <algorithm>
#include <atomic>
#include <thread>
#include <utility>
#include <vector>
#include <mutex>
#include <shared_mutex>
#include <wrl/module.h>
#include <wil/stl.h>
#include <wil/win32_helpers.h>
#include <wil/resource.h>
#include <wil/result.h>
#include <TraceLoggingProvider.h>
#include <telemetry/ProjectTelemetry.h>

namespace HandoffTests
{
    struct Registration
    {
        DWORD cookie;
        DWORD context;
        DWORD thread;
        bool active;
    };

    inline bool enabled = false;
    inline CLSID proxyAlias{};
    inline CLSID listenerAlias{};
    inline std::mutex ledgerMutex;
    inline std::vector<Registration> registrations;
    inline std::vector<DWORD> revoked;
    inline Microsoft::WRL::ComPtr<IClassFactory> listenerFactory;
    inline unsigned listenerCalls = 0;
    inline bool failListener = false;
    inline bool failMapping = false;
    inline bool failRevoke = false;
    inline DWORD failedRevokeCookie = 0;

    inline HRESULT WINAPI RegisterClass(REFCLSID clsid, IUnknown* factory, DWORD context, DWORD flags, LPDWORD cookie)
    {
        if (!enabled)
        {
            return CoRegisterClassObject(clsid, factory, context, flags, cookie);
        }
        std::lock_guard lock{ ledgerMutex };
        if (context == CLSCTX_LOCAL_SERVER)
        {
            ++listenerCalls;
            if (std::exchange(failListener, false))
            {
                return E_OUTOFMEMORY;
            }
        }
        // Alias only registration/mapping boundaries, never the DLL's factory.
        const auto hr = CoRegisterClassObject(context == CLSCTX_INPROC_SERVER ? proxyAlias : listenerAlias,
                                              factory,
                                              context,
                                              flags,
                                              cookie);
        if (SUCCEEDED(hr))
        {
            registrations.push_back({ *cookie, context, GetCurrentThreadId(), true });
            if (context == CLSCTX_LOCAL_SERVER)
            {
                RETURN_IF_FAILED(factory->QueryInterface(IID_PPV_ARGS(listenerFactory.ReleaseAndGetAddressOf())));
            }
        }
        return hr;
    }

    inline HRESULT WINAPI RegisterMapping(REFIID iid, REFCLSID clsid)
    {
        if (enabled && std::exchange(failMapping, false))
        {
            return E_OUTOFMEMORY;
        }
        return CoRegisterPSClsid(iid, enabled ? proxyAlias : clsid);
    }

    inline HRESULT WINAPI Revoke(DWORD cookie)
    {
        if (!enabled)
        {
            return CoRevokeClassObject(cookie);
        }
        std::lock_guard lock{ ledgerMutex };
        if (std::exchange(failRevoke, false))
        {
            failedRevokeCookie = cookie;
            return E_ACCESSDENIED;
        }
        const auto hr = CoRevokeClassObject(cookie);
        if (SUCCEEDED(hr))
        {
            revoked.push_back(cookie);
            for (auto& entry : registrations)
            {
                if (entry.cookie == cookie)
                {
                    entry.active = false;
                }
            }
        }
        return hr;
    }
}

// Compile the actual listener under API-boundary seams without linking the
// WinRT DLL. Registration and rollback still execute production code.
#define CoRegisterClassObject HandoffTests::RegisterClass
#define CoRegisterPSClsid HandoffTests::RegisterMapping
#define CoRevokeClassObject HandoffTests::Revoke
#include "../../inc/TerminalProtocolProxyRegistration.h"

namespace Microsoft::Terminal::Protocol
{
    // Native probes explicitly trust their sibling DLL without changing the
    // production package/elevation policy for any branding.
    [[nodiscard]] inline HRESULT LoadHandoffProbeProxyDll(wil::unique_hmodule& module) noexcept
    try
    {
        module.reset();
        module = details::LoadAndVerifyProxyDll(details::GetExecutableLocalProxyPath());
        return S_OK;
    }
    CATCH_RETURN()
}

#define LoadAndVerifyLocalProxyDll LoadHandoffProbeProxyDll
#include "../../TerminalConnection/CTerminalHandoff.cpp"
#undef LoadAndVerifyLocalProxyDll
#undef CoRevokeClassObject
#undef CoRegisterPSClsid
#undef CoRegisterClassObject

TRACELOGGING_DEFINE_PROVIDER(g_hTerminalConnectionProvider,
                             "IntelligentTerminal.Tests.Handoff",
                             (0x417cb049, 0x9a8f, 0x409c, 0x97, 0x31, 0x35, 0x72, 0x52, 0xe7, 0x96, 0x45));

namespace HandoffTests
{
    namespace Protocol = Microsoft::Terminal::Protocol;

    inline bool Active(const DWORD cookie)
    {
        std::lock_guard lock{ ledgerMutex };
        return std::any_of(registrations.begin(), registrations.end(), [&](const auto& entry) {
            return entry.cookie == cookie && entry.active;
        });
    }

    inline HRESULT MarshalHandoff()
    {
        Microsoft::WRL::ComPtr<ITerminalHandoff3> object;
        if (listenerFactory)
        {
            RETURN_IF_FAILED(listenerFactory->CreateInstance(nullptr, IID_PPV_ARGS(object.GetAddressOf())));
        }
        else
        {
            object = Microsoft::WRL::Make<CTerminalHandoff>();
        }
        RETURN_HR_IF_NULL(E_OUTOFMEMORY, object);
        Microsoft::WRL::ComPtr<IStream> stream;
        RETURN_IF_FAILED(CreateStreamOnHGlobal(nullptr, TRUE, &stream));
        const auto hr = CoMarshalInterface(stream.Get(), __uuidof(ITerminalHandoff3), object.Get(), MSHCTX_LOCAL, nullptr, MSHLFLAGS_NORMAL);
        std::printf("STA/MTA real handoff marshal: 0x%08lX\n", hr);
        RETURN_IF_FAILED(hr);
        RETURN_IF_FAILED(stream->Seek({}, STREAM_SEEK_SET, nullptr));
        return CoReleaseMarshalData(stream.Get());
    }

    inline HRESULT MtaWorker(wil::unique_event& ready, wil::unique_event& stop, wil::unique_event& request, wil::unique_event& response, std::atomic<HRESULT>& result)
    try
    {
        auto initialized = wil::CoInitializeEx(COINIT_MULTITHREADED);
        wil::unique_hmodule module;
        RETURN_IF_FAILED(Protocol::LoadHandoffProbeProxyDll(module));
        RETURN_IF_FAILED(Protocol::RegisterProcessLocalProxyFactory(module));
        const auto cleanup = wil::scope_exit([] { LOG_IF_FAILED(Protocol::UnregisterTerminalProtocolProxy()); });
        result = S_OK;
        ready.SetEvent();
        HANDLE events[]{ stop.get(), request.get() };
        for (;;)
        {
            const auto wait = WaitForMultipleObjects(ARRAYSIZE(events), events, FALSE, 15000);
            if (wait == WAIT_OBJECT_0)
            {
                return Protocol::UnregisterTerminalProtocolProxy();
            }
            RETURN_HR_IF(HRESULT_FROM_WIN32(ERROR_TIMEOUT), wait != WAIT_OBJECT_0 + 1);
            // This apartment exports its own non-agile production object.
            auto object = Microsoft::WRL::Make<CTerminalHandoff>();
            Microsoft::WRL::ComPtr<IStream> stream;
            auto hr = CreateStreamOnHGlobal(nullptr, TRUE, &stream);
            if (SUCCEEDED(hr))
            {
                hr = CoMarshalInterface(stream.Get(), __uuidof(ITerminalHandoff3), object.Get(), MSHCTX_LOCAL, nullptr, MSHLFLAGS_NORMAL);
                if (SUCCEEDED(hr))
                {
                    hr = stream->Seek({}, STREAM_SEEK_SET, nullptr);
                    if (SUCCEEDED(hr))
                    {
                        hr = CoReleaseMarshalData(stream.Get());
                    }
                }
            }
            result = hr;
            response.SetEvent();
        }
    }
    CATCH_RETURN()

    inline HRESULT WrongThreadStart()
    {
        std::atomic<HRESULT> result{ E_PENDING };
        std::thread thread([&] {
            const auto initialized = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
            result = FAILED(initialized) ? initialized : CTerminalHandoff::s_StartListening();
            if (SUCCEEDED(initialized))
            {
                CoUninitialize();
            }
        });
        if (WaitForSingleObject(thread.native_handle(), 5000) != WAIT_OBJECT_0)
        {
            std::fputs("Wrong-thread startup timed out\n", stderr);
            ExitProcess(2);
        }
        thread.join();
        return result;
    }

    inline HRESULT Test(const wchar_t* mode)
    try
    {
        // A successful listener is process-lifetime; do not uninitialize its
        // STA before this isolated child exits.
        RETURN_IF_FAILED(CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED));
        if constexpr (!Protocol::details::AllowDevelopmentProxy)
        {
            UINT32 length = 0;
            if (GetCurrentPackageFullName(&length, nullptr) == APPMODEL_ERROR_NO_PACKAGE && !Protocol::details::IsProcessElevated())
            {
                wil::unique_hmodule module;
                const auto hr = Protocol::LoadAndVerifyLocalProxyDll(module);
                RETURN_HR_IF(E_UNEXPECTED, hr != HRESULT_FROM_WIN32(APPMODEL_ERROR_NO_PACKAGE) || module);
                std::puts("Production trust policy still rejects this unpackaged, non-elevated process");
            }
        }
        RETURN_IF_FAILED(CoCreateGuid(&proxyAlias));
        RETURN_IF_FAILED(CoCreateGuid(&listenerAlias));
        enabled = true;
        if (std::wcscmp(mode, L"--handoff-missing") == 0)
        {
            const auto present = std::filesystem::path{ wil::GetModuleFileNameW<std::wstring>() }.parent_path().parent_path() / L"Present";
            RETURN_IF_WIN32_BOOL_FALSE(SetCurrentDirectoryW(present.c_str()));
            const auto hr = CTerminalHandoff::s_StartListening();
            RETURN_HR_IF(E_UNEXPECTED, hr != HRESULT_FROM_WIN32(ERROR_MOD_NOT_FOUND) || listenerCalls != 0);
            return S_OK;
        }

        wil::unique_event ready, stop, request, response;
        ready.create();
        stop.create(wil::EventOptions::ManualReset);
        request.create();
        response.create();
        std::atomic<HRESULT> workerResult{ E_PENDING };
        std::thread worker([&] {
            const auto hr = MtaWorker(ready, stop, request, response, workerResult);
            if (FAILED(hr))
            {
                workerResult = hr;
                ready.SetEvent();
                response.SetEvent();
            }
        });
        const auto finish = wil::scope_exit([&] {
            stop.SetEvent();
            if (WaitForSingleObject(worker.native_handle(), 5000) != WAIT_OBJECT_0)
            {
                std::fputs("MTA worker cleanup timed out\n", stderr);
                ExitProcess(2);
            }
            worker.join();
            if (FAILED(workerResult.load()))
            {
                std::fprintf(stderr, "MTA worker failed: 0x%08lX\n", workerResult.load());
                ExitProcess(2);
            }
        });
        RETURN_HR_IF(HRESULT_FROM_WIN32(ERROR_TIMEOUT), !ready.wait(5000));
        RETURN_IF_FAILED(workerResult.load());
        const auto checkMta = [&]() -> HRESULT {
            request.SetEvent();
            RETURN_HR_IF(HRESULT_FROM_WIN32(ERROR_TIMEOUT), !response.wait(5000));
            return workerResult.load();
        };
        const auto rollback = std::wcscmp(mode, L"--handoff-rollback") == 0;
        const auto revokeRetry = std::wcscmp(mode, L"--handoff-revoke-retry") == 0;
        const auto proxyFailure = std::wcscmp(mode, L"--handoff-proxy-failure") == 0;
        Protocol::details::ProxyRegistration other;
        wil::unique_hmodule module;
        DWORD otherCookie = 0;
        const auto otherCleanup = wil::scope_exit([&] { LOG_IF_FAILED(other.Unregister()); });
        if (rollback || revokeRetry)
        {
            RETURN_IF_FAILED(Protocol::LoadHandoffProbeProxyDll(module));
            RETURN_IF_FAILED(other.Register(module.get()));
            otherCookie = registrations.back().cookie;
            failListener = true;
            failRevoke = revokeRetry;
        }
        failMapping = proxyFailure;
        const auto beforeStartup = registrations.size();
        const auto mtaCookie = registrations.front().cookie;
        if (rollback || revokeRetry || proxyFailure)
        {
            const auto hr = CTerminalHandoff::s_StartListening();
            RETURN_HR_IF(E_UNEXPECTED, hr != E_OUTOFMEMORY || listenerFactory);
            RETURN_HR_IF(E_UNEXPECTED, proxyFailure && listenerCalls != 0);
            RETURN_HR_IF(E_UNEXPECTED, revokeRetry && !failedRevokeCookie);
            RETURN_HR_IF(E_UNEXPECTED, !Active(mtaCookie));
            if (otherCookie)
            {
                RETURN_HR_IF(E_UNEXPECTED, !Active(otherCookie));
            }
            RETURN_HR_IF(E_UNEXPECTED, registrations.size() != beforeStartup + 1 || registrations.back().context != CLSCTX_INPROC_SERVER || registrations.back().thread != GetCurrentThreadId());
            RETURN_HR_IF(E_UNEXPECTED, Active(registrations.back().cookie) != revokeRetry);
            RETURN_IF_FAILED(checkMta());
            if (rollback || revokeRetry)
            {
                RETURN_IF_FAILED(MarshalHandoff());
            }
            RETURN_HR_IF(E_UNEXPECTED, WrongThreadStart() != RPC_E_WRONG_THREAD);
        }
        const auto beforeRetryRevokes = revoked.size();
        RETURN_IF_FAILED(CTerminalHandoff::s_StartListening());
        RETURN_IF_FAILED(MarshalHandoff());
        if (revokeRetry)
        {
            RETURN_HR_IF(E_UNEXPECTED, revoked.size() <= beforeRetryRevokes || revoked[beforeRetryRevokes] != failedRevokeCookie);
        }
        const auto published = listenerCalls;
        const auto publishedRegistrations = registrations.size();
        RETURN_IF_FAILED(CTerminalHandoff::s_StartListening());
        RETURN_HR_IF(E_UNEXPECTED, listenerCalls != published || registrations.size() != publishedRegistrations);
        RETURN_HR_IF(E_UNEXPECTED, WrongThreadStart() != RPC_E_WRONG_THREAD);
        RETURN_IF_FAILED(other.Unregister());
        RETURN_IF_FAILED(MarshalHandoff());
        RETURN_IF_FAILED(checkMta());
        return S_OK;
    }
    CATCH_RETURN()

    inline int Run(const wchar_t* mode)
    {
        constexpr std::array modes{ L"--handoff-sta", L"--handoff-rollback", L"--handoff-revoke-retry", L"--handoff-proxy-failure", L"--handoff-missing" };
        if (std::none_of(modes.begin(), modes.end(), [&](const auto candidate) { return std::wcscmp(mode, candidate) == 0; }))
        {
            std::fputs("Unknown handoff probe mode\n", stderr);
            return 2;
        }
        const auto hr = Test(mode);
        std::printf("Handoff startup result: 0x%08lX\n", hr);
        return FAILED(hr) ? 1 : 0;
    }
}
