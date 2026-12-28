// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include <Windows.h>
#include <oleauto.h>
#include <wil/token_helpers.h>
#include <winrt/Windows.Foundation.h>
#include "ITerminalProtocol.h"
#include <limits>
#include <stdexcept>
#include <utility>

// Load SDK/WIL declarations before mocking the CLI's COM activation calls.
#include "..\..\..\cascadia\TerminalProtocol\ProtocolMarshaling.h"
#include "..\..\..\cascadia\inc\AgentPolicy.h"

namespace NativeMock
{
    HRESULT WINAPI GetActiveObject(REFCLSID, void*, IUnknown**);
    HRESULT WINAPI CoCreateInstance(REFCLSID, IUnknown*, DWORD, REFIID, void**);
    HWND WINAPI FindWindowExW(HWND, HWND, LPCWSTR, LPCWSTR);
    DWORD WINAPI GetWindowThreadProcessId(HWND, LPDWORD);
    BOOL WINAPI QueryFullProcessImageNameW(HANDLE, DWORD, LPWSTR, PDWORD);
    BOOL WINAPI EqualSid(PSID, PSID);
    LRESULT WINAPI SendMessageTimeoutW(HWND, UINT, WPARAM, LPARAM, UINT, UINT, PDWORD_PTR);
    HRESULT LoadProxy(wil::unique_hmodule&);
    HRESULT RegisterProxy(const wil::unique_hmodule&);
    void ReloadPolicy();
}

namespace Microsoft::Terminal::Settings::Model::AgentPolicy
{
    using NativeMock::ReloadPolicy;
}

#define Reload ReloadPolicy
#define LoadAndVerifyLocalProxyDll LoadProxy
#define RegisterProcessLocalProxyFactory RegisterProxy
namespace Microsoft::Terminal::Protocol
{
    using NativeMock::LoadProxy;
    using NativeMock::RegisterProxy;
}
#define GetActiveObject NativeMock::GetActiveObject
#define FindWindowExW NativeMock::FindWindowExW
#define GetWindowThreadProcessId NativeMock::GetWindowThreadProcessId
#define QueryFullProcessImageNameW NativeMock::QueryFullProcessImageNameW
#define EqualSid NativeMock::EqualSid
#define SendMessageTimeoutW NativeMock::SendMessageTimeoutW
#define CoCreateInstance NativeMock::CoCreateInstance
#define wmain WtcliMain
#include "..\main.cpp"
#undef wmain
#undef CoCreateInstance
#undef GetActiveObject
#undef FindWindowExW
#undef GetWindowThreadProcessId
#undef QueryFullProcessImageNameW
#undef EqualSid
#undef SendMessageTimeoutW
#undef RegisterProcessLocalProxyFactory
#undef LoadAndVerifyLocalProxyDll
#undef Reload

namespace NativeMock
{
    unsigned activeCalls = 0;
    unsigned activationCalls = 0;
    std::wstring requestedWindow;

    enum class Mismatch { None, User, Integrity };
    Mismatch mismatch = Mismatch::None;
    HWND candidate{};
    HWND contacted{};

    HWND WINAPI FindWindowExW(HWND, HWND previous, LPCWSTR className, LPCWSTR)
    {
        requestedWindow = className;
        if (mismatch == Mismatch::None)
            return nullptr;
        candidate = !previous ? HWND_TOPMOST : previous == HWND_TOPMOST ? HWND_NOTOPMOST : nullptr;
        return candidate;
    }

    DWORD WINAPI GetWindowThreadProcessId(HWND, LPDWORD pid)
    {
        *pid = GetCurrentProcessId();
        return GetCurrentThreadId();
    }

    BOOL WINAPI QueryFullProcessImageNameW(HANDLE, DWORD, LPWSTR path, PDWORD length)
    {
        auto image = wil::GetModuleFileNameW<std::wstring>(nullptr);
        image.replace(image.find_last_of(L'\\') + 1, std::wstring::npos, L"WindowsTerminal.exe");
        if (wcscpy_s(path, *length, image.c_str()) != 0)
            return FALSE;
        *length = static_cast<DWORD>(image.size());
        return TRUE;
    }

    BOOL WINAPI EqualSid(PSID left, PSID right)
    {
        const SID_IDENTIFIER_AUTHORITY mandatory = SECURITY_MANDATORY_LABEL_AUTHORITY;
        const auto integrity = memcmp(GetSidIdentifierAuthority(left), &mandatory, sizeof(mandatory)) == 0;
        if (candidate == HWND_TOPMOST && mismatch == (integrity ? Mismatch::Integrity : Mismatch::User))
            return FALSE;
        return ::EqualSid(left, right);
    }

    LRESULT WINAPI SendMessageTimeoutW(HWND window, UINT, WPARAM, LPARAM, UINT, UINT, PDWORD_PTR)
    {
        contacted = window;
        return 0;
    }
    unsigned factoryCalls = 0;
    HRESULT activationResult = E_NOINTERFACE;
    bool registered = true;
    bool supportsFactory = true;
    HRESULT loadResult = S_OK;
    HRESULT registerResult = S_OK;
    unsigned loadCalls = 0;
    unsigned registerCalls = 0;
    ITerminalProtocol* queryServer = nullptr;
    bool customPolicyAllowed = true;
    unsigned policyReloads = 0;
    void ReloadPolicy()
    {
        ++policyReloads;
        auto policy = std::make_shared<Microsoft::Terminal::Settings::Model::AgentPolicy::PolicySnapshot>();
        policy->customAgents = customPolicyAllowed ?
            Microsoft::Terminal::Settings::Model::AgentPolicy::PolicyState::Allowed :
            Microsoft::Terminal::Settings::Model::AgentPolicy::PolicyState::Blocked;
        Microsoft::Terminal::Settings::Model::AgentPolicy::SetSnapshotForTest(std::move(policy));
    }

    struct ProfileServer : ITerminalProtocol, ITerminalProtocolNativeAgent
    {
        const char* capabilities = R"(["list_profiles"])";
        const char* profiles = R"([{"id":"{5784e726-2a17-4932-bd11-18a387ef9c02}","name":"Copilot","is_default":false,"agent_id":"copilot"}])";
        HRESULT queryResult = S_OK;
        unsigned queryCalls = 0;
        unsigned nativeInterfaceQueries = 0;
        unsigned nativeResumeCalls = 0;
        const char* settings = "{}";
        unsigned settingsCalls = 0;

        HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** object) override
        {
            *object = nullptr;
            if (iid == __uuidof(IUnknown) || iid == __uuidof(ITerminalProtocol))
            {
                *object = static_cast<ITerminalProtocol*>(this);
                AddRef();
                return S_OK;
            }
            if (iid == __uuidof(ITerminalProtocolNativeAgent))
            {
                ++nativeInterfaceQueries;
                *object = static_cast<ITerminalProtocolNativeAgent*>(this);
                AddRef();
                return S_OK;
            }
            return E_NOINTERFACE;
        }
        ULONG STDMETHODCALLTYPE AddRef() override { return 2; }
        ULONG STDMETHODCALLTYPE Release() override { return 1; }
        HRESULT STDMETHODCALLTYPE Authenticate(BSTR, BSTR* json) override
        {
            *json = Bstr(R"({"authenticated":true,"protocol_version":"2.4"})");
            return S_OK;
        }
        HRESULT STDMETHODCALLTYPE GetCapabilities(BSTR* json) override
        {
            *json = Bstr(capabilities);
            return S_OK;
        }
        HRESULT STDMETHODCALLTYPE ListProfiles(BSTR* json) override
        {
            ++queryCalls;
            *json = SUCCEEDED(queryResult) ? Bstr(profiles) : nullptr;
            return queryResult;
        }
        HRESULT STDMETHODCALLTYPE GetActivePane(BSTR*) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE ListWindows(BSTR*) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE ListTabs(unsigned __int64, BSTR*) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE ListPanes(unsigned __int64, unsigned long, BSTR*) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE ReadPaneOutput(GUID, BSTR, long, BSTR*) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE GetProcessStatus(GUID, BSTR*) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE GetSessionVariable(GUID, BSTR, BSTR*) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE GetSettings(BSTR* json) override
        {
            ++settingsCalls;
            *json = SUCCEEDED(queryResult) ? Bstr(settings) : nullptr;
            return queryResult;
        }
        HRESULT STDMETHODCALLTYPE CreateTab(unsigned __int64, BSTR, BSTR, BSTR, BSTR, boolean, boolean, BSTR*) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE SplitPane(GUID, BSTR, float, BSTR, BSTR, boolean, BSTR*) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE ClosePane(GUID) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE SendInput(GUID, BSTR) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE FocusPane(GUID) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE SetSessionVariable(GUID, BSTR, BSTR) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE Subscribe(ITerminalProtocolEventSink*) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE Unsubscribe() override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE SendEvent(BSTR) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE GetPaneContext(GUID, boolean, long, long, BSTR*) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE CreateAgentCliTab(unsigned __int64, BSTR, BSTR, BSTR, BSTR, boolean, boolean, BSTR, BSTR*) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE SplitAgentCliPane(GUID, BSTR, float, BSTR, BSTR, boolean, BSTR, BSTR*) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE CreateNativeProfileResumeTab(unsigned __int64, BSTR, BSTR*) override
        {
            ++nativeResumeCalls;
            return E_NOTIMPL;
        }
    };

    HRESULT LoadProxy(wil::unique_hmodule& module)
    {
        ++loadCalls;
        if (FAILED(loadResult))
        {
            module.reset();
            return loadResult;
        }
        return Microsoft::Terminal::Protocol::LoadAndVerifyLocalProxyDll(module);
    }

    HRESULT RegisterProxy(const wil::unique_hmodule& module)
    {
        ++registerCalls;
        return FAILED(registerResult) ? registerResult : Microsoft::Terminal::Protocol::RegisterProcessLocalProxyFactory(module);
    }

    struct Factory : IClassFactory
    {
        HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** object) override
        {
            *object = nullptr;
            if (iid == __uuidof(IUnknown) || (supportsFactory && iid == __uuidof(IClassFactory)))
            {
                *object = static_cast<IClassFactory*>(this);
                AddRef();
                return S_OK;
            }
            return E_NOINTERFACE;
        }
        ULONG STDMETHODCALLTYPE AddRef() override { return 2; }
        ULONG STDMETHODCALLTYPE Release() override { return 1; }
        HRESULT STDMETHODCALLTYPE CreateInstance(IUnknown*, REFIID iid, void** object) override
        {
            ++factoryCalls;
            *object = nullptr;
            if (iid != __uuidof(ITerminalProtocol))
                throw std::runtime_error("wrong protocol interface");
            if (queryServer)
            {
                *object = queryServer;
                queryServer->AddRef();
                return S_OK;
            }
            return E_NOINTERFACE;
        }
        HRESULT STDMETHODCALLTYPE LockServer(BOOL) override { return S_OK; }
    } factory;

    HRESULT WINAPI GetActiveObject(REFCLSID, void*, IUnknown** object)
    {
        ++activeCalls;
        *object = registered ? &factory : nullptr;
        return registered ? S_OK : MK_E_UNAVAILABLE;
    }

    HRESULT WINAPI CoCreateInstance(REFCLSID, IUnknown*, DWORD, REFIID, void** object)
    {
        ++activationCalls;
        if (queryServer)
        {
            *object = queryServer;
            queryServer->AddRef();
            return S_OK;
        }
        *object = nullptr;
        return activationResult;
    }

    void Reset()
    {
        activeCalls = activationCalls = factoryCalls = 0;
        activationResult = E_NOINTERFACE;
        registered = supportsFactory = true;
        loadResult = registerResult = S_OK;
        loadCalls = registerCalls = 0;
        queryServer = nullptr;
    }

    void Require(bool condition, const char* message = "listener connection contract failed")
    {
        if (!condition)
            throw std::runtime_error(message);
    }

    void CheckListenTimestampFormatting()
    {
        using Result = wtcli::ListenEventFormatResult;

        Json::StreamWriterBuilder writer;
        writer["indentation"] = "";
        Json::Value event;
        event["type"] = "event";
        event["method"] = "agent_event";
        event["params"]["event"] = "agent.notification";
        event["params"]["pane_id"] = "owner";
        event["params"]["payload"]["message"] = "approve command";
        event["params"]["payload"]["tool_input"]["timestamp"] = 123;
        event["params"]["last_activity_at_ms"] = 456;
        const std::pair<Json::Int64, const char*> cases[]{
            { 1792473545608, "2026-10-20T05:19:05.608Z" },
            { 0, "1970-01-01T00:00:00.000Z" },
            { -1, "1969-12-31T23:59:59.999Z" },
            { 1709164800000, "2024-02-29T00:00:00.000Z" },
            { 253402300799999, "9999-12-31T23:59:59.999Z" },
        };
        for (const auto& [timestamp, expected] : cases)
        {
            event["params"]["payload"]["timestamp"] = timestamp;
            const auto raw = Json::writeString(writer, event);
            std::string formatted;
            Require(wtcli::FormatListenEvent(raw, false, formatted) == Result::Unchanged, "plain listen must preserve numeric timestamps");
            Require(wtcli::FormatListenEvent(raw, true, formatted) == Result::Normalized, "JSON listen must normalize numeric timestamps");
            Json::Value actual;
            Json::CharReaderBuilder reader;
            std::string errors;
            std::istringstream stream{ formatted };
            Require(Json::parseFromStream(reader, stream, &actual, &errors), "normalized output must remain valid JSON");
            event["params"]["payload"]["timestamp"] = expected;
            Require(actual == event, "normalization must produce UTC ISO 8601 and preserve other fields");
            Require(formatted.find('\n') == std::string::npos, "listen output must remain one JSON object per line");
            Require(wtcli::FormatListenEvent(formatted, true, formatted) == Result::Unchanged, "existing ISO timestamps must stay unchanged");
        }

        for (const auto& timestamp : {
                 Json::Value{ (std::numeric_limits<Json::UInt64>::max)() },
                 Json::Value{ Json::Int64{ 253402300800000 } },
                 Json::Value{ 1.5 },
             })
        {
            event["params"]["payload"]["timestamp"] = timestamp;
            std::string formatted;
            Require(wtcli::FormatListenEvent(Json::writeString(writer, event), true, formatted) == Result::InvalidTimestamp, "invalid timestamps must be reported instead of inventing dates");
        }
        for (const auto* unchanged : {
                 R"({"method":"agent_event","params":{"payload":{"timestamp":"2026-10-20T13:19:05.580+08:00"}}})",
                 R"({"method":"agent_event","params":{"payload":{}}})",
                 R"({"method":"connection_state","params":{"payload":{"timestamp":1792473545608}}})",
                 R"({"method":"agent_event","params":{"payload":false}})",
             })
        {
            std::string formatted;
            Require(wtcli::FormatListenEvent(unchanged, true, formatted) == Result::Unchanged, "unrelated events and existing timestamp strings must remain unchanged");
        }
        std::string formatted;
        Require(wtcli::FormatListenEvent("invalid JSON", true, formatted) == Result::InvalidJson, "JSON listen must report malformed events");
        Require(wtcli::FormatListenEvent("invalid JSON", false, formatted) == Result::Unchanged, "plain listen must remain a raw pass-through");
        puts("Listener timestamp formatting tests passed.");
    }

    void CheckListenEventFiltering()
    {
        const auto matches = [](const char* json, const char* filter) {
            return wtcli::MatchesEventFilter(json, "", filter);
        };

        Require(matches(R"({"method":"program_status_changed","params":{"pane_id":"owner"}})", "program_status_changed"));
        Require(matches(R"({"method":"program_status_changed","params":{"pane_id":"owner"}})", "program_status*"));
        Require(matches(R"({"method":"agent_event","params":{"event":"agent.task.completed","pane_id":"owner"}})", "agent_event"));
        Require(matches(R"({"method":"agent_event","params":{"event":"agent.task.completed","pane_id":"owner"}})", "agent.task.completed"));
        Require(matches(R"({"method":"agent_event","params":{"event":"agent.task.completed","pane_id":"owner"}})", "agent.*"));
        Require(!matches(R"({"method":"program_status_changed","params":{"event":"agent.task.completed"}})", "agent.task.completed"));

        for (const auto* subtype : {
                 R"({"method":"agent_event","params":{}})",
                 R"({"method":"agent_event","params":{"event":1}})",
                 R"({"method":"agent_event","params":{"event":true}})",
                 R"({"method":"agent_event","params":{"event":{}}})",
                 R"({"method":"agent_event","params":{"event":[]}})",
             })
        {
            Require(matches(subtype, "agent_event"));
            Require(!matches(subtype, "agent.*"));
        }

        Require(wtcli::MatchesEventFilter(R"({"method":"program_status_changed","params":{"pane_id":"owner"}})", "owner", "program_status_changed"));
        Require(!wtcli::MatchesEventFilter(R"({"method":"program_status_changed","params":{"pane_id":"other"}})", "owner", "program_status_changed"));
        puts("Listener event filtering tests passed.");
    }

    int Listen(bool existingOnly)
    {
        wchar_t executable[] = L"wtcli";
        wchar_t json[] = L"--json";
        wchar_t skip[] = L"--skip-authenticate";
        wchar_t listen[] = L"listen";
        wchar_t flag[] = L"--existing-only";
        wchar_t tokenOption[] = L"--ready-token";
        wchar_t token[] = L"native-test";
        wchar_t* argv[]{ executable, json, skip, listen, tokenOption, token, flag };
        const auto result = WtcliMain(existingOnly ? 7 : 6, argv);
        winrt::uninit_apartment();
        return result;
    }

    int Publish(bool existingOnly, bool fromStdin = false)
    {
        wchar_t executable[] = L"wtcli";
        wchar_t json[] = L"--json";
        wchar_t skip[] = L"--skip-authenticate";
        wchar_t publish[] = L"publish";
        wchar_t payload[] = L"{\"method\":\"fixture.completed\"}";
        wchar_t stdinOption[] = L"--stdin";
        wchar_t flag[] = L"--existing-only";
        wchar_t* argv[]{ executable, json, skip, publish, fromStdin ? stdinOption : payload, flag };
        std::istringstream input{ "{\"method\":\"fixture.completed\"}" };
        auto* previousInput = std::cin.rdbuf(input.rdbuf());
        const auto result = WtcliMain(existingOnly ? 6 : 5, argv);
        std::cin.rdbuf(previousInput);
        std::cin.clear();
        winrt::uninit_apartment();
        return result;
    }

    int NativeProfileResume(bool wsl = false)
    {
        wchar_t executable[] = L"wtcli";
        wchar_t json[] = L"--json";
        wchar_t command[] = L"native-profile-resume";
        wchar_t windowOption[] = L"--window-id";
        wchar_t windowId[] = L"42";
        wchar_t payload[] = L"{\"method\":\"resume_in_new_agent_tab\",\"params\":{\"request_id\":\"owned\",\"window_id\":\"42\",\"resume_target\":\"native\",\"agent_source\":\"host\",\"session_id\":\"external\",\"agent_id\":\"custom:hookless\"}}";
        wchar_t wslPayload[] = L"{\"method\":\"resume_in_new_agent_tab\",\"params\":{\"request_id\":\"owned\",\"window_id\":\"42\",\"resume_target\":\"wsl_cli_v1\",\"agent_source\":\"wsl\",\"session_id\":\"external\",\"agent_id\":\"antigravity\",\"commandline\":\"wsl.exe\"}}";
        wchar_t* argv[]{ executable, json, command, windowOption, windowId, wsl ? wslPayload : payload };
        const auto result = WtcliMain(6, argv);
        winrt::uninit_apartment();
        return result;
    }

    void CheckProfileQueries()
    {
        Reset();
        ProfileServer server;
        queryServer = &server;
        const auto reset = wil::scope_exit([]() noexcept { queryServer = nullptr; });
        const auto query = []() {
            wchar_t executable[] = L"wtcli";
            wchar_t json[] = L"--json";
            wchar_t command[] = L"list-profiles";
            wchar_t* argv[]{ executable, json, command };
            const auto result = WtcliMain(3, argv);
            winrt::uninit_apartment();
            return result;
        };

        Require(query() == 0 && server.queryCalls == 1, "profile queries must reach the runtime server");
        server.profiles = "[]";
        Require(query() == 0 && server.queryCalls == 2, "an empty profile list must remain a successful query");
        server.queryResult = E_FAIL;
        Require(query() == 1 && server.queryCalls == 3, "profile query failures must not become empty lists");
        server.queryResult = S_OK;
        server.profiles = "{}";
        Require(query() == 1 && server.queryCalls == 4, "malformed profile results must fail explicitly");
        server.capabilities = "[]";
        Require(query() == 2 && server.queryCalls == 4, "older servers must not receive the appended profile query");
        server.capabilities = "{}";
        Require(query() == 1 && server.queryCalls == 4, "malformed capabilities must not reach the appended method");
        puts("Profile query compatibility tests passed.");
    }

    void CheckCustomAcpProjection()
    {
        Reset();
        ProfileServer server;
        queryServer = &server;
        policyReloads = 0;
        customPolicyAllowed = true;
        const auto cleanup = wil::scope_exit([]() noexcept {
            queryServer = nullptr;
            Microsoft::Terminal::Settings::Model::AgentPolicy::ResetForTest();
        });
        const auto query = [](bool projection) {
            wchar_t executable[] = L"wtcli";
            wchar_t command[] = L"get-settings";
            wchar_t option[] = L"--custom-acp-commands";
            wchar_t* argv[]{ executable, command, option };
            const auto result = WtcliMain(projection ? 3 : 2, argv);
            winrt::uninit_apartment();
            return result;
        };
        server.settings = R"({/* JSONC */"acpCustomCommands":["QWEN.cmd --acp",null,"qwen --duplicate"],"acpCustomCommand":"qwen --legacy","unrelatedInvalidSetting":42,})";
        Require(query(true) == 0 && server.settingsCalls == 1 && policyReloads == 1, "catalog projection must use existing raw JSONC read and reload policy");
        Json::Value settings;
        settings["acpCustomCommands"].append("QWEN.cmd --acp");
        settings["acpCustomCommands"].append(Json::Value{});
        settings["acpCustomCommands"].append("qwen --duplicate");
        settings["acpCustomCommand"] = "qwen --legacy";
        const auto commands = Microsoft::Terminal::Settings::Model::ProjectCustomAcpAgentCommands(settings);
        Require(commands.size() == 1 && commands["custom:qwen"] == "QWEN.cmd --acp", "plural-first canonical IDs must preserve the first command");
        server.settings = R"({"acpCustomCommands":"kimi acp","acpCustomCommand":null})";
        Require(query(true) == 0, "SettingsModel scalar-vector and null-string conversion must remain supported");
        for (const auto invalid : { "[]", R"({"acpCustomCommands":[42]})", R"({"acpCustomCommand":{}})", "invalid JSON" })
        {
            server.settings = invalid;
            Require(query(true) == 1, "invalid catalogs must fail explicitly");
        }
        server.settings = R"({"acpCustomCommands":42})";
        const auto reloads = policyReloads;
        Require(query(false) == 0 && policyReloads == reloads, "ordinary get-settings must not project, validate the catalog, or reload policy");
        server.queryResult = E_FAIL;
        Require(query(true) == 1, "raw settings read failure must not become an empty catalog");
        customPolicyAllowed = false;
        server.settings = "invalid JSON";
        const auto calls = server.settingsCalls;
        Require(query(true) == 0 && server.settingsCalls == calls, "confirmed policy block must return empty before reading even invalid settings");
        customPolicyAllowed = true;
        server.queryResult = S_OK;
        server.settings = R"({"acpCustomCommands":["\"C:\\Agents\\QWEN.cmd\" --acp"],"acpCustomCommand":"qwen --legacy"})";
        Require(query(true) == 0 && server.settingsCalls == calls + 1, "policy unblock must immediately resume the authoritative raw read");
        puts("Custom ACP settings projection tests passed.");
    }
}

int wmain()
{
    using namespace NativeMock;
    try
    {
        CheckListenTimestampFormatting();
        CheckListenEventFiltering();
        winrt::init_apartment(winrt::apartment_type::multi_threaded);
        auto cleanup = wil::scope_exit([]() noexcept {
            LOG_IF_FAILED(Microsoft::Terminal::Protocol::UnregisterTerminalProtocolProxy());
            winrt::uninit_apartment();
        });
        for (const auto id : { L"A2E4F6B8-1C3D-4E5F-A6B7-C8D9E0F1A2B3",
                               L"B3F5A7C9-2D4E-4F6A-B7C8-D9E0F1A2B3C4",
                               L"C4A6B8D0-3E5F-4A7B-C8D9-E0F1A2B3C4D5",
                               L"D5B7C9E1-4F6A-4B8C-D9E0-F1A2B3C4D5E6" })
        {
            Reset();
            registered = false;
            requestedWindow.clear();
            const auto clsid = std::wstring{ L"{" } + id + L"}";
            SetEnvironmentVariableW(L"WT_COM_CLSID", clsid.c_str());
            SetEnvironmentVariableW(L"WT_COM_RUNTIME_CLSID", clsid.c_str());
            Require(!ConnectToTerminal(nullptr, nullptr, false, true, false, TerminalConnectionMode::ReadWorker));
            Require(activeCalls == 1 && activationCalls == 0, "worker attempted packaged COM activation");
            Require(requestedWindow == std::wstring{ L"WT.Protocol.Factory." } + id, "worker searched the wrong brand");
        }
        for (const auto difference : { Mismatch::Integrity, Mismatch::User })
        {
            mismatch = difference;
            contacted = nullptr;
            Require(!ConnectToTerminal(nullptr, nullptr, false, true, false, TerminalConnectionMode::ReadWorker));
            Require(contacted == HWND_NOTOPMOST, "worker did not skip the mismatched first factory");
        }
        mismatch = Mismatch::None;
        Reset();
        SetEnvironmentVariableW(L"WT_COM_RUNTIME_CLSID", nullptr);
        SetEnvironmentVariableW(L"WT_COM_CLSID", L"{11111111-1111-1111-1111-111111111111}");
        registered = false;
        Require(!ConnectToTerminal(nullptr, nullptr, false, true, false, TerminalConnectionMode::ReadWorker));
        Require(activationCalls == 0, "unknown worker class must not implicitly opt in to activation");
        cleanup.reset();
        Reset();
        CheckProfileQueries();
        CheckCustomAcpProjection();
        for (const auto failLoad : { false, true })
        {
            for (const auto existingOnly : { false, true })
            {
                for (const auto operation : { 0, 1, 2 })
                {
                    Reset();
                    const auto resetFailure = wil::scope_exit([]() noexcept { loadResult = registerResult = S_OK; });
                    (failLoad ? loadResult : registerResult) = E_OUTOFMEMORY;
                    Require((operation == 0 ? Listen(existingOnly) : Publish(existingOnly, operation == 2)) == 1);
                    Require(loadCalls == 1 && registerCalls == (failLoad ? 0u : 1u));
                    Require(activationCalls == 0 && activeCalls == 0 && factoryCalls == 0);
                }
            }
        }
        Reset();
        Require(Listen(false) == 1);
        Require(activationCalls == 1 && activeCalls == 0 && factoryCalls == 0);

        for (const auto factoryRegistered : { false, true })
        {
            Reset();
            activationResult = REGDB_E_CLASSNOTREG;
            registered = factoryRegistered;
            Require(Listen(false) == 1);
            Require(activationCalls == 1 && activeCalls == 1 && factoryCalls == (factoryRegistered ? 1u : 0u));
        }

        Reset();
        Require(Listen(true) == 1);
        Require(activationCalls == 0 && activeCalls == 1 && factoryCalls == 1);

        Reset();
        registered = false;
        Require(Listen(true) == 1);
        Require(activationCalls == 0 && activeCalls == 1 && factoryCalls == 0);

        Reset();
        supportsFactory = false;
        Require(Listen(true) == 1);
        Require(activationCalls == 0 && activeCalls == 1 && factoryCalls == 0);

        for (const auto fromStdin : { false, true })
        {
            Reset();
            Require(Publish(false, fromStdin) == 1);
            Require(activationCalls == 1 && activeCalls == 0 && factoryCalls == 0);

            for (const auto factoryRegistered : { false, true })
            {
                Reset();
                activationResult = REGDB_E_CLASSNOTREG;
                registered = factoryRegistered;
                Require(Publish(false, fromStdin) == 1);
                Require(activationCalls == 1 && activeCalls == 1 && factoryCalls == (factoryRegistered ? 1u : 0u));
            }

            Reset();
            Require(Publish(true, fromStdin) == 1);
            Require(activationCalls == 0 && activeCalls == 1 && factoryCalls == 1);

            Reset();
            registered = false;
            Require(Publish(true, fromStdin) == 1);
            Require(activationCalls == 0 && activeCalls == 1 && factoryCalls == 0);

            Reset();
            supportsFactory = false;
            Require(Publish(true, fromStdin) == 1);
            Require(activationCalls == 0 && activeCalls == 1 && factoryCalls == 0);
        }

        for (const auto factoryRegistered : { false, true })
        {
            Reset();
            registered = factoryRegistered;
            Require(NativeProfileResume() != 0, "native resume must fail when no existing protocol instance can be created");
            Require(activationCalls == 0 && activeCalls == 1 && factoryCalls == (factoryRegistered ? 1u : 0u),
                    "native-profile-resume must never activate a replacement Terminal");
        }

        for (const auto capabilities : { R"(["create_agent_cli_tab","split_agent_cli_pane"])", "{}" })
        {
            Reset();
            ProfileServer server;
            server.capabilities = capabilities;
            queryServer = &server;
            const auto resetServer = wil::scope_exit([]() noexcept { queryServer = nullptr; });
            Require(NativeProfileResume() != 0, "native resume must reject unsupported or malformed capabilities");
            Require(activationCalls == 0 && activeCalls == 1 && factoryCalls == 1,
                    "native resume capability checks must use only the existing Terminal");
            Require(server.nativeInterfaceQueries == 0 && server.nativeResumeCalls == 0,
                    "native resume capability gate must run before native interface QI and the appended method");
        }

        {
            Reset();
            ProfileServer server;
            server.capabilities = R"(["create_native_profile_resume_tab","create_agent_cli_tab"])";
            queryServer = &server;
            const auto resetServer = wil::scope_exit([]() noexcept { queryServer = nullptr; });
            Require(NativeProfileResume(true) != 0, "WSL resume requires its own versioned server capability");
            Require(activationCalls == 0 && server.nativeInterfaceQueries == 0 && server.nativeResumeCalls == 0,
                    "WSL resume must reject an older server without activating Terminal or dispatching creation");
        }

        puts("Listener/publisher connection tests passed (no real COM server or agent).");
        return 0;
    }
    catch (const std::exception& error)
    {
        fprintf(stderr, "%s\n", error.what());
        return 1;
    }
}
