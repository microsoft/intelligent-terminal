// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once
#include "SidebarTelemetry.h"

#include <ThrottledFunc.h>
#include <atomic>
#include <functional>
#include <unordered_map>
#include <unordered_set>
#include <winrt/Windows.UI.ViewManagement.h>

#include "TerminalPage.g.h"
#include "Tab.h"
#include "TabListViewModel.h"
#include "AppKeyBindings.h"
#include "AppCommandlineArgs.h"
#include "RenameWindowRequestedArgs.g.h"
#include "OpenWindowRequestedArgs.g.h"
#include "SummonWindowByIdRequestedArgs.g.h"
#include "RequestMoveContentArgs.g.h"
#include "LaunchPositionRequest.g.h"
#include "WindowListEntry.g.h"
#include "WindowListRequest.g.h"
#include "Toast.h"
#include "SharedWta.h"
#include "ProgramStatusPresentation.h"

#include "WindowsPackageManagerFactory.h"
#include "../inc/CustomModelProviderUtils.h"

#define DECLARE_ACTION_HANDLER(action) void _Handle##action(const IInspectable& sender, const Microsoft::Terminal::Settings::Model::ActionEventArgs& args);

namespace TerminalAppLocalTests
{
    class TabTests;
    class SettingsTests;
}

namespace Microsoft::Terminal::Core
{
    class ControlKeyStates;
}

namespace Microsoft::Terminal::WtaProcess
{
    struct CaptureResult;
}

namespace Json
{
    class Value;
}

namespace winrt::Microsoft::Terminal::Settings
{
    struct TerminalSettingsCreateResult;
}

namespace winrt::TerminalApp::implementation
{
    struct KeptWindowGeometry;
    struct TerminalSettingsCache;

    inline constexpr uint32_t DefaultRowsToScroll{ 3 };
    inline constexpr std::wstring_view TabletInputServiceKey{ L"TabletInputService" };

    enum StartupState : int
    {
        NotInitialized = 0,
        InStartup = 1,
        Initialized = 2
    };

    enum ScrollDirection : int
    {
        ScrollUp = 0,
        ScrollDown = 1
    };

    enum class ConfirmCloseDialogKind
    {
        Pane,
        Tab,
        MultiplePanes,
        MultipleTabs,
        Window,
        CloseAll
    };

    struct RenameWindowRequestedArgs : RenameWindowRequestedArgsT<RenameWindowRequestedArgs>
    {
        WINRT_PROPERTY(winrt::hstring, ProposedName);

    public:
        RenameWindowRequestedArgs(const winrt::hstring& name) :
            _ProposedName{ name } {};
    };

    struct OpenWindowRequestedArgs : OpenWindowRequestedArgsT<OpenWindowRequestedArgs>
    {
        WINRT_PROPERTY(winrt::hstring, Name);

    public:
        OpenWindowRequestedArgs(const winrt::hstring& name) :
            _Name{ name } {};
    };

    struct SummonWindowByIdRequestedArgs : SummonWindowByIdRequestedArgsT<SummonWindowByIdRequestedArgs>
    {
        WINRT_PROPERTY(uint64_t, WindowId);

    public:
        SummonWindowByIdRequestedArgs(uint64_t id) :
            _WindowId{ id } {};
    };

    struct RequestMoveContentArgs : RequestMoveContentArgsT<RequestMoveContentArgs>
    {
        WINRT_PROPERTY(winrt::hstring, Window);
        WINRT_PROPERTY(winrt::hstring, Content);
        WINRT_PROPERTY(uint32_t, TabIndex);
        WINRT_PROPERTY(uint64_t, TransferId, 0);
        WINRT_PROPERTY(Windows::Foundation::IReference<Windows::Foundation::Point>, WindowPosition);

    public:
        RequestMoveContentArgs(const winrt::hstring window, const winrt::hstring content, uint32_t tabIndex) :
            _Window{ window },
            _Content{ content },
            _TabIndex{ tabIndex } {};
    };

    struct LaunchPositionRequest : LaunchPositionRequestT<LaunchPositionRequest>
    {
        LaunchPositionRequest() = default;

        til::property<winrt::Microsoft::Terminal::Settings::Model::LaunchPosition> Position;
    };

    struct WindowListEntry : WindowListEntryT<WindowListEntry>
    {
        WindowListEntry() = default;

        til::property<uint64_t> Id;
        til::property<winrt::hstring> Name;
    };

    struct WindowListRequest : WindowListRequestT<WindowListRequest>
    {
        WindowListRequest() :
            _Entries{ winrt::single_threaded_vector<winrt::TerminalApp::WindowListEntry>() } {}

        winrt::Windows::Foundation::Collections::IVector<winrt::TerminalApp::WindowListEntry> Entries() const { return _Entries; }

    private:
        winrt::Windows::Foundation::Collections::IVector<winrt::TerminalApp::WindowListEntry> _Entries;
    };

    struct WinGetSearchParams
    {
        winrt::Microsoft::Management::Deployment::PackageMatchField Field;
        winrt::Microsoft::Management::Deployment::PackageFieldMatchOption MatchOption;
    };

    struct TerminalPage : TerminalPageT<TerminalPage>
    {
    public:
        TerminalPage(TerminalApp::WindowProperties properties, const TerminalApp::ContentManager& manager);
        ~TerminalPage();

        // This implements shobjidl's IInitializeWithWindow, but due to a XAML Compiler bug we cannot
        // put it in our inheritance graph. https://github.com/microsoft/microsoft-ui-xaml/issues/3331
        STDMETHODIMP Initialize(HWND hwnd);

        void SetSettings(Microsoft::Terminal::Settings::Model::CascadiaSettings settings, bool needRefreshUI);

        void Create();
        Windows::UI::Xaml::Automation::Peers::AutomationPeer OnCreateAutomationPeer();

        bool ShouldImmediatelyHandoffToElevated(const Microsoft::Terminal::Settings::Model::CascadiaSettings& settings) const;
        void HandoffToElevated(const Microsoft::Terminal::Settings::Model::CascadiaSettings& settings);

        hstring Title();

        void TitlebarClicked();
        void WindowVisibilityChanged(const bool showOrHide);

        float CalcSnappedDimension(const bool widthOrHeight, const float dimension) const;

        winrt::hstring ApplicationDisplayName();
        winrt::hstring ApplicationVersion();

        winrt::TerminalApp::CommandPalette LoadCommandPalette();
        SuggestionsControl LoadSuggestionsUI();

        safe_void_coroutine RequestQuit();
        safe_void_coroutine CloseWindow();
        winrt::Microsoft::Terminal::Settings::Model::WindowLayout GetWindowLayout();
        winrt::Microsoft::Terminal::Settings::Model::WindowLayout GetStartupRestoreLayout();
        void PersistState();
        std::vector<IPaneContent> Panes() const;

        void ToggleFocusMode();
        void ToggleFullscreen();
        void ToggleAlwaysOnTop();
        bool FocusMode() const;
        bool Fullscreen() const;
        bool AlwaysOnTop() const;
        bool ShowTabsFullscreen() const;
        void SetShowTabsFullscreen(bool newShowTabsFullscreen);
        void SetFullscreen(bool);
        void SetFocusMode(const bool inFocusMode);
        void Maximized(bool newMaximized);
        void RequestSetMaximized(bool newMaximized);

        void SetStartupActions(std::vector<Microsoft::Terminal::Settings::Model::ActionAndArgs> actions);
        void SetStartupSidebarCollapsed(std::optional<bool> collapsed) noexcept { _startupSidebarCollapsed = collapsed; }
        void SetStartupTransfer(uint64_t transferId) noexcept { _startupTransferId = transferId; }
        void ContentTransferReceiverReady();
        void SetStartupConnection(winrt::Microsoft::Terminal::TerminalConnection::ITerminalConnection connection);

        static std::vector<Microsoft::Terminal::Settings::Model::ActionAndArgs> ConvertExecuteCommandlineToActions(const Microsoft::Terminal::Settings::Model::ExecuteCommandlineArgs& args);

        winrt::TerminalApp::IDialogPresenter DialogPresenter() const;
        void DialogPresenter(winrt::TerminalApp::IDialogPresenter dialogPresenter);

        winrt::TerminalApp::TaskbarState TaskbarState() const;

        void ShowKeyboardServiceWarning() const;
        winrt::hstring KeyboardServiceDisabledText();

        void IdentifyWindow();
        void ActionSaved(winrt::hstring input, winrt::hstring name, winrt::hstring keyChord);
        void ActionSaveFailed(winrt::hstring message);
        void ShowTerminalWorkingDirectory();

        safe_void_coroutine ProcessStartupActions(std::vector<Microsoft::Terminal::Settings::Model::ActionAndArgs> actions,
                                                  const winrt::hstring cwd = winrt::hstring{},
                                                  const winrt::hstring env = winrt::hstring{},
                                                  bool forceFirstActionSynchronous = false);
        safe_void_coroutine CreateTabFromConnection(winrt::Microsoft::Terminal::TerminalConnection::ITerminalConnection connection);

        TerminalApp::WindowProperties WindowProperties() const noexcept { return _WindowProperties; };

        bool CanDragDrop() const noexcept;
        bool IsRunningElevated() const noexcept;

        void OpenSettingsUI();
        void WindowActivated(const bool activated);
        bool FocusTab(const winrt::TerminalApp::Tab& tab);

        bool OnDirectKeyEvent(const uint32_t vkey, const uint8_t scanCode, const bool down);

        bool AttachContent(Windows::Foundation::Collections::IVector<Microsoft::Terminal::Settings::Model::ActionAndArgs> args, uint32_t tabIndex, uint64_t transferId = 0);
        void SendContentToOther(winrt::TerminalApp::RequestReceiveContentArgs args);

        uint32_t NumberOfTabs() const;
        bool CanKeepTabRunning(const winrt::guid& tabId);
        bool IsTabKeepRunning(const winrt::guid& tabId);
        void SetTabKeepRunning(const winrt::guid& tabId, bool enabled);
        bool RestoreKeptGroup(const winrt::guid& groupId);
        void ShutdownPanes();
        void SetStartupKeptGroups(std::vector<winrt::guid> groups) noexcept { _startupKeptGroups = std::move(groups); }

        // Terminal Protocol Bridge Methods
        uint32_t TabCount() const;
        Windows::Foundation::IReference<uint32_t> FocusedTabIndex() const;
        Windows::Foundation::IAsyncOperation<Microsoft::Terminal::Protocol::PaneInfo> GetProtocolActivePane();
        Windows::Foundation::IAsyncOperation<Windows::Foundation::Collections::IVector<Microsoft::Terminal::Protocol::ProfileInfo>> GetProtocolProfiles();
        Windows::Foundation::IAsyncOperation<Windows::Foundation::Collections::IVector<Microsoft::Terminal::Protocol::TabInfo>> GetProtocolTabs();
        Windows::Foundation::IAsyncOperation<Windows::Foundation::Collections::IVector<Microsoft::Terminal::Protocol::PaneInfo>> GetProtocolPanes(uint32_t tabIdFilter);
        Windows::Foundation::IAsyncOperation<Microsoft::Terminal::Protocol::PaneOutput> ReadProtocolPaneOutput(winrt::guid sessionId, hstring source, int32_t maxLines);
        Windows::Foundation::IAsyncOperation<Microsoft::Terminal::Protocol::PaneContext> GetProtocolPaneContext(winrt::guid sourceSessionId, bool hasExplicitSource, int32_t maxLines, int32_t maxCharacters);
        Windows::Foundation::IAsyncOperation<bool> GetProtocolPaneIsBackground(winrt::guid paneSessionId);
        Windows::Foundation::IAsyncOperation<Microsoft::Terminal::Protocol::ProcessStatus> GetProtocolProcessStatus(winrt::guid sessionId);
        Windows::Foundation::IAsyncOperation<Microsoft::Terminal::Protocol::SessionVariable> GetProtocolSessionVariable(winrt::guid sessionId, hstring name);
        Windows::Foundation::IAsyncOperation<bool> SetProtocolSessionVariable(winrt::guid sessionId, hstring name, hstring value);
        Windows::Foundation::IAsyncOperation<Microsoft::Terminal::Protocol::TabCreationResult> CreateProtocolTab(Microsoft::Terminal::Settings::Model::NewTerminalArgs args, bool background);
        Windows::Foundation::IAsyncOperation<Microsoft::Terminal::Protocol::TabCreationResult> SplitProtocolPane(winrt::guid sessionId, Microsoft::Terminal::Settings::Model::SplitDirection direction, float size, Microsoft::Terminal::Settings::Model::NewTerminalArgs args, bool background);
        Windows::Foundation::IAsyncOperation<bool> CloseProtocolPane(winrt::guid sessionId);
        Windows::Foundation::IAsyncOperation<bool> SendProtocolInput(winrt::guid sessionId, hstring text);
        Windows::Foundation::IAsyncOperation<bool> FocusProtocolPane(winrt::guid sessionId);
        void OnAutofixStateChanged(hstring eventJson);
        void OnAgentStatusChanged(hstring eventJson);
        void OnAgentAvailabilityChanged(hstring eventJson);
        void OnAgentSwitchRequested(hstring eventJson);
        void OnCloseAgentPaneRequested(hstring eventJson);
        void OnDefaultPasteRequested(hstring eventJson);
        void OnAgentContextMenuRequested(hstring eventJson);
        void OnAgentStateChanged(hstring eventJson);
        void OnResumeInNewAgentTabRequested(hstring eventJson);
        Windows::Foundation::IAsyncOperation<hstring> CreateNativeProfileResumeTab(hstring eventJson);
        void _OnResumeInNewAgentTabRequested(hstring eventJson, Json::Value* creationReceipt);
        void OnPaneAgentSessionChanged(hstring eventJson);
        void OnVerifiedNativeHook(hstring eventJson, winrt::guid paneId, uint64_t rootProcessHandle);
        void OnAgentChipTargetChanged(hstring eventJson);
        void OnRestartAgentStackRequested(hstring eventJson);
        void OnAgentSessionsRetired(hstring eventJson);
        void OnSessionRegistryChanged(hstring eventJson);

        til::property_changed_event PropertyChanged;

        // -------------------------------- WinRT Events ---------------------------------
        til::typed_event<IInspectable, winrt::hstring> ProtocolVtSequenceReceived;
        til::typed_event<IInspectable, IInspectable> TitleChanged;
        til::typed_event<IInspectable, IInspectable> CloseWindowRequested;
        til::typed_event<IInspectable, winrt::Windows::UI::Xaml::UIElement> SetTitleBarContent;
        til::typed_event<IInspectable, IInspectable> FocusModeChanged;
        til::typed_event<IInspectable, IInspectable> FullscreenChanged;
        til::typed_event<IInspectable, IInspectable> ChangeMaximizeRequested;
        til::typed_event<IInspectable, IInspectable> AlwaysOnTopChanged;
        til::typed_event<IInspectable, IInspectable> RaiseVisualBell;
        til::typed_event<IInspectable, IInspectable> SetTaskbarProgress;
        til::typed_event<IInspectable, IInspectable> Initialized;
        til::typed_event<IInspectable, IInspectable> IdentifyWindowsRequested;
        til::typed_event<IInspectable, winrt::TerminalApp::RenameWindowRequestedArgs> RenameWindowRequested;
        til::typed_event<IInspectable, IInspectable> SummonWindowRequested;
        til::typed_event<IInspectable, winrt::TerminalApp::SummonWindowByIdRequestedArgs> SummonWindowByIdRequested;
        til::typed_event<IInspectable, winrt::TerminalApp::Tab> FocusTabRequested;
        til::typed_event<IInspectable, winrt::Microsoft::Terminal::Control::WindowSizeChangedEventArgs> WindowSizeChanged;

        til::typed_event<IInspectable, IInspectable> OpenSystemMenu;
        til::typed_event<IInspectable, IInspectable> QuitRequested;
        til::typed_event<IInspectable, winrt::Microsoft::Terminal::Control::ShowWindowArgs> ShowWindowChanged;
        til::typed_event<Windows::Foundation::IInspectable, Windows::Foundation::Collections::IVectorView<winrt::Microsoft::Terminal::Settings::Model::SettingsLoadWarnings>> ShowLoadWarningsDialog;

        til::typed_event<Windows::Foundation::IInspectable, winrt::TerminalApp::RequestMoveContentArgs> RequestMoveContent;
        til::typed_event<Windows::Foundation::IInspectable, winrt::TerminalApp::RequestReceiveContentArgs> RequestReceiveContent;

        til::typed_event<IInspectable, winrt::TerminalApp::LaunchPositionRequest> RequestLaunchPosition;
        til::typed_event<IInspectable, winrt::TerminalApp::WindowListRequest> RequestWindowList;
        til::typed_event<IInspectable, winrt::TerminalApp::OpenWindowRequestedArgs> RequestOpenWindow;
        til::typed_event<IInspectable, winrt::TerminalApp::WindowRequestedArgs> RequestNewWindow;

        WINRT_OBSERVABLE_PROPERTY(winrt::Windows::UI::Xaml::Media::Brush, TitlebarBrush, PropertyChanged.raise, nullptr);
        WINRT_OBSERVABLE_PROPERTY(winrt::Windows::UI::Xaml::Media::Brush, FrameBrush, PropertyChanged.raise, nullptr);

        WINRT_OBSERVABLE_PROPERTY(winrt::hstring, SavedActionName, PropertyChanged.raise, L"");
        WINRT_OBSERVABLE_PROPERTY(winrt::hstring, SavedActionKeyChord, PropertyChanged.raise, L"");
        WINRT_OBSERVABLE_PROPERTY(winrt::hstring, SavedActionCommandLine, PropertyChanged.raise, L"");

    private:
        friend struct TerminalPageT<TerminalPage>; // for Xaml to bind events
        std::optional<HWND> _hostingHwnd;

        // If you add controls here, but forget to null them either here or in
        // the ctor, you're going to have a bad time. It'll mysteriously fail to
        // activate the app.
        // ALSO: If you add any UIElements as roots here, make sure they're
        // updated in App::_ApplyTheme. The roots currently is _tabRow
        // (which is a root when the tabs are in the titlebar.)
        Microsoft::UI::Xaml::Controls::TabView _tabView{ nullptr };
        TerminalApp::TabRowControl _tabRow{ nullptr };
        // Spec A §4.1: the alternate strip used when tabLayout == vertical.
        // Populated with real TabViewItems via the routed _tabItems() helper.
        TerminalApp::TabStrip _tabStrip{ nullptr };
        bool _isVerticalLayout{ false };
        bool _isRightToLeft{ false };
        bool _changingTabLayout{ false };
        bool _hasTitlebarHost{ false };
        bool _verticalTitlebarKeyHandlerInstalled{ false };
        uint64_t _tabLayoutGeneration{ 0 };
        std::optional<winrt::Microsoft::Terminal::Settings::Model::TabLayout> _pendingTabLayout;
        std::optional<winrt::Microsoft::Terminal::Settings::Model::TabLayout> _tabLayoutTransitionTarget;
        Windows::Foundation::IInspectable _tabLayoutTransitionSelectedItem{ nullptr };
        bool _tabLayoutTransitionPreviousVertical{ false };
        bool _isVerticalRailVisible{ true };
        bool _isVerticalRailCollapsed{ false };
        std::optional<bool> _startupSidebarCollapsed;
        Windows::UI::Xaml::Controls::Button _sidebarPaneFocusStop{ nullptr };
        winrt::weak_ref<Microsoft::Terminal::Control::TermControl> _sidebarPaneFocusShell;
        TerminalApp::TabStripFilterMode _tabFilterMode{ TerminalApp::TabStripFilterMode::AllTabs };
        bool _tabSearchActive{ false };
        winrt::hstring _tabSearchQuery;
        bool _pendingTabProjectionRefresh{ false };
        uint32_t _sidebarUpdateBatchDepth{ 0 };
        bool _pendingSidebarUpdates{ false };
        bool _flushingSidebarUpdates{ false };
        bool _sidebarUpdateFlushQueued{ false };
        bool _deferSidebarHistoryCurrentSessionRefresh{ false };
        bool _mutatingTabCollections{ false };
        bool _suppressTabFocusRequests{ false };
        uint64_t _historyRequestGeneration{ 0 };
        uint64_t _historyActivationSerial{ 0 };
        std::unordered_map<std::wstring, winrt::hstring> _historyUnresolvedActivations;
        std::unordered_map<winrt::hstring, int64_t> _historyActivationAges;
        std::unordered_map<winrt::hstring, std::pair<std::string, int64_t>> _pendingSidebarResumeTelemetry;
        bool _preserveSidebarHistory{ false };
        Windows::UI::Xaml::DispatcherTimer _historyRefreshTimer{ nullptr };
        Windows::UI::Xaml::DispatcherTimer _historyMasterRecoveryTimer{ nullptr };
        bool _historyRefreshInFlight{ false };
        bool _historyRefreshPending{ false };
        std::shared_ptr<std::atomic<bool>> _historyRefreshCancellation;
        std::chrono::seconds _historyRetryDelay{ 0 };
        std::chrono::steady_clock::time_point _historyNextRefresh{};
        std::optional<std::chrono::steady_clock::time_point> _historyMasterUnavailableSince;
        bool _tabDragReorderAuthorized{ false };
        Windows::Foundation::IInspectable _tabDragSelectedItem{ nullptr };
        winrt::weak_ref<Tab> _pendingPinTab;
        bool _pendingPinValue{ false };
        // Spec A §5.2: hand-rolled splitter for resizing the vertical rail.
        // Lives in the content column and straddles the rail boundary.
        Windows::UI::Xaml::Controls::Border _verticalRailSplitter{ nullptr };
        Windows::UI::Core::CoreCursor _railSplitterPriorCursor{ nullptr };
        bool _railSplitterCursorSaved{ false };
        Windows::UI::Xaml::Input::Pointer _railSplitterPointer{ nullptr };

        // In-window only. Capture on the page so a recycled sidebar row is
        // never responsible for the lifetime or identity of a drag.
        struct PaneGesture
        {
            Windows::UI::Xaml::Input::Pointer pointer{ nullptr };
            Windows::Foundation::Point origin{};
            weak_ref<Tab> owner;
            std::weak_ptr<Pane> source;
            uint32_t contentId{};
            winrt::guid session{};
            bool dragging{};
            weak_ref<Tab> hoveredTab;
            std::weak_ptr<Pane> hovered;
            uint32_t hoveredContentId{};
            winrt::guid hoveredSession{};
            Windows::Foundation::Rect hoveredBounds{};
            bool tabHeader{};
            bool accepted{};
            Windows::UI::Xaml::UIElement::PointerMoved_revoker moved;
            Windows::UI::Xaml::UIElement::PointerReleased_revoker released;
            Windows::UI::Xaml::UIElement::PointerCanceled_revoker canceled;
            Windows::UI::Xaml::UIElement::PointerCaptureLost_revoker lost;
            Windows::UI::Xaml::UIElement::PreviewKeyDown_revoker keyDown;
        };
        struct PaneDropSite
        {
            winrt::com_ptr<Tab> owner;
            std::shared_ptr<Pane> anchor;
            Windows::Foundation::Rect bounds{};
            bool tabHeader{};
        };
        std::optional<PaneGesture> _paneGesture;
        void _SetupPaneDrag();
        void _BeginPaneDrag(const winrt::com_ptr<Tab>& tab, uint32_t id, const Windows::UI::Xaml::Input::PointerRoutedEventArgs& args);
        void _TrackPaneDrag(const IInspectable& sender, const Windows::UI::Xaml::Input::PointerRoutedEventArgs& args);
        void _EndPaneDrag(const IInspectable& sender, const Windows::UI::Xaml::Input::PointerRoutedEventArgs& args);
        void _TrackPaneDragAt(Windows::Foundation::Point position);
        void _FinishPaneDragAt(Windows::Foundation::Point position);
        void _CancelPaneDrag(bool releaseCapture = true);
        PaneDropSite _PaneDropAt(Windows::Foundation::Point position);
        std::optional<Microsoft::Terminal::Settings::Model::SplitDirection> _PlanPaneDrop(
            const winrt::com_ptr<Tab>& sourceTab, const std::shared_ptr<Pane>& source, const PaneDropSite& target) const;
        bool _CommitPaneDrop(const winrt::com_ptr<Tab>& sourceTab, const std::shared_ptr<Pane>& source, const PaneDropSite& target);
        double _verticalRailWidth{ 220.0 };
        double _railSplitterStartWidth{ 0.0 };
        Windows::Foundation::Point _railSplitterStartPointer{};
        Windows::UI::Xaml::Controls::Grid _tabContent{ nullptr };
        Microsoft::UI::Xaml::Controls::SplitButton _newTabButton{ nullptr };
        Microsoft::UI::Xaml::Controls::SplitButton _horizontalNewTabButton{ nullptr };
        Microsoft::UI::Xaml::Controls::SplitButton _verticalNewTabButton{ nullptr };
        Windows::UI::Xaml::Controls::MenuFlyout _workspaceFlyout{ nullptr };
        Windows::UI::Xaml::Controls::Button _workspaceDropdown{ nullptr };
        winrt::TerminalApp::ColorPickupFlyout _tabColorPicker{ nullptr };

        Microsoft::Terminal::Settings::Model::CascadiaSettings _settings{ nullptr };

        Windows::Foundation::Collections::IObservableVector<TerminalApp::Tab> _tabs;
        Windows::Foundation::Collections::IObservableVector<TerminalApp::Tab> _mruTabs;
        static winrt::com_ptr<Tab> _GetTabImpl(const TerminalApp::Tab& tab);

        void _UpdateTabIndices();
        uint32_t _PinnedTabCount() const;
        void _RequestPinTab(const winrt::com_ptr<Tab>& tab, bool pinned);
        void _ApplyPendingPinRequest();
        void _SetTabPinned(const winrt::com_ptr<Tab>& tab, bool pinned);
        void _UnpinAllTabs();
        void _MoveTabToIndex(uint32_t from, uint32_t to, bool selectMoved);

        TerminalApp::Tab _settingsTab{ nullptr };
        winrt::Microsoft::Terminal::Settings::Editor::MainPage _settingsMainPage{ nullptr };

        bool _isInFocusMode{ false };
        bool _isFullscreen{ false };
        bool _isMaximized{ false };
        bool _isAlwaysOnTop{ false };

        bool _showTabsFullscreen{ false };

        std::optional<uint32_t> _loadFromPersistedLayoutIdx{};

        bool _rearranging{ false };
        std::optional<int> _rearrangeFrom{};
        std::optional<int> _rearrangeTo{};
        bool _removing{ false };

        bool _activated{ false };
        bool _visible{ true };

        std::vector<std::vector<Microsoft::Terminal::Settings::Model::ActionAndArgs>> _previouslyClosedPanesAndTabs{};

        uint32_t _systemRowsToScroll{ DefaultRowsToScroll };

        // use a weak reference to prevent circular dependency with AppLogic
        winrt::weak_ref<winrt::TerminalApp::IDialogPresenter> _dialogPresenter;

        winrt::com_ptr<AppKeyBindings> _bindings{ winrt::make_self<implementation::AppKeyBindings>() };
        winrt::com_ptr<ShortcutActionDispatch> _actionDispatch{ winrt::make_self<implementation::ShortcutActionDispatch>() };

        winrt::Windows::UI::Xaml::Controls::Grid::LayoutUpdated_revoker _layoutUpdatedRevoker;
        winrt::Windows::UI::ViewManagement::AccessibilitySettings::HighContrastChanged_revoker _highContrastChangedRevoker;
        StartupState _startupState{ StartupState::NotInitialized };
        uint64_t _startupTransferId{ 0 };
        bool _transferReceiverReady{ false };
        void _TryCompleteStartupTransfer();

        std::vector<Microsoft::Terminal::Settings::Model::ActionAndArgs> _startupActions;
        winrt::Microsoft::Terminal::TerminalConnection::ITerminalConnection _startupConnection{ nullptr };

        std::shared_ptr<Toast> _windowIdToast{ nullptr };
        std::shared_ptr<Toast> _actionSavedToast{ nullptr };
        std::shared_ptr<Toast> _actionSaveFailedToast{ nullptr };
        std::shared_ptr<Toast> _windowCwdToast{ nullptr };

        // ── Per-tab agent pane + window-level bottom bar ────────────────
        // Each tab independently owns (or doesn't own) one agent pane,
        // which lives as an AgentPaneContent leaf in that tab's pane tree.
        // The bottom bar lives at the window level (TerminalPage.xaml)
        // but reflects the active tab's agent-pane state, so its display
        // toggles each time the user switches tabs.
        //
        // The bottom-bar click handlers (`_AgentToggleButtonOnClick`,
        // `_SessionToggleButtonOnClick`, `_DiagnosticsButtonOnClick`)
        // target the *active* tab's AgentPaneContent (or open one if
        // it doesn't exist yet).
        void _AgentToggleButtonOnClick(const winrt::Windows::Foundation::IInspectable& sender,
                                       const winrt::Windows::UI::Xaml::RoutedEventArgs& eventArgs);
        void _SessionToggleButtonOnClick(const winrt::Windows::Foundation::IInspectable& sender,
                                         const winrt::Windows::UI::Xaml::RoutedEventArgs& eventArgs);
        void _DiagnosticsButtonOnClick(const winrt::Windows::Foundation::IInspectable& sender,
                                       const winrt::Windows::UI::Xaml::RoutedEventArgs& eventArgs);
        // Recomputes the bottom bar's visibility / toggle-lit / diagnostics
        // affordance from the active tab's AgentPaneContent (or absence
        // thereof). Called on tab switch and whenever an AgentPaneContent
        // raises `StateChanged` for the active tab.
        void _UpdateBottomBarState();
        void _UpdateDiagnostics(const winrt::com_ptr<Tab>& tab, const winrt::TerminalApp::AgentPaneContent& agent, bool inBar);
        void _DismissAutofixHint(const winrt::Windows::Foundation::IInspectable& sender,
                                 const winrt::Windows::UI::Xaml::RoutedEventArgs& args);
        // Refresh ONLY the bottom-bar visibility (show on terminal/agent
        // tabs, collapse on Settings/etc.). Safe to call synchronously
        // on tab switch because the decision depends solely on the
        // focused tab's content type and not on any wta-projected
        // agent state. `_UpdateBottomBarState` calls this first and
        // then refreshes the agent-state-dependent UI (toggle
        // highlights, diagnostics).
        void _UpdateBottomBarVisibility();
        // Subscribe to an AgentPaneContent's StateChanged event so the
        // window-level bottom bar refreshes when its state mutates.
        // Wired once per AgentPaneContent creation.
        void _WireAgentPaneEvents(const winrt::TerminalApp::AgentPaneContent& content,
                                  const winrt::com_ptr<Tab>& ownerTab);

        // Hot-reload of agent/model settings. Native models update live,
        // built-in binding changes reconnect helpers, and trust/execution
        // boundary changes recreate the affected pane.
        struct AgentSettingsSnapshot
        {
            std::wstring acpAgent;
            std::wstring acpCustomCommand;
            std::wstring acpModel;
            std::optional<::Microsoft::Terminal::CustomModels::LaunchConfiguration> customModelLaunch;
            std::vector<std::pair<winrt::guid, std::wstring>> profileBackends;
            bool agentSessionManagementEnabled{ true };
            std::vector<std::wstring> allowedAgentIds;
            bool customAgentsAllowed{ true };
        };
        AgentSettingsSnapshot _lastAgentSettings{};
        bool _agentSettingsSnapshotInitialized{ false };
        enum class AgentSettingsChangeKind
        {
            None,
            ModelHotUpdate,
            AgentRebind,
            RecreatePane,
        };
        enum class AgentHooksReconciliationScope
        {
            None,
            Startup,
            All,
            SelectedAgent,
        };
        struct AgentPaneSettingsBindingRequest
        {
            bool hasAgentOverride{ false };
            std::wstring agentIdOverride;
            std::wstring agentModelOverride;
            std::wstring agentCustomCommandOverride;
            std::wstring agentSourceOverride;
            std::wstring agentWslDistroOverride;
            std::wstring profileBackend;
            std::wstring profileActiveShell;
            std::wstring globalAgentId;
            std::wstring globalModel;
            std::wstring globalAgentCliPath;
            std::wstring detectedGlobalAgentId;
            std::wstring customModelSelection;
        };
        struct AgentPaneSettingsBinding
        {
            std::wstring agentId;
            std::wstring agentSource;
            std::wstring agentWslDistro;
            std::wstring acpModel;
            std::wstring customModelSelection;
            bool followsGlobalAgent{ false };
            bool followsGlobalAcpModel{ false };
            bool launchable{ false };
            bool supportsGlobalHostByok{ false };
        };
        struct AgentPaneRecreationOptions
        {
            bool autoStash;
            bool focusPane;
        };
        std::string _settingsReloadRequestId;
        std::optional<std::string> _pendingAgentSettingsRequestId;
        uint64_t _agentRebindGeneration{ 0 };
        static std::string _AgentSettingsRequestIdentity(const AgentSettingsSnapshot& snapshot);
        // Hot-updatable non-binding agent config. When any of these change we
        // push a single consolidated `agent_config_changed` event to the
        // running wta-helper(s) so they update in place. ACP model binding
        // changes are reconciled separately so unready helpers can be
        // recreated before the settings snapshot advances. This remains the
        // unified dispatch point for the autofix gate, delegate agent/model,
        // credential-free model catalogs, and YOLO default/policy.
        // `delegateAgent` holds the resolved effective value (custom-command
        // ids already expanded).
        struct AgentRuntimeConfigSnapshot
        {
            std::wstring delegateAgent;
            std::wstring delegateAgentId;
            std::wstring delegateModel;
            std::wstring customModelSelection;
            std::vector<::Microsoft::Terminal::CustomModels::CatalogEntry> customModels;
            bool autofixEnabled{ false };
            std::wstring defaultAgentId;
            bool yoloEnabled{ false };
            bool yoloPolicyBlocked{ false };
            std::string autofixPolicyState{ "unknown" };
            bool sessionsInSidebar{ false };
            bool renderAgentMarkdown{ true };
            bool sidebarSessionAutoDiscoveryEnabled{ false };
        };
        AgentRuntimeConfigSnapshot _lastAgentRuntimeConfig{};
        bool _agentRuntimeConfigInitialized{ false };
        // Snapshot of EffectiveAutoErrorDetectionEnabled at last
        // SetSettings call. Drives the silent shell-integration reconcile
        // (Install when ON, Uninstall when OFF) on first-load and on
        // every change — handles both Settings-UI toggle-off (which
        // previously left our $PROFILE block behind) and roaming
        // settings.json arriving on a fresh machine (which previously
        // never ran the install).
        bool _lastAutoErrorDetectionEnabled{ false };
        bool _lastAutoErrorDetectionHasExplicit{ false };
        bool _autoErrorDetectionSnapshotInitialized{ false };
        // Cross-thread "latest desired state" for the shell-integration
        // reconcile. SetSettings (UI thread) stores the current value
        // *before* spawning the fire-and-forget reconcile; the coroutine
        // reads this inside the serialization mutex so the last lock
        // acquirer always observes the most recent setting. Together
        // with idempotent Install/Uninstall this guarantees the on-disk
        // state matches the latest setting even when reconciles arrive
        // back-to-back (e.g. file-watcher reload storms).
        std::atomic<bool> _shellIntegrationDesiredEnabled{ false };
        std::mutex _shellIntegrationReconcileMutex;
        bool _agentLifecycleOperationInProgress{ false };
        details::CoalescedRequest _pendingAgentStackRestart;
        struct _PendingAgentRetirement
        {
            std::function<void(std::string_view)> continuation;
            std::string reason;
        };
        std::unordered_map<std::string, _PendingAgentRetirement> _pendingAgentRetirements;
        details::TabRetirementTracker _agentTabRetirements;
        // Set when a settings change needs reconciliation but the active
        // tab can't host an agent pane (e.g. the Settings tab itself).
        // _FlushPendingAgentSettingsReconciliation runs it from
        // _OnTabSelectionChanged once a terminal tab is active.
        bool _pendingAgentSettingsReconciliation{ false };

        // Depth of in-flight `ProcessStartupActions` replays. A restored agent
        // pane arrives as one of those actions, so a tab created during a
        // replay must not also pre-warm a blank one — it would race the
        // restore and leave the tab with two. `_PrewarmAgentPanesAfterStartup`
        // picks up whatever the replay did not provide.
        //
        // A counter rather than a flag: `ExecuteCommandline` can hand a second
        // batch to this window while the startup batch is still suspended
        // between actions, and a flag would let that inner batch clear the
        // suppression out from under the outer one.
        uint32_t _startupActionReplayDepth{ 0 };
        bool _startupStructureSettleQueued{ false };
        // Tabs that skipped their own pre-warm because a replay was in flight.
        // Drained when the outermost replay finishes. Recording the tabs —
        // rather than re-scanning every tab in the window — is what keeps an
        // unrelated `wt` handoff from resurrecting an agent pane the user
        // deliberately closed.
        std::vector<winrt::weak_ref<Tab>> _tabsAwaitingPrewarm;
        AgentSettingsSnapshot _CaptureAgentSettingsSnapshot() const;
        static AgentSettingsChangeKind _ClassifyAgentSettingsChange(
            const AgentSettingsSnapshot& previous,
            const AgentSettingsSnapshot& current);
        static AgentHooksReconciliationScope _ClassifyAgentHooksReconciliation(
            const AgentSettingsSnapshot& previous,
            const AgentSettingsSnapshot& current);
        winrt::fire_and_forget _ReconcileAgentHooksAsync(
            AgentHooksReconciliationScope scope,
            std::wstring agentId);
        static bool _ShouldDeferAgentSettingsChange(
            AgentSettingsChangeKind changeKind,
            bool canHostPane,
            bool masterConfigurationChanged) noexcept;
        static bool _CanRebindAgentPane(
            winrt::Microsoft::Terminal::TerminalConnection::ConnectionState connectionState,
            bool helperEventReady) noexcept;
        static bool _CanSwitchAgentInPlace(
            const AgentPaneSettingsBinding& current,
            const AgentPaneSettingsBinding& target,
            winrt::Microsoft::Terminal::TerminalConnection::ConnectionState connectionState,
            bool helperEventReady) noexcept;
        static bool _CanRetainAgentPaneForMasterRestart(
            winrt::Microsoft::Terminal::TerminalConnection::ConnectionState connectionState) noexcept;
        static bool _ResolveHotAutomaticYoloForAgentBinding(
            const AgentRuntimeConfigSnapshot& previous,
            const AgentRuntimeConfigSnapshot& current,
            const AgentPaneSettingsBinding& binding,
            std::wstring_view actualCurrentAgentId) noexcept;
        static AgentPaneRecreationOptions _GetAgentPaneRecreationOptions(
            bool wasStashed,
            bool isActiveTab) noexcept;
        static bool _FollowsGlobalAcpModel(
            bool hasAgentOverride,
            bool hasProfileBackend,
            std::wstring_view agentId,
            std::wstring_view agentSource,
            std::wstring_view modelOverride,
            std::wstring_view globalAgentId) noexcept;
        static AgentPaneSettingsBinding _ResolveAgentPaneSettingsBinding(
            const AgentPaneSettingsBindingRequest& request);
        AgentPaneSettingsBinding _ResolveAgentPaneSettingsBindingForTab(
            const winrt::com_ptr<Tab>& tab,
            bool forSettingsUpdate = false);
        static bool _IsSameAgentPaneBackend(
            const AgentPaneSettingsBinding& current,
            const AgentPaneSettingsBinding& target) noexcept;
        static bool _IsAgentPaneSettingsRebindAffected(
            const AgentPaneSettingsBinding& binding,
            bool globalAgentChanged,
            bool cloudModelChanged,
            bool customModelLaunchChanged) noexcept;
        static bool _IsAgentPaneModelHotUpdateTarget(
            const std::optional<AgentPaneSettingsBinding>& binding,
            std::optional<winrt::Microsoft::Terminal::TerminalConnection::ConnectionState> connectionState,
            bool helperEventReady,
            bool agentConnected) noexcept;
        static bool _ShouldRecreateAgentPaneForModelHotUpdate(
            const std::optional<AgentPaneSettingsBinding>& binding,
            std::optional<winrt::Microsoft::Terminal::TerminalConnection::ConnectionState> connectionState,
            bool helperEventReady,
            bool agentConnected) noexcept;
        static Json::Value _BuildAgentPaneSettingsRebindPayload(
            const AgentPaneSettingsBinding& binding);
        static Json::Value _BuildAgentPaneModelHotUpdatePayload(
            const AgentPaneSettingsBinding& binding,
            std::wstring_view tabId,
            std::wstring_view windowId);
        void _RaiseAgentPaneRebindRequest(
            const winrt::com_ptr<Tab>& tab,
            const AgentPaneSettingsBinding& binding,
            std::string_view operationId,
            uint64_t generation);
        static bool _AgentSettingsChanged(const AgentSettingsSnapshot& a, const AgentSettingsSnapshot& b);
        AgentRuntimeConfigSnapshot _CaptureAgentRuntimeConfig() const;
        static Json::Value _BuildAgentReadyRuntimeConfigPayload(
            std::string_view tabId,
            std::string_view windowId,
            const AgentRuntimeConfigSnapshot& config);
        // Diffs the hot-updatable runtime config against the last snapshot
        // and, on change, emits one `agent_config_changed` event carrying
        // only the changed fields. No agent-pane teardown.
        void _EmitAgentRuntimeConfigIfChanged();
        // Serialize and raise a `{type:"event", method, params}` envelope on
        // ProtocolVtSequenceReceived. Single source of the wta protocol-event
        // wire shape — callers just supply the method name and a params object.
        bool _RaiseProtocolEvent(std::string_view method, const Json::Value& params);
        // Raises one `connection_state` protocol event. Terminal end states
        // (`closed` / `failed`) must go through `_TryRaiseTerminalEndStateEvent`
        // so only the first producer emits.
        void _RaiseConnectionStateEvent(std::string_view paneId,
                                        std::string_view state,
                                        std::string_view tabId = {},
                                        std::optional<bool> processStarted = std::nullopt);
        // Terminal end states are deduplicated per TermControl lifetime. When
        // `_SetupControl` wires a new control that reuses the same SessionId,
        // it clears any stale tombstone before subscribing that control's
        // events.
        bool _TryRaiseTerminalEndStateEvent(std::string_view paneId,
                                            std::string_view state,
                                            std::string_view tabId = {},
                                            std::optional<bool> processStarted = std::nullopt);
        void _BeginAgentSessionRetirement(bool scopeAll,
                                          std::vector<winrt::hstring> tabIds,
                                          std::string reason,
                                          std::string requestId,
                                          std::function<void(std::string_view)> continuation);
        safe_void_coroutine _WaitForAgentSessionRetirement(std::string operationId);
        void _CompleteAgentSessionRetirement(std::string_view operationId, bool timedOut);
        void _TeardownAgentPane(const winrt::com_ptr<Tab>& tab);
        void _RecreateAgentPane(
            const winrt::com_ptr<Tab>& tab,
            const AgentPaneRecreationOptions& options);
        void _ReconcileAgentSettings(std::string requestId = {});
        void _RestartAgentStack(std::string requestId);
        // Scoped per-tab fallback when an agent override cannot be rebound
        // through the existing helper. Does not restart the shared master.
        void _RecreateAgentPaneForTab(const winrt::com_ptr<Tab>& tab);
        void _ApplyAgentPaneBindingForTab(
            const winrt::com_ptr<Tab>& tab,
            const AgentPaneSettingsBinding& current,
            const AgentPaneSettingsBinding& target);
        bool _HandleAgentModelSwitch(
            const winrt::hstring& agentId,
            const Json::Value& params);
        void _FlushPendingAgentSettingsReconciliation();
        // Build the per-process flag/value pairs that the wta-master
        // inherits at spawn time (--agent, --agent-id, --no-autofix,
        // --language, --acp-model, --delegate-agent, --delegate-model).
        // Single source of truth shared by `_AutoCreateHiddenAgentPaneShared`
        // (first acquire) and `_ReconcileAgentSettings` (settings-change-driven
        // SharedWta::Restart). Reads from `_settings.GlobalSettings()`.
        std::vector<std::wstring> _BuildSharedWtaExtraArgs(const std::function<winrt::hstring()>& detectFallback = {});
        std::vector<std::pair<std::wstring, std::wstring>> _BuildSharedWtaEnvironment();
        bool _EnsureSharedWtaService();
        safe_void_coroutine _StartSharedWtaServiceWithFallback();
        bool _sharedWtaFallbackProbeInFlight{ false };
        // Helper+master agent-pane creation (Z-M3, default since Z-M6):
        // spawns a wta-helper as a normal conpty child for this pane and
        // connects it to the SharedWta-managed wta-master process over a
        // named pipe (helper ↔ master speaks ACP JSON-RPC). Returns true
        // when the helper was spawned successfully.
        //
        // `intoSessionsView` is passed through to the helper as
        // `--initial-view sessions`. Called from `_OpenOrReuseAgentPane`
        // user-initiated paths.
        //
        // `initialLoadSessionId` + `initialLoadCwd` plumb a Plan-C boot-time
        // resume hint down to the helper: when non-empty, the spawned wta
        // process gets `--initial-load-session-id` (+ `--initial-load-cwd`)
        // on its cmdline and immediately calls `session/load` instead of
        // creating a fresh session. Used by the "Enter on Historical /
        // Ended row" path to bundle spawn + resume atomically (replacing
        // the prior race-prone "spawn, then broadcast `load_session` VT"
        // design).
        //
        // `autoStash` controls visibility, not whether creation is speculative.
        // Restores, recreation and automatic fixes may need a hidden helper
        // even when per-tab prewarming is disabled.
        bool _AutoCreateHiddenAgentPaneShared(winrt::com_ptr<Tab> tab,
                                              bool intoSessionsView = false,
                                              bool autoStash = false,
                                              std::string_view initialLoadSessionId = {},
                                              std::string_view initialLoadCwd = {},
                                              std::wstring_view initialAuthAgent = {},
                                              std::string_view initialView = {},
                                              std::wstring_view initialPanePosition = {},
                                              float initialPaneSize = 0.0f,
                                              bool focusPane = true,
                                              std::wstring_view initialYoloControlOwner = {});
        winrt::hstring _GetAgentPaneIdentity(Tab* tab) const;
        winrt::hstring _GetAgentPaneCustomCommand(Tab* tab) const;
        void _ScheduleStartupStructureSettled() noexcept;
        void _OnStartupStructureSettled();
        void _TryPrewarmAgentPane(const winrt::com_ptr<Tab>& tab);
        void _PrewarmAgentPanesAfterStartup();
        void _TrackColdAutofix(const winrt::com_ptr<Tab>& tab, const std::string& paneId, std::string_view sequence);
        void _DeliverColdAutofix(const winrt::com_ptr<Tab>& tab, std::string_view helperPaneId);
        bool _TriggerAutofix();
        // Rebuild an agent pane from a persisted layout entry. `contentArgs`
        // carries only the stable resume command line; everything runtime-bound
        // (the master pipe, the owner ids, the resolved CLI path) is
        // re-derived, and the agent selection is re-checked against policy.
        bool _RestoreAgentPaneFromLayout(const winrt::com_ptr<Tab>& tab,
                                         const winrt::Microsoft::Terminal::Settings::Model::NewTerminalArgs& contentArgs,
                                         winrt::Microsoft::Terminal::Settings::Model::SplitDirection splitDirection,
                                         float splitSize);
        // Wraps the raw terminal pane's TerminalPaneContent in an
        // AgentPaneContent so the leaf renders the 36px XAML agent bar
        // above the wta TermControl + the bottom-bar below.
        std::shared_ptr<Pane> _WrapInAgentPaneContent(std::shared_ptr<Pane> rawPane);

        // Per-tab: ask wta to flip view/pane_open state on a specific tab.
        // Sole writer of `set_agent_state` for that tab. Routes through
        // `ProtocolVtSequenceReceived` like the rest of the C++ → wta events.
        void _RequestAgentStateForTab(const winrt::com_ptr<Tab>& tab,
                                      std::optional<std::string_view> view,
                                      std::optional<bool> paneOpen);
        // Tells wta that a tab is being destroyed so it can drop the matching
        // TabSession and any session_to_tab entries pointing at it.
        void _NotifyAgentTabClosed(const winrt::hstring& tabId);
        void _NotifyAgentTabReset(const winrt::hstring& tabId);
        void _NotifyAgentTabChanged(const winrt::hstring& tabId);
        // Look up a tab by its StableId; returns nullptr if unknown.
        winrt::com_ptr<Tab> _FindTabByStableId(const winrt::hstring& stableId) const;

        winrt::Windows::UI::Xaml::Controls::TextBox::LayoutUpdated_revoker _renamerLayoutUpdatedRevoker;
        int _renamerLayoutCount{ 0 };
        bool _renamerPressedEnter{ false };

        TerminalApp::WindowProperties _WindowProperties{ nullptr };
        PaneResources _paneResources;

        // Cached agent-pane title-bar fallback brushes (#348). Reused to theme
        // agent panes created mid-session before their own background is ready.
        winrt::Windows::UI::Xaml::Media::Brush _agentBarBackgroundBrush{ nullptr };
        winrt::Windows::UI::Xaml::Media::Brush _agentBarForegroundBrush{ nullptr };

        TerminalApp::ContentManager _manager{ nullptr };
        winrt::event_token _keepRunningTabsChangedToken{};
        winrt::event_token _paneWindowChangedToken{};
        winrt::event_token _agentCompletionChangedToken{};

        std::shared_ptr<TerminalSettingsCache> _terminalSettingsCache{};

        struct StashedDragData
        {
            winrt::com_ptr<winrt::TerminalApp::implementation::Tab> draggedTab{ nullptr };
            winrt::Windows::Foundation::Point dragOffset{ 0, 0 };
        } _stashed;

        safe_void_coroutine _NewTerminalByDrop(const Windows::Foundation::IInspectable&, winrt::Windows::UI::Xaml::DragEventArgs e);

        __declspec(noinline) winrt::TerminalApp::CommandPalette _loadCommandPaletteSlowPath();
        bool _commandPaletteIs(winrt::Windows::UI::Xaml::Visibility visibility);
        __declspec(noinline) SuggestionsControl _loadSuggestionsElementSlowPath();
        bool _suggestionsControlIs(winrt::Windows::UI::Xaml::Visibility visibility);

        winrt::Windows::Foundation::IAsyncOperation<winrt::Windows::UI::Xaml::Controls::ContentDialogResult> _ShowDialogHelper(const std::wstring_view& name);

        void _ShowAboutDialog();
        winrt::Windows::Foundation::IAsyncOperation<winrt::Windows::UI::Xaml::Controls::ContentDialogResult> _ShowConfirmCloseDialog(ConfirmCloseDialogKind kind);
        winrt::Windows::Foundation::IAsyncOperation<winrt::Windows::UI::Xaml::Controls::ContentDialogResult> _ShowCloseReadOnlyDialog();
        winrt::Windows::Foundation::IAsyncOperation<winrt::Windows::UI::Xaml::Controls::ContentDialogResult> _ShowMultiLinePasteWarningDialog();
        winrt::Windows::Foundation::IAsyncOperation<winrt::Windows::UI::Xaml::Controls::ContentDialogResult> _ShowLargePasteWarningDialog();

        safe_void_coroutine _InitShellIntegration(const Microsoft::Terminal::Settings::Model::ShellIntegrationTarget target);
        safe_void_coroutine _ReconcileShellIntegration();
        void _ShowShellIntegrationDialog(const winrt::hstring& title, const winrt::hstring& message);
        void _OnSettingsInitShellIntegration(const winrt::Windows::Foundation::IInspectable& sender, const Microsoft::Terminal::Settings::Model::ShellIntegrationTarget target);

        void _CreateNewTabFlyout();
        void _PopulateNewTabFlyout(const Windows::UI::Xaml::Controls::MenuFlyout& flyout);
        std::vector<winrt::Windows::UI::Xaml::Controls::MenuFlyoutItemBase> _CreateNewTabFlyoutItems(winrt::Windows::Foundation::Collections::IVector<Microsoft::Terminal::Settings::Model::NewTabMenuEntry> entries);
        winrt::Windows::UI::Xaml::Controls::IconElement _CreateNewTabFlyoutIcon(const winrt::hstring& icon);
        static winrt::Windows::UI::Xaml::Media::Imaging::WriteableBitmap _NewTabProfileBitmap(
            std::wstring_view uri, double scale, const winrt::Windows::UI::Xaml::Media::Imaging::WriteableBitmap& current = nullptr);
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _CreateNewTabFlyoutProfile(const Microsoft::Terminal::Settings::Model::Profile profile, int profileIndex, const winrt::hstring& iconPathOverride);
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _CreateNewTabFlyoutAction(const winrt::hstring& actionId, const winrt::hstring& iconPathOverride);

        void _OpenNewTabDropdown();
        HRESULT _OpenNewTab(const Microsoft::Terminal::Settings::Model::INewContentArgs& newContentArgs, bool openInBackground = false, winrt::com_ptr<Tab>* createdTab = nullptr);
        TerminalApp::Tab _CreateNewTabFromPane(std::shared_ptr<Pane> pane, uint32_t insertPosition = -1, bool openInBackground = false);

        std::wstring _evaluatePathForCwd(std::wstring_view path);

        winrt::Microsoft::Terminal::TerminalConnection::ITerminalConnection _CreateConnectionFromSettings(Microsoft::Terminal::Settings::Model::Profile profile, Microsoft::Terminal::Control::IControlSettings settings, const bool inheritCursor);
        winrt::Microsoft::Terminal::TerminalConnection::ITerminalConnection _duplicateConnectionForRestart(const TerminalApp::TerminalPaneContent& paneContent);
        void _restartPaneConnection(const TerminalApp::TerminalPaneContent&, const winrt::Windows::Foundation::IInspectable&);
        void _RestartPaneWithConnection(const TerminalApp::TerminalPaneContent& paneContent, const winrt::Microsoft::Terminal::TerminalConnection::ITerminalConnection& connection);

        void _OpenNewWindow(const Microsoft::Terminal::Settings::Model::INewContentArgs& contentArgs);
        void _OpenWorkspaceWindow(const winrt::hstring name);

        void _OpenNewTerminalViaDropdown(const Microsoft::Terminal::Settings::Model::NewTerminalArgs newTerminalArgs);
        void _OpenNewTerminalViaDropdown(const Microsoft::Terminal::Settings::Model::NewTerminalArgs newTerminalArgs,
                                         bool altPressed,
                                         bool shiftPressed,
                                         bool dispatchToElevatedWindow,
                                         bool debugTap);

        bool _displayingCloseDialog{ false };
        bool _windowCloseAccepted{ false };
        winrt::Microsoft::Terminal::Settings::Model::WindowLayout _closingStartupRestoreLayout{ nullptr };
        bool _windowPanesShutdown{ false };
        bool _hiddenAgentThemeRefreshQueued{ false };
        std::vector<winrt::guid> _startupKeptGroups;
        bool _restoringStartupKeptGroups{ false };
        std::vector<winrt::TerminalApp::Tab> _RuntimeTabs() const;
        std::pair<uint32_t, uint32_t> _KeepRunningTabCounts() const;
        void _LogKeepRunningMarked(const winrt::com_ptr<Tab>& tab);
        const char* _sidebarLaunchSource{ "other" };
        const char* _sidebarViewMethod{ "menu" };
        bool _sidebarKeyboardAction{ false };
        bool _applyingSidebarFilters{ false };
        ::TerminalApp::SidebarTelemetry::KeyboardEntry _sidebarKeyboardEntry;
        bool _IsSidebarElement(const Windows::Foundation::IInspectable& element) const;
        bool _KeepTabRunning(const winrt::com_ptr<Tab>& tab, const KeptWindowGeometry* geometry = nullptr);
        friend struct ContentManager;
        void _SettingsButtonOnClick(const IInspectable& sender, const Windows::UI::Xaml::RoutedEventArgs& eventArgs);
        void _CommandPaletteButtonOnClick(const IInspectable& sender, const Windows::UI::Xaml::RoutedEventArgs& eventArgs);
        void _AboutButtonOnClick(const IInspectable& sender, const Windows::UI::Xaml::RoutedEventArgs& eventArgs);

        enum class KeyDispatchScope
        {
            All,
            SidebarNavigation,
            SidebarFilters
        };

        void _KeyDownHandler(const Windows::Foundation::IInspectable& sender, const Windows::UI::Xaml::Input::KeyRoutedEventArgs& e);
        void _SidebarNavigationKeyDown(const Windows::Foundation::IInspectable& sender, const Windows::UI::Xaml::Input::KeyRoutedEventArgs& e);
        void _SidebarTabFocusKeyDown(const Windows::Foundation::IInspectable& sender, const Windows::UI::Xaml::Input::KeyRoutedEventArgs& e);
        void _SidebarF6FocusKeyDown(const Windows::Foundation::IInspectable& sender, const Windows::UI::Xaml::Input::KeyRoutedEventArgs& e);
        void _DispatchKeyEvent(const Windows::UI::Xaml::Input::KeyRoutedEventArgs& e, KeyDispatchScope scope);
        static ::Microsoft::Terminal::Core::ControlKeyStates _GetPressedModifierKeys() noexcept;
        static void _ClearKeyboardState(const WORD vkey, const WORD scanCode) noexcept;
        void _HookupKeyBindings(const Microsoft::Terminal::Settings::Model::IActionMapView& actionMap) noexcept;
        void _RegisterActionCallbacks();

        void _UpdateTitle(const Tab& tab);
        void _UpdateTabIcon(Tab& tab);
        void _UpdateTabView();
        struct SidebarUpdateBatch
        {
            SidebarUpdateBatch(TerminalPage& page, bool enabled = true) noexcept;
            ~SidebarUpdateBatch() noexcept;
            SidebarUpdateBatch(const SidebarUpdateBatch&) = delete;
            SidebarUpdateBatch& operator=(const SidebarUpdateBatch&) = delete;
            void Commit();

        private:
            TerminalPage* _page;
        };
        bool _DeferSidebarUpdates();
        void _FlushSidebarUpdates();
        void _QueueSidebarUpdateFlush() noexcept;
        void _ApplyTabListProjection(
            const TerminalApp::Tab& changedTab = nullptr,
            bool refreshPaneItems = true,
            bool updateBookkeeping = true);
        void _ApplyTabListProjectionCore(
            const TerminalApp::Tab& changedTab,
            bool refreshPaneItems,
            bool updateBookkeeping);
        ::TerminalApp::TabListViewModel::Criteria _ReadTabListCriteria() const;
        ::TerminalApp::TabListViewModel::OwnerEntry _ReadTabListOwner(const Tab& tab, uint32_t index, const TerminalApp::TabStripDisplayItem& display = nullptr) const;
        ::TerminalApp::TabListViewModel::OwnerState _TabListStateFor(const Tab* tab, const TerminalApp::TabStripDisplayItem& display = nullptr) const;
        std::vector<::TerminalApp::TabListViewModel::OwnerEntry> _BuildTabListSnapshot() const;
        static bool _IsPresentedTabSwitchChord(const Microsoft::Terminal::Control::KeyChord& chord, uint32_t index);
        std::optional<::TerminalApp::TabListViewModel::Target> _EvaluateTabSwitchTarget(const Microsoft::Terminal::Control::KeyChord& chord, const ::TerminalApp::TabListViewModel* list = nullptr) const;
        void _AttachOrUpdateRichTabControl(const Microsoft::Terminal::Control::TermControl& control);
        void _DetachRichTabControl(const Microsoft::Terminal::Control::TermControl& control);
        void _NotifyRichTabControl(
            const Microsoft::Terminal::Control::TermControl& control,
            ::Microsoft::Terminal::RichTab::Provider::ActivationEvent reason);
        void _ReleaseRichTabAttachments(const std::shared_ptr<Pane>& rootPane);
        struct _RichTabAgentInfo
        {
            std::string sessionId;
            std::string status;
            std::string providerId;
            std::optional<uint64_t> lastActivityAtMs;
            std::optional<winrt::guid> paneSessionId;
            std::optional<std::string> cwd;
            std::optional<uint64_t> modeEpoch;
            uint64_t windowId{ 0 };
            std::string tabId;
            Json::Value location;
            Json::Value inferredHistoryKey; // Transient WTA input; moved into the content observation at accepted ingress.
            bool inputRequired{};
            bool canonicalError{};
            bool canonicalWorking{};
            std::string inputMessage;
            bool launchMetadata{ false };
            std::optional<uint64_t> oscAuthoritySinceRevision;
            uint64_t oscAuthorityModeEpoch{ 0 };
        };
        bool _MatchesNativeAgentSnapshotForControl(const Microsoft::Terminal::Control::TermControl& control, const _RichTabAgentInfo& info, uint64_t receiverGeneration);
        void _ProjectNativeAgentAdvisoryHistory(const Microsoft::Terminal::Control::TermControl& control, uint64_t receiverGeneration);
        static bool _IsBuiltinAgentProviderId(std::string_view id);
        static bool _ShouldUseIncomingAgentProvider(std::string_view existingProviderId, std::string_view incomingProviderId);
        static bool _ShouldReplaceReportedAgentState(const _RichTabAgentInfo& existing, const _RichTabAgentInfo& incoming);
        static bool _ShouldReplaceSnapshotAgentState(const _RichTabAgentInfo& existing, const _RichTabAgentInfo& incoming, const _RichTabAgentInfo* lastReceived);
        struct _RichTabAgentStatusSnapshot
        {
            std::unordered_map<std::string, _RichTabAgentInfo> bySession;
            std::unordered_map<winrt::guid, _RichTabAgentInfo> byPane;
        };
        static _RichTabAgentStatusSnapshot _BuildAgentStatusSnapshot(const std::vector<_RichTabAgentInfo>& rows, const std::unordered_map<winrt::guid, _RichTabAgentInfo>& lastReceivedByPane);
        static std::vector<_RichTabAgentInfo> _ParsePaneAgentStatuses(const Json::Value& response);
        static bool _NativeAgentReceiverSnapshotReady(const Json::Value& response, uint64_t capturedGeneration, uint64_t currentGeneration);
        void _PreserveNativeAgentIdentity(const Microsoft::Terminal::Control::TermControl& control);
        void _ReplayNativeAgentObservationsForReceiver(uint64_t receiverGeneration);
        std::optional<_RichTabAgentInfo> _ManagedProfileLaunchInfoForControl(const Microsoft::Terminal::Control::TermControl& control);
        std::optional<_RichTabAgentInfo> _RichTabAgentInfoForControl(const Microsoft::Terminal::Control::TermControl& control);
        void _UpdateAgentCompletions();
        bool _CanAcknowledgePaneActivity(const Tab& tab, const Microsoft::Terminal::Control::TermControl& control) const;
        void _ReadFocusedPaneAgentActivity(Tab& tab);
        bool _HasUnreadAgentActivity(const Microsoft::Terminal::Control::TermControl& control, bool* needsAttention = nullptr);
        void _RefreshTabUnreadActivity(Tab& tab);
        void _AgentCompletionChanged(const winrt::guid& paneId);
        bool _HistoryItemHasUnreadCompletion(const TerminalApp::TabStripHistoryItem& item) const;
        std::string_view _AgentStatusForPresentation(const _RichTabAgentInfo& info) const;
        void _SyncNativeAgentStatusMode();
        void _PublishNativeAgentSignal(const Microsoft::Terminal::Control::TermControl& control, bool attention, uint64_t progressState);
        void _UpdateProgramStatusForTab(Tab& tab);
        Tab::PaneActivity _ResolvePaneActivity(const Microsoft::Terminal::Control::TermControl& control,
                                               const ::Microsoft::Terminal::ProgramStatusPresentation::PaneStatus* current = nullptr);
        struct PaneObservation
        {
            weak_ref<Microsoft::Terminal::Control::TermControl> control;
            weak_ref<Tab> owner;
            std::weak_ptr<Pane> leaf;
            winrt::guid session{};
            uint64_t revision{};
            std::shared_ptr<const Json::Value> snapshot;
        };
        // UI-thread only. The lookup key is the control ID, not Pane::Id().
        std::unordered_map<uint64_t, PaneObservation> _paneObservations;
        std::shared_ptr<const Json::Value> _PaneProgramSnapshot(const Microsoft::Terminal::Control::TermControl& control);
        void _RefreshPaneProjection(const winrt::com_ptr<Tab>& tab);
        ::Microsoft::Terminal::ProgramStatusPresentation::PaneStatus _ProgramPaneStatus(const Json::Value& snapshot, const Microsoft::Terminal::Control::TermControl& control);
        static std::optional<::Microsoft::Terminal::ProgramStatusPresentation::PaneStatus> _ParseHistoryProgramStatus(const Json::Value& pane);
        static winrt::hstring _ProgramSummaryText(const ::Microsoft::Terminal::ProgramStatusPresentation::Summary& summary);
        void _PublishNativeAgentObservation(const Microsoft::Terminal::Control::TermControl& control, std::string_view kind, bool reset = false, std::optional<uint64_t> progressState = std::nullopt, bool birthBeforeReset = false, Json::Value* promptContext = nullptr, uint64_t promptProgressReceipt = 0);
        void _OnPaneAgentSessionChanged(hstring eventJson, std::optional<uint64_t> verifiedHostContentId);
        uint64_t _nativeAgentPromptSequence{ 0 };
        std::optional<uint64_t> _programBadgeDispositionReceiver;
        struct _ProgramBadgeRetry
        {
            Json::Value probe;
            uint64_t contentId;
            uint64_t receiver;
            uint64_t epoch;
            uint64_t revision;
            unsigned attempts{ 0 };
        };
        std::vector<_ProgramBadgeRetry> _programBadgeRetries;
        bool _programBadgeRetryScheduled{ false };
        void _ScheduleProgramBadgeRetry();
        safe_void_coroutine _RetryProgramBadgeDisposition();
        static std::string _NativeAgentObservationSource(const Microsoft::Terminal::Control::TermControl& control, const winrt::hstring& backend);
        static Json::Value _NativeAgentObservationLocation(std::string_view source);
        std::optional<bool> _lastEffectiveAgentSessionManagementEnabled;
        uint64_t _nativeAgentStatusSnapshotReceiverGeneration{ 0 };
        uint64_t _lastReadyNativeAgentReceiverGeneration{ 0 };
        std::unordered_set<winrt::guid> _explicitNativeAgentSessions;
        std::pair<bool, std::optional<std::string>> _RichTabAgentCwdForControl(const Microsoft::Terminal::Control::TermControl& control);
        bool _RichTabCwdDependentFieldsVisible() const;
        std::vector<std::string> _SelectedRichTabVisibleFields() const;
        winrt::hstring _AgentIconForControl(const Microsoft::Terminal::Control::TermControl& control,
                                            const winrt::hstring& profileIcon,
                                            const winrt::Microsoft::Terminal::Settings::Model::Profile& profile = nullptr);
        winrt::Microsoft::Terminal::Settings::Model::Profile _FindNativeAgentProfile(
            const winrt::hstring& providerId,
            const winrt::hstring& sessionId,
            std::optional<winrt::guid> requestedGuid = std::nullopt);
        winrt::hstring _ResolveSidebarHistoryIconPath(const TerminalApp::TabStripHistoryItem& item);
        std::unordered_map<std::string, std::string> _BuildRichTabFirstPartyFields(const Microsoft::Terminal::Control::TermControl& control);
        void _UpdateRichTabFirstPartyFields(const Microsoft::Terminal::Control::TermControl& control);
        void _LogSidebarRowFieldsTelemetry(const char* source) const;
        void _RefreshRichTabForTab(Tab& tab, bool activate, bool refreshPaneItems = true);
        void _ApplyRichTabUpdate(
            uintptr_t controlKey,
            uint64_t reservation,
            const ::Microsoft::Terminal::RichTab::Provider::BrokerUpdate& update);
        static bool _IsKnownAgentCliTitle(std::wstring_view title) noexcept;
        bool _MatchesPaneAgentScope(const Tab::VisiblePaneSnapshot& pane) const;
        bool _IsPaneRowProjectionEligible(const Tab::VisiblePaneSnapshot& pane) const;
        bool _TabHasCliAgent(const winrt::com_ptr<Tab>& tab) const;
        bool _TabHasCliAgent(const Tab& tab) const;
        bool _IsAgentScopeEffective() const
        {
            return ::TerminalApp::TabListViewModel{ std::span<const ::TerminalApp::TabListViewModel::OwnerEntry>{}, _ReadTabListCriteria() }.Policy().displayAgentScopeEffective;
        }
        bool _IsTabSearchEffective() const
        {
            return ::TerminalApp::TabListViewModel{ std::span<const ::TerminalApp::TabListViewModel::OwnerEntry>{}, _ReadTabListCriteria() }.Policy().searchEffective;
        }
        bool _IsTabListProjectionActive() const
        {
            return ::TerminalApp::TabListViewModel{ std::span<const ::TerminalApp::TabListViewModel::OwnerEntry>{}, _ReadTabListCriteria() }.Policy().positionOperationsBlocked;
        }
        bool _AreRecentAgentSessionsVisible() const
        {
            return _isVerticalLayout && _isVerticalRailVisible && !_isVerticalRailCollapsed &&
                   _tabStrip && _tabStrip.SidebarFilters().RecentAgentSessionsVisible();
        }
        void _UpdateRecentAgentSessionsVisibility();
        void _ApplySidebarFilterSettings();
        void _OnSidebarFilterSettingsChanged(const Windows::Foundation::IInspectable& sender,
                                             const Windows::UI::Xaml::Data::PropertyChangedEventArgs& args);
        bool _IsTabListPositionOperationBlocked() const
        {
            return _IsTabListProjectionActive();
        }
        bool _MatchesTabScope(const winrt::com_ptr<Tab>& tab) const;
        bool _MatchesTabSearch(const Tab& tab, const TerminalApp::TabStripDisplayItem& display = nullptr) const;
        bool _IsTabVisibleInProjection(const winrt::com_ptr<Tab>& tab, const TerminalApp::TabStripDisplayItem& display = nullptr) const;
        void _ClearTabSearch();
        void _StartSidebarHistoryRefreshTimer();
        void _StopSidebarHistoryRefreshTimer();
        void _ResetSidebarHistoryMasterRecovery();
        bool _ExpireSidebarHistoryMasterRecovery(std::chrono::steady_clock::time_point now);
        bool _IsVisibleSidebarControl(const Windows::UI::Xaml::Controls::Control& control) const;
        Windows::UI::Xaml::Controls::Control _SidebarFocusedControl() const;
        bool _FocusSidebarShellPaneStop();
        bool _TryFocusSidebarInput(const Microsoft::Terminal::Control::TermControl& control);
        void _FocusSidebarTerminalFallback();
        void _CloseSidebarHistory(bool restoreFocus);
        void _RequestSidebarHistoryRefresh(bool initialLoad);
        void _UpdateSidebarHistoryCurrentSession();
        void _UpdateSidebarHistoryCurrentSessionCore();
        static winrt::hstring _SidebarHistoryStatusText(std::string_view status);
        static winrt::hstring _FormatLocalizedPercentValue(uint32_t progressValue, std::wstring_view languageTag = {});
        bool _ApplyAgentSessionStatusDelta(std::string_view sessionId,
                                           std::string_view paneSessionId,
                                           std::string_view providerId,
                                           std::optional<uint64_t> lastActivityAtMs,
                                           std::string_view status,
                                           std::optional<std::string> cwd = std::nullopt);
        void _RaiseAgentAttentionBell(const winrt::guid& paneSessionId);
        static winrt::hstring _SidebarHistoryAgeText(std::optional<uint64_t> lastActivityAtMs, uint64_t nowMs, std::wstring_view languageTag = {});
        friend struct TabStripHistoryItem;
        struct _SidebarHistorySnapshot
        {
            enum class State
            {
                Loading,
                Ready,
                Error,
                Timeout,
                InvalidResponse,
                Cancelled,
                MasterUnavailable,
            };
            State state{ State::Error };
            std::vector<TerminalApp::TabStripHistoryItem> items;
        };
        static _SidebarHistorySnapshot _ParseSidebarHistorySnapshot(const std::string& output, uint64_t currentWindowId = 0);
        static _SidebarHistorySnapshot _ParseSidebarHistoryFailure(const std::string& output);
        static std::wstring _BuildSessionsListArguments(std::wstring_view masterPipe);
        void _CompleteSidebarHistoryRefresh(uint64_t generation, _SidebarHistorySnapshot snapshot);
        struct _SidebarHistoryActivationRequest
        {
            std::wstring arguments;
            winrt::hstring id;
            bool statusOnly{ false };
            int64_t ageDays{ -1 };
        };
        struct _SidebarHistoryActivationResult
        {
            enum class State
            {
                Unknown,
                Pending,
                Complete,
            };
            State state{ State::Unknown };
            bool accepted{ false };
            winrt::hstring detail;
            std::string action;
            bool launched{ false };
        };
        _SidebarHistoryActivationRequest _PrepareSidebarHistoryActivation(TerminalApp::TabStripHistoryItem const& item, std::wstring_view masterPipe);
        static _SidebarHistoryActivationResult _ParseSidebarHistoryActivation(const std::string& output, const winrt::hstring& activationId);
        void _ReconcileSidebarHistoryActivation(const _SidebarHistoryActivationRequest& request, const _SidebarHistoryActivationResult& result);
        void _LogSidebarSessionResumed(int64_t ageDays, const char* route, const char* outcome) const;
        safe_void_coroutine _ActivateSidebarHistoryItem(TerminalApp::TabStripHistoryItem item);
        bool _CompleteSidebarHistoryActivation(uint64_t activationSerial, bool accepted, const winrt::hstring& detail);
        bool _IsCollapsedVerticalRail() const noexcept
        {
            return _isVerticalLayout &&
                   _isVerticalRailVisible &&
                   _isVerticalRailCollapsed;
        }

        struct RichTabAttachment
        {
            ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::AttachmentId id{ 0 };
            std::string sessionId;
            uint64_t reservation{ 0 };
        };
        struct RichTabPresentationState
        {
            uint64_t sessionIncarnation{ 0 };
            uint64_t updateSequence{ 0 };
            std::optional<::Microsoft::Terminal::RichTab::Provider::Presentation> presentation;
        };
        std::mutex _richTabAttachmentsMutex;
        std::unordered_map<uintptr_t, RichTabAttachment> _richTabAttachments;
        std::vector<std::string> _richTabVisibleFields;
        std::unordered_map<std::string, RichTabPresentationState> _richTabPresentations;
        std::unordered_map<std::string, _RichTabAgentInfo> _richTabAgentStatusBySessionId;
        std::unordered_map<winrt::guid, _RichTabAgentInfo> _richTabAgentStatusByPaneId;
        std::unordered_map<winrt::guid, std::string> _richTabEndedSessionByPaneId;
        bool _richTabAgentCwdAvailable{ false };
        bool _agentSnapshotLoaded{ false };
        bool _agentSnapshotRefreshInFlight{ false };
        bool _agentSnapshotRefreshPending{ false };
        bool _agentSnapshotAutoRefreshBlocked{ false };
        uint64_t _agentSnapshotRequestGeneration{ 0 };
        uint64_t _nextRichTabAttachmentReservation{ 1 };
        void _RequestAgentSnapshotRefresh();
        void _InvalidateRichTabAgentCwdCache();
        struct _AgentSnapshotRequest
        {
            uint64_t generation;
            uint64_t receiverGeneration;
            std::optional<uint64_t> historyGeneration;
            std::shared_ptr<std::atomic<bool>> historyCancellation;
        };
        bool _CompleteAgentSnapshot(const _AgentSnapshotRequest& request,
                                    const ::Microsoft::Terminal::WtaProcess::CaptureResult& capture,
                                    const Json::Value& response,
                                    _RichTabAgentStatusSnapshot snapshot,
                                    bool parsed);
        safe_void_coroutine _LoadAgentSnapshot(uint64_t generation);
        void _UpdateTabWidthMode();
        void _SetBackgroundImage(const winrt::Microsoft::Terminal::Settings::Model::IAppearanceConfig& newAppearance);

        void _DuplicateFocusedTab();
        void _DuplicateTab(const Tab& tab);

        safe_void_coroutine _ExportTab(const Tab& tab, winrt::hstring filepath);
        void _RefreshAgentRestoreIdentity(Tab* tab);
        void _StampAgentResumeCommandlines(std::vector<winrt::Microsoft::Terminal::Settings::Model::ActionAndArgs>& actions, const std::shared_ptr<Pane>& rootPane);
        std::vector<winrt::Microsoft::Terminal::Settings::Model::ActionAndArgs> _BuildPersistedTabActions(Tab* tab, bool elevated);
        winrt::Microsoft::Terminal::Settings::Model::WindowLayout _AppendKeptTabsToStartupLayout(const winrt::Microsoft::Terminal::Settings::Model::WindowLayout& visibleLayout);
        // Pane ids whose terminal end event (`closed` / `failed`) already went
        // out on ProtocolVtSequenceReceived for the current TermControl
        // lifetime. `_SetupControl` clears any stale mark when a new control
        // starts using that SessionId. Only terminal end states belong in this
        // set; non-terminal updates stay untracked.
        std::unordered_set<std::string> _panesWithEmittedTerminalEndState;
        struct _PaneAgentSession
        {
            winrt::hstring sessionId;
            winrt::hstring agent;
            winrt::hstring resumeCommandline;
            winrt::hstring backend;
            winrt::hstring cwd;
            struct VerifiedHost
            {
                uint64_t contentId;
                uint64_t afterRevision;
            };
            std::optional<VerifiedHost> verifiedHost;
        };
        std::optional<_PaneAgentSession> _ResolvePaneAgentRestoreBinding(const winrt::Microsoft::Terminal::Settings::Model::NewTerminalArgs& args, const Microsoft::Terminal::Control::TermControl& control);
        // Most recent resumable agent session observed in each shell pane.
        // Retained after the CLI exits so a persisted-layout restore can
        // relaunch it; removed only when the pane itself closes or a new
        // binding replaces it.
        std::unordered_map<winrt::guid, _PaneAgentSession> _paneAgentSessions;
        // Shell panes with a currently active agent CLI. Unlike the resumable
        // binding above, this does not require an ACP session id: Copilot may
        // publish its startup lifecycle event before that id is available.
        // Keep the lifecycle session id when available so a delayed end from
        // an older CLI cannot remove a newer session from Agent view.
        struct _ActiveCliAgentPane
        {
            winrt::hstring sessionId;
            std::vector<winrt::hstring> supersededSessionIds;
        };
        std::unordered_map<winrt::guid, _ActiveCliAgentPane> _activeCliAgentPanes;
        std::unordered_map<winrt::guid, _PaneAgentSession> _interactiveResumeSessions;
        struct _PendingRestoredSessionBinding
        {
            winrt::hstring sessionId;
            winrt::hstring agent;
            winrt::hstring cwd;
            winrt::hstring backend;
            uint64_t publishedReceiverGeneration{ 0 };
            bool helperReplayed{ false };
        };
        // Track master registration and subscribed-helper replay independently.
        std::unordered_map<winrt::guid, _PendingRestoredSessionBinding> _pendingRestoredSessionBindings;
        std::unordered_set<winrt::hstring> _tabsAwaitingRestoredBindings;
        void _NotifyRestoredSessionBindings(const winrt::com_ptr<Tab>& tab);
        void _ReplayRestoredSessionBindings(const winrt::com_ptr<Tab>& tab, bool helperSubscribed = true);
        void _TryPublishInteractiveResumeBinding(
            const Microsoft::Terminal::Control::TermControl& control,
            std::string_view paneId,
            std::string_view tabId,
            std::wstring_view agent,
            std::wstring_view sessionId);
        void _CompleteInteractiveResumeBinding(std::string_view paneId, std::string_view tabId);
        void _ReconcileShellPromptAgentExit(const Microsoft::Terminal::Control::TermControl& control);

        winrt::Windows::Foundation::IAsyncAction _HandleCloseTabRequested(winrt::TerminalApp::Tab tab, bool skipConfirmClose = false);
        void _CloseTabAtIndex(uint32_t index);
        void _RemoveTab(const winrt::TerminalApp::Tab& tab, bool movingAway = false, bool keepAlive = false);
        safe_void_coroutine _RemoveTabs(const std::vector<winrt::TerminalApp::Tab> tabs);
        void _SaveWorkspaceIfNeeded();

        void _InitializeTab(winrt::com_ptr<Tab> newTabImpl, uint32_t insertPosition = -1, bool openInBackground = false);
        void _RegisterTerminalEvents(Microsoft::Terminal::Control::TermControl term);
        void _OnTerminalBackgroundBrushChanged(const Microsoft::Terminal::Control::TermControl& control);
        std::string _FindSessionIdForControl(const Microsoft::Terminal::Control::TermControl& control);
        std::string _FindTabIdForControl(const Microsoft::Terminal::Control::TermControl& control);
        winrt::com_ptr<Tab> _FindTabForSessionId(std::string_view sessionId);
        std::string _FindTabIdForSessionId(std::string_view sessionId);
        void _RegisterTabEvents(Tab& hostingTab);
        void _RefreshTabStripPaneItems(
            const winrt::com_ptr<Tab>& tab,
            const TerminalApp::TabStripDisplayItem& display = nullptr);
        void _RefreshTabStripPaneItemsCore(
            const winrt::com_ptr<Tab>& tab,
            const TerminalApp::TabStripDisplayItem& display);
        void _ActivatePaneFromTabStrip(const TerminalApp::TabStripPaneEventArgs& args);
        safe_void_coroutine _ClosePaneFromTabStrip(TerminalApp::TabStripPaneEventArgs args);

        void _DismissTabContextMenus();
        void _FocusCurrentTab(const bool focusAlways);
        bool _HasMultipleTabs() const;

        void _SelectNextTab(const bool bMoveRight, const Windows::Foundation::IReference<Microsoft::Terminal::Settings::Model::TabSwitcherMode>& customTabSwitcherMode);
        bool _SelectAdjacentSidebarTab(bool forward);
        bool _SelectTab(uint32_t tabIndex);
        bool _MoveFocus(const Microsoft::Terminal::Settings::Model::FocusDirection& direction);
        bool _SwapPane(const Microsoft::Terminal::Settings::Model::FocusDirection& direction);
        bool _MovePane(const Microsoft::Terminal::Settings::Model::MovePaneArgs args);
        bool _MoveTab(winrt::com_ptr<Tab> tab, const Microsoft::Terminal::Settings::Model::MoveTabArgs args);

        std::shared_ptr<ThrottledFunc<>> _adjustProcessPriorityThrottled;
        std::unordered_set<std::wstring> _pendingTabStripPaneCloses;
        void _adjustProcessPriority() const;

        template<typename F>
        bool _ApplyToActiveControls(F f) const
        {
            if (const auto tab{ _GetFocusedTabImpl() })
            {
                if (const auto activePane = tab->GetActivePane())
                {
                    activePane->WalkTree([&](auto p) {
                        if (const auto& control{ p->GetTerminalControl() })
                        {
                            f(control);
                        }
                    }, true);

                    return true;
                }
            }
            return false;
        }

        winrt::Microsoft::Terminal::Control::TermControl _GetActiveControl() const;
        std::optional<uint32_t> _GetFocusedTabIndex() const noexcept;
        std::optional<uint32_t> _GetTabIndex(const TerminalApp::Tab& tab) const noexcept;
        TerminalApp::Tab _GetFocusedTab() const noexcept;
        winrt::com_ptr<Tab> _GetFocusedTabImpl() const noexcept;
        static std::shared_ptr<Pane> _SourceTerminalPaneForTab(const winrt::com_ptr<Tab>& tab, bool requireVisible = false);
        winrt::Microsoft::Terminal::Settings::Model::INewContentArgs _PrepareSplitDirectory(
            const winrt::com_ptr<Tab>& tab,
            const winrt::Microsoft::Terminal::Settings::Model::INewContentArgs& content,
            bool duplicate);
        static winrt::Microsoft::Terminal::Settings::Model::Profile _SourceTerminalProfileForTab(const winrt::com_ptr<Tab>& tab);
        static winrt::Microsoft::Terminal::Settings::Model::Profile _ResolveAgentSourceProfile(const winrt::com_ptr<Tab>& tab, const winrt::Microsoft::Terminal::Settings::Model::CascadiaSettings& settings);
        TerminalApp::Tab _GetTabByTabViewItem(const IInspectable& tabViewItem) const noexcept;

        // Spec A §4.1: routing indirection so TabManagement.cpp doesn't have to
        // branch on the tab-layout mode at every call site. Phase 2 forwards
        // unconditionally to _tabView; Phase 3 flips the vertical branch to
        // _tabStrip once real Tab objects are wired.
        Windows::Foundation::Collections::IVector<Windows::Foundation::IInspectable> _tabItems() const;
        Windows::Foundation::IInspectable _selectedTabItem() const;
        void _selectedTabItem(const Windows::Foundation::IInspectable& item);

        void _HandleClosePaneRequested(std::shared_ptr<Pane> pane);
        void _NotifyPanesClosing(const std::shared_ptr<Pane>& rootPane);
        void _ForgetPaneAgentIdentity(const winrt::guid& paneId);
        bool _ShouldWarnOnClose() const;
        bool _ShouldWarnOnCloseTab(const winrt::com_ptr<Tab>& tab) const;
        safe_void_coroutine _SetFocusedTab(const winrt::TerminalApp::Tab tab);
        safe_void_coroutine _CloseFocusedPane(winrt::com_ptr<Tab> targetTab = nullptr);
        safe_void_coroutine _ClosePanes(weak_ref<Tab> weakTab, std::vector<uint32_t> paneIds);
        void _CloseRemainingPanes(weak_ref<Tab> weakTab, std::vector<uint32_t> paneIds);
        winrt::Windows::Foundation::IAsyncOperation<bool> _PaneConfirmCloseReadOnly(std::shared_ptr<Pane> pane);
        void _AddPreviouslyClosedPaneOrTab(std::vector<Microsoft::Terminal::Settings::Model::ActionAndArgs>&& args);

        void _Scroll(ScrollDirection scrollDirection, const Windows::Foundation::IReference<uint32_t>& rowsToScroll);

        bool _SplitPane(const winrt::com_ptr<Tab>& tab,
                        const Microsoft::Terminal::Settings::Model::SplitDirection splitType,
                        const float splitSize,
                        std::shared_ptr<Pane> newPane,
                        bool focusNewPane = true);
        bool _ResizePane(const Microsoft::Terminal::Settings::Model::ResizeDirection& direction);
        void _ToggleSplitOrientation();

        void _ScrollPage(ScrollDirection scrollDirection);
        void _ScrollToBufferEdge(ScrollDirection scrollDirection);
        void _SetAcceleratorForMenuItem(Windows::UI::Xaml::Controls::MenuFlyoutItem& menuItem, const winrt::Microsoft::Terminal::Control::KeyChord& keyChord);

        safe_void_coroutine _PasteFromClipboardHandler(const IInspectable sender,
                                                       const Microsoft::Terminal::Control::PasteFromClipboardEventArgs eventArgs);

        safe_void_coroutine _OpenHyperlinkHandler(const IInspectable sender, const Microsoft::Terminal::Control::OpenHyperlinkEventArgs eventArgs);
        static bool _IsUriSupported(const winrt::Windows::Foundation::Uri& parsedUri);
        bool _IsUriConsideredSomewhatSafe(const winrt::Windows::Foundation::Uri& parsedUri) const;

        void _ShowCouldNotOpenDialog(winrt::hstring reason, winrt::hstring uri);
        bool _CopyText(bool dismissSelection, bool singleLine, bool withControlSequences, Microsoft::Terminal::Control::CopyFormat formats);

        safe_void_coroutine _SetTaskbarProgressHandler(const IInspectable sender, const IInspectable eventArgs);

        void _copyToClipboard(IInspectable, Microsoft::Terminal::Control::WriteToClipboardEventArgs args) const;
        void _PasteText();

        safe_void_coroutine _ControlNoticeRaisedHandler(const IInspectable sender, const Microsoft::Terminal::Control::NoticeEventArgs eventArgs);
        void _ShowControlNoticeDialog(const winrt::hstring& title, const winrt::hstring& message);

        safe_void_coroutine _LaunchSettings(const Microsoft::Terminal::Settings::Model::SettingsTarget target);

        void _TabDragStarted(const IInspectable& sender, const IInspectable& eventArgs);
        void _TabDragCompleted(const IInspectable& sender, const IInspectable& eventArgs);

        // BODGY: WinUI's TabView has a broken close event handler:
        // If the close button is disabled, middle-clicking the tab raises no close
        // event. Because that's dumb, we implement our own middle-click handling.
        // `_tabItemMiddleClickHookEnabled` is true whenever the close button is hidden,
        // and that enables all of the rest of this machinery (and this workaround).
        bool _tabItemMiddleClickHookEnabled = false;
        bool _tabItemMiddleClickExited = false;
        PointerEntered_revoker _tabItemMiddleClickPointerEntered;
        PointerExited_revoker _tabItemMiddleClickPointerExited;
        PointerCaptureLost_revoker _tabItemMiddleClickPointerCaptureLost;
        void _OnTabPointerPressed(const IInspectable& sender, const Windows::UI::Xaml::Input::PointerRoutedEventArgs& eventArgs);
        safe_void_coroutine _OnTabPointerReleasedCloseTab(IInspectable sender, uint64_t layoutGeneration);

        void _OnTabSelectionChanged(const IInspectable& sender, const Windows::UI::Xaml::Controls::SelectionChangedEventArgs& eventArgs);
        void _OnTabStripSelectionChanged(const IInspectable& sender, const TerminalApp::TabStripSelectionChangedEventArgs& eventArgs);
        void _OnSelectionChangedCore();
        void _OnTabItemsChanged(const IInspectable& sender, const Windows::Foundation::Collections::IVectorChangedEventArgs& eventArgs);
        void _OnTabCloseRequested(const IInspectable& sender, const Microsoft::UI::Xaml::Controls::TabViewTabCloseRequestedEventArgs& eventArgs);
        void _OnTabStripCloseRequested(const IInspectable& sender, const TerminalApp::TabStripCloseRequestedEventArgs& eventArgs);
        void _HandleTabCloseRequestedCore(const Microsoft::UI::Xaml::Controls::TabViewItem& tabViewItem);
        bool _IsActiveTabControl(const IInspectable& sender) const noexcept;
        void _OnFirstLayout(const IInspectable& sender, const IInspectable& eventArgs);
        void _ApplyVerticalLayoutReshape(bool initializeWidth = false);
        void _ApplyHorizontalLayoutReshape();
        void _SetVerticalRailColumnWidth(double width);
        void _UpdateTabLayoutHost();
        void _RequestTabLayoutChange(winrt::Microsoft::Terminal::Settings::Model::TabLayout targetLayout);
        bool _ApplyTabLayout(winrt::Microsoft::Terminal::Settings::Model::TabLayout targetLayout);
        void _RebuildTabLayout(bool vertical, const winrt::Windows::Foundation::IInspectable& selectedItem, std::string& stage);
        void _CompleteTabLayoutChange(uint64_t generation);
        void _ApplyPendingTabLayout();
        void _InstallVerticalRailSplitter();
        void _SetVerticalRailVisibility(bool visible);
        void _OnVerticalRailCollapseRequested(const IInspectable& sender, const IInspectable& eventArgs);
        void _CancelRailSplitterDrag();
        void _SetRailSplitterCursor();
        void _RestoreRailSplitterCursor();
        void _OnRailSplitterPointerEntered(const IInspectable& sender, const Windows::UI::Xaml::Input::PointerRoutedEventArgs& e);
        void _OnRailSplitterPointerExited(const IInspectable& sender, const Windows::UI::Xaml::Input::PointerRoutedEventArgs& e);
        void _OnRailSplitterPointerPressed(const IInspectable& sender, const Windows::UI::Xaml::Input::PointerRoutedEventArgs& e);
        void _OnRailSplitterPointerMoved(const IInspectable& sender, const Windows::UI::Xaml::Input::PointerRoutedEventArgs& e);
        void _OnRailSplitterPointerReleased(const IInspectable& sender, const Windows::UI::Xaml::Input::PointerRoutedEventArgs& e);
        void _OnRailSplitterPointerCaptureLost(const IInspectable& sender, const Windows::UI::Xaml::Input::PointerRoutedEventArgs& e);
        void _UpdatedSelectedTab(const winrt::TerminalApp::Tab& tab);
        void _UpdateBackground(const winrt::Microsoft::Terminal::Settings::Model::Profile& profile);

        void _OnDispatchCommandRequested(const IInspectable& sender, const Microsoft::Terminal::Settings::Model::Command& command);
        void _OnCommandLineExecutionRequested(const IInspectable& sender, const winrt::hstring& commandLine);
        void _OnSwitchToTabRequested(const IInspectable& sender, const winrt::TerminalApp::Tab& tab);
        void _OnAgentForegroundPromptRequested(const IInspectable& sender, const winrt::hstring& prompt);
        void _OnAgentBackgroundTaskRequested(const IInspectable& sender, const winrt::hstring& prompt);

        // Agent pane helpers
        winrt::hstring _DetectAgentCli() const;
        winrt::hstring _DetectWtaPath() const;
        std::optional<uint32_t> _FindSourceOfAgentPaneId(const std::shared_ptr<Pane>& root);
        void _DelegatePromptToAgent(const winrt::hstring& prompt);
        void _OpenBackgroundAgentTab();
        void _LaunchDelegate(const std::optional<winrt::hstring>& prompt);

        // Note (Phase 5): the per-pane wta-process watch + Job Object members
        // and their setup/teardown methods were removed when the legacy
        // per-pane-wta architecture was deleted. Helper processes are now
        // ordinary conpty children of TermControl — TermControl /
        // ConptyConnection owns their lifetime.
        void _OpenOrReuseAgentPane(bool intoSessionsView, const wchar_t* triggerSource, std::wstring_view initialAuthAgent = {});
        void _FocusAgentPane();
        void _RepositionAgentPanes();
        static winrt::Microsoft::Terminal::Settings::Model::SplitDirection _AgentPanePositionToSplitDirection(const winrt::hstring& position);
        static winrt::hstring _SplitDirectionToAgentPanePosition(winrt::Microsoft::Terminal::Settings::Model::SplitDirection direction);
        static winrt::hstring _AgentPanePositionToContentPosition(const winrt::hstring& position);

        void _Find(const Tab& tab);

        winrt::Microsoft::Terminal::Control::TermControl _CreateNewControlAndContent(const winrt::Microsoft::Terminal::Settings::TerminalSettingsCreateResult& settings,
                                                                                     const winrt::Microsoft::Terminal::TerminalConnection::ITerminalConnection& connection,
                                                                                     const winrt::hstring& nativeAgentProviderId = {});
        winrt::Microsoft::Terminal::Control::TermControl _SetupControl(const winrt::Microsoft::Terminal::Control::TermControl& term);
        winrt::Microsoft::Terminal::Control::TermControl _AttachControlToContent(
            const uint64_t& contentGuid,
            const winrt::Microsoft::Terminal::Settings::Model::NewTerminalArgs& newTerminalArgs = nullptr);

        TerminalApp::IPaneContent _makeSettingsContent();
        std::shared_ptr<Pane> _MakeTerminalPane(const Microsoft::Terminal::Settings::Model::NewTerminalArgs& newTerminalArgs = nullptr,
                                                const winrt::TerminalApp::Tab& sourceTab = nullptr,
                                                winrt::Microsoft::Terminal::TerminalConnection::ITerminalConnection existingConnection = nullptr);
        std::shared_ptr<Pane> _MakePane(const Microsoft::Terminal::Settings::Model::INewContentArgs& newContentArgs = nullptr,
                                        const winrt::TerminalApp::Tab& sourceTab = nullptr,
                                        winrt::Microsoft::Terminal::TerminalConnection::ITerminalConnection existingConnection = nullptr);

        void _RefreshUIForSettingsReload();

        void _SetNewTabButtonColor(til::color color, til::color accentColor);
        void _ClearNewTabButtonColor();

        safe_void_coroutine _CompleteInitialization();

        void _FocusActiveControl(IInspectable sender, IInspectable eventArgs);

        void _UnZoomIfNeeded();

        static int _ComputeScrollDelta(ScrollDirection scrollDirection, const uint32_t rowsToScroll);
        static uint32_t _ReadSystemRowsToScroll();

        void _UpdateMRUTab(const winrt::TerminalApp::Tab& tab);

        void _TryMoveTab(const uint32_t currentTabIndex, const int32_t suggestedNewTabIndex);

        void _PreviewAction(const Microsoft::Terminal::Settings::Model::ActionAndArgs& args);
        void _PreviewActionHandler(const IInspectable& sender, const Microsoft::Terminal::Settings::Model::Command& args);
        void _EndPreview();
        void _RunRestorePreviews();
        void _PreviewColorScheme(const Microsoft::Terminal::Settings::Model::SetColorSchemeArgs& args);
        void _PreviewAdjustOpacity(const Microsoft::Terminal::Settings::Model::AdjustOpacityArgs& args);
        void _PreviewSendInput(const Microsoft::Terminal::Settings::Model::SendInputArgs& args);

        winrt::Microsoft::Terminal::Settings::Model::ActionAndArgs _lastPreviewedAction{ nullptr };
        std::vector<std::function<void()>> _restorePreviewFuncs{};

        HRESULT _OnNewConnection(const winrt::Microsoft::Terminal::TerminalConnection::ConptyConnection& connection);
        void _HandleToggleInboundPty(const IInspectable& sender, const Microsoft::Terminal::Settings::Model::ActionEventArgs& args);

        void _WindowRenamerActionClick(const IInspectable& sender, const IInspectable& eventArgs);
        void _RequestWindowRename(const winrt::hstring& newName);
        void _WindowRenamerKeyDown(const IInspectable& sender, const winrt::Windows::UI::Xaml::Input::KeyRoutedEventArgs& e);
        void _WindowRenamerKeyUp(const IInspectable& sender, const winrt::Windows::UI::Xaml::Input::KeyRoutedEventArgs& e);

        void _UpdateTeachingTipTheme(winrt::Windows::UI::Xaml::FrameworkElement element);

        winrt::Microsoft::Terminal::Settings::Model::Profile GetClosestProfileForDuplicationOfProfile(const winrt::Microsoft::Terminal::Settings::Model::Profile& profile) const noexcept;

        bool _maybeElevate(const winrt::Microsoft::Terminal::Settings::Model::NewTerminalArgs& newTerminalArgs,
                           const winrt::Microsoft::Terminal::Settings::TerminalSettingsCreateResult& controlSettings,
                           const winrt::Microsoft::Terminal::Settings::Model::Profile& profile);
        void _OpenElevatedWT(winrt::Microsoft::Terminal::Settings::Model::NewTerminalArgs newTerminalArgs);

        safe_void_coroutine _ConnectionStateChangedHandler(const winrt::Windows::Foundation::IInspectable& sender, const winrt::Windows::Foundation::IInspectable& args);
        void _CloseOnExitInfoDismissHandler(const winrt::Windows::Foundation::IInspectable& sender, const winrt::Windows::Foundation::IInspectable& args) const;
        void _KeyboardServiceWarningInfoDismissHandler(const winrt::Windows::Foundation::IInspectable& sender, const winrt::Windows::Foundation::IInspectable& args) const;
        static bool _IsMessageDismissed(const winrt::Microsoft::Terminal::Settings::Model::InfoBarMessage& message);
        static void _DismissMessage(const winrt::Microsoft::Terminal::Settings::Model::InfoBarMessage& message);

        void _updateThemeColors();
        void _updateThemeColors(bool highContrast);
        void _updateAllTabCloseButtons();
        void _updatePaneResources(const winrt::Windows::UI::Xaml::ElementTheme& requestedTheme);

        safe_void_coroutine _ControlCompletionsChangedHandler(const winrt::Windows::Foundation::IInspectable sender, const winrt::Microsoft::Terminal::Control::CompletionsChangedEventArgs args);

        void _OpenSuggestions(const Microsoft::Terminal::Control::TermControl& sender, Windows::Foundation::Collections::IVector<winrt::Microsoft::Terminal::Settings::Model::Command> commandsCollection, winrt::TerminalApp::SuggestionsMode mode, winrt::hstring filterText);

        void _ShowWindowChangedHandler(const IInspectable sender, const winrt::Microsoft::Terminal::Control::ShowWindowArgs args);
        Windows::Foundation::IAsyncAction _SearchMissingCommandHandler(const IInspectable sender, const winrt::Microsoft::Terminal::Control::SearchMissingCommandEventArgs args);
        static Windows::Foundation::IAsyncOperation<Windows::Foundation::Collections::IVectorView<winrt::Microsoft::Management::Deployment::MatchResult>> _FindPackageAsync(hstring query);

        void _WindowSizeChanged(const IInspectable sender, const winrt::Microsoft::Terminal::Control::WindowSizeChangedEventArgs args);
        void _windowPropertyChanged(const IInspectable& sender, const winrt::Windows::UI::Xaml::Data::PropertyChangedEventArgs& args);

        void _onTabDragStarting(const winrt::Microsoft::UI::Xaml::Controls::TabView& sender, const winrt::Microsoft::UI::Xaml::Controls::TabViewTabDragStartingEventArgs& e);
        void _OnTabStripDragStarting(const winrt::Windows::Foundation::IInspectable& sender, const TerminalApp::TabStripDragStartingEventArgs& e);
        void _OnTabDragStartingCore(const winrt::Microsoft::UI::Xaml::Controls::TabViewItem& tab, const winrt::Windows::ApplicationModel::DataTransfer::DataPackage& data);
        void _onTabStripDragOver(const winrt::Windows::Foundation::IInspectable& sender, const winrt::Windows::UI::Xaml::DragEventArgs& e);
        void _onTabStripDrop(winrt::Windows::Foundation::IInspectable sender, winrt::Windows::UI::Xaml::DragEventArgs e);
        void _onTabDroppedOutside(winrt::Windows::Foundation::IInspectable sender, winrt::Microsoft::UI::Xaml::Controls::TabViewTabDroppedOutsideEventArgs e);
        void _OnTabStripDroppedOutside(const winrt::Windows::Foundation::IInspectable& sender, const TerminalApp::TabStripDroppedOutsideEventArgs& e);
        void _OnTabDroppedOutsideCore();

        void _DetachPaneFromWindow(std::shared_ptr<Pane> pane, const winrt::com_ptr<Tab>& sourceTab, uint64_t firstPaneContentId = 0);
        void _DetachTabFromWindow(const winrt::com_ptr<Tab>& tabImpl);
        void _MoveContent(std::vector<winrt::Microsoft::Terminal::Settings::Model::ActionAndArgs>&& actions,
                          const winrt::hstring& windowName,
                          const uint32_t tabIndex,
                          const winrt::com_ptr<Tab>& sourceTab,
                          const std::shared_ptr<Pane>& sourcePane,
                          const std::optional<winrt::Windows::Foundation::Point>& dragPoint = std::nullopt);
        bool _AttachTransferredContent(TerminalPage& source, const winrt::com_ptr<Tab>& sourceTab, const std::shared_ptr<Pane>& sourcePane,
                                       Windows::Foundation::Collections::IVector<Microsoft::Terminal::Settings::Model::ActionAndArgs> actions, uint32_t tabIndex);
        struct ReceivingContentTransfer
        {
            winrt::com_ptr<Tab> sourceTab;
            Tab::VisibilityMap paneVisibility;
            bool restoringKeptTab{ false };
            uint64_t firstContentId{ 0 };
            uint32_t actionIndex{ 0 };
            // Reader-thread callbacks may publish only after UI ownership commits.
            std::shared_ptr<std::atomic<bool>> publication{ std::make_shared<std::atomic<bool>>(false) };
            std::unordered_set<std::string> sessionIds;
            std::vector<std::function<void()>> afterCommit;
            std::unordered_map<uint64_t, winrt::TerminalApp::AgentPaneContent> sourceAgents;
            std::vector<Microsoft::Terminal::Control::TermControl> controls;
            std::vector<winrt::com_ptr<Tab>> tabs;
            std::vector<std::pair<winrt::TerminalApp::AgentPaneContent, winrt::TerminalApp::AgentPaneContent>> agents;
        };
        ReceivingContentTransfer* _receivingContentTransfer{ nullptr };
        enum class ContentTransferStage
        {
            BeforeClaim,
            ControlAttached,
            BeforeFirstPaneInsertion,
            BeforeSplitInsertion,
        };
        // Friend-accessible deterministic failure injection; never configured by production.
        std::function<void(ContentTransferStage, uint64_t, uint32_t)> _contentTransferTestHook;
        void _CheckpointContentTransfer(ContentTransferStage stage, uint64_t contentId = 0);
        void _sendDraggedTabToWindow(const winrt::hstring& windowId, const uint32_t tabIndex, std::optional<winrt::Windows::Foundation::Point> dragPoint);

        void _PopulateContextMenu(const Microsoft::Terminal::Control::TermControl& control, const Microsoft::UI::Xaml::Controls::CommandBarFlyout& sender, const bool withSelection);
        void _PopulateQuickFixMenu(const Microsoft::Terminal::Control::TermControl& control, const Windows::UI::Xaml::Controls::MenuFlyout& sender);
        void _PopulateWorkspaceFlyout();
        winrt::Windows::UI::Xaml::Controls::MenuFlyout _CreateRunAsAdminFlyout(int profileIndex);

        winrt::Microsoft::Terminal::Control::TermControl _senderOrActiveControl(const winrt::Windows::Foundation::IInspectable& sender);
        winrt::com_ptr<Tab> _senderOrFocusedTab(const IInspectable& sender);

        void _activePaneChanged(winrt::TerminalApp::Tab tab, Windows::Foundation::IInspectable args);
        safe_void_coroutine _doHandleSuggestions(Microsoft::Terminal::Settings::Model::SuggestionsArgs realArgs);

        void _SendDesktopNotification(const winrt::hstring& tabTitle, const winrt::hstring& body, const winrt::com_ptr<Tab>& tab, const winrt::TerminalApp::IPaneContent& content);

#pragma region ActionHandlers
        // These are all defined in AppActionHandlers.cpp
#define ON_ALL_ACTIONS(action) DECLARE_ACTION_HANDLER(action);
        ALL_SHORTCUT_ACTIONS
        INTERNAL_SHORTCUT_ACTIONS
#undef ON_ALL_ACTIONS
#pragma endregion

        friend class TerminalAppLocalTests::TabTests;
        friend class TerminalAppLocalTests::SettingsTests;
    };
}

namespace winrt::TerminalApp::factory_implementation
{
    BASIC_FACTORY(TerminalPage);
    BASIC_FACTORY(WindowListEntry);
}
