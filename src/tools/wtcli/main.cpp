// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include <unknwn.h>
#include <oleauto.h>
#include <oleacc.h>
#include <winrt/Windows.Foundation.h>

#include "Formatting.h"
#include "wtcli_functions.h"
#include "../../cascadia/TerminalProtocol/ProtocolParsing.h"

// Classic-COM Terminal protocol. Generated from
// src/host/proxy/ITerminalProtocol.idl; found via the OpenConsoleProxy IntDir
// added to this project's include path. Marshaled by the OpenConsoleProxy
// proxy/stub (NOT WinRT MBM), so activation/marshaling never hits the combase
// WinRT activation catalog.
#include "ITerminalProtocol.h"
#include "../../cascadia/inc/TerminalProtocolClassIds.h"
#include "../../cascadia/inc/TerminalProtocolProxyRegistration.h"
#include "../../cascadia/inc/WslDistroName.h"
#include "../../cascadia/inc/AgentPolicy.h"
#include "../../cascadia/inc/CustomAcpAgentCommands.h"

#include <CLI/CLI.hpp>

#include <wil/resource.h>
#include <wil/token_helpers.h>

#include <algorithm>
#include <array>
#include <charconv>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <functional>
#include <fcntl.h>
#include <io.h>
#include <iostream>
#include <string>
#include <string_view>
#include <thread>
#include <vector>

// ── EventSink — pure classic-COM event sink for `listen` ──
struct EventSink : ITerminalProtocolEventSink
{
    LONG _ref{ 1 };
    std::function<void(const std::string&)> _handler;

    explicit EventSink(std::function<void(const std::string&)> handler) :
        _handler(std::move(handler)) {}

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void** ppv) override
    {
        if (!ppv)
            return E_POINTER;
        if (riid == __uuidof(IUnknown) || riid == __uuidof(ITerminalProtocolEventSink))
        {
            *ppv = static_cast<ITerminalProtocolEventSink*>(this);
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    ULONG STDMETHODCALLTYPE AddRef() override { return InterlockedIncrement(&_ref); }
    ULONG STDMETHODCALLTYPE Release() override
    {
        const auto r = InterlockedDecrement(&_ref);
        if (r == 0)
            delete this;
        return r;
    }
    HRESULT STDMETHODCALLTYPE OnEvent(BSTR eventJson) override
    {
        if (_handler)
            _handler(eventJson ? winrt::to_string(winrt::hstring{ eventJson }) : std::string{});
        return S_OK;
    }
};

// ── Helpers ──

enum class TerminalConnectionMode
{
    Activate,
    ExistingOnly,
    ReadWorker,
};

struct __declspec(uuid(WT_PROTOCOL_RELEASE)) ReleaseProtocol;
struct __declspec(uuid(WT_PROTOCOL_PREVIEW)) PreviewProtocol;
struct __declspec(uuid(WT_PROTOCOL_CANARY)) CanaryProtocol;
struct __declspec(uuid(WT_PROTOCOL_DEV)) DevProtocol;

struct TerminalBrand
{
    CLSID clsid;
    const wchar_t* windowClass;
    const wchar_t* family;
};

static constexpr TerminalBrand terminalBrands[]{
    { __uuidof(ReleaseProtocol), L"WT.Protocol.Factory." WT_PROTOCOL_RELEASE, L"Microsoft.IntelligentTerminal_8wekyb3d8bbwe" },
    { __uuidof(PreviewProtocol), L"WT.Protocol.Factory." WT_PROTOCOL_PREVIEW, L"Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe" },
    { __uuidof(CanaryProtocol), L"WT.Protocol.Factory." WT_PROTOCOL_CANARY, L"Microsoft.WindowsTerminalCanary_8wekyb3d8bbwe" },
    { __uuidof(DevProtocol), L"WT.Protocol.Factory." WT_PROTOCOL_DEV, L"IntelligentTerminal_rd9vj3e6a2mbr" },
};

static bool IsPackagedTerminal(HANDLE host, const std::wstring_view image, const wchar_t* family)
{
    wchar_t name[PACKAGE_FULL_NAME_MAX_LENGTH + 1]{};
    UINT32 length = ARRAYSIZE(name);
    if (GetPackageFamilyName(host, &length, name) != ERROR_SUCCESS || std::wstring_view{ name } != family)
    {
        return false;
    }
    length = ARRAYSIZE(name);
    if (GetPackageFullName(host, &length, name) != ERROR_SUCCESS)
    {
        return false;
    }
    length = 0;
    if (GetPackagePathByFullName(name, &length, nullptr) != ERROR_INSUFFICIENT_BUFFER || length < 2)
    {
        return false;
    }
    std::wstring expected(length, L'\0');
    if (GetPackagePathByFullName(name, &length, expected.data()) != ERROR_SUCCESS)
    {
        return false;
    }
    expected.resize(length - 1);
    expected.append(L"\\WindowsTerminal.exe");
    return CompareStringOrdinal(image.data(), static_cast<int>(image.size()), expected.c_str(), -1, TRUE) == CSTR_EQUAL;
}

static bool MatchesWorkerContext(HANDLE host) noexcept
{
    wil::unique_handle token;
    wil::unique_tokeninfo_ptr<TOKEN_USER> hostUser, workerUser;
    wil::unique_tokeninfo_ptr<TOKEN_MANDATORY_LABEL> hostIntegrity, workerIntegrity;
    return OpenProcessToken(host, TOKEN_QUERY, token.put()) &&
           SUCCEEDED(wil::get_token_information_nothrow(hostUser, token.get())) &&
           SUCCEEDED(wil::get_token_information_nothrow(workerUser, GetCurrentProcessToken())) &&
           EqualSid(hostUser->User.Sid, workerUser->User.Sid) &&
           SUCCEEDED(wil::get_token_information_nothrow(hostIntegrity, token.get())) &&
           SUCCEEDED(wil::get_token_information_nothrow(workerIntegrity, GetCurrentProcessToken())) &&
           EqualSid(hostIntegrity->Label.Sid, workerIntegrity->Label.Sid);
}

static HRESULT GetRunningFactory(const TerminalBrand& brand, IUnknown** factory) noexcept
try
{
    auto expected = wil::GetModuleFileNameW<std::wstring>(nullptr);
    expected.resize(expected.find_last_of(L"\\/") + 1);
    expected.append(L"WindowsTerminal.exe");
    HWND window = nullptr;
    while ((window = FindWindowExW(HWND_MESSAGE, window, brand.windowClass, nullptr)) != nullptr)
    {
        DWORD pid{};
        GetWindowThreadProcessId(window, &pid);
        wil::unique_handle host{ OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) };
        std::wstring path(32768, L'\0');
        DWORD length = static_cast<DWORD>(path.size());
        if (!host || !QueryFullProcessImageNameW(host.get(), 0, path.data(), &length))
        {
            continue;
        }
        // WT_WTCLI_PATH can point at a standalone build outside the package.
        if (CompareStringOrdinal(path.data(), static_cast<int>(length), expected.c_str(), -1, TRUE) != CSTR_EQUAL &&
            !IsPackagedTerminal(host.get(), { path.data(), length }, brand.family))
        {
            continue;
        }
        // Normal and elevated Terminals share the same image but own different panes.
        if (!MatchesWorkerContext(host.get()))
        {
            continue;
        }
        // An idle factory thread may not have pumped in several seconds.
        // Bound the send, but don't treat inactivity as a hung server.
        DWORD_PTR result{};
        if (!SendMessageTimeoutW(window, WM_GETOBJECT, 0, OBJID_NATIVEOM, SMTO_ERRORONEXIT, 1000, &result) || !result)
        {
            return MK_E_UNAVAILABLE;
        }
        return ObjectFromLresult(static_cast<LRESULT>(result), IID_IClassFactory, 0, reinterpret_cast<void**>(factory));
    }
    return MK_E_UNAVAILABLE;
}
CATCH_RETURN()

static winrt::com_ptr<ITerminalProtocol> ConnectToTerminal(bool* outAuthenticated = nullptr,
                                                           std::string* outVersion = nullptr,
                                                           bool skipAuthenticate = false,
                                                           bool quiet = false,
                                                           bool requireProtocolVersion = false,
                                                           TerminalConnectionMode mode = TerminalConnectionMode::Activate)
{
    if (outAuthenticated)
        *outAuthenticated = false;
    if (outVersion)
        outVersion->clear();

    wchar_t clsid[128]{};
    if (!GetEnvironmentVariableW(L"WT_COM_CLSID", clsid, ARRAYSIZE(clsid)))
    {
        if (!quiet)
            fprintf(stderr, "[wtcli] WT_COM_CLSID not set. Must run inside an Intelligent Terminal pane.\n");
        return nullptr;
    }

    CLSID cls{};
    if (FAILED(CLSIDFromString(clsid, &cls)))
    {
        if (!quiet)
            fprintf(stderr, "[wtcli] Invalid CLSID: %ls\n", clsid);
        return nullptr;
    }

    wil::unique_hmodule proxyDll;
    auto hr = Microsoft::Terminal::Protocol::LoadAndVerifyLocalProxyDll(proxyDll);
    if (SUCCEEDED(hr))
    {
        // Set the process-local proxy factory used by activation and callbacks.
        hr = Microsoft::Terminal::Protocol::RegisterProcessLocalProxyFactory(proxyDll);
    }
    if (FAILED(hr))
    {
        if (!quiet)
            fprintf(stderr, "[wtcli] Failed to load or register protocol proxy: 0x%08X\n", static_cast<uint32_t>(hr));
        return nullptr;
    }

    winrt::com_ptr<ITerminalProtocol> server;
    const auto connectExisting = [&]() -> HRESULT {
        // Keep the returned factory instead of probing then activating: shutdown
        // can race either call, but must never launch a replacement Terminal.
        winrt::com_ptr<IUnknown> running;
        auto result = GetActiveObject(cls, nullptr, running.put());
        if (result == MK_E_UNAVAILABLE && mode == TerminalConnectionMode::ReadWorker)
        {
            const auto brand = std::find_if(std::begin(terminalBrands), std::end(terminalBrands), [&](const auto& entry) {
                return cls == entry.clsid;
            });
            if (brand != std::end(terminalBrands))
            {
                result = GetRunningFactory(*brand, running.put());
            }
            else
            {
                // Only a private host can opt its own runtime-only class in.
                wchar_t runtimeId[39]{};
                CLSID runtimeClass{};
                const auto length = GetEnvironmentVariableW(L"WT_COM_RUNTIME_CLSID", runtimeId, ARRAYSIZE(runtimeId));
                if (!length || length >= ARRAYSIZE(runtimeId) || FAILED(CLSIDFromString(runtimeId, &runtimeClass)) || runtimeClass != cls)
                {
                    return MK_E_UNAVAILABLE;
                }
                return CoCreateInstance(cls, nullptr, CLSCTX_LOCAL_SERVER, __uuidof(ITerminalProtocol), server.put_void());
            }
        }
        if (SUCCEEDED(result))
        {
            winrt::com_ptr<IClassFactory> factory;
            result = running->QueryInterface(__uuidof(IClassFactory), factory.put_void());
            if (SUCCEEDED(result))
            {
                result = factory->CreateInstance(nullptr, __uuidof(ITerminalProtocol), server.put_void());
            }
        }
        return result;
    };
    if (mode != TerminalConnectionMode::Activate)
    {
        hr = connectExisting();
    }
    else
    {
        hr = CoCreateInstance(cls, nullptr, CLSCTX_LOCAL_SERVER, __uuidof(ITerminalProtocol), server.put_void());
        if (hr == REGDB_E_CLASSNOTREG)
        {
            // Elevated unpackaged shells cannot discover the packaged class,
            // but can use an already-running factory at their integrity level.
            hr = connectExisting();
        }
    }
    if (FAILED(hr))
    {
        if (!quiet)
            fprintf(stderr, "[wtcli] Connection failed: 0x%08X\n", static_cast<uint32_t>(hr));
        return nullptr;
    }
    if (skipAuthenticate)
    {
        return server;
    }

    BSTR rawAuth = nullptr;
    wil::unique_bstr token;
    if (mode == TerminalConnectionMode::ReadWorker)
    {
        token.reset(SysAllocString(TerminalReadWorkerToken));
        if (!token)
        {
            return nullptr;
        }
    }
    hr = server->Authenticate(token.get(), &rawAuth);
    bool parsed = false;
    bool authenticated = false;
    std::string version;
    if (SUCCEEDED(hr) && rawAuth)
    {
        Json::Value v;
        Json::CharReaderBuilder rb;
        std::string errs;
        auto s = winrt::to_string(winrt::hstring{ rawAuth });
        std::istringstream ss(s);
        if (Json::parseFromStream(rb, ss, &v, &errs) &&
            (!requireProtocolVersion || (v.isObject() && v["authenticated"].isBool() &&
                                         v["protocol_version"].isString())))
        {
            parsed = true;
            authenticated = v["authenticated"].asBool();
            version = v["protocol_version"].asString();
        }
    }
    if (rawAuth)
        SysFreeString(rawAuth);

    if (FAILED(hr))
    {
        if (!quiet)
            fprintf(stderr, "[wtcli] Authentication failed: 0x%08X\n", static_cast<uint32_t>(hr));
        return nullptr;
    }
    if (!parsed)
    {
        // Success HRESULT but a null/malformed auth payload is a broken
        // server contract — don't misreport it as a server rejection.
        if (!quiet)
            fprintf(stderr, "[wtcli] Authentication response missing or malformed (server contract error)\n");
        return nullptr;
    }
    if (!authenticated)
    {
        if (!quiet)
            fprintf(stderr, "[wtcli] Authentication rejected by server\n");
        return nullptr;
    }

    if (outAuthenticated)
        *outAuthenticated = authenticated;
    if (outVersion)
        *outVersion = version;
    return server;
}

// Call a method that returns a JSON BSTR; parse into `out`. Returns the HRESULT.
template<typename F>
static HRESULT CallJson(F&& call, Json::Value& out)
{
    BSTR raw = nullptr;
    HRESULT hr = call(&raw);
    if (SUCCEEDED(hr))
    {
        bool parsed = false;
        if (raw)
        {
            Json::CharReaderBuilder rb;
            std::string errs;
            auto s = winrt::to_string(winrt::hstring{ raw });
            std::istringstream ss(s);
            parsed = Json::parseFromStream(rb, ss, &out, &errs);
        }
        // A success HRESULT with a null BSTR or malformed JSON is a broken
        // server contract; surface it as an error so callers' FAILED(hr)
        // checks fire immediately instead of proceeding with a
        // default-constructed `out`.
        if (!parsed)
            hr = E_UNEXPECTED;
    }
    if (raw)
        SysFreeString(raw);
    return hr;
}

static std::string GuidToString(const GUID& g)
{
    wchar_t buf[40]{};
    StringFromGUID2(g, buf, ARRAYSIZE(buf));
    std::wstring ws(buf);
    if (ws.size() > 2 && ws.front() == L'{' && ws.back() == L'}')
        ws = ws.substr(1, ws.size() - 2);
    return winrt::to_string(winrt::hstring{ ws });
}

static GUID GuidFromString(const std::string& target, bool quiet = false)
{
    auto wstr = winrt::to_hstring(target);
    std::wstring guidStr{ wstr };
    if (!guidStr.empty() && guidStr[0] != L'{')
        guidStr = L"{" + guidStr + L"}";
    GUID g{};
    if (FAILED(CLSIDFromString(guidStr.c_str(), &g)))
    {
        if (!quiet && !target.empty())
            fprintf(stderr, "[wtcli] Invalid session ID: %s\n", target.c_str());
        return GUID{};
    }
    return g;
}

// Resolve a session id: an explicit GUID string, or the active pane's id.
static GUID ResolveSessionId(ITerminalProtocol* server, const std::string& target)
{
    if (!target.empty())
        return GuidFromString(target);

    Json::Value info;
    const auto hr = CallJson([&](BSTR* j) { return server->GetActivePane(j); }, info);
    if (FAILED(hr))
    {
        fprintf(stderr, "[wtcli] Could not resolve active pane (GetActivePane failed: 0x%08X)\n", static_cast<uint32_t>(hr));
        return GUID{};
    }
    const auto sessionId = info["session_id"].asString();
    if (sessionId.empty())
    {
        fprintf(stderr, "[wtcli] No active pane.\n");
        return GUID{};
    }
    return GuidFromString(sessionId);
}

static uint64_t GetFirstWindowId(ITerminalProtocol* server)
{
    Json::Value windows;
    CallJson([&](BSTR* j) { return server->ListWindows(j); }, windows);
    if (windows.isArray() && !windows.empty())
        return windows[0u]["window_id"].asUInt64();
    return 0;
}

static uint32_t GetFirstTabId(ITerminalProtocol* server, uint64_t windowId)
{
    Json::Value tabs;
    CallJson([&](BSTR* j) { return server->ListTabs(windowId, j); }, tabs);
    if (tabs.isArray() && !tabs.empty())
        return tabs[0u]["tab_id"].asUInt();
    return UINT32_MAX;
}

// Allocate a BSTR from a UTF-8 std::string.
static BSTR Bstr(const std::string& s)
{
    return SysAllocString(winrt::to_hstring(s).c_str());
}

static std::string EnvironmentValue(const wchar_t* name)
{
    const auto required = GetEnvironmentVariableW(name, nullptr, 0);
    if (required == 0)
    {
        return {};
    }

    std::wstring value(required, L'\0');
    const auto written = GetEnvironmentVariableW(name, value.data(), required);
    if (written == 0 || written >= required)
    {
        return {};
    }
    value.resize(written);
    return winrt::to_string(winrt::hstring{ value });
}

static bool IsRegisteredWslDistro(const std::string_view name)
{
    if (!::Microsoft::Terminal::WslDistroName::IsSafe(name))
    {
        return false;
    }
    wil::unique_hkey root;
    const auto opened = RegOpenKeyExW(HKEY_CURRENT_USER, L"Software\\Microsoft\\Windows\\CurrentVersion\\Lxss", 0, KEY_READ, root.put());
    if (opened != ERROR_SUCCESS)
    {
        return false;
    }
    const std::wstring expected{ name.begin(), name.end() };
    for (DWORD index = 0;; ++index)
    {
        wchar_t keyName[256]{};
        DWORD keyLength = ARRAYSIZE(keyName);
        const auto result = RegEnumKeyExW(root.get(), index, keyName, &keyLength, nullptr, nullptr, nullptr, nullptr);
        if (result == ERROR_NO_MORE_ITEMS)
        {
            return false;
        }
        if (result != ERROR_SUCCESS)
        {
            LOG_WIN32(result);
            return false;
        }
        wchar_t registeredName[257]{};
        DWORD bytes = sizeof(registeredName);
        if (RegGetValueW(root.get(), keyName, L"DistributionName", RRF_RT_REG_SZ, nullptr, registeredName, &bytes) == ERROR_SUCCESS &&
            CompareStringOrdinal(registeredName, -1, expected.c_str(), -1, TRUE) == CSTR_EQUAL)
        {
            return true;
        }
    }
}

static std::string AgentSessionIdFromEnvironment(const std::string& cliSource)
{
    if (cliSource == "copilot")
        return EnvironmentValue(L"COPILOT_SESSION_ID");
    if (cliSource == "claude")
        return EnvironmentValue(L"CLAUDE_SESSION_ID");
    if (cliSource == "gemini")
        return EnvironmentValue(L"GEMINI_SESSION_ID");
    if (cliSource == "codex")
        return EnvironmentValue(L"CODEX_SESSION_ID");
    return {};
}

// Parse a base-10 unsigned 64-bit integer without throwing (unlike std::stoull,
// which aborts wtcli on non-numeric input). Returns false on empty, non-numeric,
// trailing-garbage, or overflowing input.
static bool TryParseU64(const std::string& s, uint64_t& out)
{
    if (s.empty())
        return false;
    uint64_t v = 0;
    const auto* first = s.data();
    const auto* last = s.data() + s.size();
    const auto [ptr, ec] = std::from_chars(first, last, v);
    if (ec != std::errc{} || ptr != last)
        return false;
    out = v;
    return true;
}

static HRESULT ProtocolAtLeast(const std::string& version, const unsigned requiredMajor, const unsigned requiredMinor)
{
    const auto dot = version.find('.');
    if (dot == std::string::npos)
    {
        return E_UNEXPECTED;
    }

    uint64_t major = 0;
    uint64_t minor = 0;
    if (!TryParseU64(version.substr(0, dot), major) ||
        !TryParseU64(version.substr(dot + 1), minor))
    {
        return E_UNEXPECTED;
    }
    return major > requiredMajor || (major == requiredMajor && minor >= requiredMinor) ? S_OK : S_FALSE;
}

static HRESULT SupportsCapability(ITerminalProtocol* server, const std::string_view capability)
{
    Json::Value capabilities;
    const auto hr = CallJson([&](BSTR* json) { return server->GetCapabilities(json); }, capabilities);
    if (FAILED(hr))
    {
        return hr;
    }

    using namespace Microsoft::Terminal::Protocol::Parsing;
    switch (ClassifyCapability(capabilities, capability))
    {
    case CapabilitySupport::Supported:
        return S_OK;
    case CapabilitySupport::Unsupported:
        return S_FALSE;
    default:
        return E_UNEXPECTED;
    }
}

template<typename Connect>
static HRESULT ReadSettings(bool custom, Connect&& connect, Json::Value& settings)
{
    if (custom)
    {
        Microsoft::Terminal::Settings::Model::AgentPolicy::Reload();
        if (!Microsoft::Terminal::Settings::Model::AgentPolicy::IsCustomAgentAllowed())
        {
            settings = Json::Value{ Json::objectValue };
            return S_OK;
        }
    }
    const auto server = connect();
    RETURN_HR_IF(E_FAIL, !server);
    RETURN_IF_FAILED(CallJson([&](BSTR* j) { return server->GetSettings(j); }, settings));
    if (custom)
    {
        try
        {
            settings = Microsoft::Terminal::Settings::Model::ProjectCustomAcpAgentCommands(settings);
        }
        catch (...)
        {
            return E_INVALIDARG;
        }
    }
    return S_OK;
}

static int RunReadWorker(const std::string& kind, DWORD parentPid)
{
    wil::unique_handle parent{ OpenProcess(SYNCHRONIZE, FALSE, parentPid) };
    if (!parent || _setmode(_fileno(stdout), _O_BINARY) == -1)
    {
        return 1;
    }
    // The parent must be able to go away while stdin, stdout or COM is blocked.
    const auto onParentExit = [](PTP_CALLBACK_INSTANCE, void*, PTP_WAIT, TP_WAIT_RESULT) {
        TerminateProcess(GetCurrentProcess(), 0);
    };
    wil::unique_threadpool_wait parentWait{ CreateThreadpoolWait(onParentExit, nullptr, nullptr) };
    if (!parentWait)
    {
        return 1;
    }
    SetThreadpoolWait(parentWait.get(), parent.get(), nullptr);

    winrt::com_ptr<ITerminalProtocol> server;
    const auto connect = [&]() {
        if (!server)
        {
            server = ConnectToTerminal(nullptr, nullptr, false, true, false, TerminalConnectionMode::ReadWorker);
        }
        return server;
    };
    Json::StreamWriterBuilder writer;
    writer["indentation"] = "";
    writer["commentStyle"] = "None";
    char line[32]{};
    while (std::cin.getline(line, sizeof(line)))
    {
        // One fixed read operation per process. Only a decimal correlation ID crosses stdin.
        uint64_t id{};
        const auto end = line + std::cin.gcount() - 1;
        const auto parsed = std::from_chars(line, end, id);
        if (std::cin.eof() || parsed.ec != std::errc{} || parsed.ptr != end)
        {
            return 1;
        }

        Json::Value response;
        response["id"] = static_cast<Json::UInt64>(id);
        try
        {
            Json::Value result;
            if (kind == "catalog")
            {
                THROW_IF_FAILED(ReadSettings(true, connect, result));
            }
            else
            {
                THROW_HR_IF(E_FAIL, !connect());
                winrt::com_ptr<ITerminalProtocolPaneOwnership> ownership;
                THROW_IF_FAILED(server->QueryInterface(__uuidof(ITerminalProtocolPaneOwnership), ownership.put_void()));
                // A queued caller may share this result only if it predates
                // every page in the snapshot. QPC is common to both processes.
                LARGE_INTEGER sample{};
                QueryPerformanceCounter(&sample);
                THROW_IF_FAILED(CallJson([&](BSTR* json) { return ownership->GetPaneOwnership(json); }, result));
                response["sample_qpc"] = static_cast<Json::Int64>(sample.QuadPart);
            }
            response["result"] = std::move(result);
        }
        catch (...)
        {
            server = nullptr;
            response["error"] = true;
        }
        const auto frame = Json::writeString(writer, response);
        if (frame.size() > 4 * 1024 * 1024 || !(std::cout << frame << std::endl))
        {
            return 1;
        }
    }
    return std::cin.eof() ? 0 : 1;
}

// ── Main ──

// `wmain` — deliberately NOT `main`. Almost every string this tool forwards to
// the terminal arrives as an argument: `new-tab -d` starting directories,
// `-n` tab titles, `-c` command lines, `send-keys` payloads and the JSON blobs
// of `publish` / `send-event`. All of them may hold non-ASCII text.
//
// The CRT's narrow `__argv` is transcoded from the real UTF-16 command line
// through the *process ANSI code page*, so anything outside that code page is
// destroyed before we ever see it — on ACP 936 `D:\Obsidian\我的笔记` turns
// into GBK bytes that `Bstr()` below then decodes as UTF-8 (mojibake), and on
// a Latin ACP it degrades to literal `?`. Either way `CreateProcessW` on the
// terminal side fails the starting directory with 0x8007010b ERROR_DIRECTORY
// (GH#641), and titles / keystrokes / JSON silently lose characters.
//
// Taking `wchar_t**` keeps the original UTF-16 and lets CLI11's wide `parse`
// overload narrow it with `codecvt_utf8_utf16`, so every `std::string` bound
// to an option really is UTF-8 — which is exactly what `Bstr()` and
// `winrt::to_hstring` already assume.
int wmain(int argc, wchar_t** argv)
{
    winrt::init_apartment(winrt::apartment_type::multi_threaded);
    const auto unregisterProxy = wil::scope_exit([]() noexcept {
        LOG_IF_FAILED(Microsoft::Terminal::Protocol::UnregisterTerminalProtocolProxy());
    });

    CLI::App app{ "wtcli - Windows Terminal CLI" };
    app.require_subcommand(0, 1);

    bool jsonMode = false;
    bool skipAuthenticate = false;
    int exitCode = 0;
    app.add_flag("--json", jsonMode, "Output raw JSON");
    app.add_flag("--skip-authenticate", skipAuthenticate, "Skip the compatibility handshake (testing only)");

    std::string readKind;
    DWORD readParentPid{};
    auto* readWorker = app.add_subcommand("read-worker", "Serve a single read-only WTA query over stdin")->group("");
    readWorker->add_option("--kind", readKind)->required()->check(CLI::IsMember({ "catalog", "ownership" }));
    readWorker->add_option("--parent-pid", readParentPid)->required();
    readWorker->callback([&] {
        exitCode = RunReadWorker(readKind, readParentPid);
    });

    auto connect = [&](TerminalConnectionMode mode = TerminalConnectionMode::Activate) -> winrt::com_ptr<ITerminalProtocol> {
        auto server = ConnectToTerminal(nullptr, nullptr, skipAuthenticate, false, false, mode);
        if (!server)
            exitCode = 1;
        return server;
    };

    // ── list-windows ──
    auto* listWindowsCmd = app.add_subcommand("list-windows", "List all windows")->alias("lsw");
    listWindowsCmd->callback([&]() {
        auto server = connect();
        if (!server) return;
        Json::Value windows;
        auto hr = CallJson([&](BSTR* j) { return server->ListWindows(j); }, windows);
        if (FAILED(hr)) { fprintf(stderr, "ListWindows failed: 0x%08X\n", static_cast<uint32_t>(hr)); exitCode = 1; return; }
        if (jsonMode)
        {
            Json::Value arr(Json::objectValue);
            arr["windows"] = windows;
            PrintJson(arr);
        }
        else
        {
            FormatWindowsHuman(windows);
        }
    });

    // ── list-tabs ──
    std::string listTabsWindowId;
    auto* listTabsCmd = app.add_subcommand("list-tabs", "List tabs in a window")->alias("lst");
    listTabsCmd->add_option("-w,--window-id", listTabsWindowId, "Window ID");
    listTabsCmd->callback([&]() {
        auto server = connect();
        if (!server) return;
        uint64_t wid = 0;
        if (listTabsWindowId.empty())
        {
            wid = GetFirstWindowId(server.get());
            if (wid == 0)
            {
                // 0 is the server's "no filter" sentinel, not a real window id;
                // bail rather than silently listing tabs for ALL windows.
                fprintf(stderr, "[wtcli] Could not resolve a window (no windows or ListWindows failed)\n");
                exitCode = 1;
                return;
            }
        }
        else if (!TryParseU64(listTabsWindowId, wid))
        {
            fprintf(stderr, "[wtcli] Invalid --window-id: %s\n", listTabsWindowId.c_str());
            exitCode = 1;
            return;
        }
        Json::Value tabs;
        auto hr = CallJson([&](BSTR* j) { return server->ListTabs(wid, j); }, tabs);
        if (FAILED(hr)) { fprintf(stderr, "ListTabs failed: 0x%08X\n", static_cast<uint32_t>(hr)); exitCode = 1; return; }
        if (jsonMode)
        {
            Json::Value arr(Json::objectValue);
            arr["tabs"] = tabs;
            PrintJson(arr);
        }
        else
        {
            FormatTabsHuman(tabs);
        }
    });

    // ── list-panes ──
    std::string listPanesTabId, listPanesWindowId;
    auto* listPanesCmd = app.add_subcommand("list-panes", "List panes in a tab")->alias("lsp");
    listPanesCmd->add_option("-t,--tab-id", listPanesTabId, "Tab ID");
    listPanesCmd->add_option("-w,--window-id", listPanesWindowId, "Window ID");
    listPanesCmd->callback([&]() {
        auto server = connect();
        if (!server) return;
        uint64_t wid = 0;
        if (!listPanesWindowId.empty() && !TryParseU64(listPanesWindowId, wid))
        {
            fprintf(stderr, "[wtcli] Invalid --window-id: %s\n", listPanesWindowId.c_str());
            exitCode = 1;
            return;
        }
        uint32_t tid = UINT32_MAX;
        if (!listPanesTabId.empty())
        {
            uint64_t t = 0;
            if (!TryParseU64(listPanesTabId, t) || t > UINT32_MAX)
            {
                fprintf(stderr, "[wtcli] Invalid --tab-id: %s\n", listPanesTabId.c_str());
                exitCode = 1;
                return;
            }
            tid = static_cast<uint32_t>(t);
        }
        if (tid == UINT32_MAX)
        {
            if (wid == 0)
            {
                wid = GetFirstWindowId(server.get());
                if (wid == 0)
                {
                    fprintf(stderr, "[wtcli] Could not resolve a window (no windows or ListWindows failed)\n");
                    exitCode = 1;
                    return;
                }
            }
            tid = GetFirstTabId(server.get(), wid);
            if (tid == UINT32_MAX)
            {
                fprintf(stderr, "[wtcli] Could not resolve a tab (no tabs or ListTabs failed)\n");
                exitCode = 1;
                return;
            }
        }
        Json::Value panes;
        auto hr = CallJson([&](BSTR* j) { return server->ListPanes(wid, tid, j); }, panes);
        if (FAILED(hr)) { fprintf(stderr, "ListPanes failed: 0x%08X\n", static_cast<uint32_t>(hr)); exitCode = 1; return; }
        if (jsonMode)
        {
            Json::Value arr(Json::objectValue);
            arr["panes"] = panes;
            PrintJson(arr);
        }
        else
        {
            FormatPanesHuman(panes);
        }
    });

    auto* listProfilesCmd = app.add_subcommand("list-profiles", "List effective terminal profiles, including dynamically generated agent profiles");
    listProfilesCmd->callback([&]() {
        auto server = connect();
        if (!server)
            return;

        const auto support = SupportsCapability(server.get(), "list_profiles");
        if (support != S_OK)
        {
            if (support == S_FALSE)
            {
                fprintf(stderr, "[wtcli] WT_PROTOCOL_UNSUPPORTED_LIST_PROFILES: update Terminal to query runtime profiles\n");
                exitCode = 2;
            }
            else
            {
                fprintf(stderr, "[wtcli] GetCapabilities failed or returned malformed capabilities: 0x%08X\n", static_cast<uint32_t>(support));
                exitCode = 1;
            }
            return;
        }

        Json::Value profiles;
        const auto hr = CallJson([&](BSTR* json) { return server->ListProfiles(json); }, profiles);
        if (FAILED(hr))
        {
            fprintf(stderr, "ListProfiles failed: 0x%08X\n", static_cast<uint32_t>(hr));
            exitCode = 1;
            return;
        }
        if (!profiles.isArray())
        {
            fprintf(stderr, "[wtcli] ListProfiles returned malformed profiles\n");
            exitCode = 1;
            return;
        }
        if (jsonMode)
        {
            Json::Value result(Json::objectValue);
            result["profiles"] = std::move(profiles);
            PrintJson(result);
        }
        else
        {
            FormatProfilesHuman(profiles);
        }
    });

    // ── get-settings ──
    auto* getSettingsCmd = app.add_subcommand("get-settings", "Read the current Terminal settings");
    bool customAcpCommands = false;
    getSettingsCmd->add_flag("--custom-acp-commands", customAcpCommands, "Project the policy-allowed configured custom ACP commands");
    getSettingsCmd->callback([&]() {
        Json::Value settings;
        const auto hr = ReadSettings(customAcpCommands, connect, settings);
        if (FAILED(hr))
        {
            if (customAcpCommands && hr == E_INVALIDARG)
                fprintf(stderr, "Custom ACP catalog projection failed: invalid catalog settings\n");
            else
                fprintf(stderr, "GetSettings failed: 0x%08X\n", static_cast<uint32_t>(hr));
            exitCode = 1;
            return;
        }
        PrintJson(settings);
    });

    // ── active-pane ──
    auto* activePaneCmd = app.add_subcommand("active-pane", "Show the currently active pane");
    activePaneCmd->callback([&]() {
        auto server = connect();
        if (!server) return;
        Json::Value info;
        auto hr = CallJson([&](BSTR* j) { return server->GetActivePane(j); }, info);
        if (FAILED(hr)) { fprintf(stderr, "GetActivePane failed: 0x%08X\n", static_cast<uint32_t>(hr)); exitCode = 1; return; }
        if (jsonMode)
            PrintJson(info);
        else
            FormatActivePaneHuman(info);
    });

    // ── capture-pane ──
    std::string capturePaneTarget;
    int captureMaxLines = 200;
    bool captureLastPrompt = false;
    auto* capturePaneCmd = app.add_subcommand("capture-pane", "Capture pane output")->alias("capturep");
    capturePaneCmd->add_option("-t,--target", capturePaneTarget, "Session ID (GUID)");
    capturePaneCmd->add_option("-l,--max-lines", captureMaxLines, "Max lines");
    capturePaneCmd->add_flag("--last-prompt", captureLastPrompt,
        "Only return the most recent completed shell prompt (command + output, requires OSC 133 shell integration)");
    capturePaneCmd->callback([&]() {
        auto server = connect();
        if (!server) return;
        auto sessionId = ResolveSessionId(server.get(), capturePaneTarget);
        wil::unique_bstr src{ Bstr(captureLastPrompt ? "last_prompt" : "scrollback") };
        Json::Value output;
        auto hr = CallJson([&](BSTR* j) { return server->ReadPaneOutput(sessionId, src.get(), captureMaxLines, j); }, output);
        if (FAILED(hr)) { fprintf(stderr, "ReadPaneOutput failed: 0x%08X\n", static_cast<uint32_t>(hr)); exitCode = 1; return; }
        if (jsonMode)
            PrintJson(output);
        else
            printf("%s\n", output["content"].asString().c_str());
    });

    // ── get-pane-context ──
    std::string paneContextTarget;
    int paneContextMaxLines = 30;
    int paneContextMaxCharacters = 4000;
    auto* paneContextCmd = app.add_subcommand("get-pane-context", "Resolve a pane and capture bounded context (requires the authentication handshake)");
    auto* paneContextTargetOption = paneContextCmd->add_option("-t,--target", paneContextTarget, "Explicit source pane session ID (GUID)");
    paneContextCmd->add_option("-l,--max-lines", paneContextMaxLines, "Maximum content lines for marked commands or buffer tails");
    paneContextCmd->add_option("--max-chars", paneContextMaxCharacters, "Maximum returned content characters");
    paneContextCmd->callback([&]() {
        constexpr int MaxContextLines = 1000;
        constexpr int MaxContextCharacters = 100000;
        if (paneContextMaxLines < 0 || paneContextMaxLines > MaxContextLines)
        {
            fprintf(stderr, "[wtcli] --max-lines must be between 0 and %d\n", MaxContextLines);
            exitCode = 1;
            return;
        }
        if (paneContextMaxCharacters < 0 || paneContextMaxCharacters > MaxContextCharacters)
        {
            fprintf(stderr, "[wtcli] --max-chars must be between 0 and %d\n", MaxContextCharacters);
            exitCode = 1;
            return;
        }

        GUID source{};
        const auto hasExplicitSource = paneContextTargetOption->count() != 0;
        if (hasExplicitSource)
        {
            source = GuidFromString(paneContextTarget, true);
            if (InlineIsEqualGUID(source, GUID{}))
            {
                fprintf(stderr, "[wtcli] Invalid session ID: %s\n", paneContextTarget.empty() ? "(empty)" : paneContextTarget.c_str());
                exitCode = 1;
                return;
            }
        }

        if (skipAuthenticate)
        {
            fprintf(stderr, "[wtcli] get-pane-context requires protocol negotiation; --skip-authenticate is not supported\n");
            exitCode = 1;
            return;
        }

        std::string version;
        auto server = ConnectToTerminal(nullptr, &version, skipAuthenticate, false, true);
        if (!server)
        {
            exitCode = 1;
            return;
        }

        auto support = ProtocolAtLeast(version, 2, 3);
        if (FAILED(support))
        {
            fprintf(stderr, "[wtcli] Invalid protocol version (server contract error)\n");
            exitCode = 1;
            return;
        }
        if (support == S_OK)
        {
            support = SupportsCapability(server.get(), "get_pane_context");
            if (FAILED(support))
            {
                fprintf(stderr, "[wtcli] GetCapabilities failed or returned malformed capabilities: 0x%08X\n", static_cast<uint32_t>(support));
                exitCode = 1;
                return;
            }
        }
        if (support == S_FALSE)
        {
            fprintf(stderr,
                    "[wtcli] WT_PROTOCOL_UNSUPPORTED_PANE_CONTEXT server=%s required=2.3\n",
                    version.empty() ? "unknown" : version.c_str());
            exitCode = 2;
            return;
        }

        Json::Value context;
        const auto hr = CallJson([&](BSTR* json) {
            return server->GetPaneContext(
                source,
                hasExplicitSource,
                paneContextMaxLines,
                paneContextMaxCharacters,
                json);
        }, context);
        if (FAILED(hr))
        {
            fprintf(stderr, "GetPaneContext failed: 0x%08X\n", static_cast<uint32_t>(hr));
            exitCode = 1;
            return;
        }

        if (jsonMode)
        {
            PrintJson(context);
        }
        else
        {
            printf("%s\n", context["content"].asString().c_str());
        }
    });

    // ── pane-status ──
    std::string paneStatusTarget;
    auto* paneStatusCmd = app.add_subcommand("pane-status", "Show pane process status");
    paneStatusCmd->add_option("-t,--target", paneStatusTarget, "Session ID (GUID)");
    paneStatusCmd->callback([&]() {
        auto server = connect();
        if (!server) return;
        auto sessionId = ResolveSessionId(server.get(), paneStatusTarget);
        Json::Value status;
        auto hr = CallJson([&](BSTR* j) { return server->GetProcessStatus(sessionId, j); }, status);
        if (FAILED(hr)) { fprintf(stderr, "GetProcessStatus failed: 0x%08X\n", static_cast<uint32_t>(hr)); exitCode = 1; return; }
        if (jsonMode)
            PrintJson(status);
        else
            FormatPaneStatusHuman(status);
    });

    // ── new-tab ──
    std::string newTabCommand, newTabTitle, newTabCwd, newTabProfile, newTabAgentProvider;
    uint64_t newTabWindowId = 0;
    bool newTabBackground = false;
    auto* newTabCmd = app.add_subcommand("new-tab", "Create a new tab")->alias("neww");
    newTabCmd->add_option("-c,--command", newTabCommand, "Command to run");
    newTabCmd->add_option("-n,--title", newTabTitle, "Tab title");
    newTabCmd->add_option("-d,--cwd", newTabCwd, "Starting directory");
    newTabCmd->add_option("-p,--profile", newTabProfile, "Profile");
    newTabCmd->add_option("--agent-provider", newTabAgentProvider, "Native interactive agent CLI provider ID");
    newTabCmd->add_option("-w,--window-id", newTabWindowId, "Target window ID (0 uses the most recent window)");
    newTabCmd->add_flag("--background", newTabBackground, "Create the tab without selecting it");
    newTabCmd->callback([&]() {
        auto server = connect();
        if (!server) return;
        wil::unique_bstr profile{ Bstr(newTabProfile) }, command{ Bstr(newTabCommand) }, title{ Bstr(newTabTitle) }, cwd{ Bstr(newTabCwd) };
        Json::Value result;
        auto hr = CallJson([&](BSTR* j) {
            if (newTabCmd->get_option("--agent-provider")->count())
            {
                const auto support = SupportsCapability(server.get(), "create_agent_cli_tab");
                RETURN_IF_FAILED(support);
                RETURN_HR_IF(E_NOINTERFACE, support != S_OK);
                winrt::com_ptr<ITerminalProtocolNativeAgent> nativeAgent;
                RETURN_IF_FAILED(server->QueryInterface(__uuidof(ITerminalProtocolNativeAgent), nativeAgent.put_void()));
                wil::unique_bstr provider{ Bstr(newTabAgentProvider) };
                return nativeAgent->CreateAgentCliTab(newTabWindowId, profile.get(), command.get(), title.get(), cwd.get(), false, newTabBackground, provider.get(), j);
            }
            return server->CreateTab(newTabWindowId, profile.get(), command.get(), title.get(), cwd.get(), false, newTabBackground, j);
        },
                           result);
        if (FAILED(hr)) { fprintf(stderr, "CreateTab failed: 0x%08X\n", static_cast<uint32_t>(hr)); exitCode = 1; return; }
        if (jsonMode)
            PrintJson(result);
        else
            FormatCreatedTabHuman(result);
    });

    // Internal native resume creation uses the same direct result transport as new-tab.
    std::string nativeResumeJson;
    uint64_t nativeResumeWindowId = 0;
    auto* nativeResumeCmd = app.add_subcommand("native-profile-resume", "Create a native profile resume tab and return its receipt");
    nativeResumeCmd->add_option("json", nativeResumeJson, "Native resume request JSON")->required();
    nativeResumeCmd->add_option("-w,--window-id", nativeResumeWindowId, "Exact target window ID")->required();
    auto* nativeResumeProbe = app.add_subcommand("wsl-cli-resume-capability", "Check WSL resume capability without opening a tab");
    nativeResumeProbe->callback([&]() {
        auto server = ConnectToTerminal(nullptr, nullptr, false, false, false, TerminalConnectionMode::ExistingOnly);
        if (!server)
        {
            exitCode = 1;
            return;
        }
        const auto support = SupportsCapability(server.get(), "create_wsl_cli_resume_tab_v1");
        if (FAILED(support))
        {
            fprintf(stderr, "Could not read WSL resume capability: 0x%08X\n", static_cast<uint32_t>(support));
            exitCode = 1;
            return;
        }
        Json::Value result;
        result["wsl_cli_resume_v1"] = support == S_OK;
        PrintJson(result);
    });
    nativeResumeCmd->callback([&]() {
        Json::Value request;
        const bool wslResume = Microsoft::Terminal::Protocol::Parsing::ParseJson(nativeResumeJson, request) &&
                               request.isObject() && request["params"].isObject() &&
                               request["params"]["resume_target"] == "wsl_cli_v1";
        const auto rejectWslResume = [&](const char* reason) {
            Json::Value receipt;
            receipt["request_id"] = request["params"]["request_id"];
            receipt["success"] = false;
            receipt["error"] = reason;
            PrintJson(receipt);
            exitCode = 1;
        };
        auto server = ConnectToTerminal(nullptr, nullptr, false, false, false, TerminalConnectionMode::ExistingOnly);
        if (!server)
        {
            if (wslResume)
            {
                rejectWslResume("WSL resume requires a running Terminal.");
                return;
            }
            fprintf(stderr, "Native profile resume requires a running Terminal.\n");
            exitCode = 1;
            return;
        }
        Json::Value result;
        bool createCalled = false;
        auto hr = CallJson([&](BSTR* j) {
            const auto support = SupportsCapability(server.get(), wslResume ? "create_wsl_cli_resume_tab_v1" : "create_native_profile_resume_tab");
            RETURN_IF_FAILED(support);
            RETURN_HR_IF(E_NOINTERFACE, support != S_OK);
            winrt::com_ptr<ITerminalProtocolNativeAgent> nativeAgent;
            RETURN_IF_FAILED(server->QueryInterface(__uuidof(ITerminalProtocolNativeAgent), nativeAgent.put_void()));
            wil::unique_bstr request{ Bstr(nativeResumeJson) };
            createCalled = true;
            return nativeAgent->CreateNativeProfileResumeTab(nativeResumeWindowId, request.get(), j);
        },
                           result);
        if (FAILED(hr))
        {
            if (wslResume && !createCalled)
            {
                rejectWslResume("Terminal does not support WSL resume or the target window no longer exists.");
                return;
            }
            fprintf(stderr, "Native profile resume failed: 0x%08X\n", static_cast<uint32_t>(hr));
            exitCode = 1;
            return;
        }
        PrintJson(result);
    });

    // ── split-pane ──
    std::string splitPaneTarget, splitPaneCommand, splitPaneDirection, splitPaneProfile, splitPaneAgentProvider;
    bool splitHorizontal = false, splitVertical = false;
    double splitSize = 0.5;
    auto* splitPaneCmd = app.add_subcommand("split-pane", "Split a pane")->alias("splitw");
    splitPaneCmd->add_option("-t,--target", splitPaneTarget, "Session ID (GUID)");
    splitPaneCmd->add_option("-d,--direction", splitPaneDirection, "Split direction: right|left|up|down|auto");
    splitPaneCmd->add_flag("-H,--horizontal", splitHorizontal, "Split horizontally (legacy alias for --direction down)");
    splitPaneCmd->add_flag("-v,--vertical", splitVertical, "Split vertically (legacy alias for --direction right)");
    splitPaneCmd->add_option("-s,--size", splitSize, "Size fraction");
    splitPaneCmd->add_option("-c,--command", splitPaneCommand, "Command to run");
    splitPaneCmd->add_option("-p,--profile", splitPaneProfile, "Profile");
    splitPaneCmd->add_option("--agent-provider", splitPaneAgentProvider, "Native interactive agent CLI provider ID");
    splitPaneCmd->callback([&]() {
        auto server = connect();
        if (!server) return;
        auto sessionId = ResolveSessionId(server.get(), splitPaneTarget);
        std::string dir;
        if (!splitPaneDirection.empty())
            dir = splitPaneDirection;
        else if (splitHorizontal)
            dir = "down";
        else if (splitVertical)
            dir = "right";
        else
            dir = "automatic";
        wil::unique_bstr dirB{ Bstr(dir) }, profile{ Bstr(splitPaneProfile) }, command{ Bstr(splitPaneCommand) };
        Json::Value result;
        auto hr = CallJson([&](BSTR* j) {
            if (splitPaneCmd->get_option("--agent-provider")->count())
            {
                const auto support = SupportsCapability(server.get(), "split_agent_cli_pane");
                RETURN_IF_FAILED(support);
                RETURN_HR_IF(E_NOINTERFACE, support != S_OK);
                winrt::com_ptr<ITerminalProtocolNativeAgent> nativeAgent;
                RETURN_IF_FAILED(server->QueryInterface(__uuidof(ITerminalProtocolNativeAgent), nativeAgent.put_void()));
                wil::unique_bstr provider{ Bstr(splitPaneAgentProvider) };
                return nativeAgent->SplitAgentCliPane(sessionId, dirB.get(), static_cast<float>(splitSize), profile.get(), command.get(), true, provider.get(), j);
            }
            return server->SplitPane(sessionId, dirB.get(), static_cast<float>(splitSize), profile.get(), command.get(), true, j);
        },
                           result);
        if (FAILED(hr)) { fprintf(stderr, "SplitPane failed: 0x%08X\n", static_cast<uint32_t>(hr)); exitCode = 1; return; }
        if (jsonMode)
            PrintJson(result);
        else
            FormatCreatedPaneHuman(result);
    });

    // ── kill-pane ──
    std::string killPaneTarget;
    auto* killPaneCmd = app.add_subcommand("kill-pane", "Close a pane")->alias("killp");
    killPaneCmd->add_option("-t,--target", killPaneTarget, "Session ID (GUID)");
    killPaneCmd->callback([&]() {
        auto server = connect();
        if (!server) return;
        auto sessionId = ResolveSessionId(server.get(), killPaneTarget);
        auto hr = server->ClosePane(sessionId);
        if (FAILED(hr)) { fprintf(stderr, "ClosePane failed: 0x%08X\n", static_cast<uint32_t>(hr)); exitCode = 1; return; }
        if (jsonMode)
        {
            Json::Value v;
            v["ok"] = true;
            v["session_id"] = GuidToString(sessionId);
            PrintJson(v);
        }
        else
        {
            printf("Session %s closed.\n", GuidToString(sessionId).c_str());
        }
    });

    // ── send-keys ──
    std::string sendKeysTarget;
    std::vector<std::string> sendKeysArgs;
    bool sendKeysRaw = false;
    auto* sendKeysCmd = app.add_subcommand("send-keys", "Send keys to a pane")->alias("send");
    sendKeysCmd->add_option("-t,--target", sendKeysTarget, "Session ID (GUID)");
    sendKeysCmd->add_flag("--raw", sendKeysRaw,
                          "Treat the payload as literal UTF-8 text — skip tmux-style "
                          "token translation (Enter/Tab/Escape/BSpace/C-x). Use this when "
                          "forwarding arbitrary agent-supplied text.");
    sendKeysCmd->add_option("keys", sendKeysArgs, "Keys to send")->required();
    sendKeysCmd->callback([&]() {
        auto server = connect();
        if (!server) return;
        auto sessionId = ResolveSessionId(server.get(), sendKeysTarget);
        auto text = sendKeysRaw
            ? wtcli::JoinAsUtf16(sendKeysArgs)
            : wtcli::TranslateKeys(sendKeysArgs);
        wil::unique_bstr textB{ SysAllocString(text.c_str()) };
        auto hr = server->SendInput(sessionId, textB.get());
        if (FAILED(hr)) { fprintf(stderr, "SendInput failed: 0x%08X\n", static_cast<uint32_t>(hr)); exitCode = 1; return; }
        if (jsonMode)
        {
            Json::Value v;
            v["ok"] = true;
            v["session_id"] = GuidToString(sessionId);
            PrintJson(v);
        }
    });

    // ── focus-pane ──
    std::string focusPaneTarget;
    auto* focusPaneCmd = app.add_subcommand("focus-pane", "Switch focus to a pane")->alias("focusp");
    focusPaneCmd->add_option("-t,--target", focusPaneTarget, "Session ID (GUID)");
    focusPaneCmd->callback([&]() {
        auto server = connect();
        if (!server) return;
        auto sessionId = ResolveSessionId(server.get(), focusPaneTarget);
        auto hr = server->FocusPane(sessionId);
        if (FAILED(hr)) { fprintf(stderr, "FocusPane failed: 0x%08X\n", static_cast<uint32_t>(hr)); exitCode = 1; return; }
        if (jsonMode)
        {
            Json::Value v;
            v["ok"] = true;
            v["session_id"] = GuidToString(sessionId);
            PrintJson(v);
        }
        else
        {
            printf("Focused pane %s.\n", GuidToString(sessionId).c_str());
        }
    });

    // ── test-pipe ──
    auto* testPipeCmd = app.add_subcommand("test-pipe", "Test connection to Windows Terminal");
    testPipeCmd->callback([&]() {
        printf("Connecting to Windows Terminal...\n");
        auto server = connect();
        if (!server) { fprintf(stderr, "Connection failed.\n"); return; }
        printf(skipAuthenticate ? "Connected without compatibility handshake!\n\n" : "Connected and authenticated!\n\n");

        Json::Value windows;
        if (SUCCEEDED(CallJson([&](BSTR* j) { return server->ListWindows(j); }, windows)))
        {
            Json::Value arr(Json::objectValue);
            arr["windows"] = windows;
            printf("list_windows:\n");
            PrintJson(arr);
        }
        printf("\n");

        Json::Value caps;
        if (SUCCEEDED(CallJson([&](BSTR* j) { return server->GetCapabilities(j); }, caps)))
        {
            printf("get_capabilities:\n");
            PrintJson(caps);
        }
    });

    // ── info ──
    auto* infoCmd = app.add_subcommand("info", "Show connection info");
    infoCmd->callback([&]() {
        wchar_t clsid[128]{};
        auto hasClsid = GetEnvironmentVariableW(L"WT_COM_CLSID", clsid, ARRAYSIZE(clsid)) > 0;

        std::string version;
        auto server = ConnectToTerminal(nullptr, &version, skipAuthenticate);

        Json::Value methods(Json::arrayValue);
        if (server)
        {
            CallJson([&](BSTR* j) { return server->GetCapabilities(j); }, methods);
        }

        if (jsonMode)
        {
            Json::Value v;
            if (hasClsid)
                v["com_clsid"] = winrt::to_string(winrt::hstring{ clsid });
            v["connected"] = (server != nullptr);
            if (!version.empty())
                v["protocol_version"] = version;
            v["methods"] = methods.isArray() ? methods : Json::Value(Json::arrayValue);
            PrintJson(v);
        }
        else
        {
            printf("Windows Terminal Protocol Info\n");
            printf("========================================\n");
            if (hasClsid)
                printf("  COM CLSID:  %ls\n", clsid);
            else
                printf("  COM CLSID:  (not set)\n");
            printf("\n");
            if (!server)
            {
                printf("  Connection: FAILED\n");
            }
            else
            {
                printf("  Connection: OK\n");
                if (!version.empty())
                    printf("  Protocol:   %s\n", version.c_str());
                printf("\n");
                if (methods.isArray() && methods.size() > 0)
                {
                    printf("  Methods:    %u supported\n", methods.size());
                    for (const auto& m : methods)
                        printf("              - %s\n", m.asString().c_str());
                }
            }
        }

        if (!server)
            exitCode = 1;
    });

    // ── wait-for ──
    std::string waitForTarget;
    int waitInterval = 500;
    int waitTimeout = 0;
    auto* waitForCmd = app.add_subcommand("wait-for", "Wait for a pane to exit");
    waitForCmd->add_option("-t,--target", waitForTarget, "Session ID (GUID)")->required();
    waitForCmd->add_option("--interval", waitInterval, "Poll interval (ms)");
    waitForCmd->add_option("--timeout", waitTimeout, "Timeout (seconds, 0=forever)");
    waitForCmd->callback([&]() {
        auto server = connect();
        if (!server) return;
        auto sessionId = ResolveSessionId(server.get(), waitForTarget);
        auto start = std::chrono::steady_clock::now();

        while (true)
        {
            Json::Value status;
            auto hr = CallJson([&](BSTR* j) { return server->GetProcessStatus(sessionId, j); }, status);
            if (FAILED(hr))
            {
                fprintf(stderr, "GetProcessStatus failed: 0x%08X\n", static_cast<uint32_t>(hr));
                exitCode = 1;
                return;
            }
            if (status["state"].asString() == "exited")
            {
                if (jsonMode)
                {
                    Json::Value v;
                    v["state"] = "exited";
                    if (status.isMember("exit_code"))
                        v["exit_code"] = status["exit_code"].asInt();
                    PrintJson(v);
                }
                else
                {
                    printf("Process exited");
                    if (status.isMember("has_exit_code") ? status["has_exit_code"].asBool() : status.isMember("exit_code"))
                        printf(" (code %d)", status["exit_code"].asInt());
                    printf("\n");
                }
                return;
            }

            if (waitTimeout > 0)
            {
                auto elapsed = std::chrono::duration_cast<std::chrono::seconds>(
                                   std::chrono::steady_clock::now() - start)
                                   .count();
                if (elapsed >= waitTimeout)
                {
                    fprintf(stderr, "Timeout waiting for pane %s\n", waitForTarget.c_str());
                    exitCode = 1;
                    return;
                }
            }
            std::this_thread::sleep_for(std::chrono::milliseconds(waitInterval));
        }
    });

    // ── set-env ──
    std::string setEnvShell = "powershell";
    auto* setEnvCmd = app.add_subcommand("set-env", "Print env setup commands")->alias("setenv");
    setEnvCmd->add_option("-s,--shell", setEnvShell, "Shell: powershell, bash, cmd");
    setEnvCmd->callback([&]() {
        wchar_t clsid[128]{};
        GetEnvironmentVariableW(L"WT_COM_CLSID", clsid, ARRAYSIZE(clsid));
        auto cl = winrt::to_string(winrt::hstring{ clsid });

        if (setEnvShell == "powershell" || setEnvShell == "pwsh")
        {
            if (!cl.empty()) printf("$env:WT_COM_CLSID = '%s'\n", cl.c_str());
        }
        else if (setEnvShell == "bash" || setEnvShell == "sh" || setEnvShell == "zsh")
        {
            if (!cl.empty()) printf("export WT_COM_CLSID='%s'\n", cl.c_str());
        }
        else if (setEnvShell == "cmd")
        {
            if (!cl.empty()) printf("set WT_COM_CLSID=%s\n", cl.c_str());
        }
    });

    // ── publish ──
    // Low-level "pass this JSON through to SendEvent verbatim" escape hatch.
    std::string publishJson;
    bool publishFromStdin = false;
    bool publishExistingOnly = false;
    auto* publishCmd = app.add_subcommand("publish", "Forward raw JSON to SendEvent");
    auto* publishJsonOption = publishCmd->add_option("json", publishJson, "Full event JSON (e.g. {\"method\":\"autofix_state\",\"params\":{...}})");
    auto* publishStdinOption = publishCmd->add_flag("--stdin", publishFromStdin, "Read the full UTF-8 event JSON from stdin");
    publishCmd->add_flag("--existing-only", publishExistingOnly, "Connect only to a running Terminal; never activate a new server");
    publishJsonOption->excludes(publishStdinOption);
    // The connection flag can accompany either mutually exclusive input form.
    publishCmd->require_option(1, 2);
    publishCmd->callback([&]() {
        if (publishFromStdin)
        {
            if (_setmode(_fileno(stdin), _O_BINARY) == -1)
            {
                fprintf(stderr, "[wtcli] publish: failed to configure stdin for binary input.\n");
                exitCode = 1;
                return;
            }
            std::string input;
            std::array<char, 8192> buffer;
            while (std::cin.read(buffer.data(), buffer.size()) || std::cin.gcount() > 0)
            {
                input.append(buffer.data(), static_cast<size_t>(std::cin.gcount()));
            }
            if (!std::cin.eof())
            {
                fprintf(stderr, "[wtcli] publish: failed to read JSON from stdin.\n");
                exitCode = 1;
                return;
            }
            publishJson = std::move(input);
        }
        if (publishJson.empty())
        {
            fprintf(stderr, "[wtcli] publish: JSON input must not be empty.\n");
            exitCode = 1;
            return;
        }
        auto server = connect(publishExistingOnly ? TerminalConnectionMode::ExistingOnly : TerminalConnectionMode::Activate);
        if (!server) return;
        wil::unique_bstr evt{ Bstr(publishJson) };
        auto hr = server->SendEvent(evt.get());
        if (FAILED(hr)) { fprintf(stderr, "publish failed: 0x%08X\n", static_cast<uint32_t>(hr)); exitCode = 1; }
    });

    // ── send-event ──
    //
    // Also the transport every hook bundle installed before the native
    // `agent-hook` bridge still uses. Those bundles live in each CLI's own
    // plugin cache, which a Terminal upgrade never rewrites and whose
    // auto-refresh can fail outright, so they keep calling this subcommand
    // indefinitely. Removing it as superseded would silently stop tracking
    // every user whose hooks never refreshed.
    // Guarded by Feature.LegacyHookBundle.Tests.ps1 (C270).
    std::string sendEventType, sendEventJson, sendEventPaneTarget;
    auto* sendEventCmd = app.add_subcommand("send-event", "Publish an event to all listeners")->alias("se");
    sendEventCmd->add_option("-p,--pane", sendEventPaneTarget, "Source session ID (GUID); omit when the source pane is unknown");
    sendEventCmd->add_option("-e,--event", sendEventType, "Event type (e.g. agent.task.started)")->required();
    sendEventCmd->add_option("json", sendEventJson, "Event params as JSON object");
    sendEventCmd->callback([&]() {
        // Cached hook bundles still publish agent lifecycle events here.
        auto server = connect(sendEventType.starts_with("agent.") ? TerminalConnectionMode::ExistingOnly : TerminalConnectionMode::Activate);
        if (!server)
            return;
        // No `--pane` publishes an empty `pane_id`, meaning "this event has no
        // known source pane". It deliberately does NOT fall back to the focused
        // pane: the callers that omit `--pane` are hook bridges whose process
        // never inherited WT_SESSION, and the focused pane is simply wherever
        // the user happens to be looking, so attributing to it is wrong in a
        // way that corrupts state rather than merely losing it. A legacy bundle
        // firing `agent.session.start` would evict the focused pane's real
        // session (the orphan-handover branch in agent_sessions.rs demotes the
        // previous owner of a reused pane to Ended) and rebind the pane to an
        // agent that was never in it, so Enter in the session list then focuses
        // a stranger's pane. Empty is the case WTA already models: `pane_known`
        // is false, so it skips the handover, leaves `active_by_pane` alone,
        // and routes by cli_source instead.
        Json::Value evt;
        if (!wtcli::BuildSendEventJson(sendEventType, sendEventJson, sendEventPaneTarget, evt))
        {
            fprintf(stderr, "Invalid JSON for --json: value must be a JSON object (e.g. '{\"key\":\"val\"}')\n");
            exitCode = 1;
            return;
        }
        Json::StreamWriterBuilder wb;
        wb["indentation"] = "";
        wil::unique_bstr evtB{ Bstr(Json::writeString(wb, evt)) };
        auto hr = server->SendEvent(evtB.get());
        if (FAILED(hr))
        {
            fprintf(stderr, "SendEvent failed: 0x%08X\n", static_cast<uint32_t>(hr));
            exitCode = 1;
        }
    });

    // ── agent-hook ──
    // Native hook bridge. It deliberately never writes to stdout/stderr and
    // never returns a failure because hook failures can block agent actions.
    std::string agentHookEventType, agentHookCliSource;
    auto* agentHookCmd = app.add_subcommand("agent-hook", "Forward an agent lifecycle hook from stdin");
    agentHookCmd->add_option("-e,--event", agentHookEventType, "WTA agent event type")->required();
    agentHookCmd->add_option("-c,--cli-source", agentHookCliSource, "Source agent CLI")->required();
    agentHookCmd->callback([&]() {
        try
        {
            // A shell-pane session always has both values. The shared ACP
            // process has no pane identity and is already tracked over ACP, so
            // dropping it here also prevents events from binding to the active
            // user pane.
            const auto paneGuid = GuidFromString(EnvironmentValue(L"WT_SESSION"), true);
            if (EnvironmentValue(L"WT_COM_CLSID").empty() || IsEqualGUID(paneGuid, GUID{}))
            {
                return;
            }
            const auto paneId = GuidToString(paneGuid);

            // Read a bounded amount. `BuildAgentHookEventJson` caps what goes
            // on the wire, but that happens *after* the whole of stdin is in
            // memory and parsed, so an oversized hook payload still costs
            // memory and parse time first. The ceiling is deliberately far
            // above the event budget rather than equal to it: payloads larger
            // than the budget are normal and still produce a useful event
            // (truncated body, routing fields intact), so capping at the
            // budget would drop events that work today.
            constexpr std::streamsize kMaxHookStdinChars = 1024 * 1024;
            std::string input(static_cast<size_t>(kMaxHookStdinChars) + 1, '\0');
            std::cin.read(input.data(), static_cast<std::streamsize>(input.size()));
            const auto readChars = std::cin.gcount();
            if (readChars > kMaxHookStdinChars)
            {
                // Anything this large is a broken or hostile producer, not a
                // hook. Drop it rather than parse it; the callback still exits
                // 0 so a fail-closed CLI is unaffected.
                return;
            }
            input.resize(static_cast<size_t>(readChars));

            Json::Value event;
            if (!wtcli::BuildAgentHookEventJson(
                    agentHookEventType,
                    agentHookCliSource,
                    input,
                    paneId,
                    AgentSessionIdFromEnvironment(agentHookCliSource),
                    event))
            {
                return;
            }

            auto server = ConnectToTerminal(nullptr, nullptr, skipAuthenticate, true, false, TerminalConnectionMode::ExistingOnly);
            if (!server)
            {
                return;
            }

            if (event["params"]["cli_source"].asString() == "antigravity")
            {
                const auto distro = EnvironmentValue(L"WSL_DISTRO_NAME");
                const auto hookCwd = EnvironmentValue(L"WTA_HOOK_CWD");
                Json::Value context;
                const auto hr = CallJson([&](BSTR* json) {
                    return server->GetPaneContext(paneGuid, true, 0, 0, json);
                },
                                         context);
                if (FAILED(hr))
                {
                    LOG_HR(hr);
                    return;
                }
                const auto& shellValue = context["pane"]["shell"];
                const auto shell = shellValue.isString() ? shellValue.asString() : std::string{};
                if (shell.starts_with("wsl:"))
                {
                    const auto actualDistro = shell.substr(4);
                    if (!IsRegisteredWslDistro(actualDistro) ||
                        (!distro.empty() && hookCwd.starts_with('/') && _stricmp(distro.c_str(), actualDistro.c_str()) != 0))
                    {
                        return;
                    }
                    event["params"]["wsl_distro"] = actualDistro;
                }
                else if (!distro.empty() && hookCwd.starts_with('/'))
                {
                    if (!shell.empty() || !IsRegisteredWslDistro(distro))
                    {
                        return;
                    }
                    event["params"]["wsl_distro"] = distro;
                }
                wtcli::ApplyAgentHookPaneCwd(
                    event["params"]["payload"], context["pane"], event["params"].isMember("wsl_distro"));
            }

            Json::StreamWriterBuilder writer;
            writer["indentation"] = "";
            const auto serialized = Json::writeString(writer, event);
            if (serialized.size() > wtcli::kMaxHookEventChars)
            {
                return;
            }
            wil::unique_bstr eventJson{ Bstr(serialized) };
            if (eventJson)
            {
                server->SendEvent(eventJson.get());
            }
        }
        catch (...)
        {
            // Session tracking must never affect the parent agent CLI.
        }
    });

    // ── listen ──
    std::string listenTarget;
    std::string listenEventFilter;
    std::string listenReadyToken;
    bool listenExistingOnly = false;
    DWORD listenParentPid = 0;
    auto* listenCmd = app.add_subcommand("listen", "Stream real-time events from Windows Terminal");
    listenCmd->add_option("-t,--target", listenTarget, "Filter by session ID (GUID)");
    listenCmd->add_option("--event", listenEventFilter, "Filter by event type (supports trailing wildcard, e.g. agent.*)");
    listenCmd->add_option("--parent-pid", listenParentPid, "Exit when the specified parent process exits");
    listenCmd->add_option("--ready-token", listenReadyToken, "Emit an internal JSON readiness marker after Subscribe succeeds");
    listenCmd->add_flag("--existing-only", listenExistingOnly, "Connect only to a running Terminal; never activate a new server");
    listenCmd->callback([&]() {
        wil::unique_handle parentProcess;
        if (listenParentPid != 0)
        {
            parentProcess.reset(OpenProcess(SYNCHRONIZE, FALSE, listenParentPid));
            if (!parentProcess)
            {
                fprintf(stderr, "[wtcli] listen: failed to open parent process %lu (0x%08X)\n", listenParentPid, GetLastError());
                exitCode = 1;
                return;
            }
        }

        auto server = connect(listenExistingOnly ? TerminalConnectionMode::ExistingOnly : TerminalConnectionMode::Activate);
        if (!server)
        {
            exitCode = 1;
            return;
        }

        static HANDLE s_stopEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        if (!s_stopEvent)
        {
            fprintf(stderr, "[wtcli] listen: failed to create stop event (0x%08X)\n", GetLastError());
            exitCode = 1;
            return;
        }
        SetConsoleCtrlHandler([](DWORD) -> BOOL {
            SetEvent(s_stopEvent);
            return TRUE;
        }, TRUE);

        if (!jsonMode)
            fprintf(stderr, "Listening for events... (Ctrl-C to stop)\n");

        // EventSink is born with _ref == 1, so attach() (adopt, no AddRef) hands
        // that reference to the com_ptr. RAII then Releases on every exit path --
        // exception-safe and robust against future early-returns, no manual
        // Release to forget.
        winrt::com_ptr<ITerminalProtocolEventSink> sink;
        sink.attach(new EventSink([&](const std::string& eventUtf8) {
            if (!wtcli::MatchesEventFilter(eventUtf8, listenTarget, listenEventFilter))
                return;
            std::string formattedJson;
            const auto result = wtcli::FormatListenEvent(eventUtf8, jsonMode, formattedJson);
            if (result == wtcli::ListenEventFormatResult::InvalidJson)
            {
                fprintf(stderr, "[wtcli] listen: invalid event JSON; forwarding unchanged\n");
            }
            else if (result == wtcli::ListenEventFormatResult::InvalidTimestamp)
            {
                fprintf(stderr, "[wtcli] listen: unsupported hook timestamp; forwarding unchanged\n");
            }
            const auto& output = result == wtcli::ListenEventFormatResult::Normalized ? formattedJson : eventUtf8;
            printf("%s\n", output.c_str());
            fflush(stdout);
        }));

        auto hr = server->Subscribe(sink.get());
        if (FAILED(hr))
        {
            fprintf(stderr, "Subscribe failed: 0x%08X\n", static_cast<uint32_t>(hr));
            exitCode = 1;
            return;
        }
        if (!listenReadyToken.empty())
        {
            Json::Value ready{ Json::objectValue };
            ready["_wtcli"] = "listener_ready";
            ready["token"] = listenReadyToken;
            Json::StreamWriterBuilder writer;
            writer["indentation"] = "";
            printf("%s\n", Json::writeString(writer, ready).c_str());
            fflush(stdout);
        }

        DWORD waitResult = WAIT_OBJECT_0;
        if (parentProcess)
        {
            const HANDLE waitHandles[]{ s_stopEvent, parentProcess.get() };
            waitResult = WaitForMultipleObjects(ARRAYSIZE(waitHandles), waitHandles, FALSE, INFINITE);
        }
        else
        {
            waitResult = WaitForSingleObject(s_stopEvent, INFINITE);
        }
        if (waitResult == WAIT_FAILED)
        {
            fprintf(stderr, "[wtcli] listen: wait failed (0x%08X)\n", GetLastError());
            exitCode = 1;
        }
        server->Unsubscribe();
        // s_stopEvent is intentionally NOT closed: it is static and still
        // referenced by the registered Ctrl-C handler (a non-capturing lambda
        // that can only reach it via the static), so closing it would leave the
        // handler pointing at an invalid handle. It is reclaimed at process exit.
    });

    // ── Default (no subcommand) ──
    app.callback([&]() {
        if (app.get_subcommands().empty())
        {
            printf("wtcli - Windows Terminal CLI\n\n");
            printf("Usage: wtcli [--json] <subcommand>\n\n");
            printf("Run 'wtcli --help' for available subcommands.\n");
        }
    });

    try
    {
        // CLI11's wide overload; see the comment on `wmain` above.
        app.parse(argc, argv);
    }
    catch (const CLI::ParseError& e)
    {
        return app.exit(e);
    }

    return exitCode;
}
