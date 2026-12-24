/*++
Copyright (c) Microsoft Corporation Licensed under the MIT license.

Class Name:
- WindowEmperor.h

Abstract:
- The WindowEmperor is our class for managing the single Terminal process
  with all our windows. It will be responsible for handling the commandline
  arguments. It will initially try to find another terminal process to
  communicate with. If it does, it'll hand off to the existing process.
- If it determines that it should create a window, it will set up a new thread
  for that window, and a message loop on the main thread for handling global
  state, such as hotkeys and the notification icon.

--*/

#pragma once

#include <mutex>
#include "../inc/WindowPersistence.h"

class AppHost;
struct TerminalProtocolComServer;

class WindowEmperor
{

public:
    enum UserMessages : UINT
    {
        WM_CLOSE_TERMINAL_WINDOW = WM_USER,
        WM_MESSAGE_BOX_CLOSED,
        WM_IDENTIFY_ALL_WINDOWS,
        WM_NOTIFY_FROM_NOTIFICATION_AREA,
        WM_GET_WINDOW_LIST,
        WM_KEPT_SESSIONS_CHANGED,
    };

    // Used by WM_GET_WINDOW_LIST.  Callers allocate a vector on their
    // stack and pass a pointer through LPARAM; the emperor fills it in
    // synchronously via SendMessage.
    struct WindowListEntry
    {
        uint64_t Id;
        std::wstring Name;
    };

    WindowEmperor();
    ~WindowEmperor();

    HWND GetMainWindow() const noexcept;
    AppHost* GetWindowById(uint64_t id) const noexcept;
    AppHost* GetWindowByName(std::wstring_view name) const noexcept;
    // CreateNewWindow is used for creating a new window from existing Content
    void CreateNewWindow(winrt::TerminalApp::WindowRequestedArgs args);
    void HandleCommandlineArgs(int nCmdShow);
    void FocusTabInAnyWindow(const winrt::TerminalApp::Tab& tab) const;
    // OpenWindow is used for opening a new window or summoning an existing window by name.
    void OpenWindow(const winrt::hstring& name);

    // Protocol server access
    const std::wstring& GetComClsid() const noexcept { return _comClsid; }
    std::vector<std::shared_ptr<::AppHost>> GetWindows() const;
    std::vector<winrt::TerminalApp::TerminalPage> GetProtocolPages() const;
    AppHost* GetMostRecentWindow() const noexcept { return _mostRecentWindow(); }
    void TrackPaneAgentSession(const winrt::hstring& eventJson);
    void UseStartupLayoutPreferenceForQuit(winrt::Microsoft::Terminal::Settings::Model::FirstWindowPreference preference) noexcept;

private:
    enum class ActivationIntent
    {
        Ordinary,
        ConsoleHandoff,
    };

    struct SummonWindowSelectionArgs
    {
        uint64_t WindowID = 0;
        std::wstring_view WindowName;
        bool OnCurrentDesktop = false;
        winrt::TerminalApp::SummonWindowBehavior SummonBehavior;
    };

    [[nodiscard]] static LRESULT __stdcall _wndProc(HWND window, UINT message, WPARAM wparam, LPARAM lparam) noexcept;

    AppHost* _mostRecentWindow() const noexcept;
    void CreateNewWindow(winrt::TerminalApp::WindowRequestedArgs args, ActivationIntent intent);
    void _createWindowMaybeRestoringWorkspace(uint64_t windowId, const winrt::hstring& windowName, winrt::TerminalApp::CommandlineArgs args, ActivationIntent intent = ActivationIntent::Ordinary);
    bool _summonWindow(const SummonWindowSelectionArgs& args) const;
    void _summonAllWindows() const;
    void _dispatchSpecialKey(const MSG& msg) const;
    void _dispatchCommandline(winrt::TerminalApp::CommandlineArgs args, ActivationIntent intent = ActivationIntent::Ordinary);
    void _dispatchCommandlineCommon(winrt::array_view<const winrt::hstring> args, wil::zwstring_view currentDirectory, wil::zwstring_view envString, uint32_t showWindowCommand);
    safe_void_coroutine _dispatchCommandlineCurrentDesktop(winrt::TerminalApp::CommandlineArgs args, ActivationIntent intent);
    LRESULT _messageHandler(HWND window, UINT message, WPARAM wParam, LPARAM lParam) noexcept;
    void _createMessageWindow(const wchar_t* className);
    void _postQuitMessageIfNeeded() const;
    safe_void_coroutine _showMessageBox(winrt::hstring message, bool error);
    void _notificationAreaMenuRequested(WPARAM wParam);
    void _notificationAreaMenuClicked(WPARAM wParam, LPARAM lParam);
    bool _restoreKeptGroup(const winrt::guid& groupId);
    void _createWindowForKeptGroups(std::vector<winrt::guid> groups);
    bool _restoreAllKeptGroups();
    void _setupKeptSessions();
    void _hotkeyPressed(long hotkeyIndex);
    void _registerHotKey(int index, const winrt::Microsoft::Terminal::Control::KeyChord& hotkey) noexcept;
    void _unregisterHotKey(int index) noexcept;
    void _setupGlobalHotkeys();
    bool _restorePersistedWindows(wil::zwstring_view currentDirectory, wil::zwstring_view envString, uint32_t showWindowCommand);
    bool _restoreDeferredPersistedLayouts(wil::zwstring_view currentDirectory, wil::zwstring_view envString, uint32_t showWindowCommand);
    void _setupSessionPersistence(bool enabled);
    void _persistState(const winrt::Microsoft::Terminal::Settings::Model::ApplicationState& state, std::optional<bool> persistLayout = std::nullopt) const;
    void _finalizeSessionPersistence() const;
    void _checkWindowsForNotificationIcon();
    void _setupAumid(const std::wstring& aumid);

    wil::unique_hwnd _window;
    std::optional<winrt::Microsoft::Terminal::Settings::Model::FirstWindowPreference> _startupLayoutPreferenceForQuit;
    winrt::TerminalApp::App _app{ nullptr };
    mutable std::mutex _windowsMutex;
    std::vector<std::shared_ptr<::AppHost>> _windows;
    Microsoft::Terminal::WindowPersistence::Snapshot _lastClosedWindow;

    // Protocol server for AI CLI integration
    std::wstring _comClsid; // Stringified CLSID for WT_COM_CLSID env var
    void _initializeProtocolServer();
    std::vector<winrt::Microsoft::Terminal::Settings::Model::GlobalSummonArgs> _hotkeys;
    NOTIFYICONDATA _notificationIcon{};
    UINT WM_TASKBARCREATED = 0;
    HMENU _currentWindowMenu = nullptr;
    static constexpr UINT _closeAllKeptTabsMenuId = 1;
    bool _notificationIconShown = false;
    winrt::TerminalApp::ContentManager _keptManager{ nullptr };
    mutable std::mutex _keptPagesMutex;
    std::vector<winrt::TerminalApp::TerminalPage> _keptPages;
    winrt::Windows::System::DispatcherQueue _keptDispatcher{ nullptr };
    winrt::TerminalApp::ContentManager::KeptSessionsChanged_revoker _keptChanged;
    winrt::TerminalApp::ContentManager::DetachedSessionEvent_revoker _keptEvents;
    std::unordered_map<HMENU, winrt::guid> _keptSessionMenus;
    bool _skipPersistence = false;
    bool _needsPersistenceCleanup = false;
    // COM-started sessions leave history untouched until an ordinary activation,
    // even when console handoff has already created windows.
    bool _deferPersistedLayoutRestore = false;
    bool _restoringPersistedLayouts = false;
    SafeDispatcherTimer _persistStateTimer;
    // Captured at startup so a deferred layout restore, which can be triggered
    // long after HandleCommandlineArgs() returned, still sees the environment
    // the process was launched with.
    std::wstring _startupCurrentDirectory;
    std::wstring _startupEnvironment;
    uint32_t _startupShowWindowCommand = SW_SHOWDEFAULT;
    std::optional<bool> _currentSystemThemeIsDark;
    int32_t _windowCount = 0;
    int32_t _messageBoxCount = 0;
    std::wstring _pendingAumidLnkPath;
    std::wstring _pendingAumid;

#if 0 // #ifdef NDEBUG
    static constexpr void _assertIsMainThread() noexcept
    {
    }
#else
    void _assertIsMainThread() const noexcept
    {
        WI_ASSERT_MSG(_mainThreadId == GetCurrentThreadId(), "This part of WindowEmperor must be accessed from the UI thread");
    }
    DWORD _mainThreadId = GetCurrentThreadId();
#endif
};
