// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include <windows.h>
#include <mutex>
#include <shared_mutex>
#include <wrl/module.h>
#include <wil/result.h>
#include <TraceLoggingProvider.h>
#include <telemetry/ProjectTelemetry.h>

TRACELOGGING_DECLARE_PROVIDER(g_hTerminalConnectionProvider);

#include "CTerminalHandoff.h"
#include "../inc/TerminalProtocolProxyRegistration.h"

using namespace Microsoft::WRL;

// The callback function when a connection is received
static NewHandoffFunction _pfnHandoff = nullptr;
// Both registrations live until process exit, on the listener's apartment.
static DWORD g_cTerminalHandoffRegistration = 0;
static DWORD g_handoffOwnerThread = 0;
static Microsoft::Terminal::Protocol::details::ProxyRegistration g_handoffProxy;
static bool g_proxyNeedsCleanup = false;
static std::shared_mutex _mtx;

// This is the callback that will be called when a connection is received.
// Call this once during startup and don't ever change it again (race condition).
void CTerminalHandoff::s_setCallback(NewHandoffFunction callback) noexcept
{
    _pfnHandoff = callback;
}

// Routine Description:
// - Starts listening for TerminalHandoff requests by registering
//   our class and interface with COM.
// Return Value:
// - S_OK, RPC_E_WRONG_THREAD, or a proxy/listener registration error.
HRESULT CTerminalHandoff::s_StartListening()
try
{
    std::unique_lock lock{ _mtx };

    const auto thread = GetCurrentThreadId();
    RETURN_HR_IF(RPC_E_WRONG_THREAD, g_handoffOwnerThread && g_handoffOwnerThread != thread);
    g_handoffOwnerThread = thread;
    if (g_cTerminalHandoffRegistration)
    {
        return S_OK;
    }
    if (g_proxyNeedsCleanup)
    {
        RETURN_IF_FAILED(g_handoffProxy.Unregister());
        g_proxyNeedsCleanup = false;
    }

    const auto classFactory = Make<SimpleClassFactory<CTerminalHandoff>>();
    RETURN_HR_IF_NULL(E_OUTOFMEMORY, classFactory);

    ComPtr<IUnknown> unk;
    RETURN_IF_FAILED(classFactory.As(&unk));

    // The protocol server's MTA factory is not available in this STA, even
    // though its IID mappings are process-wide. Own a separate registration.
    wil::unique_hmodule proxyDll;
    RETURN_IF_FAILED(Microsoft::Terminal::Protocol::LoadAndVerifyLocalProxyDll(proxyDll));
    RETURN_IF_FAILED(g_handoffProxy.Register(proxyDll.get()));
    g_proxyNeedsCleanup = true;
    auto rollback = wil::scope_exit([]() noexcept {
        const auto hr = g_handoffProxy.Unregister();
        LOG_IF_FAILED(hr);
        g_proxyNeedsCleanup = FAILED(hr);
    });

    DWORD registration = 0;
    RETURN_IF_FAILED(CoRegisterClassObject(__uuidof(CTerminalHandoff), unk.Get(), CLSCTX_LOCAL_SERVER, REGCLS_MULTIPLEUSE, &registration));
    g_cTerminalHandoffRegistration = registration;
    g_proxyNeedsCleanup = false;
    rollback.release();

    return S_OK;
}
CATCH_RETURN()

// Routine Description:
// - Receives the terminal handoff via COM from the other process,
//   duplicates handles as COM will free those given on the way out,
//   then fires off an event notifying the rest of the terminal that
//   a connection is on its way in.
// Arguments:
// - in - PTY input handle that we will read from
// - out - PTY output handle that we will write to
// - signal - PTY signal handle for out of band messaging
// - ref - Client reference handle for console session so it stays alive until we let go
// - server - PTY process handle to track for lifetime/cleanup
// - client - Process handle to client so we can track its lifetime and exit appropriately
// Return Value:
// - E_NOT_VALID_STATE if an event handler is not registered before calling. `::DuplicateHandle`
//   error codes if we cannot manage to make our own copy of handles to retain. Or S_OK/error
//   from the registered handler event function.
HRESULT CTerminalHandoff::EstablishPtyHandoff(HANDLE* in, HANDLE* out, HANDLE signal, HANDLE reference, HANDLE server, HANDLE client, const TERMINAL_STARTUP_INFO* startupInfo)
{
    // Report an error if no one registered a handoff function before calling this.
    RETURN_HR_IF_NULL(E_NOT_VALID_STATE, _pfnHandoff);

    // Call registered handler from when we started listening.
    RETURN_IF_FAILED(_pfnHandoff(in, out, signal, reference, server, client, startupInfo));

#pragma warning(suppress : 26477)
    TraceLoggingWrite(
        g_hTerminalConnectionProvider,
        "ReceiveTerminalHandoff_Success",
        TraceLoggingDescription("successfully received a terminal handoff"),
        TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
        TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));

    return S_OK;
}
