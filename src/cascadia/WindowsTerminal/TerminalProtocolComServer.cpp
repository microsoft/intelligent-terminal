// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"

#include "TerminalProtocolComServer.h"
#include "WindowEmperor.h"
#include "AppHost.h"
#include "../TerminalApp/AgentPaneLog.h"

#include <json/json.h>
#include <til/io.h>
#include "../inc/TerminalProtocolProxyRegistration.h"
#include "../TerminalProtocol/ProtocolParsing.h"
#include "../inc/AgentRegistry.h"

#include <algorithm>
#include <chrono>
#include <semaphore>
#include <thread>
#include <vector>

#include <wrl/module.h>
#include <wil/resource.h>
#include <oleauto.h>
#include <oleacc.h>
#include <rpc.h>
#include <rpcasync.h>
#include <tlhelp32.h>
#include <softpub.h>
#include <wintrust.h>
#include <winver.h>

#pragma comment(lib, "crypt32.lib")
#pragma comment(lib, "version.lib")

using namespace Microsoft::WRL;

namespace ProtocolParsing = Microsoft::Terminal::Protocol::Parsing;

namespace Protocol = winrt::Microsoft::Terminal::Protocol;

namespace
{
    bool _isSignedNativeCopilot(const std::wstring& image)
    {
        const auto name = std::wstring_view{ image }.substr(image.find_last_of(L'\\') + 1);
        if (CompareStringOrdinal(name.data(), static_cast<int>(name.size()), L"copilot.exe", -1, TRUE) != CSTR_EQUAL)
        {
            return false;
        }
        const auto versionSize = GetFileVersionInfoSizeW(image.c_str(), nullptr);
        if (!versionSize || versionSize > 64 * 1024)
        {
            return false;
        }
        std::vector<std::byte> version(versionSize);
        void* translations{};
        UINT size{};
        if (!GetFileVersionInfoW(image.c_str(), 0, versionSize, version.data()) ||
            !VerQueryValueW(version.data(), L"\\VarFileInfo\\Translation", &translations, &size) ||
            size < 2 * sizeof(WORD))
        {
            return false;
        }
        const auto words = static_cast<const WORD*>(translations);
        wchar_t productKey[64]{};
        swprintf_s(productKey, L"\\StringFileInfo\\%04x%04x\\ProductName",
                   static_cast<unsigned>(words[0]), static_cast<unsigned>(words[1]));
        void* product{};
        if (!VerQueryValueW(version.data(), productKey, &product, &size) || !size ||
            std::wstring_view{ static_cast<const wchar_t*>(product), size - 1 } != L"GitHub Copilot CLI")
        {
            return false;
        }
        WINTRUST_FILE_INFO file{ sizeof(file) };
        file.pcwszFilePath = image.c_str();
        WINTRUST_DATA trust{ sizeof(trust) };
        trust.dwUIChoice = WTD_UI_NONE;
        trust.dwUnionChoice = WTD_CHOICE_FILE;
        trust.pFile = &file;
        trust.dwStateAction = WTD_STATEACTION_VERIFY;
        trust.dwProvFlags = WTD_CACHE_ONLY_URL_RETRIEVAL;
        GUID policy = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        const auto result = WinVerifyTrust(nullptr, &policy, &trust);
        const auto close = wil::scope_exit([&] {
            trust.dwStateAction = WTD_STATEACTION_CLOSE;
            WinVerifyTrust(nullptr, &policy, &trust);
        });
        if (result != ERROR_SUCCESS)
        {
            return false;
        }
        const auto provider = WTHelperProvDataFromStateData(trust.hWVTStateData);
        const auto signer = provider ? WTHelperGetProvSignerFromChain(provider, 0, FALSE, 0) : nullptr;
        const auto cert = signer && signer->csCertChain ? signer->pasCertChain[0].pCert : nullptr;
        wchar_t publisher[64]{};
        return cert &&
               CertGetNameStringW(cert, CERT_NAME_ATTR_TYPE, 0, const_cast<char*>(szOID_ORGANIZATION_NAME),
                                  publisher, ARRAYSIZE(publisher)) > 1 &&
               std::wstring_view{ publisher } == L"GitHub, Inc.";
    }

    uint64_t _creationTime(const HANDLE process) noexcept
    {
        FILETIME created{}, exited{}, kernel{}, user{};
        if (!process || !GetProcessTimes(process, &created, &exited, &kernel, &user) ||
            WaitForSingleObject(process, 0) != WAIT_TIMEOUT)
        {
            return 0;
        }
        return (uint64_t{ created.dwHighDateTime } << 32) | created.dwLowDateTime;
    }
}

std::shared_ptr<TerminalProtocolComServer::NativeHookOrigin> TerminalProtocolComServer::_verifyNativeHookOrigin(const Json::Value& params) noexcept
    try
    {
        const auto& event = params["event"];
        if (params["cli_source"] != "copilot" ||
            (event != "agent.session.start" && event != "agent.prompt.submit") ||
            !params["agent_session_id"].isString() || params["agent_session_id"].asString().empty() ||
            params.isMember("wsl_distro") || params.isMember("agent_backend"))
        {
            return {};
        }
        RPC_CALL_ATTRIBUTES_V2_W call{};
        call.Version = 2;
        call.Flags = RPC_QUERY_CLIENT_PID;
        if (RpcServerInqCallAttributesW(nullptr, &call) != RPC_S_OK || !call.ClientPID)
        {
            return {};
        }
        const auto callerId = static_cast<DWORD>(reinterpret_cast<uintptr_t>(call.ClientPID));
        constexpr auto processAccess = PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE;
        const wil::unique_handle caller{ OpenProcess(processAccess, FALSE, callerId) };
        const auto callerCreated = _creationTime(caller.get());
        if (!callerCreated)
        {
            return {};
        }
        const wil::unique_handle snapshot{ CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if (snapshot.get() == INVALID_HANDLE_VALUE)
        {
            return {};
        }
        const auto parentOf = [&](const DWORD pid, const std::wstring_view imageName = {}) {
            PROCESSENTRY32W entry{ sizeof(entry) };
            if (Process32FirstW(snapshot.get(), &entry))
            {
                do
                {
                    if (entry.th32ProcessID == pid)
                    {
                                    return imageName.empty() ||
                                                   CompareStringOrdinal(imageName.data(), static_cast<int>(imageName.size()), entry.szExeFile, -1, TRUE) == CSTR_EQUAL ?
                                               entry.th32ParentProcessID : DWORD{};
                    }
                } while (Process32NextW(snapshot.get(), &entry));
            }
            return DWORD{};
        };
        const auto agentId = parentOf(callerId, L"wtcli.exe");
        const auto rootId = parentOf(agentId);
        wil::unique_handle agent{ OpenProcess(processAccess, FALSE, agentId) };
        wil::unique_handle root{ OpenProcess(processAccess, FALSE, rootId) };
        const auto agentCreated = _creationTime(agent.get());
        const auto rootCreated = _creationTime(root.get());
        if (!rootCreated || rootCreated > agentCreated || !agentCreated || agentCreated > callerCreated)
        {
            return {};
        }
        const auto image = wil::QueryFullProcessImageNameW<std::wstring>(agent.get());
        if (!_isSignedNativeCopilot(image) ||
            !_creationTime(caller.get()) || !_creationTime(agent.get()) || !_creationTime(root.get()))
        {
            return {};
        }
        return std::make_shared<NativeHookOrigin>(NativeHookOrigin{ std::move(root), std::move(agent) });
}
catch (...)
{
    return {};
}

// Static state — set once before registration, never mutated.
WindowEmperor* TerminalProtocolComServer::s_emperor = nullptr;

static DWORD g_comRegistration = 0;
static DWORD g_activeRegistration = 0;
static std::atomic<bool> g_listening{ false };
static std::shared_mutex g_mtx;
static std::thread g_comMtaThread;
static wil::unique_event g_comMtaStop;

// Expose the already-running MTA factory, never an activatable CLSID. A
// worker racing shutdown can only receive a disconnected factory or fail.
static LRESULT CALLBACK FactoryWindowProc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) noexcept
{
    if (message == WM_GETOBJECT && static_cast<DWORD>(lParam) == OBJID_NATIVEOM && g_listening)
    {
        const auto factory = reinterpret_cast<IUnknown*>(GetWindowLongPtrW(window, GWLP_USERDATA));
        if (factory)
        {
            return LresultFromObject(IID_IClassFactory, wParam, factory);
        }
    }
    return DefWindowProcW(window, message, wParam, lParam);
}

static HRESULT RevokeActiveRegistrationUnderLock() noexcept
{
    g_listening = false;
    if (g_activeRegistration)
    {
        RETURN_IF_FAILED(RevokeActiveObject(g_activeRegistration, nullptr));
        g_activeRegistration = 0;
    }
    return S_OK;
}

// Static instance tracking for event delivery to COM clients
std::mutex TerminalProtocolComServer::s_instancesMutex;
std::vector<TerminalProtocolComServer*> TerminalProtocolComServer::s_instances;

void TerminalProtocolComServer::s_setEmperor(WindowEmperor* emperor) noexcept
{
    s_emperor = emperor;
}

HRESULT TerminalProtocolComServer::s_StartListening()
try
{
    std::unique_lock lock{ g_mtx };

    // Register the COM class factory on a dedicated MTA thread so that
    // incoming COM calls are dispatched to MTA worker threads rather than
    // the STA/UI thread. This keeps long-running calls off the UI thread —
    // and is what lets each method co_await onto the UI thread and .get()
    // without blocking the UI thread.
    g_comMtaStop.create(wil::EventOptions::ManualReset);

    wil::unique_event ready(wil::EventOptions::ManualReset);
    HRESULT regHr = S_OK;

    g_comMtaThread = std::thread([&ready, &regHr]() {
        auto coInit = wil::CoInitializeEx(COINIT_MULTITHREADED);

        ComPtr<IUnknown> unk;
        wil::unique_hmodule proxyDll;
        regHr = Microsoft::Terminal::Protocol::LoadAndVerifyLocalProxyDll(proxyDll);
        if (SUCCEEDED(regHr))
        {
            // Set COM's proxy factory, not the terminal server factory below.
            regHr = Microsoft::Terminal::Protocol::RegisterProcessLocalProxyFactory(proxyDll);
        }
        if (SUCCEEDED(regHr))
        {
            // Classic-COM class factory (WRL) — marshaled via the OpenConsoleProxy
            // proxy/stub, not WinRT MBM.
            const auto factory = Make<SimpleClassFactory<TerminalProtocolComServer>>();
            if (!factory)
            {
                regHr = E_OUTOFMEMORY;
            }
            else
            {
                regHr = factory.As(&unk);
                if (SUCCEEDED(regHr))
                {
                    regHr = CoRegisterClassObject(
                        __uuidof(TerminalProtocolComServer),
                        unk.Get(),
                        CLSCTX_LOCAL_SERVER,
                        REGCLS_MULTIPLEUSE,
                        &g_comRegistration);
                    if (SUCCEEDED(regHr))
                    {
                        g_listening = true;
                        // Publish the same factory under the fixed CLSID for non-activating
                        // hook lookups. A ROT failure must not disable ordinary COM clients.
                        LOG_IF_FAILED(RegisterActiveObject(
                            unk.Get(),
                            __uuidof(TerminalProtocolComServer),
                            ACTIVEOBJECT_STRONG,
                            &g_activeRegistration));
                    }
                }
            }
        }

        const WNDCLASSW wc{
            .lpfnWndProc = FactoryWindowProc,
            .hInstance = GetModuleHandleW(nullptr),
            .lpszClassName = TerminalProtocolFactoryWindow,
        };
        const auto atom = SUCCEEDED(regHr) ? RegisterClassW(&wc) : 0;
        wil::unique_hwnd window;
        if (atom)
        {
            window.reset(CreateWindowExW(0, wc.lpszClassName, nullptr, 0, 0, 0, 0, 0, HWND_MESSAGE, nullptr, wc.hInstance, nullptr));
            if (window)
            {
                SetWindowLongPtrW(window.get(), GWLP_USERDATA, reinterpret_cast<LONG_PTR>(unk.Get()));
            }
        }
        ready.SetEvent();

        const auto stop = g_comMtaStop.get();
        while (MsgWaitForMultipleObjects(1, &stop, FALSE, INFINITE, QS_SENDMESSAGE) == WAIT_OBJECT_0 + 1)
        {
            MSG msg{};
            PeekMessageW(&msg, nullptr, 0, 0, PM_NOREMOVE);
        }
        window.reset();
        if (atom)
        {
            UnregisterClassW(wc.lpszClassName, wc.hInstance);
        }
        LOG_IF_FAILED(Microsoft::Terminal::Protocol::UnregisterTerminalProtocolProxy());
    });

    ready.wait();
    if (FAILED(regHr))
    {
        g_comMtaStop.SetEvent();
        g_comMtaThread.join();
    }
    RETURN_IF_FAILED(regHr);
    return S_OK;
}
CATCH_RETURN()

HRESULT TerminalProtocolComServer::s_StopHookListening() noexcept
try
{
    std::unique_lock lock{ g_mtx };
    return RevokeActiveRegistrationUnderLock();
}
CATCH_RETURN()

HRESULT TerminalProtocolComServer::s_StopListening()
{
    std::unique_lock lock{ g_mtx };

    const auto activeResult = RevokeActiveRegistrationUnderLock();

    HRESULT result = S_OK;
    if (g_comRegistration)
    {
        result = CoRevokeClassObject(g_comRegistration);
        g_comRegistration = 0;
    }

    // Signal the MTA thread to exit
    if (g_comMtaStop)
    {
        g_comMtaStop.SetEvent();
    }
    if (g_comMtaThread.joinable())
    {
        g_comMtaThread.join();
    }

    return FAILED(activeResult) ? activeResult : result;
}

TerminalProtocolComServer::~TerminalProtocolComServer()
{
    // Remove this instance from the global fan-out set FIRST. This preserves the
    // global lock order: s_NotifyEventToComClients takes s_instancesMutex before
    // _enqueueEvent takes _deliveryMutex, so destruction must not take
    // _deliveryMutex before _removeInstance takes s_instancesMutex.
    //
    // Once removed, no new fan-out can enqueue into this instance. Then signal
    // the delivery worker to exit; do NOT join. The detached worker owns its own
    // reference to the shared _DeliveryState and never touches `this`, so the
    // object can be destroyed immediately without waiting on a slow OnEvent (and
    // without risking a re-entry deadlock). The worker frees the state when it
    // returns.
    _removeInstance();

    std::shared_ptr<_DeliveryState> d;
    {
        std::lock_guard lock{ _deliveryMutex };
        d = _delivery;
    }
    if (d)
    {
        d->queue.stop();
    }
}

void TerminalProtocolComServer::_addInstance()
{
    std::lock_guard lock{ s_instancesMutex };
    if (_instanceRegistered)
        return;
    _instanceRegistered = true;
    s_instances.push_back(this);
}

void TerminalProtocolComServer::_removeInstance()
{
    std::lock_guard lock{ s_instancesMutex };
    std::erase(s_instances, this);
}

// ============================================================================
// Helpers
// ============================================================================

static winrt::TerminalApp::TerminalPage _getPage(AppHost* host)
{
    if (!host)
        return nullptr;
    const auto logic = host->Logic();
    if (!logic)
        return nullptr;
    const auto root = logic.GetRoot();
    if (!root)
        return nullptr;
    return root.try_as<winrt::TerminalApp::TerminalPage>();
}

static std::shared_ptr<AppHost> _getMostRecentHost(const std::vector<std::shared_ptr<AppHost>>& windows) noexcept
{
    int64_t latest = INT64_MIN;
    std::shared_ptr<AppHost> result;
    for (const auto& host : windows)
    {
        if (const auto activated = host->GetLastActivatedTime(); activated > latest)
        {
            latest = activated;
            result = host;
        }
    }
    return result;
}

// Parse a JSON string into Json::Value
static bool _parseJson(const std::string& str, Json::Value& out)
{
    Json::CharReaderBuilder rb;
    std::string errs;
    std::istringstream ss(str);
    return Json::parseFromStream(rb, ss, &out, &errs);
}

// ── JSON serialization helpers (the wire format is JSON; see wtcli Formatting) ──

static std::string _guidStr(const winrt::guid& g)
{
    wchar_t buf[40]{};
    ::StringFromGUID2(g, buf, ARRAYSIZE(buf));
    std::wstring ws{ buf };
    if (ws.size() > 2 && ws.front() == L'{' && ws.back() == L'}')
        ws = ws.substr(1, ws.size() - 2);
    return winrt::to_string(winrt::hstring{ ws });
}

// Allocate a BSTR from a UTF-8 std::string. Throws E_OUTOFMEMORY on allocation
// failure so the (CATCH_RETURN-wrapped) caller returns a failure HRESULT rather
// than S_OK with a null out-param.
static BSTR _bstr(const std::string& utf8)
{
    BSTR b = ::SysAllocString(winrt::to_hstring(utf8).c_str());
    THROW_IF_NULL_ALLOC(b);
    return b;
}

// Serialize a Json::Value to a compact BSTR.
static BSTR _bstrFromJson(const Json::Value& v)
{
    Json::StreamWriterBuilder wb;
    wb["indentation"] = "";
    return _bstr(Json::writeString(wb, v));
}

static Json::Value _toJson(const Protocol::WindowInfo& w)
{
    Json::Value v;
    v["window_id"] = static_cast<Json::UInt64>(w.WindowId);
    v["title"] = winrt::to_string(w.Title);
    v["is_focused"] = static_cast<bool>(w.IsFocused);
    v["tab_count"] = static_cast<Json::UInt>(w.TabCount);
    return v;
}

static Json::Value _toJson(const Protocol::TabInfo& t)
{
    Json::Value v;
    v["tab_id"] = static_cast<Json::UInt>(t.TabId);
    v["window_id"] = static_cast<Json::UInt64>(t.WindowId);
    v["title"] = winrt::to_string(t.Title);
    v["is_active"] = static_cast<bool>(t.IsActive);
    v["pane_count"] = static_cast<Json::UInt>(t.PaneCount);
    return v;
}

static Json::Value _toJson(const Protocol::PaneInfo& p)
{
    Json::Value v;
    v["session_id"] = _guidStr(p.SessionId);
    v["tab_id"] = static_cast<Json::UInt>(p.TabId);
    v["window_id"] = static_cast<Json::UInt64>(p.WindowId);
    v["title"] = winrt::to_string(p.Title);
    v["profile"] = winrt::to_string(p.Profile);
    v["is_active"] = static_cast<bool>(p.IsActive);
    v["is_agent_pane"] = static_cast<bool>(p.IsAgentPane);
    v["native_agent_provider_id"] = winrt::to_string(p.NativeAgentProviderId);
    v["pid"] = static_cast<Json::UInt>(p.Pid);
    v["size"]["rows"] = p.Rows;
    v["size"]["columns"] = p.Columns;
    v["cwd"] = winrt::to_string(p.Cwd);
    v["shell"] = winrt::to_string(p.Shell);
    v["shell_version"] = winrt::to_string(p.ShellVersion);
    return v;
}

static Json::Value _toJson(const Protocol::PaneOutput& o)
{
    Json::Value v;
    v["session_id"] = _guidStr(o.SessionId);
    v["content"] = winrt::to_string(o.Content);
    v["line_count"] = o.LineCount;
    v["truncated"] = static_cast<bool>(o.Truncated);
    v["has_marks"] = static_cast<bool>(o.HasMarks);
    return v;
}

static Json::Value _toJson(const Protocol::PaneContext& context)
{
    Json::Value v;
    v["pane"] = _toJson(context.Pane);
    v["content"] = winrt::to_string(context.Content);
    v["output_source"] = winrt::to_string(context.OutputSource);
    v["fallback_reason"] = winrt::to_string(context.FallbackReason);
    v["line_count"] = context.LineCount;
    v["truncated"] = static_cast<bool>(context.Truncated);
    v["has_marks"] = static_cast<bool>(context.HasMarks);
    return v;
}

static Json::Value _toJson(const Protocol::ProcessStatus& s)
{
    Json::Value v;
    v["session_id"] = _guidStr(s.SessionId);
    v["state"] = winrt::to_string(s.State);
    v["pid"] = static_cast<Json::UInt>(s.Pid);
    v["has_exit_code"] = static_cast<bool>(s.HasExitCode);
    // Only emit exit_code when it's meaningful; clients gate on has_exit_code,
    // so omitting it for a still-running process avoids a misleading 0.
    if (s.HasExitCode)
        v["exit_code"] = s.ExitCode;
    return v;
}

static Json::Value _toJson(const Protocol::SessionVariable& s)
{
    Json::Value v;
    v["session_id"] = _guidStr(s.SessionId);
    v["name"] = winrt::to_string(s.Name);
    v["value"] = winrt::to_string(s.Value);
    v["exists"] = static_cast<bool>(s.Exists);
    return v;
}

static Json::Value _toJson(const Protocol::TabCreationResult& r)
{
    Json::Value v;
    v["tab_id"] = static_cast<Json::UInt>(r.TabId);
    v["session_id"] = _guidStr(r.SessionId);
    v["window_id"] = static_cast<Json::UInt64>(r.WindowId);
    v["pid"] = static_cast<Json::UInt>(r.Pid);
    return v;
}

// Convert an [in] BSTR to a winrt::hstring (null-safe).
static winrt::hstring _hstr(BSTR b)
{
    return b ? winrt::hstring{ b } : winrt::hstring{};
}

void TerminalProtocolComServer::_ensurePageEventsRegistered()
{
    if (!s_emperor)
        return;

    // Per-TerminalPage registration tracking. Each window gets its
    // ProtocolVtSequenceReceived wired exactly once, so events from any
    // window — not just the lexically-first one — reach the COM fan-out.
    //
    // Key on `winrt::weak_ref<TerminalPage>` rather than `AppHost*`:
    // - A closed window's AppHost is destructed and the same memory
    //   address may later be reused by a freshly-created AppHost. With a
    //   raw-pointer key the new window would be misidentified as
    //   "already registered" and silently skipped (ABA bug).
    // - `weak_ref` tracks the WinRT object's actual identity; dead
    //   entries surface as `weak_ref::get()` returning null, and new
    //   pages are recognized as distinct even if they share an address
    //   with a defunct one.
    static std::mutex s_regMutex;
    static std::vector<winrt::weak_ref<winrt::TerminalApp::TerminalPage>> s_registered;

    std::lock_guard lock{ s_regMutex };

    // Prune dead entries (page destructed → weak_ref returns null).
    std::erase_if(s_registered, [](const auto& w) { return !w.get(); });

    // Register any TerminalPage we haven't seen before. If the page
    // isn't ready yet (early startup race), skip silently — the next
    // Subscribe() or s_OnWindowAdded() call will retry.
    for (const auto& host : s_emperor->GetWindows())
    {
        const auto page = _getPage(host.get());
        if (!page)
        {
            continue;
        }

        const bool alreadyRegistered = std::any_of(
            s_registered.begin(),
            s_registered.end(),
            [&page](const auto& w) {
                const auto p = w.get();
                return p && p == page;
            });
        if (alreadyRegistered)
        {
            continue;
        }

        page.ProtocolVtSequenceReceived(
            [](auto&&, const winrt::hstring& eventJson) {
                s_NotifyEventToComClients(winrt::to_string(eventJson));
            });
        s_registered.push_back(winrt::make_weak(page));
    }
}

void TerminalProtocolComServer::s_OnWindowAdded(AppHost* /*host*/)
{
    _ensurePageEventsRegistered();
}

void TerminalProtocolComServer::s_NotifyEventToComClients(const std::string& eventJson)
{
    // Enqueue the event into every connected subscriber's bounded queue and
    // return immediately. Each subscriber's dedicated worker thread performs
    // the synchronous cross-process OnEvent OFF this (producer) thread, so a
    // slow or blocked subscriber can no longer stall the terminal UI thread,
    // and subscribers are isolated from one another. See issue #239.
    //
    // Instance members are touched only under s_instancesMutex; _removeInstance
    // takes the same lock, so an instance cannot be erased mid-iteration. This
    // matches the locking discipline of the previous (synchronous) fan-out.
    std::lock_guard lock{ s_instancesMutex };
    for (auto* instance : s_instances)
    {
        instance->_enqueueEvent(eventJson);
    }
}

void TerminalProtocolComServer::_enqueueEvent(const std::string& eventJson)
{
    // Hand the event to the current subscriber's bounded queue and return. The
    // queue applies the subscribe-gate (drops while inactive) and drop-oldest
    // back-pressure; the producer never blocks. The detached worker performs the
    // actual cross-process OnEvent. Hold the shared_ptr across the push so a
    // concurrent Unsubscribe swap can't free the state from under us.
    std::shared_ptr<_DeliveryState> d;
    {
        std::lock_guard lock{ _deliveryMutex };
        d = _delivery;
    }
    d->queue.try_push(eventJson);
}

void TerminalProtocolComServer::_runDeliveryWorker(std::shared_ptr<_DeliveryState> state)
{
    // Resolve the agile sink reference and call OnEvent on THIS dedicated MTA
    // thread, so the synchronous cross-process call never runs on a producer
    // (UI/STA or COM MTA) thread. MTA init is required so Resolve hands back a
    // proxy valid on this thread. The worker owns `state`; when wait_pop returns
    // false (stop()) the loop exits and the last reference is released here.
    //
    // This worker is DETACHED: an exception escaping the thread function would
    // call std::terminate and crash the whole process. Everything therefore runs
    // under a catch-all — a per-event catch drops one bad event and keeps the
    // worker alive; the outer catch handles a CoInitializeEx / wait_pop failure
    // by exiting cleanly.
    try
    {
        auto coInit = wil::CoInitializeEx(COINIT_MULTITHREADED);

        std::string eventJson;
        while (state->queue.wait_pop(eventJson))
        {
            try
            {
                ComPtr<IAgileReference> ref;
                {
                    std::lock_guard lock{ state->mutex };
                    ref = state->sinkRef;
                }
                if (!ref)
                {
                    // Not subscribed (yet / anymore) — drop and keep waiting.
                    continue;
                }

                wil::unique_bstr eventBstr{ ::SysAllocString(winrt::to_hstring(eventJson).c_str()) };
                if (!eventBstr)
                {
                    // OOM allocating the payload — skip rather than call OnEvent
                    // with a null BSTR, which would break the event contract.
                    continue;
                }

                // Resolve the agile reference to a sink proxy valid on THIS
                // thread, then call it (cross-apartment-safe callback path).
                // Short-circuit so OnEvent is never called on a null sink.
                ComPtr<ITerminalProtocolEventSink> sink;
                if (FAILED(ref->Resolve(IID_PPV_ARGS(&sink))) || !sink || FAILED(sink->OnEvent(eventBstr.get())))
                {
                    // The sink can no longer be resolved, or the client
                    // disconnected — treat as a disconnect: close the gate and
                    // clear the sink so producers stop enqueuing (and we stop
                    // churning) for a dead client. BUT only if this is STILL the
                    // sink we just used: a concurrent re-Subscribe may have
                    // swapped in a new sink while this delivery (using the old
                    // `ref`) was in flight, and we must not clobber it.
                    std::lock_guard lock{ state->mutex };
                    if (state->sinkRef.Get() == ref.Get())
                    {
                        state->sinkRef.Reset();
                        state->queue.set_active(false);
                    }
                }
            }
            catch (...)
            {
                // Never let an exception escape a detached worker. Drop this
                // event and keep delivering.
            }
        }
    }
    catch (...)
    {
        // CoInitializeEx / wait_pop failure — exit the worker without crashing.
    }
}

// ============================================================================
// ITerminalProtocol — Meta
// ============================================================================

STDMETHODIMP TerminalProtocolComServer::Authenticate(BSTR token, BSTR* resultJson)
try
{
    RETURN_HR_IF_NULL(E_POINTER, resultJson);
    *resultJson = nullptr;
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);

    // Compatibility handshake only. COM activation is the trust boundary; no
    // ITerminalProtocol method is gated on this call.
    if (token && std::wstring_view{ token, SysStringLen(token) } == TerminalReadWorkerToken)
    {
        _readWorker = true;
    }
    Json::Value v;
    v["authenticated"] = true;
    // 2.4 — ListProfiles queries effective runtime profiles, including dynamic profiles.
    v["protocol_version"] = "2.4";
    *resultJson = _bstrFromJson(v);
    return S_OK;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::GetCapabilities(BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;

    static const std::vector<std::string> supportedMethods = {
        "authenticate",
        "get_capabilities",
        "get_active_pane",
        "list_windows",
        "list_tabs",
        "list_panes",
        "read_pane_output",
        "get_process_status",
        "get_session_variable",
        "get_settings",
        "create_tab",
        "split_pane",
        "create_agent_cli_tab",
        "create_native_profile_resume_tab",
        "create_wsl_cli_resume_tab_v1",
        "split_agent_cli_pane",
        "close_pane",
        "send_input",
        "focus_pane",
        "set_session_variable",
        "subscribe",
        "unsubscribe",
        "send_event",
        "get_pane_context",
        "list_profiles",
    };

    Json::Value methods(Json::arrayValue);
    for (const auto& m : supportedMethods)
        methods.append(m);

    *json = _bstrFromJson(methods);
    return S_OK;
}
CATCH_RETURN()

// ============================================================================
// Queries
// ============================================================================

STDMETHODIMP TerminalProtocolComServer::ListProfiles(BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);

    const auto host = _getMostRecentHost(s_emperor->GetWindows());
    RETURN_HR_IF(E_FAIL, !host);
    const auto page = _getPage(host.get());
    RETURN_HR_IF(E_FAIL, !page);

    Json::Value profiles(Json::arrayValue);
    for (const auto& profile : page.GetProtocolProfiles().get())
    {
        Json::Value entry(Json::objectValue);
        // Profile lookup requires braces; pane session IDs omit them.
        entry["id"] = "{" + _guidStr(profile.Id) + "}";
        entry["name"] = winrt::to_string(profile.Name);
        entry["is_default"] = profile.IsDefault;
        if (!profile.AgentId.empty())
        {
            entry["agent_id"] = winrt::to_string(profile.AgentId);
        }
        profiles.append(std::move(entry));
    }
    *json = _bstrFromJson(profiles);
    return S_OK;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::GetActivePane(BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);

    const auto windows = s_emperor->GetWindows();
    const auto host = _getMostRecentHost(windows);
    RETURN_HR_IF(E_FAIL, !host);

    const auto page = _getPage(host.get());
    RETURN_HR_IF(E_FAIL, !page);

    auto info = page.GetProtocolActivePane().get();
    RETURN_HR_IF(E_FAIL, info.SessionId == winrt::guid{});

    // TerminalPage doesn't know the window ID — fill it in here.
    const auto& props = host->Logic().WindowProperties();
    info.WindowId = props.WindowId();

    *json = _bstrFromJson(_toJson(info));
    return S_OK;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::ListWindows(BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);

    const auto windows = s_emperor->GetWindows();
    const auto mostRecent = _getMostRecentHost(windows);
    Json::Value arr(Json::arrayValue);

    for (const auto& host : windows)
    {
        const auto logic = host->Logic();
        if (!logic)
            continue;

        const auto& props = logic.WindowProperties();

        Protocol::WindowInfo info{};
        info.WindowId = props.WindowId();
        info.Title = props.WindowNameForDisplay();
        info.IsFocused = (host == mostRecent);
        info.TabCount = logic.TabCount();
        arr.append(_toJson(info));
    }

    *json = _bstrFromJson(arr);
    return S_OK;
}
CATCH_RETURN()
STDMETHODIMP TerminalProtocolComServer::ListTabs(unsigned __int64 windowIdFilter, BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);

    Json::Value arr(Json::arrayValue);

    for (const auto& page : s_emperor->GetProtocolPages())
    {
        const auto props = page.WindowProperties();
        if (windowIdFilter != 0 && props.WindowId() != windowIdFilter)
            continue;

        const auto windowId = props.WindowId();
        const auto tabs = page.GetProtocolTabs().get();
        for (uint32_t i = 0; i < tabs.Size(); ++i)
        {
            auto t = tabs.GetAt(i);
            t.WindowId = windowId;
            arr.append(_toJson(t));
        }
    }

    *json = _bstrFromJson(arr);
    return S_OK;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::GetPaneOwnership(BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);

    // Dispatch every page before waiting. Reserve the rest of the two-second
    // caller budget for COM, serialization and the worker pipes.
    const auto deadline = GetTickCount64() + 1500;
    std::vector<winrt::Windows::Foundation::IAsyncOperation<winrt::hstring>> pending;
    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (page)
        {
            try
            {
                pending.emplace_back(page.GetProtocolPaneOwnership(deadline));
            }
            CATCH_LOG()
        }
    }

    Json::Value owners{ Json::arrayValue };
    for (const auto& operation : pending)
    {
        try
        {
            const auto now = GetTickCount64();
            if (now < deadline && operation.Status() == winrt::Windows::Foundation::AsyncStatus::Started)
            {
                operation.wait_for(std::chrono::milliseconds{ static_cast<int64_t>(deadline - now) });
            }
            if (operation.Status() != winrt::Windows::Foundation::AsyncStatus::Completed)
            {
                continue;
            }
            std::istringstream input{ winrt::to_string(operation.GetResults()) };
            Json::Value rows;
            if (Json::parseFromStream(Json::CharReaderBuilder{}, input, &rows, nullptr) && rows.isArray())
            {
                for (auto& row : rows)
                {
                    owners.append(std::move(row));
                }
            }
        }
        CATCH_LOG()
    }
    *json = _bstrFromJson(owners);
    return S_OK;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::ListPanes(unsigned __int64 windowIdFilter, unsigned long tabIdFilter, BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);

    Json::Value arr(Json::arrayValue);

    for (const auto& page : s_emperor->GetProtocolPages())
    {
        const auto props = page.WindowProperties();
        if (windowIdFilter != 0 && props.WindowId() != windowIdFilter)
            continue;

        const auto windowId = props.WindowId();
        const auto panes = page.GetProtocolPanes(tabIdFilter).get();
        for (uint32_t i = 0; i < panes.Size(); ++i)
        {
            auto p = panes.GetAt(i);
            p.WindowId = windowId;
            arr.append(_toJson(p));
        }
    }

    *json = _bstrFromJson(arr);
    return S_OK;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::ReadPaneOutput(GUID sessionId, BSTR source, long maxLines, BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);

    const auto src = _hstr(source);
    const auto effectiveSource = src.empty() ? winrt::hstring{ L"scrollback" } : src;

    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
            continue;

        auto info = page.ReadProtocolPaneOutput(winrt::guid{ sessionId }, effectiveSource, maxLines).get();
        if (info.SessionId != winrt::guid{})
        {
            *json = _bstrFromJson(_toJson(info));
            return S_OK;
        }
    }

    return E_FAIL; // Pane not found
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::GetPaneContext(
    GUID sourceSessionId,
    boolean hasExplicitSource,
    long maxLines,
    long maxCharacters,
    BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;
    const auto fail = [&](const char* reason, HRESULT hr = E_FAIL, AppHost* host = nullptr) noexcept {
        try
        {
            const auto logic = host ? host->Logic() : nullptr;
            winrt::TerminalApp::implementation::_agentPaneLog(fmt::format(
                "pane_context_com_failed reason={} server_pid={} window_id={} explicit_source={} source_session={} hr=0x{:08X}",
                reason,
                GetCurrentProcessId(),
                logic ? logic.WindowProperties().WindowId() : 0,
                hasExplicitSource != 0,
                winrt::to_string(winrt::to_hstring(winrt::guid{ sourceSessionId })),
                static_cast<uint32_t>(hr)));
        }
        catch (...)
        {
        }
        return hr;
    };
    if (!s_emperor)
        return fail("server_not_initialized", E_NOT_VALID_STATE);
    const auto getContext = [&](const auto& page, AppHost* host) {
        try
        {
            return page.GetProtocolPaneContext(
                           hasExplicitSource ? winrt::guid{ sourceSessionId } : winrt::guid{},
                           hasExplicitSource != 0,
                           maxLines,
                           maxCharacters)
                .get();
        }
        catch (...)
        {
            fail("page_context_exception", wil::ResultFromCaughtException(), host);
            throw;
        }
    };

    constexpr long MaxContextLines = 1000;
    constexpr long MaxContextCharacters = 100000;
    RETURN_HR_IF(E_INVALIDARG, maxLines < 0 || maxLines > MaxContextLines);
    RETURN_HR_IF(E_INVALIDARG, maxCharacters < 0 || maxCharacters > MaxContextCharacters);

    const auto windows = s_emperor->GetWindows();
    if (hasExplicitSource)
    {
        RETURN_HR_IF(E_INVALIDARG, InlineIsEqualGUID(sourceSessionId, GUID{}));

        for (const auto& page : s_emperor->GetProtocolPages())
        {
            if (!page)
            {
                continue;
            }

            auto context = getContext(page, nullptr);
            if (context.Pane.SessionId != winrt::guid{})
            {
                context.Pane.WindowId = page.WindowProperties().WindowId();
                auto value = _toJson(context);
                // Response-only membership avoids changing the protocol PaneContext ABI.
                value["pane"]["is_background_tab"] = page.GetProtocolPaneIsBackground(context.Pane.SessionId).get();
                *json = _bstrFromJson(value);
                return S_OK;
            }
        }
        return fail("explicit_source_unresolved", HRESULT_FROM_WIN32(ERROR_NOT_FOUND));
    }

    const auto host = _getMostRecentHost(windows);
    if (!host)
        return fail("no_recent_host");

    const auto page = _getPage(host.get());
    if (!page)
        return fail("page_unavailable", E_FAIL, host.get());

    auto context = getContext(page, host.get());
    if (context.Pane.SessionId == winrt::guid{})
        return fail("page_returned_no_pane", E_FAIL, host.get());

    context.Pane.WindowId = host->Logic().WindowProperties().WindowId();
    auto value = _toJson(context);
    value["pane"]["is_background_tab"] = page.GetProtocolPaneIsBackground(context.Pane.SessionId).get();
    *json = _bstrFromJson(value);
    return S_OK;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::GetProcessStatus(GUID sessionId, BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);

    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
            continue;

        auto info = page.GetProtocolProcessStatus(winrt::guid{ sessionId }).get();
        if (info.SessionId != winrt::guid{})
        {
            *json = _bstrFromJson(_toJson(info));
            return S_OK;
        }
    }

    return E_FAIL;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::GetSessionVariable(GUID sessionId, BSTR name, BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);

    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
            continue;

        auto info = page.GetProtocolSessionVariable(winrt::guid{ sessionId }, _hstr(name)).get();
        if (info.SessionId != winrt::guid{})
        {
            *json = _bstrFromJson(_toJson(info));
            return S_OK;
        }
    }

    return E_FAIL;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::GetSettings(BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;

    // Killing a timed-out worker cannot cancel a synchronous file read.
    // Limit only opted-in worker connections, including across reconnects.
    static std::counting_semaphore<8> reads{ 8 };
    const bool worker = _readWorker.load();
    RETURN_HR_IF(HRESULT_FROM_WIN32(ERROR_BUSY), worker && !reads.try_acquire());
    const auto release = wil::scope_exit([worker] {
        if (worker)
        {
            reads.release();
        }
    });

    const std::filesystem::path settingsPath{
        std::wstring_view{ winrt::Microsoft::Terminal::Settings::Model::CascadiaSettings::SettingsPath() }
    };
    *json = _bstr(til::io::read_file_as_utf8_string_if_exists(settingsPath));
    return S_OK;
}
CATCH_RETURN()

// ============================================================================
// Mutations
// ============================================================================

STDMETHODIMP TerminalProtocolComServer::CreateTab(unsigned __int64 windowId,
                                                  BSTR profile,
                                                  BSTR commandline,
                                                  BSTR title,
                                                  BSTR startingDirectory,
                                                  boolean suppressAppTitle,
                                                  boolean background,
                                                  BSTR* json)
{
    return _CreateTab(windowId, profile, commandline, title, startingDirectory, suppressAppTitle, background, {}, json);
}

static winrt::hstring _CanonicalNativeAgentProviderId(const winrt::hstring& provider)
{
    namespace Registry = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
    namespace Policy = ::Microsoft::Terminal::Settings::Model::AgentPolicy;
    Policy::Reload();
    const auto id = Registry::CanonicalNativeAgentProviderId(std::wstring_view{ provider });
    THROW_HR_IF(E_INVALIDARG, id.empty());
    THROW_HR_IF(E_ACCESSDENIED, !Registry::IsNativeAgentProviderAllowed(id, *Policy::_GetSnapshot()));
    return winrt::hstring{ id };
}

STDMETHODIMP TerminalProtocolComServer::CreateAgentCliTab(unsigned __int64 windowId, BSTR profile, BSTR commandline, BSTR title, BSTR startingDirectory, boolean suppressAppTitle, boolean background, BSTR providerId, BSTR* json)
try
{
    return _CreateTab(windowId, profile, commandline, title, startingDirectory, suppressAppTitle, background, _CanonicalNativeAgentProviderId(_hstr(providerId)), json);
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::CreateNativeProfileResumeTab(unsigned __int64 windowId, BSTR eventJson, BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;
    const auto requestText = _hstr(eventJson);
    Json::Value request;
    const auto isWslResume = ProtocolParsing::ParseJson(winrt::to_string(requestText), request) &&
                             request.isObject() && request["params"].isObject() &&
                             request["params"]["resume_target"] == "wsl_cli_v1";
    const auto rejectBeforeDispatch = [&]() {
        Json::Value receipt;
        receipt["request_id"] = request["params"]["request_id"];
        receipt["success"] = false;
        receipt["error"] = "The target Terminal window no longer exists.";
        *json = _bstrFromJson(receipt);
        return *json ? S_OK : E_OUTOFMEMORY;
    };
    if (isWslResume && !s_emperor)
    {
        return rejectBeforeDispatch();
    }
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);
    RETURN_HR_IF(E_INVALIDARG, windowId == 0);
    for (const auto& host : s_emperor->GetWindows())
    {
        const auto logic = host->Logic();
        if (logic && logic.WindowProperties().WindowId() == windowId)
        {
            const auto page = _getPage(host.get());
            if (isWslResume && !page)
            {
                return rejectBeforeDispatch();
            }
            RETURN_HR_IF(E_FAIL, !page);
            const auto receipt = page.CreateNativeProfileResumeTab(requestText).get();
            *json = SysAllocStringLen(receipt.c_str(), receipt.size());
            RETURN_HR_IF_NULL(E_OUTOFMEMORY, *json);
            return S_OK;
        }
    }
    if (isWslResume)
    {
        return rejectBeforeDispatch();
    }
    return HRESULT_FROM_WIN32(ERROR_NOT_FOUND);
}
CATCH_RETURN()

HRESULT TerminalProtocolComServer::_CreateTab(unsigned __int64 windowId, BSTR profile, BSTR commandline, BSTR title, BSTR startingDirectory, boolean suppressAppTitle, boolean background, const winrt::hstring& nativeAgentProviderId, BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);

    // Hold a strong snapshot while resolving and dispatching to the target.
    // A drag can add or remove WindowEmperor entries concurrently with this
    // COM MTA call.
    const auto windows = s_emperor->GetWindows();
    std::shared_ptr<AppHost> targetHost;
    if (windowId != 0)
    {
        for (const auto& host : windows)
        {
            const auto logic = host->Logic();
            if (logic && logic.WindowProperties().WindowId() == windowId)
            {
                targetHost = host;
                break;
            }
        }
    }
    else
    {
        targetHost = _getMostRecentHost(windows);
    }
    RETURN_HR_IF(E_FAIL, !targetHost);

    const auto page = _getPage(targetHost.get());
    RETURN_HR_IF(E_FAIL, !page);

    // Build NewTerminalArgs.
    winrt::Microsoft::Terminal::Settings::Model::NewTerminalArgs newTermArgs;
    newTermArgs.NativeAgentProviderId(nativeAgentProviderId);
    const auto profileH = _hstr(profile);
    const auto commandlineH = _hstr(commandline);
    const auto titleH = _hstr(title);
    const auto startingDirectoryH = _hstr(startingDirectory);
    if (!profileH.empty())
        newTermArgs.Profile(profileH);
    if (!commandlineH.empty())
        newTermArgs.Commandline(commandlineH);
    if (!startingDirectoryH.empty())
        newTermArgs.StartingDirectory(startingDirectoryH);
    if (!titleH.empty())
    {
        newTermArgs.TabTitle(titleH);
        if (suppressAppTitle)
            newTermArgs.SuppressApplicationTitle(true);
    }

    auto cr = page.CreateProtocolTab(newTermArgs, background != 0).get();
    RETURN_HR_IF(E_FAIL, cr.SessionId == winrt::guid{});

    const auto& props = targetHost->Logic().WindowProperties();
    cr.WindowId = props.WindowId();
    *json = _bstrFromJson(_toJson(cr));
    return S_OK;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::SplitPane(GUID sessionId,
                                                  BSTR direction,
                                                  float size,
                                                  BSTR profile,
                                                  BSTR commandline,
                                                  boolean background,
                                                  BSTR* json)
{
    return _SplitPane(sessionId, direction, size, profile, commandline, background, {}, json);
}

STDMETHODIMP TerminalProtocolComServer::SplitAgentCliPane(GUID sessionId, BSTR direction, float size, BSTR profile, BSTR commandline, boolean background, BSTR providerId, BSTR* json)
try
{
    return _SplitPane(sessionId, direction, size, profile, commandline, background, _CanonicalNativeAgentProviderId(_hstr(providerId)), json);
}
CATCH_RETURN()

HRESULT TerminalProtocolComServer::_SplitPane(GUID sessionId, BSTR direction, float size, BSTR profile, BSTR commandline, boolean background, const winrt::hstring& nativeAgentProviderId, BSTR* json)
try
{
    RETURN_HR_IF_NULL(E_POINTER, json);
    *json = nullptr;
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);
    RETURN_HR_IF(E_INVALIDARG, winrt::guid{ sessionId } == winrt::guid{});

    // Map direction string to SplitDirection enum via shared parsing logic.
    const auto parsedDir = ProtocolParsing::ParseSplitDirection(winrt::to_string(_hstr(direction)));
    auto splitDir = static_cast<winrt::Microsoft::Terminal::Settings::Model::SplitDirection>(
        static_cast<int>(parsedDir));

    // Build NewTerminalArgs.
    winrt::Microsoft::Terminal::Settings::Model::NewTerminalArgs newTermArgs;
    newTermArgs.NativeAgentProviderId(nativeAgentProviderId);
    const auto profileH = _hstr(profile);
    const auto commandlineH = _hstr(commandline);
    if (!profileH.empty())
        newTermArgs.Profile(profileH);
    if (!commandlineH.empty())
        newTermArgs.Commandline(commandlineH);

    for (const auto& host : s_emperor->GetWindows())
    {
        const auto page = _getPage(host.get());
        if (!page)
            continue;

        auto cr = page.SplitProtocolPane(winrt::guid{ sessionId }, splitDir, size, newTermArgs, background != 0).get();
        if (cr.SessionId == winrt::guid{})
            continue; // pane not in this window

        const auto& props = host->Logic().WindowProperties();
        cr.WindowId = props.WindowId();
        *json = _bstrFromJson(_toJson(cr));
        return S_OK;
    }

    return E_FAIL;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::ClosePane(GUID sessionId)
try
{
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);
    RETURN_HR_IF(E_INVALIDARG, winrt::guid{ sessionId } == winrt::guid{});

    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
            continue;

        if (page.CloseProtocolPane(winrt::guid{ sessionId }).get())
            return S_OK;
    }

    return E_FAIL;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::SendInput(GUID sessionId, BSTR text)
try
{
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);
    RETURN_HR_IF(E_INVALIDARG, winrt::guid{ sessionId } == winrt::guid{});

    const auto textH = _hstr(text);

    // Empty input is a no-op, matching ControlCore::SendInput semantics so
    // COM clients that send "" don't see surprising E_INVALIDARG failures.
    if (textH.empty())
    {
        return S_OK;
    }

    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
            continue;

        if (page.SendProtocolInput(winrt::guid{ sessionId }, textH).get())
            return S_OK;
    }

    return E_FAIL;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::FocusPane(GUID sessionId)
try
{
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);
    RETURN_HR_IF(E_INVALIDARG, winrt::guid{ sessionId } == winrt::guid{});

    auto windows = s_emperor->GetWindows();
    if (const auto recent = _getMostRecentHost(windows))
    {
        const auto position = std::ranges::find(windows, recent);
        std::rotate(windows.begin(), position, std::next(position));
    }
    for (const auto& host : windows)
    {
        const auto page = _getPage(host.get());
        if (!page)
            continue;

        if (page.FocusProtocolPane(winrt::guid{ sessionId }).get())
            return S_OK;
    }

    return E_FAIL;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::SetSessionVariable(GUID sessionId, BSTR name, BSTR value)
try
{
    RETURN_HR_IF(E_NOT_VALID_STATE, !s_emperor);
    RETURN_HR_IF(E_INVALIDARG, winrt::guid{ sessionId } == winrt::guid{});

    const auto nameH = _hstr(name);
    RETURN_HR_IF(E_INVALIDARG, nameH.empty());

    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
            continue;

        if (page.SetProtocolSessionVariable(winrt::guid{ sessionId }, nameH, _hstr(value)).get())
            return S_OK;
    }

    return E_FAIL;
}
CATCH_RETURN()

// ============================================================================
// Events — push-based via classic sink
// ============================================================================

STDMETHODIMP TerminalProtocolComServer::Subscribe(ITerminalProtocolEventSink* sink)
try
{
    RETURN_HR_IF(E_INVALIDARG, !sink);

    // Store the sink as an agile reference so it can be resolved + called from
    // any apartment (the VT-event fan-out runs on the UI/STA thread, while the
    // sink was unmarshaled on an MTA thread).
    ComPtr<IAgileReference> ref;
    RETURN_IF_FAILED(::RoGetAgileReference(AGILEREFERENCE_DEFAULT, __uuidof(ITerminalProtocolEventSink), sink, &ref));

    std::shared_ptr<_DeliveryState> d;
    {
        std::lock_guard lock{ _deliveryMutex };
        d = _delivery;
    }
    {
        std::lock_guard lock{ d->mutex };
        d->sinkRef = ref;
    }

    // Open the subscribe-gate, then start the detached delivery worker once for
    // this state so OnEvent never runs on the producer thread. If thread
    // creation throws, roll the gate back so producers don't enqueue
    // undeliverable work for a subscriber with no worker.
    d->queue.set_active(true);
    {
        std::lock_guard lock{ d->mutex };
        if (!d->workerStarted)
        {
            try
            {
                std::thread(&TerminalProtocolComServer::_runDeliveryWorker, d).detach();
            }
            catch (...)
            {
                d->queue.set_active(false);
                throw;
            }
            d->workerStarted = true;
        }
    }

    // Subscribe, rather than the advisory Authenticate call, makes this client
    // eligible for global event fan-out.
    _addInstance();

    // Ensure page events are wired up (one-time global init).
    _ensurePageEventsRegistered();
    return S_OK;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::Unsubscribe()
try
{
    // Allocate the fresh replacement state BEFORE taking the lock so a throwing
    // allocation is caught by CATCH_RETURN (escaping a COM method would crash
    // the process) and never leaves _delivery half-swapped under the lock.
    auto fresh = std::make_shared<_DeliveryState>(s_maxQueuedEvents);

    // Non-blocking teardown: swap in the fresh state for any future Subscribe,
    // then signal the old worker to stop. We never join — a worker blocked in a
    // slow OnEvent, or a client re-entering Unsubscribe from within its own
    // OnEvent handler, must not stall or deadlock this call. The detached worker
    // owns its reference to `old` and frees it when it returns.
    std::shared_ptr<_DeliveryState> old;
    {
        std::lock_guard lock{ _deliveryMutex };
        old = _delivery;
        _delivery = std::move(fresh);
    }
    old->queue.set_active(false);
    {
        std::lock_guard lock{ old->mutex };
        old->sinkRef.Reset();
    }
    old->queue.stop();
    return S_OK;
}
CATCH_RETURN()

STDMETHODIMP TerminalProtocolComServer::SendEvent(BSTR eventJson)
try
{
    const auto eventH = _hstr(eventJson);
    auto jsonStr = winrt::to_string(eventH);
    Json::Value evt;
    const auto route = ProtocolParsing::ClassifySendEvent(jsonStr, evt);
    RETURN_HR_IF(E_INVALIDARG, route == ProtocolParsing::SendEventRoute::Invalid);

    switch (route)
    {
    case ProtocolParsing::SendEventRoute::AutofixState:
        _dispatchAutofixStateToPage(eventH);
        return S_OK;
    case ProtocolParsing::SendEventRoute::AgentStatus:
        _dispatchAgentStatusToPage(eventH);
        return S_OK;
    case ProtocolParsing::SendEventRoute::AgentAvailability:
    case ProtocolParsing::SendEventRoute::AgentInstallation:
        _dispatchAgentAvailabilityToPage(eventH);
        if (route == ProtocolParsing::SendEventRoute::AgentInstallation)
        {
            s_NotifyEventToComClients(jsonStr);
        }
        return S_OK;
    case ProtocolParsing::SendEventRoute::AgentSwitch:
        _dispatchAgentSwitchToPage(eventH);
        return S_OK;
    case ProtocolParsing::SendEventRoute::CloseAgentPane:
        // User pressed Ctrl+C twice in the wta TUI. Marshal to the UI
        // thread; the page-side handler resolves the tab via `tab_id`
        // and tears down that tab's agent pane.
        _dispatchCloseAgentPaneToPage(eventH);
        return S_OK;
    case ProtocolParsing::SendEventRoute::DefaultPaste:
        _dispatchDefaultPasteToPage(eventH);
        return S_OK;
    case ProtocolParsing::SendEventRoute::AgentContextMenu:
        _dispatchAgentContextMenuToPage(eventH);
        return S_OK;
    case ProtocolParsing::SendEventRoute::AgentState:
        // Per-tab agent-pane UI snapshot from wta. Page-side handler
        // routes by `tab_id` to the matching AgentPaneContent (creating
        // or tearing down the pane on that tab as needed).
        _dispatchAgentStateChangedToPage(eventH);
        return S_OK;
    case ProtocolParsing::SendEventRoute::ResumeInNewAgentTab:
        // Session view's Shift+Enter handler in the wta TUI. WT creates
        // a new tab and asks wta to open an agent pane in it.
        _dispatchResumeInNewAgentTabToPage(eventH);
        return S_OK;
    case ProtocolParsing::SendEventRoute::PaneAgentSession:
        _dispatchPaneAgentSessionToPage(eventH);
        return S_OK;
    case ProtocolParsing::SendEventRoute::AgentChipTarget:
        // Helper override for which pane gets the "Agent" chip; null
        // pane_session_id reverts the tab to source-flag-driven chip.
        _dispatchAgentChipTargetToPage(eventH);
        return S_OK;
    case ProtocolParsing::SendEventRoute::RestartAgentStack:
        // `/restart` from any agent pane TUI. Page-side handler tears
        // down every agent pane in its window and force-restarts the
        // wta-master process via SharedWta.
        _dispatchRestartAgentStackToPage(eventH);
        return S_OK;
    case ProtocolParsing::SendEventRoute::AgentSessionsRetired:
        _dispatchAgentSessionsRetiredToPage(eventH);
        return S_OK;
    case ProtocolParsing::SendEventRoute::SessionRegistryChanged:
        _dispatchSessionRegistryChangedToPage(eventH);
        return S_OK;
    case ProtocolParsing::SendEventRoute::Broadcast:
    {
        Json::StreamWriterBuilder wb;
        wb["indentation"] = "";
        const auto normalized = Json::writeString(wb, evt);
        // Hooks publish agent lifecycle events through the broadcast route.
        // Mirror those events into TerminalPage so a persisted layout records
        // the same pane/session binding as WTA's registry.
        const auto& params = evt["params"];
        const auto origin = evt["method"] == "agent_event" && params.isObject() ? _verifyNativeHookOrigin(params) : nullptr;
        GUID paneId{};
        bool hasPane = false;
        if (origin && params["pane_id"].isString())
        {
            std::wstring pane = winrt::to_hstring(params["pane_id"].asString()).c_str();
            if (pane.size() == 36)
            {
                pane = L"{" + pane + L"}";
            }
            hasPane = SUCCEEDED(CLSIDFromString(pane.c_str(), &paneId));
        }
        if (hasPane)
        {
            // The registry needs the hook association before a qualified Reset.
            s_NotifyEventToComClients(normalized);
            _dispatchPaneAgentSessionToPage(winrt::to_hstring(normalized), winrt::guid{ paneId }, origin);
        }
        else
        {
            _dispatchPaneAgentSessionToPage(winrt::to_hstring(normalized));
            s_NotifyEventToComClients(normalized);
        }
        return S_OK;
    }
    default:
        return S_OK;
    }
}
CATCH_RETURN()

void TerminalProtocolComServer::_dispatchAutofixStateToPage(const winrt::hstring& eventJson)
{
    if (!s_emperor)
    {
        return;
    }
    // Find any window's TerminalPage and dispatch to its UI thread. The
    // bottom bar state is per-window; for v1 we fan out to every window so
    // whichever is focused shows the update.
    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
        {
            continue;
        }
        const auto dispatcher = page.Dispatcher();
        if (!dispatcher)
        {
            continue;
        }
        // SendEvent runs on an arbitrary COM MTA thread; XAML requires the
        // UI thread. Capture by value so the lambda owns the hstring/page.
        dispatcher.RunAsync(
            winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
            [page, eventJson]() {
                try
                {
                    page.OnAutofixStateChanged(eventJson);
                }
                catch (...)
                {
                    // Swallow: page may have been torn down during dispatch.
                }
            });
    }
}

void TerminalProtocolComServer::_dispatchAgentStatusToPage(const winrt::hstring& eventJson)
{
    if (!s_emperor)
    {
        return;
    }

    // Same fan-out shape as autofix: every window gets the event so its
    // AgentPaneContent (if any) can update. Per-window owns its own agent leaf.
    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
        {
            continue;
        }
        const auto dispatcher = page.Dispatcher();
        if (!dispatcher)
        {
            continue;
        }
        dispatcher.RunAsync(
            winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
            [page, eventJson]() {
                try
                {
                    page.OnAgentStatusChanged(eventJson);
                }
                catch (...)
                {
                    // Swallow: page may have been torn down during dispatch.
                }
            });
    }
}

void TerminalProtocolComServer::_dispatchAgentAvailabilityToPage(const winrt::hstring& eventJson)
{
    if (!s_emperor)
    {
        return;
    }

    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
        {
            continue;
        }
        const auto dispatcher = page.Dispatcher();
        if (!dispatcher)
        {
            continue;
        }
        dispatcher.RunAsync(
            winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
            [page, eventJson]() {
                try
                {
                    page.OnAgentAvailabilityChanged(eventJson);
                }
                catch (...)
                {
                }
            });
    }
}

void TerminalProtocolComServer::_dispatchAgentSwitchToPage(const winrt::hstring& eventJson)
{
    if (!s_emperor)
    {
        return;
    }
    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
        {
            continue;
        }
        const auto dispatcher = page.Dispatcher();
        if (!dispatcher)
        {
            continue;
        }
        dispatcher.RunAsync(
            winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
            [page, eventJson]() {
                try
                {
                    page.OnAgentSwitchRequested(eventJson);
                }
                catch (...)
                {
                    // Page may have been torn down during dispatch.
                }
            });
    }
}

void TerminalProtocolComServer::_dispatchCloseAgentPaneToPage(const winrt::hstring& eventJson)
{
    if (!s_emperor)
    {
        return;
    }
    // Fan out to every window; the wta-master process is shared across all
    // windows, and the page-side handler resolves the right tab via tab_id.
    // Pages without a matching tab no-op the call (see OnCloseAgentPaneRequested).
    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
        {
            continue;
        }
        const auto dispatcher = page.Dispatcher();
        if (!dispatcher)
        {
            continue;
        }
        dispatcher.RunAsync(
            winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
            [page, eventJson]() {
                try
                {
                    page.OnCloseAgentPaneRequested(eventJson);
                }
                catch (...)
                {
                    // Swallow: page may have been torn down during dispatch.
                }
            });
    }
}

void TerminalProtocolComServer::_dispatchAgentContextMenuToPage(const winrt::hstring& eventJson)
{
    if (!s_emperor)
    {
        return;
    }
    for (const auto& host : s_emperor->GetWindows())
    {
        const auto page = _getPage(host.get());
        if (page && page.Dispatcher())
        {
            page.Dispatcher().RunAsync(
                winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
                [page, eventJson]() {
                    try
                    {
                        page.OnAgentContextMenuRequested(eventJson);
                    }
                    CATCH_LOG()
                });
        }
    }
}

void TerminalProtocolComServer::_dispatchDefaultPasteToPage(const winrt::hstring& eventJson)
{
    if (!s_emperor)
    {
        return;
    }
    for (const auto& host : s_emperor->GetWindows())
    {
        auto page = _getPage(host.get());
        if (!page)
        {
            continue;
        }
        const auto dispatcher = page.Dispatcher();
        if (!dispatcher)
        {
            continue;
        }
        dispatcher.RunAsync(
            winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
            [page, eventJson]() {
                try
                {
                    page.OnDefaultPasteRequested(eventJson);
                }
                catch (...)
                {
                }
            });
    }
}

void TerminalProtocolComServer::_dispatchRestartAgentStackToPage(const winrt::hstring& eventJson)
{
    if (!s_emperor)
    {
        return;
    }
    Json::Value event;
    if (!ProtocolParsing::ParseJson(winrt::to_string(eventJson), event))
    {
        return;
    }
    static std::atomic<uint64_t> nextRequestId{ 0 };
    const auto requestId =
        std::to_string(GetCurrentProcessId()) + "-restart-" +
        std::to_string(++nextRequestId);
    ProtocolParsing::EnsureRequestId(event, requestId);
    Json::StreamWriterBuilder writer;
    writer["indentation"] = "";
    const auto stampedEvent = winrt::to_hstring(Json::writeString(writer, event));

    // Stamp once before fan-out so every page joins the same retirement
    // operation, even when one window handles the dispatch much later.
    for (const auto& host : s_emperor->GetWindows())
    {
        auto page = _getPage(host.get());
        if (!page)
        {
            continue;
        }
        const auto dispatcher = page.Dispatcher();
        if (!dispatcher)
        {
            continue;
        }
        dispatcher.RunAsync(
            winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
            [page, stampedEvent]() {
                try
                {
                    page.OnRestartAgentStackRequested(stampedEvent);
                }
                catch (...)
                {
                    // Swallow: page may have been torn down during dispatch.
                }
            });
    }
}

void TerminalProtocolComServer::_dispatchAgentSessionsRetiredToPage(const winrt::hstring& eventJson)
{
    if (!s_emperor)
    {
        return;
    }
    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
        {
            continue;
        }
        const auto dispatcher = page.Dispatcher();
        if (!dispatcher)
        {
            continue;
        }
        dispatcher.RunAsync(
            winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
            [page, eventJson]() {
                try
                {
                    page.OnAgentSessionsRetired(eventJson);
                }
                catch (...)
                {
                }
            });
    }
}

void TerminalProtocolComServer::_dispatchSessionRegistryChangedToPage(const winrt::hstring& eventJson)
{
    if (!s_emperor)
    {
        return;
    }
    for (const auto& host : s_emperor->GetWindows())
    {
        auto page = _getPage(host.get());
        if (!page)
        {
            continue;
        }
        const auto dispatcher = page.Dispatcher();
        if (!dispatcher)
        {
            continue;
        }
        dispatcher.RunAsync(
            winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
            [page, eventJson]() {
                try
                {
                    page.OnSessionRegistryChanged(eventJson);
                }
                catch (...)
                {
                }
            });
    }
}

void TerminalProtocolComServer::_dispatchAgentStateChangedToPage(const winrt::hstring& eventJson)
{
    if (!s_emperor)
    {
        return;
    }
    // Same fan-out shape as the other dispatchers: the agent pane lives in
    // exactly one window, but we don't know which from here, and pages with
    // no agent pane no-op the call (see OnAgentStateChanged).
    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
        {
            continue;
        }
        const auto dispatcher = page.Dispatcher();
        if (!dispatcher)
        {
            continue;
        }
        dispatcher.RunAsync(
            winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
            [page, eventJson]() {
                try
                {
                    page.OnAgentStateChanged(eventJson);
                }
                catch (...)
                {
                    // Swallow: page may have been torn down during dispatch.
                }
            });
    }
}

void TerminalProtocolComServer::_dispatchResumeInNewAgentTabToPage(const winrt::hstring& eventJson)
{
    if (!s_emperor)
    {
        return;
    }

    Json::Value event;
    if (!ProtocolParsing::ParseJson(winrt::to_string(eventJson), event))
    {
        return;
    }
    const auto& params = event["params"];
    if (!params.isObject() || !params["window_id"].isString())
    {
        return;
    }

    uint64_t windowId = 0;
    try
    {
        windowId = std::stoull(params["window_id"].asString());
    }
    catch (...)
    {
        return;
    }
    if (windowId == 0)
    {
        return;
    }

    for (const auto& host : s_emperor->GetWindows())
    {
        const auto logic = host->Logic();
        if (!logic || logic.WindowProperties().WindowId() != windowId)
        {
            continue;
        }
        auto page = _getPage(host.get());
        if (!page)
        {
            return;
        }
        const auto dispatcher = page.Dispatcher();
        if (!dispatcher)
        {
            return;
        }
        dispatcher.RunAsync(
            winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
            [page, eventJson]() {
                try
                {
                    page.OnResumeInNewAgentTabRequested(eventJson);
                }
                catch (...)
                {
                    // Swallow: page may have been torn down during dispatch.
                }
            });
        return;
    }
}

void TerminalProtocolComServer::_dispatchPaneAgentSessionToPage(const winrt::hstring& eventJson, const winrt::guid paneId, const std::shared_ptr<NativeHookOrigin>& origin)
{
    if (!s_emperor)
    {
        return;
    }
    s_emperor->TrackPaneAgentSession(eventJson);
    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
        {
            continue;
        }
        const auto dispatcher = page.Dispatcher();
        if (!dispatcher)
        {
            continue;
        }
        dispatcher.RunAsync(
            winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
            [page, eventJson, paneId, origin]() {
                try
                {
                    if (origin && WaitForSingleObject(origin->agent.get(), 0) == WAIT_TIMEOUT)
                    {
                        page.OnVerifiedNativeHook(eventJson, paneId, reinterpret_cast<uint64_t>(origin->root.get()));
                    }
                    else
                    {
                        page.OnPaneAgentSessionChanged(eventJson);
                    }
                }
                catch (...)
                {
                    // Page may have been torn down during dispatch.
                }
            });
    }
}

void TerminalProtocolComServer::_dispatchAgentChipTargetToPage(const winrt::hstring& eventJson)
{
    if (!s_emperor)
    {
        return;
    }
    // Tab StableIds are unique across windows; fan out to every window's
    // page and let _FindTabByStableId pick the right one (pages without
    // a matching tab no-op the call). Same shape as the other dispatchers.
    for (const auto& page : s_emperor->GetProtocolPages())
    {
        if (!page)
        {
            continue;
        }
        const auto dispatcher = page.Dispatcher();
        if (!dispatcher)
        {
            continue;
        }
        dispatcher.RunAsync(
            winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
            [page, eventJson]() {
                try
                {
                    page.OnAgentChipTargetChanged(eventJson);
                }
                catch (...)
                {
                    // Swallow: page may have been torn down during dispatch.
                }
            });
    }
}
