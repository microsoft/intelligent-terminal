
// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"
#include "TerminalPage.h"
#include "ProgramStatusPresentation.h"
#include "ProgressPresentation.h"
#include "TabStrip.h"
#include "TabHeaderControl.h"
#include "CommandPalette.h"

#include <filesystem>
#include <iomanip>
#include <icu.h>
#include <Shlwapi.h>
#include <winrt/Windows.Globalization.NumberFormatting.h>

#include <json/json.h>
#include <TerminalCore/ControlKeyStates.hpp>
#include <TerminalThemeHelpers.h>
#include <ScopedResourceLoader.h>
#include <til/hash.h>
#include <til/unicode.h>
#include <Utils.h>

#include "../../types/inc/ColorFix.hpp"
#include "../../types/inc/utils.hpp"
#include "../WinRTUtils/inc/WtExeUtils.h"
#include "../inc/AcpModelUtils.h"
#include "../inc/AgentAvailability.h"
#include "../inc/AgentRegistry.h"
#include "../inc/AgentIconUtils.h"
#include "../inc/AgentProfileUtils.h"
#include "../inc/CustomAgentId.h"
#include "../inc/NewTabMenuUtils.h"
#include "../inc/AgentPolicy.h"
#include "../inc/AgentPaneBackend.h"
#include "../inc/AgentSourceUtils.h"
#include "../inc/AgentYoloPolicy.h"
#include "../inc/RtlHelper.h"
#include "../inc/WtaProcess.h"
#include "../TerminalSettingsAppAdapterLib/TerminalSettings.h"
#include "../inc/CustomModelProviderUtils.h"
#include "AgentPaneContent.h"
#include "AgentPaneDragStash.h"
#include "ContentTransfer.h"
#include "ContentManager.h"
#include "AgentPaneLog.h"
#include "AgentSessionTelemetry.h"
#include "AgentPolicyTelemetry.h"
#include "App.h"
#include "AppLogic.h"
#include "DebugTapConnection.h"
#include "FreOverlay.h"
#include "FreLayoutMetrics.h"
#include "../inc/AgentPaneRestore.h"
#include "../inc/WindowPersistence.h"
#include "MarkdownPaneContent.h"
#include "Remoting.h"
#include "ScratchpadContent.h"
#include "SettingsPaneContent.h"
#include "SharedWta.h"
#include "SnippetsPaneContent.h"
#include "TabRowControl.h"
#include "TerminalSettingsCache.h"

#include "LaunchPositionRequest.g.cpp"
#include "WindowListEntry.g.cpp"
#include "WindowListRequest.g.cpp"
#include "RenameWindowRequestedArgs.g.cpp"
#include "OpenWindowRequestedArgs.g.cpp"
#include "RequestMoveContentArgs.g.cpp"
#include "TerminalPage.g.cpp"

using namespace winrt;
using namespace winrt::Microsoft::Management::Deployment;
using namespace winrt::Microsoft::Terminal::Control;
using namespace winrt::Microsoft::Terminal::Settings::Model;
using namespace winrt::Microsoft::Terminal::TerminalConnection;
using namespace winrt::Microsoft::Terminal;
using namespace winrt::Windows::ApplicationModel::DataTransfer;
using namespace winrt::Windows::Foundation::Collections;
using namespace winrt::Windows::System;
using namespace winrt::Windows::UI;
using namespace winrt::Windows::UI::Core;
using namespace winrt::Windows::UI::Text;
using namespace winrt::Windows::UI::Xaml::Controls;
using namespace winrt::Windows::UI::Xaml;
using namespace winrt::Windows::UI::Xaml::Media;
namespace AgentPolicy = ::Microsoft::Terminal::Settings::Model::AgentPolicy;
namespace AgentYoloPolicy = ::Microsoft::Terminal::Settings::Model::AgentYoloPolicy;

// Keep direct pane dismissal disabled until split-pane chrome exposes the same affordance.
static constexpr bool PaneDismissActionsEnabled = false;
using namespace ::TerminalApp;
using namespace ::Microsoft::Console;
using namespace ::Microsoft::Terminal::Core;
using namespace std::chrono_literals;

static constexpr double railMin = 180.0;
static constexpr double railMax = 480.0;
static constexpr double railCollapsedWidth = 46.0;
static constexpr auto sidebarHistoryMasterRecoveryTimeout = std::chrono::seconds{ 15 };
static constexpr auto sidebarHistoryFastRefreshInterval = std::chrono::seconds{ 5 };
static constexpr auto sidebarHistoryRefreshInterval = std::chrono::seconds{ 60 };

#define HOOKUP_ACTION(action) _actionDispatch->action({ this, &TerminalPage::_Handle##action });

namespace winrt
{
    namespace MUX = Microsoft::UI::Xaml;
    namespace WUX = Windows::UI::Xaml;
    using IInspectable = Windows::Foundation::IInspectable;
    using VirtualKeyModifiers = Windows::System::VirtualKeyModifiers;
}

namespace clipboard
{
    static SRWLOCK lock = SRWLOCK_INIT;

    struct ClipboardHandle
    {
        explicit ClipboardHandle(bool open) :
            _open{ open }
        {
        }

        ~ClipboardHandle()
        {
            if (_open)
            {
                ReleaseSRWLockExclusive(&lock);
                CloseClipboard();
            }
        }

        explicit operator bool() const noexcept
        {
            return _open;
        }

    private:
        bool _open = false;
    };

    ClipboardHandle open(HWND hwnd)
    {
        // Turns out, OpenClipboard/CloseClipboard are not thread-safe whatsoever,
        // and on CloseClipboard, the GetClipboardData handle may get freed.
        // The problem is that WinUI also uses OpenClipboard (through WinRT which uses OLE),
        // and so even with this mutex we can still crash randomly if you copy something via WinUI.
        // Makes you wonder how many Windows apps are subtly broken, huh.
        AcquireSRWLockExclusive(&lock);

        bool success = false;

        // OpenClipboard may fail to acquire the internal lock --> retry.
        for (DWORD sleep = 10;; sleep *= 2)
        {
            if (OpenClipboard(hwnd))
            {
                success = true;
                break;
            }
            // 10 iterations
            if (sleep > 10000)
            {
                break;
            }
            Sleep(sleep);
        }

        if (!success)
        {
            ReleaseSRWLockExclusive(&lock);
        }

        return ClipboardHandle{ success };
    }

    void write(wil::zwstring_view text, std::string_view html, std::string_view rtf)
    {
        static const auto regular = [](const UINT format, const void* src, const size_t bytes) {
            wil::unique_hglobal handle{ THROW_LAST_ERROR_IF_NULL(GlobalAlloc(GMEM_MOVEABLE, bytes)) };

            const auto locked = GlobalLock(handle.get());
            memcpy(locked, src, bytes);
            GlobalUnlock(handle.get());

            THROW_LAST_ERROR_IF_NULL(SetClipboardData(format, handle.get()));
            handle.release();
        };
        static const auto registered = [](const wchar_t* format, const void* src, size_t bytes) {
            const auto id = RegisterClipboardFormatW(format);
            if (!id)
            {
                LOG_LAST_ERROR();
                return;
            }
            regular(id, src, bytes);
        };

        EmptyClipboard();

        if (!text.empty())
        {
            // As per: https://learn.microsoft.com/en-us/windows/win32/dataxchg/standard-clipboard-formats
            //   CF_UNICODETEXT: [...] A null character signals the end of the data.
            // --> We add +1 to the length. This works because .c_str() is null-terminated.
            regular(CF_UNICODETEXT, text.c_str(), (text.size() + 1) * sizeof(wchar_t));
        }

        if (!html.empty())
        {
            registered(L"HTML Format", html.data(), html.size());
        }

        if (!rtf.empty())
        {
            registered(L"Rich Text Format", rtf.data(), rtf.size());
        }
    }

    winrt::hstring read()
    {
        // This handles most cases of pasting text as the OS converts most formats to CF_UNICODETEXT automatically.
        if (const auto handle = GetClipboardData(CF_UNICODETEXT))
        {
            const wil::unique_hglobal_locked lock{ handle };
            const auto str = static_cast<const wchar_t*>(lock.get());
            if (!str)
            {
                return {};
            }

            const auto maxLen = GlobalSize(handle) / sizeof(wchar_t);
            const auto len = wcsnlen(str, maxLen);
            return winrt::hstring{ str, gsl::narrow_cast<uint32_t>(len) };
        }

        // We get CF_HDROP when a user copied a file with Ctrl+C in Explorer and pastes that into the terminal (among others).
        if (const auto handle = GetClipboardData(CF_HDROP))
        {
            const wil::unique_hglobal_locked lock{ handle };
            const auto drop = static_cast<HDROP>(lock.get());
            if (!drop)
            {
                return {};
            }

            const auto cap = DragQueryFileW(drop, 0, nullptr, 0);
            if (cap == 0)
            {
                return {};
            }

            auto buffer = winrt::impl::hstring_builder{ cap };
            const auto len = DragQueryFileW(drop, 0, buffer.data(), cap + 1);
            if (len == 0)
            {
                return {};
            }

            return buffer.to_hstring();
        }

        return {};
    }
} // namespace clipboard

namespace winrt::TerminalApp::implementation
{
    static std::optional<winrt::guid> _TryParsePaneSessionId(std::string_view value) noexcept;
    static winrt::hstring _BuildAgentResumeCommandline(std::string_view cliSource, std::string_view agentSessionId);
    static winrt::hstring _ResolveEffectiveLanguage(const winrt::Microsoft::Terminal::Settings::Model::GlobalAppSettings& globals);
    static std::wstring _FormatOverrideShortcutText(VirtualKeyModifiers modifiers);

    TerminalPage::TerminalPage(TerminalApp::WindowProperties properties, const TerminalApp::ContentManager& manager) :
        _tabs{ winrt::single_threaded_observable_vector<TerminalApp::Tab>() },
        _mruTabs{ winrt::single_threaded_observable_vector<TerminalApp::Tab>() },
        _manager{ manager },
        _hostingHwnd{},
        _WindowProperties{ std::move(properties) }
    {
        InitializeComponent();
        BottomBarRoot().ActualThemeChanged([weakThis{ get_weak() }](auto&&, auto&&) {
            if (const auto page = weakThis.get())
            {
                page->_UpdateBottomBarState();
            }
        });
        _WindowProperties.PropertyChanged({ get_weak(), &TerminalPage::_windowPropertyChanged });
        _keepRunningTabsChangedToken = winrt::get_self<implementation::ContentManager>(_manager)->KeepRunningTabsChanged(
            [weakThis{ get_weak() }](auto&&, auto&&) {
                if (const auto page = weakThis.get())
                {
                    page->_UpdateSidebarHistoryCurrentSession();
                }
            });
        _paneWindowChangedToken = winrt::get_self<implementation::ContentManager>(_manager)->PaneWindowChanged(
            [weakThis{ get_weak() }](const winrt::guid& paneId, const uint64_t ownerWindowId) {
                if (const auto page = weakThis.get(); page && page->_tabStrip)
                {
                    const auto currentWindowId = page->_WindowProperties.WindowId();
                    const auto strip = winrt::get_self<implementation::TabStrip>(page->_tabStrip);
                    strip->UpdateHistoryPaneOwnership([&](const winrt::hstring& rowPaneId) -> std::optional<bool> {
                        if (_TryParsePaneSessionId(winrt::to_string(rowPaneId)) == paneId)
                        {
                            return currentWindowId != 0 && ownerWindowId != 0 && currentWindowId != ownerWindowId;
                        }
                        return std::nullopt;
                    });
                    page->_ApplyTabListProjection();
                }
            });
        _agentCompletionChangedToken = winrt::get_self<implementation::ContentManager>(_manager)->AgentCompletionChanged(
            [weakThis{ get_weak() }](const winrt::guid& paneId) {
                if (const auto page = weakThis.get())
                {
                    page->_AgentCompletionChanged(paneId);
                }
            });
    }

    TerminalPage::~TerminalPage()
    {
        winrt::get_self<implementation::ContentManager>(_manager)->KeepRunningTabsChanged(_keepRunningTabsChangedToken);
        winrt::get_self<implementation::ContentManager>(_manager)->PaneWindowChanged(_paneWindowChangedToken);
        winrt::get_self<implementation::ContentManager>(_manager)->AgentCompletionChanged(_agentCompletionChangedToken);
        _sidebarIntroductionShuttingDown = true;
        _ReleaseSidebarIntroduction(false);
        if (_sidebarIntroductionTimer)
        {
            _sidebarIntroductionTimer.Stop();
        }
        _StopSidebarHistoryRefreshTimer();
        if constexpr (Feature_RichTabProviders::IsEnabled())
        {
            std::vector<::Microsoft::Terminal::RichTab::Provider::ProviderBroker::AttachmentId> attachments;
            {
                std::lock_guard lock{ _richTabAttachmentsMutex };
                attachments.reserve(_richTabAttachments.size());
                for (const auto& [_, attachment] : _richTabAttachments)
                {
                    attachments.emplace_back(attachment.id);
                }
                _richTabAttachments.clear();
            }
            auto& broker = ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::Instance();
            for (const auto attachment : attachments)
            {
                broker.Detach(attachment);
            }
        }

        auto& sharedWta = winrt::TerminalApp::implementation::SharedWta::Instance();
        for (const auto& retirement : _pendingAgentRetirements)
        {
            sharedWta.ReleaseRetirementContinuation(retirement.first);
        }

        // wta-helper processes are conpty children of TermControl and so
        // are torn down by the standard pane teardown path. No per-page
        // wta-process watch state to disarm here (removed in Phase 5).
    }

    // Method Description:
    // - implements the IInitializeWithWindow interface from shobjidl_core.
    // - We're going to use this HWND as the owner for the ConPTY windows, via
    //   ConptyConnection::ReparentWindow. We need this for applications that
    //   call GetConsoleWindow, and attempt to open a MessageBox for the
    //   console. By marking the conpty windows as owned by the Terminal HWND,
    //   the message box will be owned by the Terminal window as well.
    //   - see GH#2988
    HRESULT TerminalPage::Initialize(HWND hwnd)
    {
        if (!_hostingHwnd.has_value())
        {
            // GH#13211 - if we haven't yet set the owning hwnd, reparent all the controls now.
            for (const auto& tab : _tabs)
            {
                if (auto tabImpl{ _GetTabImpl(tab) })
                {
                    tabImpl->GetRootPane()->WalkTree([&](auto&& pane) {
                        if (const auto& term{ pane->GetTerminalControl() })
                        {
                            term.OwningHwnd(reinterpret_cast<uint64_t>(hwnd));
                        }
                    });
                }
                // We don't need to worry about resetting the owning hwnd for the
                // SUI here. GH#13211 only repros for a defterm connection, where
                // the tab is spawned before the window is created. It's not
                // possible to make a SUI tab like that, before the window is
                // created. The SUI could be spawned as a part of a window restore,
                // but that would still work fine. The window would be created
                // before restoring previous tabs in that scenario.
            }
        }

        _hostingHwnd = hwnd;
        return S_OK;
    }

    // INVARIANT: This needs to be called on OUR UI thread!
    void TerminalPage::SetSettings(CascadiaSettings settings, bool needRefreshUI)
    {
        assert(Dispatcher().HasThreadAccess());
        const bool firstLoad = (_settings == nullptr);
        if (firstLoad)
        {
            // Create this only on the first time we load the settings.
            _terminalSettingsCache = std::make_shared<TerminalSettingsCache>(settings);
        }
        const auto requestedTabLayout = settings.GlobalSettings().TabLayout();
        _settings = settings;
        _SyncNativeAgentStatusMode();
        if (!firstLoad)
        {
            if (const auto overlay = FreOverlayElement();
                overlay && overlay.Visibility() == Visibility::Visible)
            {
                overlay.UpdateSettings(_settings);
            }
        }
        if (!firstLoad && needRefreshUI)
        {
            const auto generation =
                winrt::TerminalApp::implementation::SharedWta::Instance().GetSettingsGeneration(settings);
            _settingsReloadRequestId =
                "settings-" +
                std::to_string(generation) +
                "-";
        }

        // Seed the agent-settings baseline on first load so that later
        // in-memory mutations (e.g. the bottom-bar agent selector click,
        // which mutates AcpAgent *before* reconciling settings) are
        // correctly diffed against the startup state. Without this, the
        // very first reconciliation would take the lazy
        // "seed-and-skip" branch with the *already-mutated* value and the
        // real reconciliation would never run.
        if (firstLoad)
        {
            _lastAgentSettings = _CaptureAgentSettingsSnapshot();
            _agentSettingsSnapshotInitialized = true;
        }

        // Shell-integration reconcile (silent, background).
        //
        // Fires on first-load AND whenever EffectiveAutoErrorDetectionEnabled
        // changes between settings reloads. This handles two cases that
        // the explicit FRE/Settings-Save install paths miss:
        //
        //   1. Toggle-OFF: previously a no-op, leaving our $PROFILE block
        //      in place. We now call UninstallForTarget to strip it.
        //   2. Roaming/sync: a synced settings.json arriving on a fresh
        //      machine never triggered an install because no user action
        //      ran. First-load reconcile installs based on an explicit
        //      setting value (sync delivers one). When no explicit value
        //      exists (truly fresh user), first-load is a no-op and the
        //      FRE / Settings Save flow remains the consent path.
        //
        // Install/Uninstall are both idempotent — when the on-disk state
        // already matches the desired state they return alreadyInstalled
        // and do no I/O beyond a read. Safe to call every reload.
        {
            const bool currentDetection = _settings.GlobalSettings().EffectiveAutoErrorDetectionEnabled();
            const bool hasExplicit = _settings.GlobalSettings().HasAutoErrorDetectionEnabled();
            const bool isFirstLoad = !_autoErrorDetectionSnapshotInitialized;
            // First load gating:
            //   - explicit value present (true or false, e.g. roaming-synced settings.json,
            //     or local user has already saved) -> reconcile, which installs or removes
            //     to match the user's expressed intent.
            //   - no explicit value (fresh user, default true) -> do NOT install just because
            //     the default is true. The FRE / Settings Save flow is the explicit consent
            //     path for first-time PowerShell profile mutation.
            // Subsequent reloads: fire on any change (so explicit toggle in Settings works
            // even when transitioning back to the default value) AND on the false->true
            // transition of explicit-ness (covers a user/sync adding the explicit key while
            // the effective value happens to match the previously-defaulted value).
            const bool effectiveChanged = (_lastAutoErrorDetectionEnabled != currentDetection);
            const bool explicitTurnedOn = (!_lastAutoErrorDetectionHasExplicit && hasExplicit);
            const bool shouldReconcile = isFirstLoad ? hasExplicit : (effectiveChanged || explicitTurnedOn);
            _lastAutoErrorDetectionEnabled = currentDetection;
            _lastAutoErrorDetectionHasExplicit = hasExplicit;
            _autoErrorDetectionSnapshotInitialized = true;
            if (shouldReconcile)
            {
                // Publish latest desired state BEFORE spawning the
                // coroutine so the eventual locked re-read picks it up.
                _shellIntegrationDesiredEnabled.store(currentDetection, std::memory_order_release);
                _ReconcileShellIntegration();
            }
        }

        // Hot-reload of runtime agent config (autofix gate, delegate
        // agent/model, and model catalogs). When any of these change between settings
        // reloads we push a single consolidated `agent_config_changed`
        // event to the running wta-helper(s) so they update in place,
        // WITHOUT tearing down and restarting the agent pane. This is the
        // unified dispatch for non-binding runtime settings. Agent identity
        // and ACP model changes go through _ReconcileAgentSettings in
        // _RefreshUIForSettingsReload so unready helpers can be recreated
        // before the settings snapshot advances.
        _EmitAgentRuntimeConfigIfChanged();

        // Make sure to call SetCommands before _RefreshUIForSettingsReload.
        // SetCommands will make sure the KeyChordText of Commands is updated, which needs
        // to happen before the Settings UI is reloaded and tries to re-read those values.
        if (const auto p = CommandPaletteElement())
        {
            p.SetActionMap(_settings.ActionMap());
        }

        if (needRefreshUI)
        {
            _RefreshUIForSettingsReload();
        }

        if (!firstLoad && _tabRow)
        {
            const bool applied = _ApplyTabLayout(requestedTabLayout);
            if (const auto infoBar = FindName(L"TabLayoutRestartInfoBar").try_as<MUX::Controls::InfoBar>())
            {
                infoBar.IsOpen(!applied);
            }
        }

        _ApplySidebarFilterSettings();

        // Upon settings update we reload the system settings for scrolling as well.
        // TODO: consider reloading this value periodically.
        _systemRowsToScroll = _ReadSystemRowsToScroll();
    }

    bool TerminalPage::IsRunningElevated() const noexcept
    {
        // GH#2455 - Make sure to try/catch calls to Application::Current,
        // because that _won't_ be an instance of TerminalApp::App in the
        // LocalTests
        try
        {
            return Application::Current().as<TerminalApp::App>().Logic().IsRunningElevated();
        }
        CATCH_LOG();
        return false;
    }
    bool TerminalPage::CanDragDrop() const noexcept
    {
        try
        {
            return Application::Current().as<TerminalApp::App>().Logic().CanDragDrop();
        }
        CATCH_LOG();
        return true;
    }

    void TerminalPage::Create()
    {
        // Hookup the key bindings
        _HookupKeyBindings(_settings.ActionMap());

        Command sessionsCommand;
        sessionsCommand.ActionAndArgs(ActionAndArgs{ ShortcutAction::OpenAgentSessions, nullptr });
        const auto sessionsLabel = sessionsCommand.Name();
        SessionToggleLabel().Text(sessionsLabel);
        Automation::AutomationProperties::SetName(SessionToggleButton(), sessionsLabel);

        _tabContent = this->TabContent();
        _tabRow = this->TabRow();
        _tabView = _tabRow.TabView();
        _tabStrip = this->VerticalTabStrip();
        GettingFocus([weakThis{ get_weak() }](auto&&, const WUX::Input::GettingFocusEventArgs& args) {
            if (const auto page = weakThis.get())
            {
                page->_sidebarKeyboardEntry.Preparing(
                    page->_IsSidebarElement(args.OldFocusedElement()),
                    page->_IsSidebarElement(args.NewFocusedElement()),
                    args.InputDevice() == WUX::Input::FocusInputDeviceKind::Keyboard || page->_sidebarKeyboardAction);
            }
        });
        GotFocus([weakThis{ get_weak() }](auto&&, const WUX::RoutedEventArgs& args) {
            if (const auto page = weakThis.get(); page && page->_sidebarKeyboardEntry.Focused(page->_IsSidebarElement(args.OriginalSource())))
            {
                TraceLoggingWrite(
                    g_hTerminalAppProvider,
                    "SidebarKeyboardEntered",
                    TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                    TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
            }
        });
        _sidebarPaneFocusStop = WUX::Controls::Button{};
        _sidebarPaneFocusStop.IsTabStop(false);
        _sidebarPaneFocusStop.IsHitTestVisible(false);
        _sidebarPaneFocusStop.HorizontalAlignment(WUX::HorizontalAlignment::Stretch);
        _sidebarPaneFocusStop.VerticalAlignment(WUX::VerticalAlignment::Stretch);
        _sidebarPaneFocusStop.Background(WUX::Media::SolidColorBrush{ Windows::UI::Colors::Transparent() });
        _sidebarPaneFocusStop.BorderThickness(WUX::Thickness{});
        _sidebarPaneFocusStop.FocusVisualMargin(WUX::Thickness{});
        Automation::AutomationProperties::SetAutomationId(_sidebarPaneFocusStop, L"SidebarShellPaneFocusStop");
        Automation::AutomationProperties::SetName(_sidebarPaneFocusStop, RS_(L"ShellPaneFocusStopName"));
        Automation::AutomationProperties::SetHelpText(_sidebarPaneFocusStop, RS_(L"ShellPaneFocusStopHelpText"));
        _sidebarPaneFocusStop.LostFocus([weakThis{ get_weak() }](const auto&, const auto&) {
            if (const auto page = weakThis.get())
            {
                page->_sidebarPaneFocusStop.IsTabStop(false);
            }
        });
        _sidebarPaneFocusStop.Click([weakThis{ get_weak() }](const auto&, const auto&) {
            if (const auto page = weakThis.get())
            {
                if (const auto shell = page->_sidebarPaneFocusShell.get())
                {
                    page->_TryFocusSidebarInput(shell);
                }
            }
        });
        _sidebarPaneFocusStop.KeyDown({ get_weak(), &TerminalPage::_KeyDownHandler });
        AgentToggleButton().KeyDown({ get_weak(), &TerminalPage::_KeyDownHandler });
        DiagnosticsButton().KeyDown({ get_weak(), &TerminalPage::_KeyDownHandler });
        _tabStrip.PreviewKeyDown({ get_weak(), &TerminalPage::_SidebarTabFocusKeyDown });
        _tabStrip.PreviewKeyDown({ get_weak(), &TerminalPage::_SidebarF6FocusKeyDown });
        _tabRow.PreviewKeyDown({ get_weak(), &TerminalPage::_SidebarF6FocusKeyDown });
        winrt::get_self<implementation::TabRowControl>(_tabRow)->VerticalTitleBarContent().PreviewKeyDown(
            { get_weak(), &TerminalPage::_SidebarF6FocusKeyDown });
        winrt::get_self<implementation::TabRowControl>(_tabRow)->VerticalRailToggleButton().PreviewKeyDown(
            { get_weak(), &TerminalPage::_SidebarTabFocusKeyDown });
        winrt::get_self<implementation::TabRowControl>(_tabRow)->VerticalRailToggleButton().PreviewKeyDown(
            { get_weak(), &TerminalPage::_SidebarF6FocusKeyDown });
        AgentToggleButton().PreviewKeyDown({ get_weak(), &TerminalPage::_SidebarTabFocusKeyDown });
        AgentToggleButton().PreviewKeyDown({ get_weak(), &TerminalPage::_SidebarF6FocusKeyDown });
        DiagnosticsButton().PreviewKeyDown({ get_weak(), &TerminalPage::_SidebarTabFocusKeyDown });
        DiagnosticsButton().PreviewKeyDown({ get_weak(), &TerminalPage::_SidebarF6FocusKeyDown });
        _tabContent.PreviewKeyDown({ get_weak(), &TerminalPage::_SidebarTabFocusKeyDown });
        _tabContent.PreviewKeyDown({ get_weak(), &TerminalPage::_SidebarF6FocusKeyDown });
        winrt::get_self<implementation::TabStrip>(_tabStrip)->SetAgentCompletionResolver(
            [weakThis{ get_weak() }](const TerminalApp::TabStripHistoryItem& item) {
                const auto page = weakThis.get();
                return page && page->_HistoryItemHasUnreadCompletion(item);
            });
        _ApplySidebarFilterSettings();
        auto tabRowImpl = winrt::get_self<implementation::TabRowControl>(_tabRow);
        _rearranging = false;
        _hasTitlebarHost = _settings.GlobalSettings().ShowTabsInTitlebar();

        const auto language = _ResolveEffectiveLanguage(_settings.GlobalSettings());
        _isRightToLeft = ::Microsoft::Terminal::RtlHelper::IsRtlLocale(language);
        const auto flowDirection = _isRightToLeft ? FlowDirection::RightToLeft : FlowDirection::LeftToRight;
        _tabRow.FlowDirection(flowDirection);
        _tabStrip.FlowDirection(flowDirection);
        BottomBarRoot().FlowDirection(flowDirection);
        if (const auto titlebar = tabRowImpl->VerticalTitleBarContent().try_as<FrameworkElement>())
        {
            titlebar.FlowDirection(flowDirection);
        }

        // Spec A §1: layout is driven by the tabLayout global setting.
        if (_settings.GlobalSettings().TabLayout() == TabLayout::Vertical)
        {
            _tabRow.IsVerticalLayout(true);
        }
        // Cache the layout mode so the routing helpers (_tabItems /
        // _selectedTabItem) don't have to reach into _tabRow on every call.
        _isVerticalLayout = _tabRow.IsVerticalLayout();
        _isVerticalRailCollapsed = _startupSidebarCollapsed.value_or(_settings.GlobalSettings().SidebarCollapsed());
        // SetSettings captures the runtime baseline before Create applies the layout.
        _lastAgentRuntimeConfig.sessionsInSidebar = _isVerticalLayout;

        _ApplyVerticalLayoutReshape(true);
        if (_isVerticalLayout)
        {
            _tabStrip.IsRailCollapsed(_isVerticalRailCollapsed);
            _SetVerticalRailColumnWidth(_isVerticalRailCollapsed ? railCollapsedWidth : _verticalRailWidth);
        }

        const auto canDragDrop = CanDragDrop();

        _tabView.CanReorderTabs(canDragDrop);
        _tabView.CanDragTabs(canDragDrop);
        _tabView.TabDragStarting({ get_weak(), &TerminalPage::_TabDragStarted });
        _tabView.TabDragCompleted({ get_weak(), &TerminalPage::_TabDragCompleted });

        _horizontalNewTabButton = tabRowImpl->NewTabButton();
        _verticalNewTabButton = tabRowImpl->VerticalNewTabButton();
        _newTabButton = _isVerticalLayout ? _verticalNewTabButton : _horizontalNewTabButton;
        _workspaceFlyout = tabRowImpl->WorkspaceFlyout();
        _workspaceDropdown = tabRowImpl->WorkspaceDropdown();

        // Set the initial workspace name from the window name.
        // Use raw WindowName() so unnamed windows show no text.
        _tabRow.WorkspaceName(_WindowProperties.WindowName());

        // Rebuild the workspace flyout each time it opens so it always
        // reflects the latest set of persisted workspaces.
        _workspaceFlyout.Opening([weakThis{ get_weak() }](auto&&, auto&&) {
            if (auto page{ weakThis.get() })
            {
                page->_PopulateWorkspaceFlyout();
            }
        });

        _UpdateTabLayoutHost();
        _highContrastChangedRevoker = Windows::UI::ViewManagement::AccessibilitySettings{}.HighContrastChanged(auto_revoke, [weakThis{ get_weak() }, dispatcher{ Dispatcher() }](auto&&, auto&&) {
            try
            {
                dispatcher.RunAsync(Windows::UI::Core::CoreDispatcherPriority::Normal, [weakThis]() {
                    if (const auto self = weakThis.get())
                    {
                        self->_updateThemeColors();
                    }
                });
            }
            CATCH_LOG();
        });
        _updateThemeColors();

        // Initialize the state of the CloseButtonOverlayMode property of
        // our TabView, to match the tab.showCloseButton property in the theme.
        if (const auto theme = _settings.GlobalSettings().CurrentTheme())
        {
            const auto visibility = theme.Tab() ? theme.Tab().ShowCloseButton() : Settings::Model::TabCloseButtonVisibility::Always;

            _tabItemMiddleClickHookEnabled = visibility == Settings::Model::TabCloseButtonVisibility::Never;

            switch (visibility)
            {
            case Settings::Model::TabCloseButtonVisibility::Never:
                _tabView.CloseButtonOverlayMode(MUX::Controls::TabViewCloseButtonOverlayMode::Auto);
                break;
            case Settings::Model::TabCloseButtonVisibility::Hover:
                _tabView.CloseButtonOverlayMode(MUX::Controls::TabViewCloseButtonOverlayMode::OnPointerOver);
                break;
            default:
                _tabView.CloseButtonOverlayMode(MUX::Controls::TabViewCloseButtonOverlayMode::Always);
                break;
            }
        }

        // Hookup our event handlers to the ShortcutActionDispatch
        _RegisterActionCallbacks();

        //Event Bindings (Early)
        const auto registerNewTabButton = [weakThis{ get_weak() }](const MUX::Controls::SplitButton& button) {
            button.Click([weakThis](auto&&, auto&&) {
                if (auto page{ weakThis.get() })
                {
                    TraceLoggingWrite(
                        g_hTerminalAppProvider,
                        "NewTabMenuDefaultButtonClicked",
                        TraceLoggingDescription("Event emitted when the default button from the new tab split button is invoked"),
                        TraceLoggingValue(page->NumberOfTabs(), "TabCount", "The count of tabs currently opened in this window"),
                        TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                        TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));

                    page->_OpenNewTerminalViaDropdown(NewTerminalArgs());
                }
            });
            button.Drop([weakThis](const auto& sender, const auto& args) {
                if (const auto page{ weakThis.get() })
                {
                    page->_NewTerminalByDrop(sender, args);
                }
            });
        };
        registerNewTabButton(_horizontalNewTabButton);
        registerNewTabButton(_verticalNewTabButton);
        _tabView.SelectionChanged({ this, &TerminalPage::_OnTabSelectionChanged });
        _tabView.TabCloseRequested({ this, &TerminalPage::_OnTabCloseRequested });
        _tabView.TabItemsChanged({ this, &TerminalPage::_OnTabItemsChanged });

        _tabView.TabDragStarting({ this, &TerminalPage::_onTabDragStarting });
        _tabView.TabStripDragOver({ this, &TerminalPage::_onTabStripDragOver });
        _tabView.TabStripDrop({ this, &TerminalPage::_onTabStripDrop });
        _tabView.TabDroppedOutside({ this, &TerminalPage::_onTabDroppedOutside });

        // Both controls remain alive for the lifetime of the page. Register
        // both event surfaces once so a settings reload can switch layouts
        // without accumulating duplicate handlers.
        _tabStrip.CanReorderTabs(canDragDrop);
        _tabStrip.CanDragTabs(canDragDrop);
        _tabStrip.TabDragCompleted({ get_weak(), &TerminalPage::_TabDragCompleted });
        _tabStrip.SelectionChanged({ this, &TerminalPage::_OnTabStripSelectionChanged });
        _tabStrip.TabCloseRequested({ this, &TerminalPage::_OnTabStripCloseRequested });
        _tabStrip.TabItemsChanged({ this, &TerminalPage::_OnTabItemsChanged });
        _tabStrip.TabDragStarting({ this, &TerminalPage::_OnTabStripDragStarting });
        _tabStrip.TabStripDragOver({ this, &TerminalPage::_onTabStripDragOver });
        _tabStrip.TabStripDrop({ this, &TerminalPage::_onTabStripDrop });
        _tabStrip.TabDroppedOutside({ this, &TerminalPage::_OnTabStripDroppedOutside });
        _tabStrip.TabRenameRequested([weakThis{ get_weak() }](auto&&, const auto& args) {
            if (const auto page = weakThis.get())
            {
                if (const auto tab = page->_GetTabByTabViewItem(args.Tab()))
                {
                    if (const auto tabImpl = page->_GetTabImpl(tab))
                    {
                        tabImpl->ActivateTabRenamer();
                    }
                }
            }
        });
        winrt::get_self<implementation::TabStrip>(_tabStrip)->HeaderTitleChangeRequested([weakThis = get_weak()](const auto& item, const auto& title) {
            if (const auto page = weakThis.get())
            {
                if (const auto tab = page->_GetTabByTabViewItem(item))
                {
                    page->_GetTabImpl(tab)->SetTabText(title);
                }
            }
        });
        _tabStrip.TabFocusRequested([weakThis{ get_weak() }](auto&&, const auto& args) {
            if (const auto page = weakThis.get())
            {
                if (const auto tab = page->_GetTabByTabViewItem(args.Tab()))
                {
                    const auto tabImpl = page->_GetTabImpl(tab);
                    const auto content = tab.Content();
                    uint32_t contentIndex{};
                    const auto isDisplayed = content &&
                                             page->_tabContent.Children().IndexOf(content, contentIndex) &&
                                             content.Opacity() == 1.0 &&
                                             content.IsHitTestVisible();
                    if (!isDisplayed)
                    {
                        if (page->_selectedTabItem() == tab.TabViewItem())
                        {
                            page->_UpdatedSelectedTab(tab);
                        }
                        else if (const auto index = page->_GetTabIndex(tab))
                        {
                            page->_SelectTab(*index);
                        }
                    }
                    tabImpl->RequestFocusActiveControl.raise();
                }
            }
        });
        _tabStrip.PaneActivationRequested([weakThis{ get_weak() }](auto&&, const auto& args) {
            if (const auto page = weakThis.get())
            {
                page->_ActivatePaneFromTabStrip(args);
            }
        });
        _tabStrip.PaneCloseRequested([weakThis{ get_weak() }](auto&&, const auto& args) {
            if (const auto page = weakThis.get())
            {
                page->_ClosePaneFromTabStrip(args);
            }
        });
        _tabStrip.FilterChanged([weakThis{ get_weak() }](const auto& sender, auto&&) {
            if (const auto page = weakThis.get())
            {
                page->_tabFilterMode = sender.FilterMode();
                page->_ApplyTabListProjection();
                page->_UpdateRecentAgentSessionsVisibility();
            }
        });
        _tabStrip.SidebarFilters().PropertyChanged({ get_weak(), &TerminalPage::_OnSidebarFilterSettingsChanged });
        _tabStrip.SearchActivationRequested([weakThis{ get_weak() }](auto&&, auto&&) {
            if (const auto page = weakThis.get())
            {
                page->_suppressTabFocusRequests = true;
                for (const auto& tab : page->_tabs)
                {
                    if (const auto tabImpl = page->_GetTabImpl(tab))
                    {
                        tabImpl->CancelTabRename();
                    }
                }
                page->_DismissTabContextMenus();
                if (page->_tabColorPicker)
                {
                    page->_tabColorPicker.Hide();
                }
                page->Dispatcher().RunAsync(CoreDispatcherPriority::Low, [weakPage = page->get_weak()]() {
                    if (const auto currentPage = weakPage.get())
                    {
                        currentPage->_suppressTabFocusRequests = false;
                    }
                });
            }
        });
        _tabStrip.SearchChanged([weakThis{ get_weak() }](const auto& sender, auto&&) {
            if (const auto page = weakThis.get())
            {
                const auto wasSearchActive = page->_tabSearchActive;
                const auto wasAgentScopeEffective = page->_IsAgentScopeEffective();
                page->_tabSearchActive = sender.SearchActive();
                page->_tabSearchQuery = sender.SearchQuery();
                page->_ApplyTabListProjection(nullptr, wasAgentScopeEffective != page->_IsAgentScopeEffective());
                page->_UpdateRecentAgentSessionsVisibility();
                page->_suppressTabFocusRequests = false;
                if (!wasSearchActive && page->_IsTabSearchEffective())
                {
                    TraceLoggingWrite(
                        g_hTerminalAppProvider,
                        "SidebarSearchOpened",
                        TraceLoggingDescription("User opened sidebar tab search"),
                        TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                        TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
                }
            }
        });
        winrt::get_self<implementation::TabStrip>(_tabStrip)->GroupExpansionChanged([weakThis{ get_weak() }](auto&&, const auto& item) {
            if (const auto page = weakThis.get(); page && page->_IsTabSearchEffective())
            {
                if (const auto tab = page->_GetTabByTabViewItem(item))
                {
                    page->_ApplyTabListProjection(tab, false);
                }
            }
        });
        _tabStrip.KeyDown({ get_weak(), &TerminalPage::_KeyDownHandler });
        _tabStrip.PreviewKeyDown({ get_weak(), &TerminalPage::_SidebarNavigationKeyDown });
        _tabRow.PreviewKeyDown({ get_weak(), &TerminalPage::_SidebarNavigationKeyDown });
        winrt::get_self<implementation::TabStrip>(_tabStrip)->DisplayOptionsKeyDown([weakThis{ get_weak() }](auto&&, const auto& e) {
            if (const auto page = weakThis.get(); page && page->_isVerticalLayout && !e.Handled())
            {
                page->_DispatchKeyEvent(e, KeyDispatchScope::SidebarFilters);
            }
        });
        _tabStrip.HistoryActivationRequested([weakThis{ get_weak() }](auto&&, const auto& args) {
            if (const auto page = weakThis.get(); page && args)
            {
                page->_ActivateSidebarHistoryItem(args.Item());
            }
        });
        winrt::get_self<implementation::TabStrip>(_tabStrip)->HistoryProjectionChanged([weakThis{ get_weak() }]() {
            if (const auto page = weakThis.get())
            {
                page->_UpdateSidebarHistoryCurrentSession();
            }
        });
        if constexpr (Feature_RichTabProviders::IsEnabled())
        {
            constexpr std::string_view gitStatusProviderId{ "com.microsoft.intelligent-terminal.git-status" };
            auto& richTabBroker = ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::Instance();
            richTabBroker.SetFieldDisplayNames(
                gitStatusProviderId,
                {
                    { "agentStatus", winrt::to_string(RS_(L"VerticalTabsMetadataStatus/Text")) },
                    { "workingDirectory", winrt::to_string(RS_(L"VerticalTabsMetadataWorkingDirectory/Text")) },
                    { "repository", winrt::to_string(RS_(L"VerticalTabsMetadataRepository/Text")) },
                    { "branch", winrt::to_string(RS_(L"VerticalTabsMetadataBranch/Text")) },
                    { "changes", winrt::to_string(RS_(L"VerticalTabsMetadataChanges/Text")) },
                });
            if (const auto fields = richTabBroker.VisibleFields(gitStatusProviderId))
            {
                const auto contains = [&](const std::string_view field) {
                    return std::find(fields->begin(), fields->end(), field) != fields->end();
                };
                _tabStrip.RichTabAgentStatusVisible(contains("agentStatus"));
                _tabStrip.RichTabWorkingDirectoryVisible(contains("workingDirectory"));
                _tabStrip.RichTabRepositoryVisible(contains("repository"));
                _tabStrip.RichTabBranchVisible(contains("branch"));
                _tabStrip.RichTabChangesVisible(contains("changes"));
            }
            _richTabVisibleFields = _SelectedRichTabVisibleFields();
            _LogSidebarRowFieldsTelemetry("Launch");
            _tabStrip.VisibleFieldsChanged([weakThis{ get_weak() }](const auto&, auto&&) {
                if (const auto page = weakThis.get())
                {
                    const auto fields = page->_SelectedRichTabVisibleFields();
                    const auto changed = page->_richTabVisibleFields != fields;
                    page->_richTabVisibleFields = fields;
                    auto& broker = ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::Instance();
                    std::vector<::Microsoft::Terminal::RichTab::Provider::ProviderBroker::AttachmentId> attachments;
                    {
                        std::lock_guard lock{ page->_richTabAttachmentsMutex };
                        attachments.reserve(page->_richTabAttachments.size());
                        for (const auto& [_, attachment] : page->_richTabAttachments)
                        {
                            attachments.emplace_back(attachment.id);
                        }
                    }
                    for (const auto attachment : attachments)
                    {
                        broker.SetVisibleFields(attachment, "com.microsoft.intelligent-terminal.git-status", fields);
                    }
                    if (changed)
                    {
                        page->_LogSidebarRowFieldsTelemetry("UserChange");
                    }
                    for (const auto& runtime : page->_RuntimeTabs())
                    {
                        if (const auto tab = page->_GetTabImpl(runtime))
                        {
                            page->_UpdateProgramStatusForTab(*tab);
                            page->_RefreshTabStripPaneItems(tab);
                        }
                    }
                    if (page->_tabStrip.RichTabAgentStatusVisible() || page->_RichTabCwdDependentFieldsVisible())
                    {
                        page->_RequestAgentSnapshotRefresh();
                    }
                }
            });
        }
        else
        {
            winrt::get_self<implementation::TabStrip>(_tabStrip)->RichTabMetadataControlsVisible(false);
        }
        _tabRow.RailCollapseRequested({ this, &TerminalPage::_OnVerticalRailCollapseRequested });
        _tabStrip.RailCollapseRequested({ this, &TerminalPage::_OnVerticalRailCollapseRequested });
        _tabStrip.CompactNewTabRequested([weakThis{ get_weak() }](auto&&, auto&&) {
            if (const auto page = weakThis.get(); page && page->_isVerticalLayout && !page->_changingTabLayout)
            {
                page->_OpenNewTerminalViaDropdown(NewTerminalArgs());
            }
        });
        _tabStrip.CompactNewTabMenuRequested([weakThis{ get_weak() }](auto&&, const auto& anchor) {
            if (const auto page = weakThis.get(); page && page->_isVerticalLayout && !page->_changingTabLayout)
            {
                if (const auto target = anchor.try_as<WUX::FrameworkElement>())
                {
                    page->_newTabButton.Flyout().ShowAt(target);
                }
            }
        });
        _CreateNewTabFlyout();

        _UpdateTabWidthMode();

        // Settings AllowDependentAnimations will affect whether animations are
        // enabled application-wide, so we don't need to check it each time we
        // want to create an animation.
        WUX::Media::Animation::Timeline::AllowDependentAnimations(!_settings.GlobalSettings().DisableAnimations());

        // Once the page is actually laid out on the screen, trigger all our
        // startup actions. Things like Panes need to know at least how big the
        // window will be, so they can subdivide that space.
        //
        // _OnFirstLayout will remove this handler so it doesn't get called more than once.
        _layoutUpdatedRevoker = _tabContent.LayoutUpdated(winrt::auto_revoke, { get_weak(), &TerminalPage::_OnFirstLayout });

        _isAlwaysOnTop = _settings.GlobalSettings().AlwaysOnTop();
        _showTabsFullscreen = _settings.GlobalSettings().ShowTabsFullscreen();

        // DON'T set up Toasts/TeachingTips here. They should be loaded and
        // initialized the first time they're opened, in whatever method opens
        // them.

        _tabRow.ShowElevationShield(IsRunningElevated() && _settings.GlobalSettings().ShowAdminShield());

        // Apply the ShowWorkspacesButton theme setting.
        if (const auto theme = _settings.GlobalSettings().CurrentTheme())
        {
            _tabRow.ShowWorkspacesButton(theme.Window() ? theme.Window().ShowWorkspacesButton() : true);
        }

        _adjustProcessPriorityThrottled = std::make_shared<ThrottledFunc<>>(
            DispatcherQueue::GetForCurrentThread(),
            til::throttled_func_options{
                .delay = std::chrono::milliseconds{ 100 },
                .debounce = true,
                .trailing = true,
            },
            [=]() {
                _adjustProcessPriority();
            });
    }

    Windows::UI::Xaml::Automation::Peers::AutomationPeer TerminalPage::OnCreateAutomationPeer()
    {
        return Automation::Peers::FrameworkElementAutomationPeer(*this);
    }

    // Method Description:
    // - This is a bit of trickiness: If we're running unelevated, and the user
    //   passed in only --elevate actions, the we don't _actually_ want to
    //   restore the layouts here. We're not _actually_ about to create the
    //   window. We're simply going to toss the commandlines
    // Arguments:
    // - <none>
    // Return Value:
    // - true if we're not elevated but all relevant pane-spawning actions are elevated
    bool TerminalPage::ShouldImmediatelyHandoffToElevated(const CascadiaSettings& settings) const
    {
        if (_startupActions.empty() || _startupConnection || IsRunningElevated())
        {
            // No point in handing off if we got no startup actions, or we're already elevated.
            // Also, we shouldn't need to elevate handoff ConPTY connections.
            assert(!_startupConnection);
            return false;
        }

        // Check that there's at least one action that's not just an elevated newTab action.
        for (const auto& action : _startupActions)
        {
            // Only new terminal panes will be requesting elevation.
            NewTerminalArgs newTerminalArgs{ nullptr };

            if (action.Action() == ShortcutAction::NewTab)
            {
                const auto& args{ action.Args().try_as<NewTabArgs>() };
                if (args)
                {
                    newTerminalArgs = args.ContentArgs().try_as<NewTerminalArgs>();
                }
                else
                {
                    // This was a nt action that didn't have any args. The default
                    // profile may want to be elevated, so don't just early return.
                }
            }
            else if (action.Action() == ShortcutAction::SplitPane)
            {
                const auto& args{ action.Args().try_as<SplitPaneArgs>() };
                if (args)
                {
                    newTerminalArgs = args.ContentArgs().try_as<NewTerminalArgs>();
                }
                else
                {
                    // This was a nt action that didn't have any args. The default
                    // profile may want to be elevated, so don't just early return.
                }
            }
            else
            {
                // This was not a new tab or split pane action.
                // This doesn't affect the outcome
                continue;
            }

            // It's possible that newTerminalArgs is null here.
            // GetProfileForArgs should be resilient to that.
            const auto profile{ settings.GetProfileForArgs(newTerminalArgs) };
            if (profile.Elevate())
            {
                continue;
            }

            // The profile didn't want to be elevated, and we aren't elevated.
            // We're going to open at least one tab, so return false.
            return false;
        }
        return true;
    }

    // Method Description:
    // - Escape hatch for immediately dispatching requests to elevated windows
    //   when first launched. At this point in startup, the window doesn't exist
    //   yet, XAML hasn't been started, but we need to dispatch these actions.
    //   We can't just go through ProcessStartupActions, because that processes
    //   the actions async using the XAML dispatcher (which doesn't exist yet)
    // - DON'T CALL THIS if you haven't already checked
    //   ShouldImmediatelyHandoffToElevated. If you're thinking about calling
    //   this outside of the one place it's used, that's probably the wrong
    //   solution.
    // Arguments:
    // - settings: the settings we should use for dispatching these actions. At
    //   this point in startup, we hadn't otherwise been initialized with these,
    //   so use them now.
    // Return Value:
    // - <none>
    void TerminalPage::HandoffToElevated(const CascadiaSettings& settings)
    {
        if (_startupActions.empty())
        {
            return;
        }

        // Hookup our event handlers to the ShortcutActionDispatch
        _settings = settings;
        _HookupKeyBindings(_settings.ActionMap());
        _RegisterActionCallbacks();

        for (const auto& action : _startupActions)
        {
            // only process new tabs and split panes. They're all going to the elevated window anyways.
            if (action.Action() == ShortcutAction::NewTab || action.Action() == ShortcutAction::SplitPane)
            {
                _actionDispatch->DoAction(action);
            }
        }
    }

    safe_void_coroutine TerminalPage::_NewTerminalByDrop(const Windows::Foundation::IInspectable&, winrt::Windows::UI::Xaml::DragEventArgs e)
    try
    {
        const auto data = e.DataView();
        if (!data.Contains(StandardDataFormats::StorageItems()))
        {
            co_return;
        }

        const auto weakThis = get_weak();
        const auto items = co_await data.GetStorageItemsAsync();
        const auto strongThis = weakThis.get();
        if (!strongThis)
        {
            co_return;
        }

        TraceLoggingWrite(
            g_hTerminalAppProvider,
            "NewTabByDragDrop",
            TraceLoggingDescription("Event emitted when the user drag&drops onto the new tab button"),
            TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
            TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));

        for (const auto& item : items)
        {
            auto directory = item.Path();

            std::filesystem::path path(std::wstring_view{ directory });
            if (!std::filesystem::is_directory(path))
            {
                directory = winrt::hstring{ path.parent_path().native() };
            }

            NewTerminalArgs args;
            args.StartingDirectory(directory);
            _OpenNewTerminalViaDropdown(args);
        }
    }
    CATCH_LOG()

    // Method Description:
    // - This method is called once command palette action was chosen for dispatching
    //   We'll use this event to dispatch this command.
    // Arguments:
    // - command - command to dispatch
    // Return Value:
    // - <none>
    void TerminalPage::_OnDispatchCommandRequested(const IInspectable& sender, const Microsoft::Terminal::Settings::Model::Command& command)
    {
        const auto& actionAndArgs = command.ActionAndArgs();
        _actionDispatch->DoAction(sender, actionAndArgs);
    }

    // Method Description:
    // - This method is called once command palette command line was chosen for execution
    //   We'll use this event to create a command line execution command and dispatch it.
    // Arguments:
    // - command - command to dispatch
    // Return Value:
    // - <none>
    void TerminalPage::_OnCommandLineExecutionRequested(const IInspectable& /*sender*/, const winrt::hstring& commandLine)
    {
        ExecuteCommandlineArgs args{ commandLine };
        ActionAndArgs actionAndArgs{ ShortcutAction::ExecuteCommandline, args };
        _actionDispatch->DoAction(actionAndArgs);
    }

    // Method Description:
    // - This method is called when the user submits a foreground agent prompt
    //   from the command palette (? prefix). Opens or reuses an agent pane
    //   and sends the prompt to it.
    // Arguments:
    // - prompt - the user's agent prompt text
    // Return Value:
    // - <none>
    void TerminalPage::_OnAgentForegroundPromptRequested(const IInspectable& /*sender*/, const winrt::hstring& prompt)
    {
        _agentPaneLog("_OnAgentForegroundPromptRequested: prompt='" + winrt::to_string(prompt) + "' empty=" + (prompt.empty() ? "true" : "false"));
        if (!prompt.empty())
        {
            _DelegatePromptToAgent(prompt);
        }
        // Empty ? is a no-op. Use >Toggle AI assistant (openAgentPane action) to open the agent pane.
    }

    // Method Description:
    // - This method is called when the user submits a background agent task
    //   from the command palette (& prefix). Currently a stub that will be
    //   connected to the Background Task Manager (C9) in a future change.
    // Arguments:
    // - prompt - the user's background task prompt text
    // Return Value:
    // - <none>
    void TerminalPage::_OnAgentBackgroundTaskRequested(const IInspectable& /*sender*/, const winrt::hstring& /*prompt*/)
    {
        // TODO: Route to Background Task Manager (C9) when available.
        // For now, this is a no-op stub. Future implementation will:
        // 1. Submit the prompt to the Background Task Manager
        // 2. Show a status indicator in the tab bar
        // 3. Deliver results via toast notification on completion
    }

    // Method Description:
    // - Auto-detects a Host agent that WTA can launch by iterating the
    //   GPO-filtered built-in list against WTA's authoritative probe.
    // Arguments:
    // - <none>
    // Return Value:
    // - The bare agent id (e.g. "copilot", "claude") of the first found
    //   CLI, or empty string if none found.  Callers must pass the result
    //   through _BuildAgentCommandLine to get a launchable command.
    winrt::hstring TerminalPage::_DetectAgentCli() const
    {
        // Walk the policy-filtered agent list so we never auto-detect an
        // agent that is blocked by GPO.  FilteredAcpAgents() returns only
        // agents whose id passes AgentPolicy::IsAgentAllowed(); when no
        // AllowedAgents policy is configured it returns all built-in agents.
        namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
        const auto availableAgents = ::Microsoft::Terminal::AgentAvailability::ProbeHostAgentIds();
        for (const auto& agent : Reg::FilteredAcpAgents())
        {
            if (availableAgents.contains(std::wstring{ agent.id }))
            {
                return winrt::hstring{ agent.id };
            }
        }
        return winrt::hstring{};
    }

    // Method Description:
    // - Auto-detects the WTA (Windows Terminal Agent) executable by searching
    //   the system PATH. WTA is the preferred way to launch agents because it
    //   handles protocol config injection, giving agents access to Windows Terminal
    //   tools (pane management, capture-pane, etc.) via the Terminal Protocol (wtcli).
    // Arguments:
    // - <none>
    // Return Value:
    // - The full path to wta.exe, or empty string if not found.
    winrt::hstring TerminalPage::_DetectWtaPath() const
    {
        const auto modulePath = std::filesystem::path{ wil::GetModuleFileNameW<std::wstring>(nullptr) };
        const auto moduleDir = modulePath.parent_path();

        // 1. Check for wta.exe next to the running module (packaged / installed
        //    scenario).  A co-located wta.exe inherits the package identity of
        //    the Terminal process, which is required for COM activation.
        {
            const auto sibling = moduleDir / L"wta.exe";
            std::error_code ec;
            if (std::filesystem::exists(sibling, ec))
            {
                return winrt::hstring{ sibling.lexically_normal().wstring() };
            }
        }

        // 2. Walk up from the running module to find a local dev build.
        //    This is the fallback for development when wta.exe is not
        //    co-located with the Terminal binary.
        auto cursor = moduleDir;
        while (!cursor.empty())
        {
            for (const auto& relative : {
                     std::filesystem::path{ L"tools\\wta\\target\\debug\\wta.exe" },
                     std::filesystem::path{ L"tools\\wta\\target\\release\\wta.exe" },
                 })
            {
                const auto candidate = cursor / relative;
                std::error_code ec;
                if (std::filesystem::exists(candidate, ec))
                {
                    return winrt::hstring{ candidate.lexically_normal().wstring() };
                }
            }

            const auto parent = cursor.parent_path();
            if (parent == cursor)
            {
                break;
            }
            cursor = parent;
        }

        // 3. Fall back to system PATH.
        wchar_t buffer[MAX_PATH];
        if (SearchPathW(nullptr, L"wta", L".exe", MAX_PATH, buffer, nullptr) > 0)
        {
            return winrt::hstring{ buffer };
        }

        return winrt::hstring{};
    }

    // Look up a foreground or kept tab by its StableId. Returns
    // nullptr if no tab has that id.
    winrt::com_ptr<Tab> TerminalPage::_FindTabByStableId(const winrt::hstring& stableId) const
    {
        if (stableId.empty())
        {
            return {};
        }
        for (const auto& tab : _RuntimeTabs())
        {
            if (auto tabImpl = _GetTabImpl(tab))
            {
                if (tabImpl->StableId() == stableId)
                {
                    return tabImpl;
                }
            }
        }
        return {};
    }

    SplitDirection TerminalPage::_AgentPanePositionToSplitDirection(const winrt::hstring& position)
    {
        if (position == L"bottom")
            return SplitDirection::Down;
        if (position == L"top" || position == L"up")
            return SplitDirection::Up;
        if (position == L"left")
            return SplitDirection::Left;
        return SplitDirection::Right;
    }

    winrt::hstring TerminalPage::_SplitDirectionToAgentPanePosition(const SplitDirection direction)
    {
        switch (direction)
        {
        case SplitDirection::Up:
            return winrt::hstring{ L"top" };
        case SplitDirection::Down:
            return winrt::hstring{ L"bottom" };
        case SplitDirection::Left:
            return winrt::hstring{ L"left" };
        case SplitDirection::Right:
            return winrt::hstring{ L"right" };
        default:
            // `Automatic` carries no side, so the caller falls back to the
            // configured position rather than guessing one.
            return winrt::hstring{};
        }
    }

    winrt::hstring TerminalPage::_AgentPanePositionToContentPosition(const winrt::hstring& position)
    {
        return position == L"up" ? winrt::hstring{ L"top" } : position;
    }

    // ── First-run experience ──────────────────────────────────────────────

    bool TerminalPage::_IsFreRequired() const
    {
        return !ApplicationState::SharedInstance().AgentFreCompleted();
    }

    void TerminalPage::_SetFreChromeVisible(const bool visible)
    {
        _freChromeVisible = visible;
        const auto visibility = visible ? Visibility::Visible : Visibility::Collapsed;
        _tabRow.Visibility(visibility);

        const auto tabRowImpl = winrt::get_self<implementation::TabRowControl>(_tabRow);
        if (const auto verticalTitlebar = tabRowImpl->VerticalTitleBarContent())
        {
            verticalTitlebar.Visibility(visibility);
        }

        if (!visible)
        {
            _tabStrip.Visibility(Visibility::Collapsed);
        }
        else
        {
            _UpdateTabView();
        }
    }

    void TerminalPage::_ShowFreOverlay()
    {
        if (auto overlay = FindName(L"FreOverlayElement").try_as<winrt::TerminalApp::FreOverlay>())
        {
            overlay.Initialize(_settings);
            overlay.Completed({ get_weak(), &TerminalPage::_OnFreCompleted });
            overlay.Visibility(Visibility::Visible);

            // Focus the Next button so Enter triggers it immediately.
            // Also announce the page title to screen readers via
            // RaiseNotificationEvent so Narrator reads it on entry.
            // Dispatched at Low priority so it runs after all pending layout.
            Dispatcher().RunAsync(winrt::Windows::UI::Core::CoreDispatcherPriority::Low,
                                  [weak = get_weak()]() {
                                      auto self = weak.get();
                                      if (!self)
                                          return;
                                      if (auto overlay = self->FreOverlayElement())
                                      {
                                          if (auto nextBtn = overlay.FindName(L"NextButton").try_as<Controls::Button>())
                                          {
                                              nextBtn.Focus(FocusState::Programmatic);

                                              // Announce page title to screen readers
                                              if (auto peer = winrt::Windows::UI::Xaml::Automation::Peers::FrameworkElementAutomationPeer::FromElement(nextBtn))
                                              {
                                                  peer.RaiseNotificationEvent(
                                                      winrt::Windows::UI::Xaml::Automation::Peers::AutomationNotificationKind::Other,
                                                      winrt::Windows::UI::Xaml::Automation::Peers::AutomationNotificationProcessing::ImportantMostRecent,
                                                      RS_(L"FreOverlay_WelcomeTitle/Text"),
                                                      L"FreWelcomeAnnouncement");
                                              }
                                          }
                                      }
                                  });

            // Hide tab creation and sidebar chrome while the wizard owns the
            // window. Native caption buttons remain available.
            _SetFreChromeVisible(false);
        }
    }

    void TerminalPage::_OnFreCompleted(const winrt::TerminalApp::FreOverlay& sender,
                                       const winrt::Windows::Foundation::IInspectable& /*args*/)
    {
        if (const auto impl = winrt::get_self<implementation::FreOverlay>(sender))
        {
            _pendingFreAutoInstallCopilot = impl->ShouldAutoInstallCopilotAfterCompletion();
        }

        // Hide the FRE overlay
        if (auto overlay = FreOverlayElement())
        {
            overlay.Visibility(Visibility::Collapsed);
        }

        // Apply the FRE choice before deferred startup creates the first tab.
        const auto layoutApplied = _ApplyTabLayout(_settings.GlobalSettings().TabLayout());
        if (const auto infoBar = FindName(L"TabLayoutRestartInfoBar").try_as<MUX::Controls::InfoBar>())
        {
            infoBar.IsOpen(!layoutApplied);
        }

        // Persist: never show FRE again
        winrt::get_self<implementation::TabStrip>(_tabStrip)->SetHistoryExpanded(false);
        ApplicationState::SharedInstance().AgentFreCompleted(true);
        _SetFreChromeVisible(true);

        // Flush settings to disk (FreOverlay already wrote to GlobalSettings
        // via _OnSaveButtonClick; if the user closed without saving, defaults
        // are used).
        _lastAgentSettings = _CaptureAgentSettingsSnapshot();
        try
        {
            _settings.WriteSettingsToDisk();
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
        }

        // Execute deferred startup actions — tab creation was postponed until
        // FRE completed so a blocking Node bootstrap can update PATH first.
        // Agent-pane visibility is settled after the outermost startup replay;
        // opening it here can race a later persisted-pane restore.
        _pendingFreEnsureAgentPaneVisible = true;
        if (_deferredStartupConnection)
        {
            CreateTabFromConnection(std::move(_deferredStartupConnection));
        }
        else if (!_deferredStartupActions.empty())
        {
            ProcessStartupActions(std::move(_deferredStartupActions));
        }
        else
        {
            // No deferred actions — open a default tab.
            _OpenNewTab(nullptr);
            _ScheduleStartupStructureSettled();
        }
    }

    // Repositions agent panes (one per tab) to match each tab's runtime
    // override or the global AgentPanePosition fallback.
    void TerminalPage::_RepositionAgentPanes()
    {
        const auto globalPosition = _settings.GlobalSettings().AgentPanePosition();
        for (const auto& tab : _tabs)
        {
            if (auto tabImpl = _GetTabImpl(tab))
            {
                const auto position = tabImpl->EffectiveAgentPanePosition(globalPosition);
                const auto splitDirection = _AgentPanePositionToSplitDirection(position);
                if (const auto rootPane = tabImpl->GetRootPane())
                {
                    rootPane->RepositionAgentPane(splitDirection);
                    _RefreshTabStripPaneItems(tabImpl);
                }
                if (const auto agentContent = tabImpl->FindAgentPaneContent())
                {
                    agentContent.SetAgentPanePosition(_AgentPanePositionToContentPosition(position));
                }
            }
        }
    }

    // Check if this is a custom agent ID (starts with "custom:").
    static bool _IsCustomAgentId(const winrt::hstring& id)
    {
        return winrt::to_string(id).starts_with("custom:");
    }

    bool TerminalPage::_IsBuiltinAgentProviderId(const std::string_view id)
    {
        return std::ranges::any_of(
            ::Microsoft::Terminal::Settings::Model::AgentRegistry::BuiltinAcpAgents,
            [&](const auto& agent) {
                return ::Microsoft::Terminal::Settings::Model::AgentRegistry::AgentIdEquals(
                    agent.id,
                    winrt::to_hstring(id));
            });
    }

    bool TerminalPage::_ShouldUseIncomingAgentProvider(const std::string_view existingProviderId,
                                                       const std::string_view incomingProviderId)
    {
        return incomingProviderId.empty() ||
               !_IsBuiltinAgentProviderId(existingProviderId) ||
               _IsBuiltinAgentProviderId(incomingProviderId);
    }

    bool TerminalPage::_ShouldReplaceReportedAgentState(const _RichTabAgentInfo& existing, const _RichTabAgentInfo& incoming)
    {
        const auto sameSession = existing.sessionId == incoming.sessionId && existing.paneSessionId == incoming.paneSessionId;
        if (sameSession && !_ShouldUseIncomingAgentProvider(existing.providerId, incoming.providerId))
        {
            return false;
        }
        if (sameSession && !existing.providerId.empty() && _IsBuiltinAgentProviderId(incoming.providerId) && !_IsBuiltinAgentProviderId(existing.providerId))
        {
            return true;
        }
        return !existing.lastActivityAtMs ||
               !incoming.lastActivityAtMs ||
               incoming.lastActivityAtMs >= existing.lastActivityAtMs;
    }

    bool TerminalPage::_ShouldReplaceSnapshotAgentState(const _RichTabAgentInfo& existing, const _RichTabAgentInfo& incoming, const _RichTabAgentInfo* lastReceived)
    {
        if (existing.sessionId == incoming.sessionId && existing.paneSessionId == incoming.paneSessionId)
        {
            if (!_ShouldUseIncomingAgentProvider(existing.providerId, incoming.providerId))
            {
                return false;
            }
            if (_IsBuiltinAgentProviderId(incoming.providerId) && !_IsBuiltinAgentProviderId(existing.providerId))
            {
                return true;
            }
        }
        if (existing.lastActivityAtMs && incoming.lastActivityAtMs &&
            existing.lastActivityAtMs != incoming.lastActivityAtMs)
        {
            return incoming.lastActivityAtMs > existing.lastActivityAtMs;
        }
        if (lastReceived)
        {
            const auto matches = [&](const auto& info) {
                return info.sessionId == lastReceived->sessionId &&
                       info.providerId == lastReceived->providerId &&
                       info.paneSessionId == lastReceived->paneSessionId;
            };
            if (matches(incoming) != matches(existing))
            {
                return matches(incoming);
            }
            if (matches(incoming))
            {
                const auto incomingIsKnownState = incoming.lastActivityAtMs == lastReceived->lastActivityAtMs && incoming.status == lastReceived->status;
                const auto existingIsKnownState = existing.lastActivityAtMs == lastReceived->lastActivityAtMs && existing.status == lastReceived->status;
                if (incomingIsKnownState != existingIsKnownState)
                {
                    return incomingIsKnownState;
                }
            }
        }
        return std::tie(existing.lastActivityAtMs, existing.providerId, existing.sessionId, existing.status) <
               std::tie(incoming.lastActivityAtMs, incoming.providerId, incoming.sessionId, incoming.status);
    }

    TerminalPage::_RichTabAgentStatusSnapshot TerminalPage::_BuildAgentStatusSnapshot(const std::vector<_RichTabAgentInfo>& rows, const std::unordered_map<winrt::guid, _RichTabAgentInfo>& lastReceivedByPane)
    {
        using Reports = std::pair<std::optional<_RichTabAgentInfo>, std::optional<_RichTabAgentInfo>>;
        std::unordered_map<std::optional<winrt::guid>, std::unordered_map<std::string, Reports>> sessionsByPane;
        for (const auto& row : rows)
        {
            if (row.modeEpoch)
            {
                continue;
            }
            const auto known = row.paneSessionId ? lastReceivedByPane.find(*row.paneSessionId) : lastReceivedByPane.end();
            const auto preferred = known != lastReceivedByPane.end() ? &known->second : nullptr;
            auto& [identified, stateWithoutProvider] = sessionsByPane[row.paneSessionId][row.sessionId];
            auto& selected = row.providerId.empty() ? stateWithoutProvider : identified;
            if (!selected || _ShouldReplaceSnapshotAgentState(*selected, row, preferred))
            {
                selected = row;
            }
        }
        _RichTabAgentStatusSnapshot snapshot;
        for (const auto& [paneId, sessions] : sessionsByPane)
        {
            const auto known = paneId ? lastReceivedByPane.find(*paneId) : lastReceivedByPane.end();
            const auto preferred = known != lastReceivedByPane.end() ? &known->second : nullptr;
            for (const auto& [sessionId, reports] : sessions)
            {
                const auto& [identified, stateWithoutProvider] = reports;
                auto state = identified ? *identified : *stateWithoutProvider;
                if (!identified && preferred && preferred->sessionId == sessionId)
                {
                    state.providerId = preferred->providerId;
                }
                if (identified && stateWithoutProvider)
                {
                    auto untyped = *stateWithoutProvider;
                    untyped.providerId = identified->providerId;
                    if (_ShouldReplaceSnapshotAgentState(state, untyped, preferred))
                    {
                        state = std::move(untyped);
                    }
                }
                if (!sessionId.empty())
                {
                    const auto session = snapshot.bySession.find(sessionId);
                    if (session == snapshot.bySession.end() ||
                        _ShouldReplaceSnapshotAgentState(session->second, state, preferred))
                    {
                        snapshot.bySession.insert_or_assign(sessionId, state);
                    }
                }
                if (paneId)
                {
                    const auto existing = snapshot.byPane.find(*paneId);
                    if (existing == snapshot.byPane.end() || _ShouldReplaceSnapshotAgentState(existing->second, state, preferred))
                    {
                        snapshot.byPane.insert_or_assign(*paneId, state);
                    }
                }
            }
        }
        for (const auto& row : rows)
        {
            if (row.modeEpoch && row.paneSessionId)
            {
                snapshot.byPane.insert_or_assign(*row.paneSessionId, row);
            }
        }
        return snapshot;
    }

    using SelectedCustomModel = std::pair<
        winrt::Microsoft::Terminal::Settings::Model::CustomModelProvider,
        winrt::Microsoft::Terminal::Settings::Model::CustomModel>;

    static std::optional<SelectedCustomModel> _FindSelectedCustomModel(
        const winrt::Microsoft::Terminal::Settings::Model::GlobalAppSettings& globals)
    {
        std::wstring providerId;
        std::wstring modelId;
        if (!::Microsoft::Terminal::CustomModels::TryParseSelectionId(
                std::wstring_view{ globals.CustomModelSelection() },
                providerId,
                modelId))
        {
            return std::nullopt;
        }

        for (const auto& provider : globals.CustomModelProviders())
        {
            if (provider.Id() != providerId)
            {
                continue;
            }
            if (!::Microsoft::Terminal::CustomModels::IsSupportedApiContract(
                    std::wstring_view{ provider.ApiContract() }))
            {
                return std::nullopt;
            }
            for (const auto& model : provider.Models())
            {
                if (model.Id() == modelId)
                {
                    return SelectedCustomModel{ provider, model };
                }
            }
        }
        return std::nullopt;
    }

    static std::optional<::Microsoft::Terminal::CustomModels::LaunchConfiguration> _CaptureCustomModelLaunchConfiguration(
        const winrt::Microsoft::Terminal::Settings::Model::GlobalAppSettings& globals)
    {
        if (const auto custom = _FindSelectedCustomModel(globals))
        {
            const auto& [provider, model] = *custom;
            return ::Microsoft::Terminal::CustomModels::MakeLaunchConfiguration(
                std::wstring_view{ globals.CustomModelSelection() },
                provider,
                model);
        }
        return std::nullopt;
    }

    static Json::Value _CloudModelOptionsToJson(const winrt::hstring& agentId)
    {
        Json::Value options{ Json::arrayValue };
        for (const auto& model :
             winrt::Microsoft::Terminal::Settings::Model::AcpRuntimeState::Current().AvailableModels(agentId))
        {
            Json::Value option{ Json::objectValue };
            option["id"] = winrt::to_string(model.Id());
            option["name"] = winrt::to_string(model.DisplayName());
            if (!model.Description().empty())
            {
                option["description"] = winrt::to_string(model.Description());
            }
            options.append(std::move(option));
        }
        return options;
    }

    static bool _IsAgentByokConfigured(
        const winrt::hstring& agentId,
        const winrt::Microsoft::Terminal::Settings::Model::GlobalAppSettings& globals) noexcept
    {
        namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
        return Reg::SupportsByok(std::wstring_view{ agentId }) &&
               _FindSelectedCustomModel(globals).has_value();
    }

    static winrt::hstring _ResolveEffectiveAgentCliPath(
        const winrt::Microsoft::Terminal::Settings::Model::GlobalAppSettings& globals,
        const std::function<winrt::hstring()>& detectFallback)
    {
        // Use the policy-aware getter — returns empty if the selected agent
        // is blocked by GPO, ensuring we never launch a disallowed agent.
        const auto acpAgent = globals.EffectiveAcpAgent();
        if (acpAgent.empty())
        {
            // The user's selection is blocked or absent. Try auto-detection
            // which will itself only pick a policy-allowed agent.
            if (detectFallback)
            {
                const auto detected = detectFallback();
                if (!detected.empty())
                {
                    const auto model = _IsAgentByokConfigured(detected, globals) ?
                                           winrt::hstring{} :
                                           globals.AcpModel();
                    return winrt::hstring{
                        ::Microsoft::Terminal::AcpModels::BuildAgentCommandLine(
                            std::wstring_view{ detected },
                            std::wstring_view{ model })
                    };
                }
            }
            return winrt::hstring{};
        }

        // Custom agents: use the stored custom command directly.
        if (_IsCustomAgentId(acpAgent))
        {
            const auto customCmd = globals.AcpCustomCommand();
            if (!customCmd.empty())
                return customCmd;
        }

        const auto model = _IsAgentByokConfigured(acpAgent, globals) ?
                               winrt::hstring{} :
                               globals.AcpModel();
        return winrt::hstring{
            ::Microsoft::Terminal::AcpModels::BuildAgentCommandLine(
                std::wstring_view{ acpAgent },
                std::wstring_view{ model })
        };
    }

    // Resolve a launchable agent command line for a SPECIFIC agent id +
    // model — the per-tab override. Mirrors `_ResolveEffectiveAgentCliPath`
    // but for an explicit id rather than the global `acpAgent`, and honors
    // the same GPO policy (so a per-tab pick can never escape AllowedAgents
    // / AllowCustomAgents). Returns empty when the id is blocked or has no
    // usable command line, which the caller treats as "fall back".
    static winrt::hstring _ResolveAgentCliPathForId(
        const winrt::hstring& agentId,
        const winrt::hstring& model,
        const winrt::hstring& customCommand,
        const bool runsInWsl = false)
    {
        if (agentId.empty())
        {
            return winrt::hstring{};
        }
        if (_IsCustomAgentId(agentId))
        {
            if (!AgentPolicy::IsCustomAgentAllowed() || customCommand.empty())
            {
                return winrt::hstring{};
            }
            return customCommand;
        }
        if (!AgentPolicy::IsAgentAllowed(std::wstring_view{ agentId }))
        {
            return winrt::hstring{};
        }
        return winrt::hstring{
            ::Microsoft::Terminal::AcpModels::BuildAgentCommandLine(
                std::wstring_view{ agentId },
                std::wstring_view{ model },
                runsInWsl)
        };
    }

    // The pane the user is actually working in, ignoring the agent pane.
    //
    // The agent pane is a real focusable pane, so once the user clicks into it
    // (or drives its session picker) it becomes the tab's `_activePane` and
    // starts answering "where is the user?" on behalf of the terminal pane it
    // was opened from. Everything that derives *user context* — the profile a
    // delegate/protocol tab should inherit, the cwd a delegated agent should
    // start in — has to look past it, or it silently picks up the hidden
    // "Agent Pane" profile and the helper process's own working directory.
    //
    // Order: the active pane when it is an ordinary terminal pane, then the
    // pane the agent pane was opened from, then any other terminal pane on the
    // tab. Returns nullptr when the tab has no terminal pane at all.
    // Insertion destinations require visible panes, including their ancestors;
    // profile/session lookups deliberately keep considering hidden terminals.
    //
    // Deliberately does NOT go through `Pane::GetFocusedProfile()`: that
    // resolves through `GetActivePane()` (`_lastActive`), and the pane we want
    // here is by definition *not* the active one, so it would always come back
    // empty in exactly the case this helper exists for.
    std::shared_ptr<Pane> TerminalPage::_SourceTerminalPaneForTab(const winrt::com_ptr<Tab>& tab, const bool requireVisible)
    {
        if (!tab)
        {
            return nullptr;
        }

        // Only terminal panes carry a profile and a working directory. Agent
        // panes wrap one but must never be picked; scratchpad-style content
        // has neither.
        const auto isSourceCandidate = [](const std::shared_ptr<Pane>& pane) {
            return pane &&
                   !pane->IsAgentPane() &&
                   pane->GetContent().try_as<TerminalApp::TerminalPaneContent>() != nullptr;
        };

        const auto activePane = tab->GetActivePane();
        if (!requireVisible && isSourceCandidate(activePane))
        {
            return activePane;
        }

        const auto rootPane = tab->GetRootPane();
        if (!rootPane)
        {
            return nullptr;
        }

        std::shared_ptr<Pane> sourcePane{ nullptr };
        rootPane->WalkTree([&](const auto& pane) {
            if (!isSourceCandidate(pane))
            {
                return false;
            }
            if (pane == activePane)
            {
                sourcePane = pane;
                return true;
            }
            // `IsSourceOfAgentPane` records the pane the user was working in
            // when the agent pane took focus, so it is the precise answer;
            // otherwise settle for the first terminal pane on the tab.
            if (!sourcePane || pane->IsSourceOfAgentPane())
            {
                sourcePane = pane;
            }
            return false;
        },
                           requireVisible);
        return sourcePane;
    }

    winrt::Microsoft::Terminal::Settings::Model::Profile TerminalPage::_SourceTerminalProfileForTab(
        const winrt::com_ptr<Tab>& tab)
    {
        if (const auto sourcePane = _SourceTerminalPaneForTab(tab))
        {
            if (const auto termContent = sourcePane->GetContent().try_as<TerminalApp::TerminalPaneContent>())
            {
                return termContent.GetProfile();
            }
        }
        return nullptr;
    }

    INewContentArgs TerminalPage::_PrepareSplitDirectory(const winrt::com_ptr<Tab>& tab,
                                                         const INewContentArgs& content,
                                                         const bool duplicate)
    {
        const auto original = content.try_as<NewTerminalArgs>();
        if (content && (!original || !original.Type().empty() || original.ContentId() ||
                        original.SessionId() != winrt::guid{} || !original.StartingDirectory().empty() ||
                        ::Microsoft::Terminal::AgentPaneRestore::IsResumeCommandline(original.Commandline())))
        {
            return content;
        }
        NewTerminalArgs args{ original ? original.Copy().as<NewTerminalArgs>() : NewTerminalArgs{} };
        if (duplicate && !original)
        {
            // A cwd-only argument must not turn an in-process duplicate into
            // a new elevated window merely because its profile changed.
            args.Elevate(false);
        }
        const auto activePane = tab ? tab->GetActivePane() : nullptr;
        const auto pane = activePane && activePane->IsAgentPane() ? _SourceTerminalPaneForTab(tab) : activePane;
        const auto control = pane ? pane->GetTerminalControl() : nullptr;
        if (!control)
        {
            return args;
        }
        const auto connection = control.Connection().try_as<TerminalConnection::ConptyConnection>();
        const auto sourceCommand = connection ? connection.Commandline() : winrt::hstring{};
        const auto sourceDirectory = connection ? connection.StartingDirectory() : winrt::hstring{};
        const auto targetSettings = duplicate ?
                                        Settings::TerminalSettings::CreateWithProfile(_settings, GetClosestProfileForDuplicationOfProfile(_SourceTerminalProfileForTab(tab))) :
                                        Settings::TerminalSettings::CreateWithNewTerminalArgs(_settings, args);
        const auto targetCommand = wil::ExpandEnvironmentStringsW<std::wstring>(targetSettings.DefaultSettings()->Commandline().c_str());
        const auto [agentOwned, agentCwd] = _RichTabAgentCwdForControl(control);
        const auto shellReportedCwd = !agentOwned && control.WorkingDirectoryReportedByShell();
        const auto sourceCwd = agentCwd ? winrt::to_hstring(*agentCwd) :
                                          winrt::hstring{ ::Microsoft::Terminal::AgentSource::ResolvePaneCwd(
                                              shellReportedCwd ? control.WorkingDirectory() : winrt::hstring{},
                                              shellReportedCwd,
                                              sourceCommand,
                                              sourceDirectory) };
        const auto directory = ::Microsoft::Terminal::AgentSource::ResolveSplitCwd(
            sourceCwd, sourceCommand, targetCommand, [](const std::wstring_view candidate) {
                const std::wstring path{ candidate };
                return ::Microsoft::Console::Utils::IsValidDirectory(path.c_str());
            });
        if (!directory.empty())
        {
            args.StartingDirectory(winrt::hstring{ directory });
        }
        return args;
    }

    static const winrt::guid& _ProfileDefaultsAgentBackendGuid()
    {
        static const winrt::guid value{ L"{6f753615-8b19-4e3f-8f49-aac2ff577d79}" };
        return value;
    }

    static winrt::guid _AgentSourceProfileGuid(
        const winrt::Microsoft::Terminal::Settings::Model::Profile& profile,
        const winrt::Microsoft::Terminal::Settings::Model::CascadiaSettings& settings)
    {
        return profile == settings.ProfileDefaults() ?
                   _ProfileDefaultsAgentBackendGuid() :
                   profile.Guid();
    }

    winrt::Microsoft::Terminal::Settings::Model::Profile TerminalPage::_ResolveAgentSourceProfile(
        const winrt::com_ptr<Tab>& tab,
        const winrt::Microsoft::Terminal::Settings::Model::CascadiaSettings& settings)
    {
        if (tab)
        {
            if (const auto profileGuid = tab->AgentSourceProfileGuid())
            {
                if (*profileGuid == _ProfileDefaultsAgentBackendGuid())
                {
                    return settings.ProfileDefaults();
                }
                for (const auto& profile : settings.AllProfiles())
                {
                    if (profile.Guid() == *profileGuid)
                    {
                        return profile;
                    }
                }
                return settings.ProfileDefaults();
            }
        }
        return _SourceTerminalProfileForTab(tab);
    }

    // The agent identity a restored agent pane has to record.
    //
    // Not simply the agent id: a WSL-backed pane is only reproducible together
    // with its distro, so the two are folded into one `AgentPaneBackend` token
    // exactly as the live pane spells it. Recording the bare id would restore
    // the pane against the host instead of the distro it was running in.
    winrt::hstring TerminalPage::_GetAgentPaneIdentity(Tab* const tab) const
    {
        if (tab->HasAgentOverride())
        {
            if (tab->AgentSourceOverride() == L"wsl")
            {
                return winrt::hstring{ ::Microsoft::Terminal::Settings::Model::AgentPaneBackend::Wsl(
                    tab->AgentWslDistroOverride(),
                    tab->AgentIdOverride()) };
            }
            return tab->AgentIdOverride();
        }

        if (const auto sourceProfile = _ResolveAgentSourceProfile(tab->get_strong(), _settings))
        {
            if (const auto backend = ::Microsoft::Terminal::Settings::Model::AgentPaneBackend::Parse(
                    std::wstring_view{ sourceProfile.AgentPaneBackend() }))
            {
                return backend->source == ::Microsoft::Terminal::Settings::Model::AgentPaneBackendSource::Wsl ?
                           winrt::hstring{ ::Microsoft::Terminal::Settings::Model::AgentPaneBackend::Wsl(backend->wslDistro, backend->agentId) } :
                           winrt::hstring{ backend->agentId };
            }
        }

        return _settings.GlobalSettings().EffectiveAcpAgent();
    }

    // The launch command a restored agent pane has to record for a custom
    // agent. Built-in agents resolve their command from the id alone, so they
    // record nothing here.
    winrt::hstring TerminalPage::_GetAgentPaneCustomCommand(Tab* const tab) const
    {
        if (tab->HasAgentOverride())
        {
            return tab->AgentCustomCommandOverride();
        }

        const auto& globals = _settings.GlobalSettings();
        return _IsCustomAgentId(globals.EffectiveAcpAgent()) ?
                   globals.AcpCustomCommand() :
                   winrt::hstring{};
    }

    // Rebuild an agent pane that a persisted layout described.
    //
    // The saved command line carries only what a restart cannot re-derive:
    // which conversation to load, which agent owns it, and which view the user
    // was on. Everything runtime-bound — the master pipe, the owner ids, the
    // resolved CLI path — is rebuilt by the ordinary spawn path, which is also
    // what re-applies GPO `AllowedAgents`. That matters: a saved layout must
    // never be able to launch an agent the policy now forbids.
    bool TerminalPage::_RestoreAgentPaneFromLayout(const winrt::com_ptr<Tab>& tab,
                                                   const NewTerminalArgs& contentArgs,
                                                   const SplitDirection splitDirection,
                                                   const float splitSize)
    {
        if (!tab || !contentArgs)
        {
            return false;
        }

        ::Microsoft::Terminal::AgentPaneRestore::Fields fields;
        {
            auto argc = 0;
            const wil::unique_hlocal_ptr<PWSTR[]> argv{ ::CommandLineToArgvW(contentArgs.Commandline().c_str(), &argc) };
            if (argv)
            {
                std::vector<std::wstring> tokens;
                tokens.reserve(gsl::narrow_cast<size_t>(argc));
                for (auto i = 0; i < argc; ++i)
                {
                    tokens.emplace_back(argv[i]);
                }
                fields = ::Microsoft::Terminal::AgentPaneRestore::ParsePaneCommandline(tokens);
            }
        }

        // Keep the saved owner available for session/load without treating it
        // as a user selection that opts out of later Settings changes.
        if (!fields.agentIdentity.empty() &&
            (fields.agentIdentity != std::wstring_view{ _GetAgentPaneIdentity(tab.get()) } ||
             fields.customCommand != std::wstring_view{ _GetAgentPaneCustomCommand(tab.get()) }))
        {
            // The saved identity folds a WSL pane's distro in with its agent
            // id, so split it back apart or the pane comes back on the host
            // instead of the distro it was running in.
            namespace Model = ::Microsoft::Terminal::Settings::Model;
            if (const auto backend = Model::AgentPaneBackend::Parse(std::wstring_view{ fields.agentIdentity }))
            {
                tab->SetAgentOverride(
                    winrt::hstring{ backend->agentId },
                    {},
                    winrt::hstring{ fields.customCommand },
                    backend->source == Model::AgentPaneBackendSource::Wsl ? L"wsl" : L"host",
                    winrt::hstring{ backend->wslDistro },
                    Tab::AgentOverrideOrigin::Restore);
            }
            else
            {
                tab->SetAgentOverride(winrt::hstring{ fields.agentIdentity }, {}, winrt::hstring{ fields.customCommand }, L"host", {}, Tab::AgentOverrideOrigin::Restore);
            }
        }

        const auto intoSessionsView = fields.view == ::Microsoft::Terminal::AgentPaneRestore::SessionsView;
        const auto stashed = ::Microsoft::Terminal::AgentPaneRestore::StashedPaneType == std::wstring_view{ contentArgs.Type() };

        // The saved split geometry is the pane's own, not the configured
        // default: the user may have dragged the splitter, or moved this one
        // pane with `>Move agent pane`. An empty position (a split direction
        // of `Automatic`) or an out-of-range size means the layout predates
        // this and the configured default still applies.
        const auto savedPosition = _SplitDirectionToAgentPanePosition(splitDirection);

        // A saved side that disagrees with the configured one can only have
        // come from a per-tab override, so put that back too. Pinning an
        // override in the common case would be wrong — the tab would then stop
        // following a later change to the global setting.
        if (!savedPosition.empty() &&
            savedPosition != tab->EffectiveAgentPanePosition(_settings.GlobalSettings().AgentPanePosition()))
        {
            tab->AgentPanePositionOverride(savedPosition);
        }

        return _AutoCreateHiddenAgentPaneShared(tab,
                                                intoSessionsView,
                                                /*autoStash*/ stashed,
                                                winrt::to_string(fields.sessionId),
                                                winrt::to_string(contentArgs.StartingDirectory()),
                                                {},
                                                winrt::to_string(fields.view),
                                                std::wstring_view{ savedPosition },
                                                splitSize,
                                                /*focusPane*/ !stashed,
                                                std::wstring_view{ fields.yoloControlOwner });
    }

    // Resolve the effective delegate agent name from structured settings.
    static winrt::hstring _ResolveEffectiveDelegateAgent(
        const winrt::Microsoft::Terminal::Settings::Model::GlobalAppSettings& globals)
    {
        // Use the policy-aware getter — returns empty if the selected agent
        // is blocked by GPO.
        const auto delegateAgent = globals.EffectiveDelegateAgent();
        if (delegateAgent.empty())
        {
            return winrt::hstring{};
        }
        // For custom agents, pass the full command so WTA can launch it.
        if (_IsCustomAgentId(delegateAgent))
        {
            const auto customCmd = globals.DelegateCustomCommand();
            if (!customCmd.empty())
                return customCmd;
        }
        return delegateAgent;
    }

    // Resolve the effective UI language for wta.
    // Priority: explicit settings.json "language" override → MRT's first
    // preferred language → empty (let
    // wta fall back to sys_locale).
    //
    // Without this, wta uses sys_locale::get_locale() (Windows
    // GetUserDefaultUILanguage), which returns just the UI culture (e.g.
    // "en-US"). The C++ XAML side uses MRT, which walks the preferred UI
    // languages list and may resolve to a different locale (e.g.
    // "zh-Hans-CN" / "zh-CN"). Passing the MRT-resolved language to wta
    // keeps both sides in sync.
    static winrt::hstring _ResolveEffectiveLanguage(
        const winrt::Microsoft::Terminal::Settings::Model::GlobalAppSettings& globals)
    {
        if (const auto lang = globals.Language(); !lang.empty())
        {
            return lang;
        }
        try
        {
            const auto context{ winrt::Windows::ApplicationModel::Resources::Core::ResourceContext::GetForViewIndependentUse() };
            const auto languages = context.Languages();
            if (languages.Size() > 0)
            {
                return languages.GetAt(0);
            }
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
        }
        return winrt::hstring{};
    }

    void TerminalPage::_DelegatePromptToAgent(const winrt::hstring& prompt)
    {
        _LaunchDelegate(prompt);
    }

    // Open the delegate agent interactively in a brand-new tab with no
    // startup prompt — the "background agent" hotkey (Alt+Shift+B). This is
    // the no-prompt sibling of the `?<prompt>` delegation: `wta delegate`
    // (invoked with no PROMPT positional) connects to WT over COM and spawns
    // a new tab whose commandline is the delegate agent's own interactive CLI.
    void TerminalPage::_OpenBackgroundAgentTab()
    {
        _LaunchDelegate(std::nullopt);
    }

    // Launch a hidden `wta delegate` process. With a prompt this is the
    // `?<prompt>` foreground delegation (one-shot; the prompt is baked into
    // the new tab's agent CLI). Without a prompt the agent opens interactively
    // in a new tab. Either way wta itself creates the tab via the WT COM
    // protocol; this launched process exits once the tab is spawned.
    void TerminalPage::_LaunchDelegate(const std::optional<winrt::hstring>& prompt)
    {
        const auto triggerSource = prompt.has_value() ? L"CommandPalette" : L"Action";
        _agentPaneLog(prompt.has_value() ?
                          "_LaunchDelegate called, prompt='" + winrt::to_string(*prompt) + "'" :
                          "_LaunchDelegate called (interactive, no prompt)");
        // Find the WTA executable.
        const auto wtaPath = _DetectWtaPath();
        if (wtaPath.empty())
        {
            _agentPaneLog("ABORT: no WTA path found");
            return;
        }

        // Resolve the command-palette agent from the active pane's profile.
        // An empty profile value follows the global delegate setting on the
        // Windows host. An explicit profile value selects both the agent and
        // its exact execution source; WTA must not infer or fall back from it.
        const auto& globals = _settings.GlobalSettings();
        auto delegateAgent = _ResolveEffectiveDelegateAgent(globals);
        auto delegateAgentId = globals.EffectiveDelegateAgent();
        auto delegateModel = globals.DelegateModel();
        winrt::hstring delegateSource{ L"host" };
        winrt::hstring delegateWslDistro;
        if (const auto sourceProfile = _SourceTerminalProfileForTab(_GetFocusedTabImpl()))
        {
            const auto configuredValue = sourceProfile.CommandPaletteAgent();
            const std::wstring_view configured{ configuredValue };
            if (!configured.empty())
            {
                const auto backend = ::Microsoft::Terminal::Settings::Model::AgentPaneBackend::Parse(configured);
                if (!backend)
                {
                    _agentPaneLog("ABORT: invalid profile commandPaletteAgent");
                    return;
                }
                namespace Registry = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
                const auto allowedAgents = Registry::FilteredDelegateAgents();
                const auto knownAndAllowed = std::any_of(
                    allowedAgents.begin(),
                    allowedAgents.end(),
                    [&](const auto& agent) {
                        return agent.id == backend->agentId;
                    });
                // Only an empty profile setting follows the global delegate.
                // An explicit unknown or blocked selection must fail closed.
                if (!knownAndAllowed)
                {
                    delegateAgent = {};
                }
                else
                {
                    delegateAgent = winrt::hstring{ backend->agentId };
                    delegateAgentId = winrt::hstring{ backend->agentId };
                    // There is no profile-scoped model setting — the profile's
                    // commandPaletteAgent selects only the agent and its exact
                    // execution source, so the global DelegateModel still
                    // applies and must not be cleared here.
                    if (backend->source == ::Microsoft::Terminal::Settings::Model::AgentPaneBackendSource::Wsl)
                    {
                        delegateSource = L"wsl";
                        delegateWslDistro = winrt::hstring{ backend->wslDistro };
                    }
                }
            }
        }

        // `wta delegate` is invoked with an exact delegate command below, so
        // absence is an error. Do not let WTA derive a replacement from the
        // ACP agent command.
        if (delegateAgent.empty())
        {
            _agentPaneLog("ABORT: no allowed delegate agent configured");
            if (AgentPolicy::IsAllowedAgentsPolicyConfigured())
            {
                if (auto tip{ FindName(L"WindowIdToast").try_as<MUX::Controls::TeachingTip>() })
                {
                    _UpdateTeachingTipTheme(tip.try_as<winrt::Windows::UI::Xaml::FrameworkElement>());
                    tip.Title(RS_(L"AgentBlockedByPolicyTitle"));
                    tip.Subtitle(RS_(L"AgentBlockedByPolicySubtitle"));
                    tip.IsOpen(true);
                }
            }
            return;
        }

        // The ACP command is retained for backward-compatible WTA context, but
        // it is never used as a delegate fallback because --delegate-agent and
        // --delegate-source are always supplied.
        const auto agentCliPath = _ResolveEffectiveAgentCliPath(globals, [this]() { return _DetectAgentCli(); });

        // Helper: escape and quote an argument for the command line.
        auto quoteArg = [](std::wstring_view arg) -> std::wstring {
            std::wstring escaped{ arg };
            for (size_t pos = 0; (pos = escaped.find(L'"', pos)) != std::wstring::npos; pos += 2)
            {
                escaped.replace(pos, 1, L"\\\"");
            }
            return L"\"" + escaped + L"\"";
        };

        // Build: wta [--language <lang>] delegate --agent <agent>
        //        --delegate-agent <delegate> --delegate-source <host|wsl>
        //        [--delegate-wsl-distro <distro>] "<prompt>"
        //
        // `--language` is a top-level Cli flag, so it must appear *before* the
        // `delegate` subcommand — otherwise clap rejects it and the process
        // exits before `logging::init("delegate")` runs (silent failure, no
        // wta-delegate.log, no new tab).
        std::wstring cmdline = quoteArg(wtaPath);

        if (const auto lang = _ResolveEffectiveLanguage(globals); !lang.empty())
        {
            cmdline += L" --language " + quoteArg(std::wstring_view{ lang });
        }

        cmdline += L" delegate";
        cmdline += L" --master " + quoteArg(SharedWta::Instance().MasterPipeName());
        if (!agentCliPath.empty())
        {
            cmdline += L" --agent " + quoteArg(std::wstring_view{ agentCliPath });
        }

        cmdline += L" --delegate-agent " + quoteArg(std::wstring_view{ delegateAgent });
        cmdline += L" --delegate-agent-id " + quoteArg(std::wstring_view{ delegateAgentId });
        cmdline += L" --delegate-source " + quoteArg(std::wstring_view{ delegateSource });
        if (!delegateWslDistro.empty())
        {
            cmdline += L" --delegate-wsl-distro " + quoteArg(std::wstring_view{ delegateWslDistro });
        }
        if (!delegateModel.empty())
        {
            cmdline += L" --delegate-model " + quoteArg(std::wstring_view{ delegateModel });
        }

        // Pass CWD from the pane the user is working in. `_GetActiveControl()`
        // would hand back the agent pane's own control whenever the agent pane
        // holds focus (which it does whenever the user just interacted with
        // it), and the wta-helper process inherits WindowsTerminal.exe's
        // working directory — so the delegated agent would start in
        // `C:\Windows\system32` instead of the user's project.
        winrt::hstring activeCwd;
        if (const auto sourcePane = _SourceTerminalPaneForTab(_GetFocusedTabImpl()))
        {
            if (const auto& sourceControl = sourcePane->GetTerminalControl())
            {
                activeCwd = sourceControl.WorkingDirectory();
            }
        }
        if (activeCwd.empty())
        {
            activeCwd = winrt::hstring{
                ::Microsoft::Terminal::AgentSource::ReadEnvironmentVariable(L"USERPROFILE")
            };
        }
        if (!activeCwd.empty())
        {
            cmdline += L" --cwd " + quoteArg(std::wstring_view{ activeCwd });
        }

        // Append the prompt as a positional argument — only for the
        // foreground `?<prompt>` path. With no prompt, `wta delegate` opens
        // the agent interactively (no PROMPT positional).
        if (prompt.has_value() && !prompt->empty())
        {
            std::wstring escapedPrompt{ *prompt };
            for (size_t pos = 0; (pos = escapedPrompt.find(L'"', pos)) != std::wstring::npos; pos += 2)
            {
                escapedPrompt.replace(pos, 1, L"\"\"");
            }
            cmdline += fmt::format(FMT_COMPILE(L" \"{}\""), escapedPrompt);
        }

        _agentPaneLog("launching: " + winrt::to_string(winrt::hstring{ cmdline }));

        // Launch as a hidden background process.
        STARTUPINFOW si{};
        si.cb = sizeof(si);
        si.dwFlags = STARTF_USESHOWWINDOW;
        si.wShowWindow = SW_HIDE;

        wil::unique_process_information pi;
        auto mutableCmdline = cmdline;
        if (!CreateProcessW(
                wtaPath.c_str(),
                mutableCmdline.data(),
                nullptr,
                nullptr,
                FALSE,
                CREATE_NO_WINDOW,
                nullptr,
                nullptr,
                &si,
                &pi))
        {
            const auto err = GetLastError();
            _agentPaneLog("FAILED to launch delegate process: GetLastError=" +
                          std::to_string(err) +
                          " cmdline=" + winrt::to_string(winrt::hstring{ cmdline }));
            return;
        }

        // pi destructor closes hProcess + hThread on scope exit.
        _agentPaneLog("delegate process launched OK");
        TraceLoggingWrite(
            g_hTerminalAppProvider,
            "DelegateInvoked",
            TraceLoggingDescription("Event emitted when delegation is launched"),
            TraceLoggingWideString(triggerSource, "TriggerSource"),
            TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
            TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
    }

    void TerminalPage::_LogSidebarRowFieldsTelemetry(const char* source) const
    {
        if constexpr (Feature_RichTabProviders::IsEnabled())
        {
            if (!::Microsoft::Terminal::RichTab::Provider::ProviderBroker::Instance().VisibleFields(
                    "com.microsoft.intelligent-terminal.git-status"))
            {
                _agentPaneLog("SidebarRowFieldsChanged: Rich Tab provider selection unavailable");
                return;
            }
            const auto fields = _SelectedRichTabVisibleFields();
            std::string fieldNames;
            for (const auto field : { "agentStatus", "workingDirectory", "repository", "branch", "changes" })
            {
                if (std::find(fields.begin(), fields.end(), field) != fields.end())
                {
                    if (!fieldNames.empty())
                    {
                        fieldNames += ',';
                    }
                    fieldNames += field;
                }
            }
            TraceLoggingWrite(
                g_hTerminalAppProvider,
                "SidebarRowFieldsChanged",
                TraceLoggingString(source, "Source"),
                TraceLoggingDescription("Current sidebar tab metadata field selection"),
                TraceLoggingString(fieldNames.c_str(), "fields"),
                TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
        }
    }

    // --- Hot-reload of agent/model settings -------------------------------
    //
    // `_ReconcileAgentSettings` reconciles agent-identity settings changed through
    // settings.json, Settings UI, or the bottom-bar selector. Built-in agent
    // changes rebind the existing helper; changes to trusted launch arguments
    // retain the destructive pane/master path.
    TerminalPage::AgentSettingsSnapshot TerminalPage::_CaptureAgentSettingsSnapshot() const
    {
        const auto& globals = _settings.GlobalSettings();
        AgentSettingsSnapshot snapshot{
            std::wstring{ globals.AcpAgent() },
            std::wstring{ globals.AcpCustomCommand() },
            _IsAgentByokConfigured(globals.EffectiveAcpAgent(), globals) ?
                std::wstring{} :
                std::wstring{ globals.AcpModel() },
            _CaptureCustomModelLaunchConfiguration(globals),
        };
        for (const auto& profile : _settings.AllProfiles())
        {
            snapshot.profileBackends.emplace_back(
                profile.Guid(),
                std::wstring{ profile.AgentPaneBackend() });
        }
        snapshot.profileBackends.emplace_back(
            _ProfileDefaultsAgentBackendGuid(),
            std::wstring{ _settings.ProfileDefaults().AgentPaneBackend() });
        snapshot.agentSessionManagementEnabled =
            globals.EffectiveAgentSessionManagementEnabled();
        for (const auto& agent : ::Microsoft::Terminal::Settings::Model::AgentRegistry::FilteredAcpAgents())
        {
            snapshot.allowedAgentIds.emplace_back(agent.id);
        }
        snapshot.customAgentsAllowed = AgentPolicy::IsCustomAgentAllowed();
        return snapshot;
    }

    std::string TerminalPage::_AgentSettingsRequestIdentity(const AgentSettingsSnapshot& snapshot)
    {
        Json::Value identity{ Json::objectValue };
        identity["acp_agent"] = winrt::to_string(winrt::hstring{ snapshot.acpAgent });
        identity["acp_custom_command"] = winrt::to_string(winrt::hstring{ snapshot.acpCustomCommand });
        identity["acp_model"] = winrt::to_string(winrt::hstring{ snapshot.acpModel });
        identity["allowed_agent_ids"] = Json::arrayValue;
        for (const auto& id : snapshot.allowedAgentIds)
        {
            identity["allowed_agent_ids"].append(winrt::to_string(winrt::hstring{ id }));
        }
        identity["custom_agents_allowed"] = snapshot.customAgentsAllowed;
        if (snapshot.customModelLaunch)
        {
            const auto& custom = *snapshot.customModelLaunch;
            auto& value = identity["custom_model"];
            value["selection_id"] = winrt::to_string(winrt::hstring{ custom.selectionId });
            value["endpoint"] = winrt::to_string(winrt::hstring{ custom.endpoint });
            value["model_id"] = winrt::to_string(winrt::hstring{ custom.modelId });
            value["credential_id"] = winrt::to_string(winrt::hstring{ custom.credentialId });
            value["api_key_required"] = custom.apiKeyRequired;
        }
        auto& profiles = identity["profile_backends"];
        profiles = Json::arrayValue;
        for (const auto& [profileGuid, backend] : snapshot.profileBackends)
        {
            Json::Value value{ Json::objectValue };
            value["profile"] = winrt::to_string(winrt::to_hstring(profileGuid));
            value["backend"] = winrt::to_string(winrt::hstring{ backend });
            profiles.append(std::move(value));
        }

        Json::StreamWriterBuilder writer;
        writer["indentation"] = "";
        return Json::writeString(writer, identity);
    }

    TerminalPage::AgentSettingsChangeKind TerminalPage::_ClassifyAgentSettingsChange(
        const AgentSettingsSnapshot& previous,
        const AgentSettingsSnapshot& current)
    {
        if (previous.allowedAgentIds != current.allowedAgentIds ||
            previous.customAgentsAllowed != current.customAgentsAllowed)
        {
            return AgentSettingsChangeKind::RecreatePane;
        }
        const bool changed =
            previous.acpAgent != current.acpAgent ||
            previous.acpCustomCommand != current.acpCustomCommand ||
            previous.acpModel != current.acpModel ||
            previous.customModelLaunch != current.customModelLaunch ||
            previous.profileBackends != current.profileBackends;
        if (!changed)
        {
            return AgentSettingsChangeKind::None;
        }

        const auto isBuiltinAgent = [](const std::wstring_view id) {
            const auto agents = ::Microsoft::Terminal::Settings::Model::AgentRegistry::FilteredAcpAgents();
            return std::ranges::any_of(agents, [&](const auto& agent) {
                return agent.id == id;
            });
        };

        const bool profileBackendsChanged =
            previous.profileBackends != current.profileBackends;
        const bool agentChanged =
            previous.acpAgent != current.acpAgent;
        const bool modelBindingChanged =
            previous.acpModel != current.acpModel ||
            previous.customModelLaunch != current.customModelLaunch;

        // A trusted custom command can only enter the master through its own
        // argv, and a profile backend change can move execution between Host
        // and WSL. Those boundaries still require pane reconstruction.
        if (previous.acpCustomCommand != current.acpCustomCommand ||
            profileBackendsChanged ||
            !isBuiltinAgent(previous.acpAgent) ||
            !isBuiltinAgent(current.acpAgent))
        {
            return AgentSettingsChangeKind::RecreatePane;
        }

        // Built-in agent changes and model changes that require launch-time
        // configuration replace only the helper's ACP binding. This preserves
        // Pane/TermControl/ConPTY/helper and the shared master.
        if (agentChanged)
        {
            return AgentSettingsChangeKind::AgentRebind;
        }

        if (modelBindingChanged)
        {
            const bool nativeModelChange =
                !previous.customModelLaunch &&
                !current.customModelLaunch;
            if (nativeModelChange &&
                !current.acpModel.empty() &&
                ::Microsoft::Terminal::Settings::Model::AgentRegistry::SupportsLiveModelSwitch(current.acpAgent))
            {
                return AgentSettingsChangeKind::ModelHotUpdate;
            }
            return AgentSettingsChangeKind::AgentRebind;
        }

        // Keep this fallback conservative if another launch-affecting field is
        // added to the snapshot without an explicit policy above.
        return AgentSettingsChangeKind::RecreatePane;
    }

    bool TerminalPage::_AgentSettingsChanged(const AgentSettingsSnapshot& a, const AgentSettingsSnapshot& b)
    {
        return _ClassifyAgentSettingsChange(a, b) != AgentSettingsChangeKind::None;
    }

    TerminalPage::AgentHooksReconciliationScope TerminalPage::_ClassifyAgentHooksReconciliation(
        const AgentSettingsSnapshot& previous,
        const AgentSettingsSnapshot& current)
    {
        if (!previous.agentSessionManagementEnabled &&
            current.agentSessionManagementEnabled)
        {
            return AgentHooksReconciliationScope::All;
        }

        if (current.agentSessionManagementEnabled &&
            previous.acpAgent != current.acpAgent)
        {
            if (::Microsoft::Terminal::Settings::Model::AgentRegistry::SupportsSessionHooks(current.acpAgent))
            {
                return AgentHooksReconciliationScope::SelectedAgent;
            }
        }

        return AgentHooksReconciliationScope::None;
    }

    winrt::fire_and_forget TerminalPage::_ReconcileAgentHooksAsync(
        const AgentHooksReconciliationScope scope,
        std::wstring agentId)
    {
        const auto strong = get_strong();
        std::wstring args{ L"hooks install" };
        if (scope == AgentHooksReconciliationScope::SelectedAgent)
        {
            args.append(L" --cli ");
            args.append(agentId);
        }

        co_await winrt::resume_background();

        namespace Wta = ::Microsoft::Terminal::WtaProcess;
        const auto wtaPath = Wta::ResolveWtaExePath();
        if (wtaPath.empty())
        {
            _agentPaneLog("hook reconciliation skipped: wta.exe was not found");
            co_return;
        }

        auto envBlock = Wta::BuildExtendedPathEnvBlock();
        const auto succeeded = Wta::RunWtaAndWait(
            wtaPath,
            args,
            scope == AgentHooksReconciliationScope::All ? 120'000 : 60'000,
            envBlock.empty() ? nullptr : envBlock.data());
        _agentPaneLog(
            "hook reconciliation " + std::string{ succeeded ? "completed" : "failed" } +
            (scope == AgentHooksReconciliationScope::SelectedAgent && !agentId.empty() ?
                 " agent=" + winrt::to_string(winrt::hstring{ agentId }) :
                 std::string{}));
    }

    bool TerminalPage::_ShouldDeferAgentSettingsChange(
        const AgentSettingsChangeKind changeKind,
        const bool canHostPane,
        const bool masterConfigurationChanged) noexcept
    {
        return changeKind == AgentSettingsChangeKind::RecreatePane &&
               !canHostPane &&
               !masterConfigurationChanged;
    }

    bool TerminalPage::_CanRebindAgentPane(
        const ConnectionState connectionState,
        const bool helperEventReady) noexcept
    {
        // Only these states can still have a helper subscribed to rebind_agent.
        // agent_status is published only after that event receiver is
        // subscribed, so the cached readiness bit closes the startup window
        // where ConPTY is live but settings events would still be lost.
        return helperEventReady &&
               (connectionState == ConnectionState::Connecting ||
                connectionState == ConnectionState::Connected);
    }

    bool TerminalPage::_CanSwitchAgentInPlace(
        const AgentPaneSettingsBinding& current,
        const AgentPaneSettingsBinding& target,
        const ConnectionState connectionState,
        const bool helperEventReady) noexcept
    {
        const auto isBuiltIn = [](const std::wstring& agentId) noexcept {
            return !agentId.empty() && !til::starts_with(agentId, L"custom:");
        };
        const bool sameSource =
            current.agentSource == target.agentSource &&
            (current.agentSource != L"wsl" ||
             (!current.agentWslDistro.empty() &&
              current.agentWslDistro == target.agentWslDistro));

        if (!current.launchable ||
            !target.launchable ||
            !isBuiltIn(current.agentId) ||
            !isBuiltIn(target.agentId) ||
            !sameSource)
        {
            return false;
        }

        return _CanRebindAgentPane(connectionState, helperEventReady);
    }

    bool TerminalPage::_CanRetainAgentPaneForMasterRestart(
        const ConnectionState connectionState) noexcept
    {
        return connectionState == ConnectionState::Connecting ||
               connectionState == ConnectionState::Connected;
    }

    bool TerminalPage::_ResolveHotAutomaticYoloForAgentBinding(
        const AgentRuntimeConfigSnapshot& previous,
        const AgentRuntimeConfigSnapshot& current,
        const AgentPaneSettingsBinding& binding,
        const std::wstring_view actualCurrentAgentId) noexcept
    {
        const auto currentAgentId =
            !actualCurrentAgentId.empty() ?
                actualCurrentAgentId :
            binding.followsGlobalAgent &&
                    !::Microsoft::Terminal::Settings::Model::AgentRegistry::AgentIdEquals(
                        previous.defaultAgentId,
                        current.defaultAgentId) ?
                std::wstring_view{ previous.defaultAgentId } :
                std::wstring_view{ binding.agentId };
        return AgentYoloPolicy::ShouldRequestAutomaticEnable(
            current.yoloEnabled,
            current.yoloPolicyBlocked,
            current.defaultAgentId,
            currentAgentId);
    }

    TerminalPage::AgentPaneRecreationOptions TerminalPage::_GetAgentPaneRecreationOptions(
        const bool wasStashed,
        const bool isActiveTab) noexcept
    {
        return AgentPaneRecreationOptions{
            .autoStash = wasStashed,
            .focusPane = !wasStashed && isActiveTab,
        };
    }

    bool TerminalPage::_FollowsGlobalAcpModel(
        const bool hasAgentOverride,
        const bool hasProfileBackend,
        const std::wstring_view agentId,
        const std::wstring_view agentSource,
        const std::wstring_view modelOverride,
        const std::wstring_view globalAgentId) noexcept
    {
        // Choosing an agent does not also choose a model. A built-in Host override can
        // inherit that same agent's global model without following agent changes.
        if (hasAgentOverride)
        {
            return !agentId.empty() &&
                   !til::starts_with(agentId, L"custom:") &&
                   agentSource == L"host" &&
                   modelOverride.empty() &&
                   ::Microsoft::Terminal::Settings::Model::AgentRegistry::AgentIdEquals(agentId, globalAgentId);
        }
        return !hasProfileBackend;
    }

    TerminalPage::AgentPaneSettingsBinding TerminalPage::_ResolveAgentPaneSettingsBinding(
        const AgentPaneSettingsBindingRequest& request)
    {
        namespace Backend = ::Microsoft::Terminal::Settings::Model;
        namespace Registry = ::Microsoft::Terminal::Settings::Model::AgentRegistry;

        AgentPaneSettingsBinding binding{
            .agentSource = L"host",
            .followsGlobalAgent = !request.hasAgentOverride && request.profileBackend.empty(),
            .followsGlobalAcpModel = _FollowsGlobalAcpModel(
                request.hasAgentOverride,
                !request.profileBackend.empty(),
                request.agentIdOverride,
                request.agentSourceOverride,
                request.agentModelOverride,
                request.globalAgentId),
        };
        winrt::hstring agentCliPath;
        bool validSource = true;

        if (request.hasAgentOverride)
        {
            binding.agentId = request.agentIdOverride;
            binding.agentSource = request.agentSourceOverride;
            binding.agentWslDistro = request.agentWslDistroOverride;
            binding.acpModel = binding.followsGlobalAcpModel ? request.globalModel : request.agentModelOverride;
            agentCliPath = _ResolveAgentCliPathForId(
                winrt::hstring{ binding.agentId },
                winrt::hstring{ binding.acpModel },
                winrt::hstring{ request.agentCustomCommandOverride },
                binding.agentSource == L"wsl");
            validSource =
                binding.agentSource == L"host" ||
                (binding.agentSource == L"wsl" && !binding.agentWslDistro.empty());
        }
        else if (!request.profileBackend.empty())
        {
            if (const auto backend = Backend::AgentPaneBackend::Parse(request.profileBackend))
            {
                binding.agentId = backend->agentId;
                binding.agentSource =
                    backend->source == Backend::AgentPaneBackendSource::Wsl ? L"wsl" : L"host";
                binding.agentWslDistro = backend->wslDistro;

                const auto allowedAgents = Registry::FilteredAcpAgents();
                const auto knownAndAllowed = std::ranges::any_of(allowedAgents, [&](const auto& agent) {
                    return Registry::AgentIdEquals(agent.id, binding.agentId);
                });
                if (knownAndAllowed)
                {
                    agentCliPath = _ResolveAgentCliPathForId(
                        winrt::hstring{ binding.agentId },
                        {},
                        {},
                        binding.agentSource == L"wsl");
                }

                if (backend->source == Backend::AgentPaneBackendSource::Wsl)
                {
                    const auto expectedShell = L"wsl:" + backend->wslDistro;
                    validSource =
                        !backend->wslDistro.empty() &&
                        (request.profileActiveShell.empty() ||
                         request.profileActiveShell == expectedShell);
                }
            }
            else
            {
                validSource = false;
            }
        }
        else
        {
            binding.agentId =
                request.globalAgentId.empty() && !request.globalAgentCliPath.empty() ?
                    request.detectedGlobalAgentId :
                    request.globalAgentId;
            binding.acpModel = request.globalModel;
            agentCliPath = winrt::hstring{ request.globalAgentCliPath };
        }

        binding.launchable = validSource && !agentCliPath.empty();
        binding.supportsGlobalHostByok =
            binding.agentSource == L"host" &&
            Registry::SupportsByok(binding.agentId);
        if (binding.supportsGlobalHostByok && !request.customModelSelection.empty())
        {
            binding.acpModel.clear();
            binding.customModelSelection = request.customModelSelection;
        }
        return binding;
    }

    TerminalPage::AgentPaneSettingsBinding TerminalPage::_ResolveAgentPaneSettingsBindingForTab(
        const winrt::com_ptr<Tab>& tab,
        const bool forSettingsUpdate)
    {
        AgentPaneSettingsBindingRequest request;
        const auto& globals = _settings.GlobalSettings();
        const auto globalAgentCliPath =
            _ResolveEffectiveAgentCliPath(globals, [this]() { return _DetectAgentCli(); });
        request.globalAgentId = std::wstring{ globals.EffectiveAcpAgent() };
        request.globalModel = std::wstring{ globals.AcpModel() };
        request.globalAgentCliPath = std::wstring{ globalAgentCliPath };
        if (const auto customModelLaunch = _CaptureCustomModelLaunchConfiguration(globals))
        {
            request.customModelSelection = customModelLaunch->selectionId;
        }
        if (request.globalAgentId.empty() && !request.globalAgentCliPath.empty())
        {
            request.detectedGlobalAgentId = std::wstring{ _DetectAgentCli() };
        }

        if (tab)
        {
            request.hasAgentOverride = forSettingsUpdate ? tab->HasExplicitAgentOverride() : tab->HasAgentOverride();
            if (request.hasAgentOverride)
            {
                request.agentIdOverride = std::wstring{ tab->AgentIdOverride() };
                request.agentModelOverride = std::wstring{ tab->AgentModelOverride() };
                request.agentCustomCommandOverride = std::wstring{ tab->AgentCustomCommandOverride() };
                request.agentSourceOverride = std::wstring{ tab->AgentSourceOverride() };
                request.agentWslDistroOverride = std::wstring{ tab->AgentWslDistroOverride() };
            }
            else
            {
                if (const auto sourceProfile = _ResolveAgentSourceProfile(tab, _settings))
                {
                    tab->AgentSourceProfileGuid(_AgentSourceProfileGuid(sourceProfile, _settings));
                    request.profileBackend = std::wstring{ sourceProfile.AgentPaneBackend() };
                }
                if (const auto control = tab->GetActiveTerminalControl())
                {
                    request.profileActiveShell = std::wstring{ control.ShellName() };
                }
            }
        }

        return _ResolveAgentPaneSettingsBinding(request);
    }

    bool TerminalPage::_IsSameAgentPaneBackend(
        const AgentPaneSettingsBinding& current,
        const AgentPaneSettingsBinding& target) noexcept
    {
        return current.agentId == target.agentId &&
               current.agentSource == target.agentSource &&
               current.agentWslDistro == target.agentWslDistro;
    }

    bool TerminalPage::_IsAgentPaneSettingsRebindAffected(
        const AgentPaneSettingsBinding& binding,
        const bool globalAgentChanged,
        const bool cloudModelChanged,
        const bool customModelLaunchChanged) noexcept
    {
        return binding.launchable &&
               ((globalAgentChanged && binding.followsGlobalAgent) ||
                (cloudModelChanged && binding.followsGlobalAcpModel) ||
                (customModelLaunchChanged &&
                 binding.supportsGlobalHostByok));
    }

    bool TerminalPage::_IsAgentPaneModelHotUpdateTarget(
        const std::optional<AgentPaneSettingsBinding>& binding,
        const std::optional<ConnectionState> connectionState,
        const bool helperEventReady,
        const bool agentConnected) noexcept
    {
        return binding &&
               binding->launchable &&
               binding->followsGlobalAcpModel &&
               agentConnected &&
               connectionState &&
               _CanRebindAgentPane(*connectionState, helperEventReady);
    }

    bool TerminalPage::_ShouldRecreateAgentPaneForModelHotUpdate(
        const std::optional<AgentPaneSettingsBinding>& binding,
        const std::optional<ConnectionState> connectionState,
        const bool helperEventReady,
        const bool agentConnected) noexcept
    {
        return binding &&
               binding->launchable &&
               binding->followsGlobalAcpModel &&
               (!agentConnected ||
                !connectionState ||
                !_CanRebindAgentPane(*connectionState, helperEventReady));
    }

    Json::Value TerminalPage::_BuildAgentPaneSettingsRebindPayload(
        const AgentPaneSettingsBinding& binding)
    {
        Json::Value params{ Json::objectValue };
        params["agent_id"] = winrt::to_string(winrt::hstring{ binding.agentId });
        params["agent_source"] = winrt::to_string(winrt::hstring{ binding.agentSource });
        params["wsl_distro"] = winrt::to_string(winrt::hstring{ binding.agentWslDistro });
        params["acp_model"] = winrt::to_string(winrt::hstring{ binding.acpModel });
        params["follows_global_acp_model"] = binding.followsGlobalAcpModel;
        params["custom_model_selection"] =
            winrt::to_string(winrt::hstring{ binding.customModelSelection });
        return params;
    }

    Json::Value TerminalPage::_BuildAgentPaneModelHotUpdatePayload(
        const AgentPaneSettingsBinding& binding,
        const std::wstring_view tabId,
        const std::wstring_view windowId)
    {
        Json::Value params{ Json::objectValue };
        params["window_id"] = winrt::to_string(winrt::hstring{ windowId });
        params["tab_id"] = winrt::to_string(winrt::hstring{ tabId });
        params["target_agent_id"] = winrt::to_string(winrt::hstring{ binding.agentId });
        params["acp_model"] = winrt::to_string(winrt::hstring{ binding.acpModel });
        params["follows_global_acp_model"] = binding.followsGlobalAcpModel;
        return params;
    }

    void TerminalPage::_RaiseAgentPaneRebindRequest(
        const winrt::com_ptr<Tab>& tab,
        const AgentPaneSettingsBinding& binding,
        const std::string_view operationId,
        const uint64_t generation)
    {
        if (!tab || operationId.empty())
        {
            return;
        }

        auto params = _BuildAgentPaneSettingsRebindPayload(binding);
        const auto runtimeConfig = _CaptureAgentRuntimeConfig();
        const auto automaticYoloTarget = AgentYoloPolicy::ShouldRequestAutomaticEnable(
            runtimeConfig.yoloEnabled,
            runtimeConfig.yoloPolicyBlocked,
            runtimeConfig.defaultAgentId,
            binding.agentId);
        params["automatic_yolo_target"] = automaticYoloTarget;
        params["yolo_enabled"] = automaticYoloTarget;
        params["yolo_policy_blocked"] = runtimeConfig.yoloPolicyBlocked;
        params["operation_id"] = std::string{ operationId };
        params["generation"] = Json::UInt64{ generation };
        params["window_id"] = std::to_string(_WindowProperties.WindowId());
        params["tab_id"] = winrt::to_string(tab->StableId());
        _RaiseProtocolEvent("rebind_agent", params);
    }

    TerminalPage::AgentRuntimeConfigSnapshot TerminalPage::_CaptureAgentRuntimeConfig() const
    {
        const auto& globals = _settings.GlobalSettings();
        const auto customModelLaunch = _CaptureCustomModelLaunchConfiguration(globals);
        return AgentRuntimeConfigSnapshot{
            std::wstring{ _ResolveEffectiveDelegateAgent(globals) },
            std::wstring{ globals.EffectiveDelegateAgent() },
            std::wstring{ globals.DelegateModel() },
            customModelLaunch ? customModelLaunch->selectionId : std::wstring{},
            ::Microsoft::Terminal::CustomModels::CaptureCatalog(globals.CustomModelProviders()),
            globals.EffectiveAutoFixEnabled(),
            std::wstring{ globals.EffectiveAcpAgent() },
            globals.AgentPaneYoloMode(),
            globals.IsYoloModePolicyLocked(),
            AgentPolicyTelemetry::AutoFixPolicyName(AgentPolicy::GetAutoFixPolicy()),
            _isVerticalLayout,
            globals.RenderAgentMarkdown(),
        };
    }

    Json::Value TerminalPage::_BuildAgentReadyRuntimeConfigPayload(
        const std::string_view tabId,
        const std::string_view windowId,
        const AgentRuntimeConfigSnapshot& config)
    {
        Json::Value params{ Json::objectValue };
        params["tab_id"] = std::string{ tabId };
        params["window_id"] = std::string{ windowId };
        params["automatic_yolo_target"] = config.yoloEnabled;
        params["yolo_enabled"] = config.yoloEnabled;
        params["yolo_policy_blocked"] = config.yoloPolicyBlocked;
        params["autofix_enabled"] = config.autofixEnabled;
        params["autofix_policy_state"] = config.autofixPolicyState;
        params["sessions_in_sidebar"] = config.sessionsInSidebar;
        params["render_agent_markdown"] = config.renderAgentMarkdown;
        params["delegate_agent"] = winrt::to_string(config.delegateAgent);
        params["delegate_agent_id"] = winrt::to_string(config.delegateAgentId);
        params["delegate_model"] = winrt::to_string(config.delegateModel);
        return params;
    }

    // Hot-propagate runtime agent config to the running wta-helper(s) over the
    // protocol event channel. A single consolidated `agent_config_changed`
    // event carries only the fields that changed:
    //   - autofix_enabled : the auto-suggest gate (was its own event)
    //   - autofix_policy_state : raw policy category for telemetry, not enforcement
    //   - delegate_agent + delegate_model : the delegate-tab agent identity
    //   - cloud_models + custom_models + custom_model_selection :
    //     credential-free picker metadata and its selected entry.
    //   - yolo_enabled + yolo_policy_blocked : the per-tab desired state,
    //     resolved for that tab's current provider, and the administrative gate.
    //   - sessions_in_sidebar : the active window layout's session-list surface.
    //   - render_agent_markdown : the helper's stopped-reply presentation.
    void TerminalPage::_EmitAgentRuntimeConfigIfChanged()
    {
        const auto current = _CaptureAgentRuntimeConfig();

        // First call just seeds the baseline — there's no running helper to
        // notify yet. Each helper requests the full catalog after its ACP
        // connection reaches Connected; argv carries only bounded bootstrap
        // identity/selection data.
        if (!_agentRuntimeConfigInitialized)
        {
            _lastAgentRuntimeConfig = current;
            _agentRuntimeConfigInitialized = true;
            return;
        }

        const auto& last = _lastAgentRuntimeConfig;
        const bool autofixChanged = last.autofixEnabled != current.autofixEnabled;
        const bool autofixPolicyChanged = last.autofixPolicyState != current.autofixPolicyState;
        const bool delegateChanged = last.delegateAgent != current.delegateAgent ||
                                     last.delegateAgentId != current.delegateAgentId ||
                                     last.delegateModel != current.delegateModel;
        const bool customModelsChanged =
            last.customModelSelection != current.customModelSelection ||
            last.customModels != current.customModels;
        const bool yoloChanged = last.defaultAgentId != current.defaultAgentId ||
                                 last.yoloEnabled != current.yoloEnabled ||
                                 last.yoloPolicyBlocked != current.yoloPolicyBlocked;
        const bool sessionsLayoutChanged = last.sessionsInSidebar != current.sessionsInSidebar;
        const bool markdownChanged = last.renderAgentMarkdown != current.renderAgentMarkdown;

        if (!autofixChanged && !autofixPolicyChanged && !delegateChanged && !customModelsChanged && !yoloChanged && !sessionsLayoutChanged && !markdownChanged)
        {
            _lastAgentRuntimeConfig = current;
            return;
        }

        Json::Value params{ Json::objectValue };
        params["window_id"] = std::to_string(_WindowProperties.WindowId());
        if (autofixChanged)
        {
            params["autofix_enabled"] = current.autofixEnabled;
        }
        if (autofixPolicyChanged)
        {
            params["autofix_policy_state"] = current.autofixPolicyState;
        }
        if (delegateChanged)
        {
            params["delegate_agent"] = winrt::to_string(current.delegateAgent);
            params["delegate_agent_id"] = winrt::to_string(current.delegateAgentId);
            params["delegate_model"] = winrt::to_string(current.delegateModel);
        }
        if (customModelsChanged)
        {
            params["custom_model_selection"] = winrt::to_string(current.customModelSelection);
            params["custom_models"] =
                ::Microsoft::Terminal::CustomModels::CatalogToJson(current.customModels);
        }
        if (sessionsLayoutChanged)
        {
            params["sessions_in_sidebar"] = current.sessionsInSidebar;
        }
        if (markdownChanged)
        {
            params["render_agent_markdown"] = current.renderAgentMarkdown;
        }
        const bool commonChanged = autofixChanged || autofixPolicyChanged || delegateChanged || customModelsChanged || sessionsLayoutChanged || markdownChanged;
        if (commonChanged)
        {
            _agentPaneLog("emitting agent_config_changed (hot settings update)");
            _RaiseProtocolEvent("agent_config_changed", params);
        }

        if (yoloChanged)
        {
            for (const auto& tab : _tabs)
            {
                const auto tabImpl = _GetTabImpl(tab);
                if (!tabImpl || !tabImpl->FindAgentPane())
                {
                    continue;
                }

                const auto binding = _ResolveAgentPaneSettingsBindingForTab(tabImpl);
                Json::Value yoloParams{ Json::objectValue };
                yoloParams["window_id"] = std::to_string(_WindowProperties.WindowId());
                yoloParams["tab_id"] = winrt::to_string(tabImpl->StableId());
                const auto automaticYoloTarget = _ResolveHotAutomaticYoloForAgentBinding(
                    last,
                    current,
                    binding,
                    std::wstring_view{ tabImpl->AgentCurrentId() });
                yoloParams["automatic_yolo_target"] = automaticYoloTarget;
                yoloParams["yolo_enabled"] = automaticYoloTarget;
                yoloParams["yolo_policy_blocked"] = current.yoloPolicyBlocked;
                _RaiseProtocolEvent("agent_config_changed", yoloParams);
            }
        }

        _lastAgentRuntimeConfig = current;
    }

    // Single source of the wta protocol-event wire shape. Wraps `params` in a
    // `{type:"event", method, params}` envelope, serializes it compactly, and
    // raises it on ProtocolVtSequenceReceived (which fans out to the agent
    // helper(s) over the COM event bus).
    bool TerminalPage::_RaiseProtocolEvent(std::string_view method, const Json::Value& params)
    {
        if (_receivingContentTransfer)
        {
            for (const auto key : { "tab_id", "new_tab_id" })
            {
                if (params[key].isString())
                {
                    const auto id = params[key].asString();
                    for (const auto& tab : _receivingContentTransfer->tabs)
                    {
                        if (id == winrt::to_string(tab->StableId()))
                        {
                            return false;
                        }
                    }
                }
            }
            if (params["pane_id"].isString() && _receivingContentTransfer->sessionIds.contains(params["pane_id"].asString()))
            {
                return false;
            }
        }
        Json::Value evt{ Json::objectValue };
        evt["type"] = "event";
        evt["method"] = std::string{ method };
        evt["params"] = params;

        Json::StreamWriterBuilder wb;
        wb["indentation"] = "";
        const auto eventTab = params["tab_id"].isString() ?
                                  _FindTabByStableId(winrt::to_hstring(params["tab_id"].asString())) :
                                  nullptr;
        if ((eventTab && !_GetTabIndex(*eventTab)) || _windowPanesShutdown)
        {
            winrt::get_self<implementation::ContentManager>(_manager)->DetachedSessionEvent.raise(
                _manager, winrt::to_hstring(Json::writeString(wb, evt)));
            return true;
        }
        ProtocolVtSequenceReceived.raise(
            *this,
            winrt::to_hstring(Json::writeString(wb, evt)));
        return true;
    }

    void TerminalPage::_RaiseConnectionStateEvent(std::string_view paneId,
                                                  std::string_view state,
                                                  std::string_view tabId,
                                                  std::optional<bool> processStarted)
    {
        if (paneId.empty() || state.empty())
        {
            return;
        }

        Json::Value params;
        params["pane_id"] = std::string{ paneId };
        if (!tabId.empty())
        {
            params["tab_id"] = std::string{ tabId };
        }
        params["state"] = std::string{ state };
        if (processStarted.has_value())
        {
            params["process_started"] = *processStarted;
        }
        _RaiseProtocolEvent("connection_state", params);
    }

    bool TerminalPage::_TryRaiseTerminalEndStateEvent(std::string_view paneId,
                                                      std::string_view state,
                                                      std::string_view tabId,
                                                      std::optional<bool> processStarted)
    {
        if (paneId.empty() || (state != "closed" && state != "failed"))
        {
            return false;
        }
        if (_receivingContentTransfer && _receivingContentTransfer->sessionIds.contains(std::string{ paneId }))
        {
            return false;
        }

        if (const auto paneSessionId = _TryParsePaneSessionId(paneId);
            paneSessionId && _settings.GlobalSettings().EffectiveAgentSessionManagementEnabled() &&
            winrt::get_self<ContentManager>(_manager)->AcceptsAgentSessionEvents(*paneSessionId))
        {
            _pendingRestoredSessionBindings.erase(*paneSessionId);
            // A CLI that exited on its own leaves nothing to resume. One that
            // was killed does: `closeOnExit` only closes a pane on a graceful
            // exit, so the pane outlives the failure and has to keep the
            // binding that describes how to bring the CLI back.
            // `_NotifyPanesClosing` is what drops a binding when the pane
            // itself goes away.
            if (state == "closed")
            {
                const auto bindingRemoved = _paneAgentSessions.erase(*paneSessionId) != 0;
                _explicitNativeAgentSessions.erase(*paneSessionId);
                _activeCliAgentPanes.erase(*paneSessionId);
                _interactiveResumeSessions.erase(*paneSessionId);
                if (bindingRemoved)
                {
                    _ApplyTabListProjection();
                }
            }
        }

        if (!_panesWithEmittedTerminalEndState.emplace(std::string{ paneId }).second)
        {
            return false;
        }

        _RaiseConnectionStateEvent(paneId, state, tabId, processStarted);
        return true;
    }

    // Close the agent pane in a specific tab, if it has one.
    //
    // Under the helper+master architecture, wta-helper processes are
    // ordinary conpty children of TermControl — the standard pane teardown
    // path (Pane::Close → ConptyConnection::Close → conpty pipes closed →
    // helper exits) is enough. Each tab has at most one agent pane.
    void TerminalPage::_TeardownAgentPane(const winrt::com_ptr<Tab>& tab)
    {
        if (!tab)
        {
            return;
        }
        if (const auto pane = tab->FindAgentPane())
        {
            _agentPaneLog("_TeardownAgentPane: closing agent pane on tab");
            pane->Close();
        } // Refresh the window-level bottom bar if this tab was the active
        tab->AgentCurrentId({});
        // one — its agent-pane state just transitioned to "absent".
        if (const auto activeTab = _GetFocusedTabImpl(); activeTab && activeTab == tab)
        {
            _UpdateBottomBarState();
        }
    }

    void TerminalPage::_RecreateAgentPane(
        const winrt::com_ptr<Tab>& tab,
        const AgentPaneRecreationOptions& options)
    {
        if (!tab)
        {
            _agentPaneLog("_RecreateAgentPane: missing tab");
            return;
        }

        _TeardownAgentPane(tab);
        _AutoCreateHiddenAgentPaneShared(
            tab,
            /*intoSessionsView*/ false,
            options.autoStash,
            {},
            {},
            {},
            {},
            {},
            {},
            options.focusPane);
    }

    // Recreate a SINGLE tab's agent pane when its per-tab agent override cannot
    // reuse the existing helper. It touches only this tab and does NOT restart
    // the shared master. The multi-agent master stays up; the freshly
    // spawned helper declares this tab's new agent in its `initialize`
    // handshake, so the master lazily spawns/reuses the matching CLI while
    // sibling tabs (and their agents) keep running untouched.
    //
    // `Pane::Close()` rewrites the tab's pane tree synchronously, so
    // `FindAgentPane()` is already null when we reopen — the conpty /
    // retiring content keeps its own master lease until session cleanup
    // finishes, independently of the replacement's lease.
    void TerminalPage::_RecreateAgentPaneForTab(const winrt::com_ptr<Tab>& tab)
    {
        if (!tab)
        {
            return;
        }
        const auto tabId = tab->StableId();
        const auto tabKey = winrt::to_string(tabId);
        if (!_agentTabRetirements.BeginRecreation(tabKey))
        {
            _agentPaneLog("_RecreateAgentPaneForTab: retirement already pending for tab");
            return;
        }
        const bool hadPane = tab->FindAgentPane() != nullptr;
        _BeginAgentSessionRetirement(
            false,
            { tabId },
            "agent_switch",
            {},
            [weakThis = get_weak(), tabId, tabKey, hadPane](const std::string_view) {
                if (const auto strongThis = weakThis.get())
                {
                    const bool shouldReopen = strongThis->_agentTabRetirements.Complete(tabKey);
                    const auto currentTab = strongThis->_FindTabByStableId(tabId);
                    if (!currentTab)
                    {
                        return;
                    }

                    const auto focusedTab = strongThis->_GetFocusedTabImpl();
                    const auto recreationOptions = _GetAgentPaneRecreationOptions(
                        currentTab->HasStashedAgentPane(),
                        focusedTab && focusedTab == currentTab);
                    strongThis->_TeardownAgentPane(currentTab);
                    if (!shouldReopen)
                    {
                        currentTab->SetAgentChipOverride(std::nullopt);
                        return;
                    }
                    if (hadPane)
                    {
                        strongThis->_AutoCreateHiddenAgentPaneShared(
                            currentTab,
                            /*intoSessionsView*/ false,
                            recreationOptions.autoStash,
                            {},
                            {},
                            {},
                            {},
                            {},
                            {},
                            recreationOptions.focusPane);
                    }
                    else if (focusedTab && focusedTab == currentTab)
                    {
                        strongThis->_OpenOrReuseAgentPane(false, L"AgentSwitch");
                    }
                    else
                    {
                        // The old helper may already have closed and removed
                        // its pane before this switch reached the tab. Restore
                        // the background tab's normal pre-warmed state without
                        // making the replacement pane visible.
                        strongThis->_AutoCreateHiddenAgentPaneShared(
                            currentTab,
                            /*intoSessionsView*/ false,
                            /*autoStash*/ true,
                            {},
                            {},
                            {},
                            {},
                            {},
                            {},
                            /*focusPane*/ false);
                    }
                }
            });
    }

    void TerminalPage::_ApplyAgentPaneBindingForTab(
        const winrt::com_ptr<Tab>& tab,
        const AgentPaneSettingsBinding& current,
        const AgentPaneSettingsBinding& target)
    {
        if (!tab)
        {
            return;
        }

        const auto pane = tab->FindAgentPane();
        const auto content = tab->FindAgentPaneContent();
        const auto control = pane ? pane->GetTerminalControl() : nullptr;
        const bool helperEventReady =
            content &&
            winrt::get_self<implementation::AgentPaneContent>(content)->IsHelperEventReady();
        if (!control ||
            !_CanSwitchAgentInPlace(
                current,
                target,
                control.ConnectionState(),
                helperEventReady))
        {
            _agentPaneLog("OnAgentSwitchRequested: recreating pane across an unsupported or unready boundary");
            _RecreateAgentPaneForTab(tab);
            return;
        }

        const auto tabId = tab->StableId();
        const auto rebindGeneration = ++_agentRebindGeneration;
        _BeginAgentSessionRetirement(
            false,
            { tabId },
            "agent_picker_rebind",
            {},
            [weakThis = get_weak(), tabId, target, rebindGeneration](const std::string_view operationId) {
                if (const auto strongThis = weakThis.get())
                {
                    const auto currentTab = strongThis->_FindTabByStableId(tabId);
                    if (!currentTab)
                    {
                        return;
                    }

                    const auto pane = currentTab->FindAgentPane();
                    if (!pane)
                    {
                        return;
                    }
                    const auto content = currentTab->FindAgentPaneContent();
                    const auto control = pane->GetTerminalControl();
                    const bool helperEventReady =
                        content &&
                        winrt::get_self<implementation::AgentPaneContent>(content)->IsHelperEventReady();
                    if (operationId.empty() ||
                        !control ||
                        !_CanRebindAgentPane(control.ConnectionState(), helperEventReady))
                    {
                        const auto focusedTab = strongThis->_GetFocusedTabImpl();
                        const auto recreationOptions = _GetAgentPaneRecreationOptions(
                            currentTab->HasStashedAgentPane(),
                            focusedTab && focusedTab == currentTab);
                        _agentPaneLog(
                            "OnAgentSwitchRequested: helper became unavailable during retirement; recreating pane");
                        strongThis->_RecreateAgentPane(currentTab, recreationOptions);
                        return;
                    }

                    _agentPaneLog(
                        "OnAgentSwitchRequested: rebinding existing helper to selected agent");
                    strongThis->_RaiseAgentPaneRebindRequest(
                        currentTab,
                        target,
                        operationId,
                        rebindGeneration);
                }
            });
    }

    std::shared_ptr<Pane> TerminalPage::_WrapInAgentPaneContent(std::shared_ptr<Pane> rawPane)
    {
        if (!rawPane)
        {
            return rawPane;
        }
        const auto innerTerm = rawPane->GetContent().try_as<winrt::TerminalApp::TerminalPaneContent>();
        if (!innerTerm)
        {
            // Defensive fallback — shouldn't happen for a terminal-content pane.
            _agentPaneLog("_WrapInAgentPaneContent: rawPane content is not TerminalPaneContent — using unwrapped pane");
            return rawPane;
        }
        // The raw Pane's first border currently parents the TermControl;
        // release it before AgentPaneContent re-parents it as the wrapper's
        // ContentPresenter child. Without this, XAML throws because the
        // TermControl would be in two visual trees at once.
        if (const auto rootGrid = rawPane->GetRootElement())
        {
            if (rootGrid.Children().Size() > 0)
            {
                if (const auto border = rootGrid.Children().GetAt(0).try_as<winrt::Windows::UI::Xaml::Controls::Border>())
                {
                    border.Child(nullptr);
                }
            }
        }
        auto agentContent = winrt::make<winrt::TerminalApp::implementation::AgentPaneContent>(innerTerm);
        winrt::get_self<ContentManager>(_manager)->MarkAgentHelper(innerTerm.GetTermControl().ContentId());
        if (const auto agentImpl = winrt::get_self<implementation::AgentPaneContent>(agentContent))
        {
            agentImpl->UpdateSettings(_settings);
            const auto flowDirection = _isRightToLeft ? FlowDirection::RightToLeft : FlowDirection::LeftToRight;
            agentImpl->AgentBarRoot().FlowDirection(flowDirection);
            agentImpl->SessionsHintRoot().FlowDirection(flowDirection);
        }
        // Apply the cached fallback immediately when a pane is created
        // mid-session (#348). The next theme refresh replaces it with the
        // agent pane's own background color.
        if (_agentBarBackgroundBrush && _agentBarForegroundBrush)
        {
            if (const auto agentImpl = winrt::get_self<implementation::AgentPaneContent>(agentContent))
            {
                agentImpl->ApplyThemeColors(_agentBarBackgroundBrush, _agentBarForegroundBrush);
            }
        }
        return std::make_shared<Pane>(agentContent);
    }

    // Tells wta to clear a tab's session (conversation history + ACP
    // SessionId binding) WITHOUT dropping the TabSession key. "Tab is
    // still around, but the user wants a clean slate for it."
    void TerminalPage::_NotifyAgentTabReset(const winrt::hstring& tabId)
    {
        if (tabId.empty())
        {
            return;
        }

        Json::Value tabParams;
        tabParams["tab_id"] = winrt::to_string(tabId);
        _RaiseProtocolEvent("reset_tab_session", tabParams);
    }

    void TerminalPage::_BeginAgentSessionRetirement(
        const bool scopeAll,
        std::vector<winrt::hstring> tabIds,
        std::string reason,
        std::string requestId,
        std::function<void(std::string_view)> continuation)
    {
        if (!scopeAll && tabIds.empty())
        {
            continuation({});
            return;
        }

        auto& sharedWta = winrt::TerminalApp::implementation::SharedWta::Instance();
        const auto registration = sharedWta.RegisterRetirement(scopeAll, reason, requestId);
        if (registration.operationId.empty())
        {
            _agentPaneLog("_BeginAgentSessionRetirement: failed to allocate operation id; continuing teardown");
            continuation({});
            return;
        }

        const auto [pending, inserted] = _pendingAgentRetirements.emplace(
            registration.operationId,
            _PendingAgentRetirement{ std::move(continuation), reason });
        if (!inserted)
        {
            sharedWta.ReleaseRetirementContinuation(registration.operationId);
            _agentPaneLog("_BeginAgentSessionRetirement: page already joined operation");
            return;
        }

        if (registration.alreadyCompleted)
        {
            _CompleteAgentSessionRetirement(registration.operationId, false);
            return;
        }

        if (registration.shouldPublish)
        {
            Json::Value params;
            params["operation_id"] = registration.operationId;
            params["scope"] = scopeAll ? "all" : "tabs";
            params["reason"] = reason;
            params["tab_ids"] = Json::arrayValue;
            for (const auto& tabId : tabIds)
            {
                if (!tabId.empty())
                {
                    params["tab_ids"].append(winrt::to_string(tabId));
                }
            }
            _RaiseProtocolEvent("retire_agent_sessions", params);
        }

        _WaitForAgentSessionRetirement(registration.operationId);
    }

    safe_void_coroutine TerminalPage::_WaitForAgentSessionRetirement(std::string operationId)
    {
        const auto weakThis = get_weak();
        const auto dispatcher = Dispatcher();
        co_await winrt::resume_after(std::chrono::seconds{ 17 });
        co_await winrt::resume_foreground(dispatcher);
        if (const auto strongThis = weakThis.get())
        {
            strongThis->_CompleteAgentSessionRetirement(operationId, true);
        }
    }

    void TerminalPage::_CompleteAgentSessionRetirement(const std::string_view operationId, const bool timedOut)
    {
        auto pending = _pendingAgentRetirements.find(std::string{ operationId });
        if (pending == _pendingAgentRetirements.end())
        {
            return;
        }

        auto continuation = std::move(pending->second.continuation);
        const auto reason = std::move(pending->second.reason);
        _pendingAgentRetirements.erase(pending);

        auto& sharedWta = winrt::TerminalApp::implementation::SharedWta::Instance();
        sharedWta.CompleteRetirement(operationId, timedOut);
        if (timedOut)
        {
            _agentPaneLog(
                "_CompleteAgentSessionRetirement: timed out after 17 seconds; continuing local teardown reason=" + reason);
        }
        const auto releaseContinuation = wil::scope_exit([&sharedWta, operationId] {
            sharedWta.ReleaseRetirementContinuation(operationId);
        });
        continuation(operationId);
    }

    void TerminalPage::OnAgentSessionsRetired(hstring eventJson)
    {
        Json::Value event;
        Json::CharReaderBuilder reader;
        std::istringstream stream{ winrt::to_string(eventJson) };
        std::string errors;
        if (!Json::parseFromStream(reader, stream, &event, &errors) ||
            !event.isMember("params") || !event["params"].isObject())
        {
            _agentPaneLog("OnAgentSessionsRetired: malformed event");
            return;
        }

        const auto& params = event["params"];
        if (!params.isMember("operation_id") || !params["operation_id"].isString() ||
            params["operation_id"].asString().empty() ||
            !params.isMember("success") || !params["success"].isBool() ||
            !params.isMember("reason") || !params["reason"].isString() ||
            !params.isMember("failed_tabs") || !params["failed_tabs"].isArray())
        {
            _agentPaneLog("OnAgentSessionsRetired: invalid completion payload");
            return;
        }

        const auto operationId = params["operation_id"].asString();
        winrt::TerminalApp::implementation::SharedWta::Instance().CompleteRetirement(operationId);
        if (!params["success"].asBool())
        {
            _agentPaneLog(
                "OnAgentSessionsRetired: master used logical fallback for " +
                std::to_string(params["failed_tabs"].size()) + " tab(s)");
        }
        _CompleteAgentSessionRetirement(operationId, false);
    }

    void TerminalPage::OnSessionRegistryChanged(hstring eventJson)
    {
        Json::Value event;
        Json::CharReaderBuilder reader;
        std::istringstream stream{ winrt::to_string(eventJson) };
        std::string errors;
        if (Json::parseFromStream(reader, stream, &event, &errors) &&
            event["params"].isObject())
        {
            const auto& params = event["params"];
            const auto sessionId = params.get("session_id", "").asString();
            const auto status = params.get("status", "").asString();
            const auto providerId = params.get("provider_id", "").asString();
            const auto lastActivityAtMs = params["last_activity_at_ms"].isUInt64() ?
                                              std::optional<uint64_t>{ params["last_activity_at_ms"].asUInt64() } :
                                              std::nullopt;
            const auto cwd = params["cwd"].isString() && !params["cwd"].asString().empty() &&
                                     !(providerId == "antigravity" && params.get("origin", "").asString() != "AgentPane") ?
                                 std::optional<std::string>{ params["cwd"].asString() } :
                                 std::nullopt;
            const auto paneSessionId = params["pane_session_id"].isString() ?
                                           params["pane_session_id"].asString() :
                                           std::string{};
            if (!sessionId.empty() && !status.empty() &&
                _ApplyAgentSessionStatusDelta(sessionId, paneSessionId, providerId, lastActivityAtMs, status, cwd))
            {
                if (_AreRecentAgentSessionsVisible())
                {
                    _RequestSidebarHistoryRefresh(false);
                }
                return;
            }
        }

        _RequestAgentSnapshotRefresh();
        if (_AreRecentAgentSessionsVisible())
        {
            _RequestSidebarHistoryRefresh(false);
        }
    }

    bool TerminalPage::_ApplyAgentSessionStatusDelta(const std::string_view sessionId,
                                                     const std::string_view paneSessionId,
                                                     const std::string_view providerId,
                                                     const std::optional<uint64_t> lastActivityAtMs,
                                                     const std::string_view status,
                                                     std::optional<std::string> cwd)
    {
        if (sessionId.empty() ||
            (status != "Idle" &&
             status != "Working" &&
             status != "Attention" &&
             status != "Error" &&
             status != "InUse" &&
             status != "Ended" &&
             status != "Historical"))
        {
            return false;
        }

        const auto sessionIdString = std::string{ sessionId };
        const auto statusString = std::string{ status };
        const auto providerIdString = std::string{ providerId };
        const auto paneId = _TryParsePaneSessionId(paneSessionId);
        _SyncNativeAgentStatusMode();
        if (paneId && !winrt::get_self<ContentManager>(_manager)->AcceptsAgentSessionEvents(*paneId))
        {
            return false;
        }
        const auto incoming = _RichTabAgentInfo{ sessionIdString, statusString, providerIdString, lastActivityAtMs, paneId, std::move(cwd) };
        const auto rejectsIncoming = [&](const auto& info) {
            return info.sessionId == sessionId && info.paneSessionId == paneId &&
                   !(info.providerId.empty() && !providerId.empty()) &&
                   !_ShouldReplaceReportedAgentState(info, incoming);
        };
        const auto previous = _richTabAgentStatusBySessionId.find(sessionIdString);
        const auto statusChanged = previous == _richTabAgentStatusBySessionId.end() ||
                                   previous->second.status != statusString ||
                                   previous->second.paneSessionId != paneId;
        if (const auto existing = _richTabAgentStatusBySessionId.find(sessionIdString);
            existing != _richTabAgentStatusBySessionId.end() && rejectsIncoming(existing->second))
        {
            return true;
        }
        const auto updateInfo = [&](auto& info, const _RichTabAgentInfo& report) {
            if (info.sessionId == report.sessionId && info.paneSessionId == report.paneSessionId &&
                info.providerId.empty() && !report.providerId.empty())
            {
                info.providerId = report.providerId;
            }
            if (!info.sessionId.empty() && info.paneSessionId == report.paneSessionId &&
                !_ShouldReplaceReportedAgentState(info, report))
            {
                return;
            }
            const auto sameSession = info.sessionId.empty() ||
                                     (info.sessionId == report.sessionId && info.paneSessionId == report.paneSessionId);
            if (!sameSession)
            {
                info = report;
                return;
            }
            info.sessionId = report.sessionId;
            info.paneSessionId = report.paneSessionId;
            info.status = report.status;
            if (report.status != "Attention")
            {
                info.inputRequired = false;
            }
            if (report.status != "Error")
            {
                info.canonicalError = false;
            }
            if (report.status != "Working")
            {
                info.canonicalWorking = false;
            }
            if (!report.providerId.empty())
            {
                info.providerId = report.providerId;
            }
            info.lastActivityAtMs = report.lastActivityAtMs;
            info.cwd = report.cwd;
        };
        ++_agentSnapshotRequestGeneration;
        _richTabAgentCwdAvailable = true;
        if (_agentSnapshotRefreshInFlight)
        {
            _agentSnapshotRefreshPending = true;
        }
        auto& sessionInfo = _richTabAgentStatusBySessionId[sessionIdString];
        updateInfo(sessionInfo, incoming);
        if (paneId)
        {
            auto& paneInfo = _richTabAgentStatusByPaneId[*paneId];
            const auto wasAttention = paneInfo.sessionId == sessionInfo.sessionId && paneInfo.status == "Attention";
            updateInfo(paneInfo, sessionInfo);
            if (!wasAttention && paneInfo.sessionId == sessionInfo.sessionId && paneInfo.status == "Attention")
            {
                _RaiseAgentAttentionBell(*paneId);
            }
        }
        if (statusChanged && sessionInfo.status == statusString && sessionInfo.paneSessionId == paneId)
        {
            _agentPaneLog("agent_status_projection: source=delta session=" + sessionIdString +
                          " pane=" + std::string{ paneSessionId } + " status=" + statusString);
        }
        _UpdateAgentCompletions();
        for (const auto& runtimeTab : _RuntimeTabs())
        {
            if (const auto tab = _GetTabImpl(runtimeTab))
            {
                _UpdateTabIcon(*tab);
                if (_tabStrip.RichTabAgentStatusVisible() || _RichTabCwdDependentFieldsVisible())
                {
                    if (const auto rootPane = tab->GetRootPane())
                    {
                        rootPane->WalkTree([&](const auto& pane) {
                            if (const auto control = pane->GetTerminalControl())
                            {
                                _AttachOrUpdateRichTabControl(control);
                                _UpdateRichTabFirstPartyFields(control);
                            }
                            return false;
                        });
                    }
                    _RefreshRichTabForTab(*tab, false, false);
                }
                _RefreshTabStripPaneItems(tab);
            }
        }

        // History needs canonical identity and authoritative window attribution,
        // neither of which is carried by this delta. Its caller requests the
        // existing throttled full snapshot rather than matching only session ID.
        return true;
    }

    void TerminalPage::_RaiseAgentAttentionBell(const winrt::guid& paneSessionId)
    {
        if (!winrt::get_self<ContentManager>(_manager)->AcceptsAgentSessionEvents(paneSessionId))
        {
            return;
        }
        for (const auto& runtimeTab : _RuntimeTabs())
        {
            if (const auto tab = _GetTabImpl(runtimeTab))
            {
                if (const auto rootPane = tab->GetRootPane(); rootPane && rootPane->FindPaneBySessionId(paneSessionId))
                {
                    tab->RaiseBellIndicator();
                    return;
                }
            }
        }
    }

    // Tells wta that a tab has been destroyed so it can drop the per-tab
    // TabSession and any session_to_tab routing keyed to it.
    void TerminalPage::_NotifyAgentTabClosed(const winrt::hstring& tabId)
    {
        if (tabId.empty())
        {
            return;
        }
        if (_freAutoInstallTargetTabId == tabId)
        {
            _freAutoInstallTargetTabId = {};
        }

        Json::Value tabParams;
        tabParams["tab_id"] = winrt::to_string(tabId);
        tabParams["window_id"] = std::to_string(_WindowProperties.WindowId());
        _RaiseProtocolEvent("tab_closed", tabParams);
    }

    // Explicitly emit `connection_state` for every terminal leaf under
    // `rootPane`. Needed because UI-initiated pane/tab close goes
    // through `ControlCore::_closeConnection` which revokes the
    // `ConnectionStateChanged` listener BEFORE the connection transitions
    // to Closed — so the normal `TermControl::ConnectionStateChanged ->
    // ProtocolVtSequenceReceived` bridge installed in
    // `_RegisterTerminalEvents` never fires for these paths. Without an
    // explicit emit, wta's session-list rows bound to those pane GUIDs
    // stay stuck at their last live status (Idle / Working /
    // "waiting for input") forever.
    //
    // Process-initiated close (agent typed `/exit`, conpty closes
    // naturally) still goes through the normal bridge because the
    // connection's own state machine drives the transition before the
    // revoker runs.
    //
    // Must be called BEFORE the destructive op (`pane->Close()`,
    // `tab.Shutdown()`) — once content is destroyed,
    // `GetTerminalControl()` returns null and the SessionId is
    // unresolvable.
    void TerminalPage::_NotifyPanesClosing(const std::shared_ptr<Pane>& rootPane)
    {
        if (!rootPane)
        {
            return;
        }
        rootPane->WalkTree([this](const std::shared_ptr<Pane>& p) -> void {
            if (!p)
            {
                return;
            }
            const auto control = p->GetTerminalControl();
            if (!control)
            {
                return;
            }
            const auto paneIdStr = _FindSessionIdForControl(control);
            if (paneIdStr.empty())
            {
                return;
            }
            if (_receivingContentTransfer && _receivingContentTransfer->sessionIds.contains(paneIdStr))
            {
                return;
            }
            const auto stateStr = control.ConnectionState() == ConnectionState::Failed ? "failed" : "closed";
            std::optional<bool> processStarted;
            if (control.ConnectionState() == ConnectionState::Failed)
            {
                if (const auto connection = control.Connection().try_as<ConptyConnection>())
                {
                    processStarted = connection.ProcessStarted();
                }
            }
            // Failure evidence must reach the owner before removal clears it,
            // even when teardown beats the queued connection-state callback.
            if (stateStr == std::string_view{ "failed" })
            {
                _TryRaiseTerminalEndStateEvent(paneIdStr, stateStr, _FindTabIdForSessionId(paneIdStr), processStarted);
            }
            _PublishNativeAgentObservation(control, "removed");
            if (stateStr == std::string_view{ "closed" })
            {
                _TryRaiseTerminalEndStateEvent(paneIdStr, stateStr, _FindTabIdForSessionId(paneIdStr), processStarted);
            }
            // This pane is going away for good, so its agent binding goes with
            // it — including the failed case that the call above deliberately
            // keeps for panes that merely outlived their CLI.
            if (const auto paneSessionId = _TryParsePaneSessionId(paneIdStr))
            {
                _ForgetPaneAgentIdentity(*paneSessionId);
            }
        });
    }

    void TerminalPage::_ForgetPaneAgentIdentity(const winrt::guid& paneId)
    {
        _paneAgentSessions.erase(paneId);
        _explicitNativeAgentSessions.erase(paneId);
        _pendingRestoredSessionBindings.erase(paneId);
        _activeCliAgentPanes.erase(paneId);
        _interactiveResumeSessions.erase(paneId);
        _richTabEndedSessionByPaneId.erase(paneId);
    }

    // Tells wta that the focused tab changed so it can re-project per-tab
    // agent-pane state (view, pane_open, autofix snapshot). wta echoes the
    // authoritative state via `agent_state_changed`, which `OnAgentStateChanged`
    // applies to the local AgentPaneContent mirror and refreshes the bottom bar.
    // wta is the single source of truth for these fields, so the C++ side
    // never reads its own cached mirror on tab switch — it just asks wta.
    void TerminalPage::_NotifyAgentTabChanged(const winrt::hstring& tabId)
    {
        if (tabId.empty() || _receivingContentTransfer)
        {
            return;
        }

        Json::Value tabParams;
        tabParams["tab_id"] = winrt::to_string(tabId);
        tabParams["window_id"] = std::to_string(_WindowProperties.WindowId());
        _RaiseProtocolEvent("tab_changed", tabParams);
    }

    // C++ → wta request for changing per-tab agent-pane UI state. The target
    // tab carries its own StableId. wta echoes back via `agent_state_changed`
    // which lands in `OnAgentStateChanged`, which routes by `tab_id` to the
    // specific AgentPaneContent.
    void TerminalPage::_RequestAgentStateForTab(const winrt::com_ptr<Tab>& tab,
                                                std::optional<std::string_view> view,
                                                std::optional<bool> paneOpen)
    {
        Json::Value params;
        params["window_id"] = std::to_string(_WindowProperties.WindowId());

        if (tab)
        {
            const auto stableId = tab->StableId();
            if (!stableId.empty())
            {
                params["tab_id"] = winrt::to_string(stableId);
            }
            if (const auto pane = tab->FindAgentPane())
            {
                if (const auto control = pane->GetTerminalControl())
                {
                    params["copy_on_select"] = control.Settings().CopyOnSelect();
                    params["pane_id"] = winrt::to_string(::Microsoft::Console::Utils::GuidToString(pane->GetSessionId()));
                    params["context_menu_bridge"] = true;
                }
            }
        }

        std::string logSuffix;
        if (view.has_value())
        {
            params["view"] = std::string{ *view };
            logSuffix += " view=" + std::string{ *view };
        }
        if (paneOpen.has_value())
        {
            params["pane_open"] = *paneOpen;
            logSuffix += " pane_open=" + std::string{ *paneOpen ? "true" : "false" };
        }
        _agentPaneLog(std::string{ "requesting set_agent_state:" } + logSuffix);
        _RaiseProtocolEvent("set_agent_state", params);
    }

    bool TerminalPage::_EnsureSharedWtaService()
    {
        if (!AppLogic::Current())
        {
            return false;
        }
        auto& shared = SharedWta::Instance();
        if (shared.IsRunning())
        {
            return true;
        }
        if (!shared.CanStart() || _sharedWtaFallbackProbeInFlight)
        {
            return false;
        }
        const auto wtaPath = _DetectWtaPath();
        if (wtaPath.empty())
        {
            return false;
        }
        if (_settings.GlobalSettings().EffectiveAcpAgent().empty())
        {
            _sharedWtaFallbackProbeInFlight = true;
            _StartSharedWtaServiceWithFallback();
            return false;
        }
        return shared.EnsureStarted(wtaPath, _BuildSharedWtaExtraArgs(), _BuildSharedWtaEnvironment());
    }

    safe_void_coroutine TerminalPage::_StartSharedWtaServiceWithFallback()
    {
        const auto weakThis = get_weak();
        const auto dispatcher = Dispatcher();
        std::unordered_set<std::wstring> availableAgents;
        try
        {
            co_await winrt::resume_background();
            availableAgents = ::Microsoft::Terminal::AgentAvailability::ProbeHostAgentIds();
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
        }
        co_await wil::resume_foreground(dispatcher);
        if (const auto page = weakThis.get())
        {
            page->_sharedWtaFallbackProbeInFlight = false;
            auto& shared = SharedWta::Instance();
            if (shared.CanStart())
            {
                const auto extraArgs = page->_BuildSharedWtaExtraArgs([&]() {
                    for (const auto& agent : ::Microsoft::Terminal::Settings::Model::AgentRegistry::FilteredAcpAgents())
                    {
                        if (availableAgents.contains(std::wstring{ agent.id }))
                        {
                            return winrt::hstring{ agent.id };
                        }
                    }
                    return winrt::hstring{};
                });
                if (!shared.EnsureStarted(page->_DetectWtaPath(), extraArgs, page->_BuildSharedWtaEnvironment()))
                {
                    co_return;
                }
            }
            if (shared.IsRunning())
            {
                page->_RequestAgentSnapshotRefresh();
            }
        }
    }

    // Builds the per-process flag/value pairs that wta-master inherits
    // at spawn time. Single source of truth so the first-acquire path
    // (`_AutoCreateHiddenAgentPaneShared`) and the settings-change-
    // driven respawn path (`_ReconcileAgentSettings` → `SharedWta::Restart`)
    // stay in sync. Each pair is pushed as two separate vector elements
    // so SharedWta can apply its own Windows command-line quoting.
    std::vector<std::wstring> TerminalPage::_BuildSharedWtaExtraArgs(const std::function<winrt::hstring()>& detectFallback)
    {
        const auto& globals = _settings.GlobalSettings();
        // Resolved here (not on the caller side) so the Restart path
        // doesn't have to duplicate the lookup. `agentCliPath` may be
        // empty when no agent CLI is detected but policy doesn't actively
        // block — pass through anyway; wta will surface the failure to
        // spawn the child as an ACP error.
        const auto agentCliPath = _ResolveEffectiveAgentCliPath(globals, [this, &detectFallback]() {
            return detectFallback ? detectFallback() : _DetectAgentCli();
        });

        std::vector<std::wstring> extraArgs;
        const auto pushFlagValue = [&extraArgs](const std::wstring_view flag, const std::wstring_view value) {
            if (value.empty())
            {
                return;
            }
            extraArgs.emplace_back(flag);
            extraArgs.emplace_back(value);
        };
        if (agentCliPath.empty())
        {
            // Omitting this flag restores WTA's executable Copilot default.
            extraArgs.emplace_back(L"--agent=");
        }
        else
        {
            pushFlagValue(L"--agent", agentCliPath);
        }
        pushFlagValue(L"--agent-id", globals.EffectiveAcpAgent());
        // Pass the GPO-filtered set of allowed agent ids to the master.
        // A per-tab helper declares the agent it wants by *id* over the
        // pipe; the master reconstructs the command from that id only when
        // it appears in this set (otherwise it falls back to --agent). This
        // keeps a peer/compromised helper from driving the master to spawn
        // a policy-blocked agent — and, combined with the master refusing
        // to execute any command string off the pipe, closes the
        // arbitrary-process-spawn surface. FilteredAcpAgents() is the same
        // policy-filtered list the picker/auto-detect use.
        {
            namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
            std::wstring allowedIds;
            for (const auto& agent : Reg::FilteredAcpAgents())
            {
                if (agent.id.empty())
                {
                    continue;
                }
                if (!allowedIds.empty())
                {
                    allowedIds.push_back(L',');
                }
                allowedIds.append(agent.id);
            }
            // Always communicate the policy — even when it filters to nothing.
            // FilteredAcpAgents() is empty ONLY when an AllowedAgents GPO policy
            // is active and blocks every built-in ACP agent (with no policy the
            // list is the full built-in set). Omitting the flag would read on
            // the master as "no host policy" (absent => accept any known id),
            // letting a peer/compromised helper request a blocked built-in id —
            // a policy bypass. So when the set is empty we still pass the flag,
            // fail-closed, and the master blocks every helper-selected id.
            //
            // An empty value can't survive as its own argv token (SharedWta's
            // command-line builder, like pushFlagValue, drops empty args), so we
            // attach it with '=': `--allowed-agent-ids=` is one non-empty token
            // that clap parses to [""] — present-but-empty => block all. See
            // master::normalize_allowed_agent_ids and its round-trip unit test.
            if (allowedIds.empty())
            {
                extraArgs.emplace_back(L"--allowed-agent-ids=");
            }
            else
            {
                pushFlagValue(L"--allowed-agent-ids", allowedIds);
            }
        }
        if (!globals.EffectiveAutoFixEnabled())
        {
            extraArgs.emplace_back(L"--no-autofix");
        }
        pushFlagValue(L"--autofix-policy-state", winrt::to_hstring(AgentPolicyTelemetry::AutoFixPolicyName(AgentPolicy::GetAutoFixPolicy())));
        if (!globals.EffectiveAgentSessionManagementEnabled())
        {
            extraArgs.emplace_back(L"--no-session-management");
        }
        if (const auto lang = _ResolveEffectiveLanguage(globals); !lang.empty())
        {
            pushFlagValue(L"--language", lang);
        }
        if (!_IsAgentByokConfigured(globals.EffectiveAcpAgent(), globals))
        {
            pushFlagValue(L"--acp-model", globals.AcpModel());
        }
        pushFlagValue(L"--delegate-agent", _ResolveEffectiveDelegateAgent(globals));
        pushFlagValue(L"--delegate-agent-id", globals.EffectiveDelegateAgent());
        pushFlagValue(L"--delegate-model", globals.DelegateModel());
        return extraArgs;
    }

    std::vector<std::pair<std::wstring, std::wstring>> TerminalPage::_BuildSharedWtaEnvironment()
    {
        const auto& globals = _settings.GlobalSettings();
        std::vector<std::pair<std::wstring, std::wstring>> environment{
            { L"WTA_CUSTOM_MODEL_BASE_URL", L"" },
            { L"WTA_CUSTOM_MODEL_ID", L"" },
            { L"WTA_CUSTOM_MODEL_CREDENTIAL_ID", L"" },
            { L"WTA_CUSTOM_MODEL_API_KEY_REQUIRED", L"0" },
        };
        if (const auto custom = _CaptureCustomModelLaunchConfiguration(globals))
        {
            environment[0].second = custom->endpoint;
            environment[1].second = custom->modelId;
            environment[2].second = custom->credentialId;
            environment[3].second = custom->apiKeyRequired ? L"1" : L"0";
        }
        return environment;
    }

    // Helper+master agent-pane creation. The C++ side spawns one wta-helper as
    // a regular conpty child per agent pane; SharedWta owns the singleton
    // wta-master process that the helpers connect to over a named pipe (helper
    // ↔ master speaks ACP JSON-RPC, master owns the single agent CLI subprocess).
    // See doc/specs/Multi-window-agent-pane.md.
    bool TerminalPage::_AutoCreateHiddenAgentPaneShared(winrt::com_ptr<Tab> tab,
                                                        bool intoSessionsView,
                                                        bool autoStash,
                                                        std::string_view initialLoadSessionId,
                                                        std::string_view initialLoadCwd,
                                                        std::wstring_view initialAuthAgent,
                                                        std::string_view initialView,
                                                        std::wstring_view initialPanePosition,
                                                        float initialPaneSize,
                                                        bool focusPane,
                                                        std::wstring_view initialYoloControlOwner)
    {
        if (!tab || !tab->GetActiveTerminalControl())
        {
            return false;
        }
        if (autoStash && tab->AgentPrewarmSuppressed())
        {
            _agentPaneLog("_AutoCreateHiddenAgentPaneShared: prewarm suppressed after explicit close");
            return false;
        }
        // Refuse if this tab already has an agent pane — caller should
        // have decided to focus / toggle / etc instead of creating again.
        if (tab->FindAgentPane())
        {
            _agentPaneLog("_AutoCreateHiddenAgentPaneShared: tab already has an agent pane");
            return false;
        }

        const auto wtaPath = _DetectWtaPath();
        if (wtaPath.empty())
        {
            _agentPaneLog("_AutoCreateHiddenAgentPaneShared: no WTA path");
            return false;
        }

        const auto& globals = _settings.GlobalSettings();
        const auto sourceProfile = _ResolveAgentSourceProfile(tab, _settings);
        if (sourceProfile)
        {
            tab->AgentSourceProfileGuid(_AgentSourceProfileGuid(sourceProfile, _settings));
        }

        // Resolve the agent for THIS tab. A per-tab override (set via the
        // agent-bar chip flyout) wins; otherwise we follow the global
        // `acpAgent`/`acpModel`. This is what lets Gemini run in one tab and
        // Claude in another within the same window — each tab's helper
        // declares its own agent to the multi-agent master.
        winrt::hstring effectiveAgentId;
        winrt::hstring effectiveModel;
        winrt::hstring agentCliPath;
        winrt::hstring effectiveAgentSource{ L"host" };
        winrt::hstring effectiveAgentWslDistro;
        const bool hasAgentOverride = tab->HasAgentOverride();
        bool hasProfileBackend = false;
        if (hasAgentOverride)
        {
            effectiveAgentId = tab->AgentIdOverride();
            effectiveModel = tab->AgentModelOverride();
            effectiveAgentSource = tab->AgentSourceOverride();
            effectiveAgentWslDistro = tab->AgentWslDistroOverride();
            if (_FollowsGlobalAcpModel(true, false, effectiveAgentId, effectiveAgentSource, effectiveModel, globals.EffectiveAcpAgent()))
            {
                effectiveModel = globals.AcpModel();
            }
            agentCliPath = _ResolveAgentCliPathForId(effectiveAgentId, effectiveModel, tab->AgentCustomCommandOverride(), effectiveAgentSource == L"wsl");
        }
        else if (sourceProfile)
        {
            const auto configuredValue = sourceProfile.AgentPaneBackend();
            const std::wstring_view configured{ configuredValue };
            hasProfileBackend = !configured.empty();
            if (const auto backend = ::Microsoft::Terminal::Settings::Model::AgentPaneBackend::Parse(configured))
            {
                effectiveAgentId = winrt::hstring{ backend->agentId };
                effectiveModel = {};
                effectiveAgentSource = backend->source == ::Microsoft::Terminal::Settings::Model::AgentPaneBackendSource::Wsl ?
                                           winrt::hstring{ L"wsl" } :
                                           winrt::hstring{ L"host" };
                effectiveAgentWslDistro = winrt::hstring{ backend->wslDistro };
                namespace Registry = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
                const auto allowedAgents = Registry::FilteredAcpAgents();
                const auto knownAndAllowed = std::any_of(
                    allowedAgents.begin(),
                    allowedAgents.end(),
                    [&](const auto& agent) {
                        return Registry::AgentIdEquals(agent.id, std::wstring_view{ effectiveAgentId });
                    });
                if (knownAndAllowed)
                {
                    agentCliPath = _ResolveAgentCliPathForId(effectiveAgentId, effectiveModel, {}, effectiveAgentSource == L"wsl");
                }
                if (backend->source == ::Microsoft::Terminal::Settings::Model::AgentPaneBackendSource::Wsl)
                {
                    const auto shellName = tab->GetActiveTerminalControl().ShellName();
                    const auto expectedShell = winrt::hstring{ L"wsl:" + backend->wslDistro };
                    if (!shellName.empty() && shellName != expectedShell)
                    {
                        _agentPaneLog("_AutoCreateHiddenAgentPaneShared: profile WSL backend does not match active shell");
                        agentCliPath = {};
                    }
                }
            }
            else if (hasProfileBackend)
            {
                _agentPaneLog("_AutoCreateHiddenAgentPaneShared: invalid profile agentPaneBackend");
            }
        }
        // `_ResolveAgentCliPathForId` returns empty to signal "fall back"
        // (the override id is unknown / blocked by GPO, or a custom override
        // has no usable command line). Honor that contract here instead of
        // proceeding with an empty command line — otherwise the helper is
        // launched with no `--agent` but a stale `--agent-id`, and the tab
        // silently runs whatever the master happens to default to. Fall back
        // to the global/default agent (the same resolution as the
        // no-override case). The GPO all-agents-blocked case is still caught
        // by the policy check below.
        if (!hasAgentOverride && !hasProfileBackend)
        {
            effectiveAgentId = globals.EffectiveAcpAgent();
            effectiveModel = globals.AcpModel();
            effectiveAgentSource = L"host";
            effectiveAgentWslDistro = {};
            agentCliPath = _ResolveEffectiveAgentCliPath(globals, [this]() { return _DetectAgentCli(); });
            // When the global selection is absent/blocked,
            // _ResolveEffectiveAgentCliPath falls back to auto-detection and
            // returns a command line — but the *id* it detected is discarded,
            // leaving effectiveAgentId empty while agentCliPath is non-empty.
            // The helper would then forward no --agent-id, and the multi-agent
            // master would pick its own default agent (and mis-stamp the
            // session's cli_source) instead of the one we actually resolved a
            // CLI for. Recover the detected id so the helper declares it.
            // _DetectAgentCli() is deterministic and is the same fallback the
            // resolver used internally, so it yields the matching id.
            if (effectiveAgentId.empty() && !agentCliPath.empty())
            {
                effectiveAgentId = _DetectAgentCli();
            }
        }
        if (_IsAgentByokConfigured(effectiveAgentId, globals))
        {
            effectiveModel.clear();
        }
        const bool followsGlobalAcpModel = _FollowsGlobalAcpModel(
            hasAgentOverride,
            hasProfileBackend,
            effectiveAgentId,
            effectiveAgentSource,
            tab->AgentModelOverride(),
            globals.EffectiveAcpAgent());

        if ((hasAgentOverride || hasProfileBackend) && agentCliPath.empty())
        {
            _agentPaneLog("_AutoCreateHiddenAgentPaneShared: explicit agent selection cannot be launched");
            return false;
        }

        // GPO `AllowedAgents` enforcement — mirror the legacy path so a
        // managed environment that blocks all agents doesn't get a
        // working pane via the shared master.
        if (agentCliPath.empty() && AgentPolicy::IsAllowedAgentsPolicyConfigured())
        {
            _agentPaneLog("_AutoCreateHiddenAgentPaneShared: ABORT — all agents blocked by GPO policy");
            return false;
        }

        // Build the per-process settings the master will inherit.
        // These are baked at first-spawn time only; subsequent acquires
        // reuse the same master (settings changes route through
        // `_ReconcileAgentSettings` → `SharedWta::Restart` instead). Runtime
        // changes flow over event channels (`autofix_enabled_changed`
        // is the existing one). See `_BuildSharedWtaExtraArgs` for the
        // shared arg layout.
        auto extraArgs = _BuildSharedWtaExtraArgs();
        auto environment = _BuildSharedWtaEnvironment();

        auto& shared = winrt::TerminalApp::implementation::SharedWta::Instance();
        auto lease = shared.AcquirePane(std::wstring_view{ wtaPath }, extraArgs, environment);
        if (!lease)
        {
            _agentPaneLog("_AutoCreateHiddenAgentPaneShared: SharedWta::AcquirePane failed");
            return false;
        }
        _agentPaneLog("_AutoCreateHiddenAgentPaneShared: wta-master pid=" + std::to_string(shared.ProcessId()));

        const auto masterPipeName = std::wstring{ shared.MasterPipeName() };
        if (masterPipeName.empty())
        {
            _agentPaneLog("_AutoCreateHiddenAgentPaneShared: SharedWta::MasterPipeName empty post-AcquirePane");
            return false;
        }

        const auto stableId = tab->StableId();
        if (stableId.empty())
        {
            _agentPaneLog("_AutoCreateHiddenAgentPaneShared: tab has no StableId");
            return false;
        }

        // Build the wta-helper cmdline. The helper is a normal conpty
        // child; it connects to the master pipe and speaks ACP JSON-RPC.
        // Per-process settings (--agent, --acp-model, ...) live on the
        // master cmdline; the helper only needs identity (--agent-id,
        // --owner-tab-id), bounded model selection, and view/behavior flags.
        std::wstring helperCmd;
        helperCmd.reserve(wtaPath.size() + masterPipeName.size() + 256);
        helperCmd.push_back(L'"');
        helperCmd.append(wtaPath);
        helperCmd.push_back(L'"');
        helperCmd.append(L" --connect-master \"").append(masterPipeName).append(L"\"");
        helperCmd.append(L" --owner-tab-id \"").append(std::wstring_view{ stableId }).append(L"\"");
        helperCmd.append(L" --owner-window-id \"").append(std::to_wstring(_WindowProperties.WindowId())).append(L"\"");

        // The helper-side cmdline mirrors the per-pane subset of the
        // legacy spawn's cmdline. The master already owns --agent /
        // --acp-model / --delegate-* / --no-autofix / --language as
        // process-wide config (passed in `extraArgs` above); the helper
        // needs them re-stated only to drive its local UI (agent name in
        // the title bar, autofix toggle in the bar, language for its
        // own UI strings).
        const auto appendHelperFlagValue = [&helperCmd](const std::wstring_view flag, const std::wstring_view value) {
            if (value.empty())
            {
                return;
            }
            helperCmd.push_back(L' ');
            helperCmd.append(flag);
            helperCmd.push_back(L' ');
            QuoteAndEscapeCommandlineArg(value, helperCmd);
        };
        // Per-tab agent identity (override or global) — the helper forwards
        // these to the multi-agent master in its `initialize` handshake so
        // master spawns/reuses the right agent CLI for THIS tab.
        appendHelperFlagValue(L"--agent", agentCliPath);
        appendHelperFlagValue(L"--agent-id", effectiveAgentId);
        appendHelperFlagValue(L"--agent-source", effectiveAgentSource);
        appendHelperFlagValue(L"--agent-wsl-distro", effectiveAgentWslDistro);
        if (followsGlobalAcpModel)
        {
            helperCmd.append(L" --follows-global-acp-model");
        }
        {
            namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
            std::wstring allowedIds;
            for (const auto& agent : Reg::FilteredAcpAgents())
            {
                if (agent.id.empty())
                {
                    continue;
                }
                if (!allowedIds.empty())
                {
                    allowedIds.push_back(L',');
                }
                allowedIds.append(agent.id);
            }
            if (allowedIds.empty())
            {
                helperCmd.append(L" --allowed-agent-ids=");
            }
            else
            {
                appendHelperFlagValue(L"--allowed-agent-ids", allowedIds);
            }
        }
        appendHelperFlagValue(L"--acp-model", effectiveModel);
        {
            namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
            if (Reg::SupportsByok(std::wstring_view{ effectiveAgentId }))
            {
                const auto customModels =
                    ::Microsoft::Terminal::CustomModels::CaptureCatalog(
                        globals.CustomModelProviders());
                for (const auto& [flag, value] :
                     ::Microsoft::Terminal::CustomModels::BuildHelperModelBootstrapArguments(
                         std::wstring_view{ globals.CustomModelSelection() },
                         customModels,
                         effectiveAgentSource == L"host"))
                {
                    appendHelperFlagValue(flag, value);
                }
            }
        }
        appendHelperFlagValue(L"--delegate-agent", _ResolveEffectiveDelegateAgent(globals));
        appendHelperFlagValue(L"--delegate-agent-id", globals.EffectiveDelegateAgent());
        appendHelperFlagValue(L"--delegate-model", globals.DelegateModel());
        if (!globals.EffectiveAutoFixEnabled())
        {
            helperCmd.append(L" --no-autofix");
        }
        if (!globals.RenderAgentMarkdown())
        {
            helperCmd.append(L" --no-agent-markdown");
        }
        appendHelperFlagValue(L"--autofix-policy-state", winrt::to_hstring(AgentPolicyTelemetry::AutoFixPolicyName(AgentPolicy::GetAutoFixPolicy())));
        // Settings-owned automatic approval for this binding. The shared
        // ShouldRequestAutomaticEnable decision applies the stored preference,
        // policy, provider support, and canonical default/current provider
        // match before asking the helper to enable its advertised ACP mode.
        if (AgentYoloPolicy::ShouldRequestAutomaticEnable(
                globals.AgentPaneYoloMode(),
                globals.IsYoloModePolicyLocked(),
                std::wstring_view{ globals.EffectiveAcpAgent() },
                std::wstring_view{ effectiveAgentId }))
        {
            helperCmd.append(L" --yolo-mode");
        }
        // Tell the helper whether organization policy blocks Yolo outright so
        // runtime settings and provider config changes stay fail-closed.
        if (globals.IsYoloModePolicyLocked())
        {
            helperCmd.append(L" --yolo-policy-blocked");
        }
        if (const auto lang = _ResolveEffectiveLanguage(globals); !lang.empty())
        {
            appendHelperFlagValue(L"--language", lang);
        }
        if (intoSessionsView || initialView == "sessions")
        {
            helperCmd.append(L" --initial-view sessions");
        }
        if (!initialPanePosition.empty())
        {
            appendHelperFlagValue(L"--initial-pane-position", initialPanePosition);
        }
        if (autoStash)
        {
            // Pre-warm path: the helper is spawned for a pane that C++
            // will stash immediately. Tell the helper to seed its
            // `tab.pane_open = false` so the initial `agent_state_changed`
            // echo matches the stashed C++ state. Without this the
            // helper defaults to `pane_open = true` (the "user just
            // opened the pane" assumption), C++ receives the echo on a
            // stashed pane and restores it — defeating pre-warm.
            helperCmd.append(L" --start-stashed");
        }
        if (!initialAuthAgent.empty())
        {
            if (autoStash)
            {
                _agentPaneLog("_AutoCreateHiddenAgentPaneShared: ignoring initial auth hint for stashed helper");
            }
            else
            {
                _agentPaneLog("_AutoCreateHiddenAgentPaneShared: helper starts in auth mode for agent=" + winrt::to_string(winrt::hstring{ initialAuthAgent }));
                appendHelperFlagValue(L"--initial-auth-agent", initialAuthAgent);
            }
        }

        // Plan-C: bundle the resume request with helper spawn. Caller
        // (currently `OnResumeInNewAgentTabRequested` via the pending-
        // load-session map in `OnAgentStateChanged`) sets these when the
        // session management Enter-on-Historical/Ended-row path needs the freshly-spawned
        // helper to immediately ACP `session/load` instead of creating a
        // fresh session. Helper-side flag handling lives in main.rs
        // (`--initial-load-session-id` + `--initial-load-cwd`).
        if (!initialLoadSessionId.empty())
        {
            const auto sidW = winrt::to_hstring(initialLoadSessionId);
            appendHelperFlagValue(L"--initial-load-session-id", std::wstring_view{ sidW });
            if (!initialLoadCwd.empty())
            {
                const auto cwdW = winrt::to_hstring(initialLoadCwd);
                appendHelperFlagValue(L"--initial-load-cwd", std::wstring_view{ cwdW });
            }
            if (::Microsoft::Terminal::AgentPaneRestore::IsValidYoloControlOwner(
                    initialYoloControlOwner))
            {
                appendHelperFlagValue(L"--initial-yolo-control-owner", initialYoloControlOwner);
            }
        }

        // Resolve the source-aware ACP cwd and the Win32 helper launch cwd separately:
        //   a) Active pane CWD of THIS tab (pre-seeded from its starting directory,
        //      then updated by shell integration / OSC 9;9)
        //   b) VirtualWorkingDirectory (CLI-remoted commands like `wt agent`)
        //   c) Profile's configured starting directory
        //   d) User's home directory
        //
        // Use `tab->GetActiveTerminalControl()` rather than the page's
        // `_GetActiveControl()`: for `openInBackground=true` new tabs the
        // tab being pre-warmed is NOT the focused one, so reading from the
        // page-focused control would pick up the foreground tab's cwd and
        // the helper would start in the wrong directory (autofix and
        // agent context would attribute to the wrong project). Reading
        // directly from `tab` resolves to whichever pane is active on
        // this specific tab. For a WSL agent, that source cwd may be POSIX and
        // must not become the Windows wta-helper process's starting directory.
        // The pane cwd must also win over the window cwd for agent context: deferred
        // pre-warm runs after startup actions restore that property to the
        // launcher directory, which is System32 for an AUMID activation.
        winrt::hstring paneDirectory;
        if (const auto activeControl = tab->GetActiveTerminalControl())
        {
            paneDirectory = activeControl.WorkingDirectory();
        }
        const auto windowDirectory = _WindowProperties.VirtualWorkingDirectory();
        winrt::hstring profileDirectory;
        if (sourceProfile)
        {
            profileDirectory = sourceProfile.EvaluatedStartingDirectory();
        }
        const winrt::hstring homeDirectory{
            ::Microsoft::Terminal::AgentSource::ReadEnvironmentVariable(L"USERPROFILE")
        };
        const auto resolvedWorkingDirectories = ::Microsoft::Terminal::AgentSource::ResolveAgentAndHelperWorkingDirectories(
            effectiveAgentSource == L"wsl",
            std::wstring_view{ paneDirectory },
            std::wstring_view{ windowDirectory },
            std::wstring_view{ profileDirectory },
            std::wstring_view{ homeDirectory },
            [](const std::wstring_view candidate) {
                const std::wstring path{ candidate };
                return Utils::IsValidDirectory(path.c_str());
            });
        if (!resolvedWorkingDirectories.agent.empty())
        {
            appendHelperFlagValue(L"--agent-source-cwd", resolvedWorkingDirectories.agent);
        }

        NewTerminalArgs args;
        args.Commandline(winrt::hstring{ helperCmd });
        args.Profile(globals.AiCoordinatorProfile());
        if (!resolvedWorkingDirectories.helper.empty())
        {
            args.StartingDirectory(winrt::hstring{ resolvedWorkingDirectories.helper });
        }

        SidebarUpdateBatch sidebarBatch{ *this, autoStash && _isVerticalLayout };
        auto rawPane = _MakeTerminalPane(args, nullptr, nullptr);
        if (!rawPane)
        {
            _agentPaneLog("_AutoCreateHiddenAgentPaneShared: _MakeTerminalPane returned null");
            return false;
        }
        auto createdPane = rawPane;
        auto closeOnFailure = wil::scope_exit([&]() noexcept {
            try
            {
                createdPane->Shutdown();
            }
            CATCH_LOG()
        });
        auto newPane = _WrapInAgentPaneContent(rawPane);
        createdPane = newPane;
        const auto ownedContent = newPane->GetContent().try_as<winrt::TerminalApp::AgentPaneContent>();
        THROW_HR_IF(E_UNEXPECTED, !ownedContent);
        const auto core = _manager.TryLookupCore(newPane->GetTerminalControl().ContentId());
        THROW_HR_IF(E_UNEXPECTED, !core);
        winrt::get_self<implementation::AgentPaneContent>(ownedContent)->AdoptLifetime(AgentPaneLifetime{ std::move(lease), core });
        newPane->IsAgentPane(true);
        // A restore supplies the side the pane was actually on, which can
        // differ from the configured default after a splitter drag or a
        // `>Move agent pane`. Everything else falls back to the setting.
        const auto panePosition = initialPanePosition.empty() ?
                                      tab->EffectiveAgentPanePosition(globals.AgentPanePosition()) :
                                      winrt::hstring{ initialPanePosition };

        // Wire the AgentPaneContent's bottom-bar click events to the page
        // so toolbar buttons drive the per-tab logic. We need the tab
        // bound here so the closure stays correct across reparents.
        if (const auto agentContent = newPane->GetContent().try_as<winrt::TerminalApp::AgentPaneContent>())
        {
            _WireAgentPaneEvents(agentContent, tab);
            agentContent.SetSessionsView(intoSessionsView || initialView == "sessions");
            agentContent.SetAgentPanePosition(_AgentPanePositionToContentPosition(panePosition));
            // Record the parts of this spawn a future restore cannot re-derive.
            // Everything else on `helperCmd` — the master pipe, the owner ids,
            // the resolved CLI path — is rebuilt from scratch next time.
            if (const auto impl = winrt::get_self<implementation::AgentPaneContent>(agentContent))
            {
                impl->SetAgentRestoreExecutable(winrt::hstring{ wtaPath });
                impl->SetAgentRestoreIdentity(_GetAgentPaneIdentity(tab.get()),
                                              _GetAgentPaneCustomCommand(tab.get()));
            }
        }

        const auto splitDirection = _AgentPanePositionToSplitDirection(panePosition);
        // Zero means the size was never recorded (a fresh pre-warm, or a
        // session saved before sizes were persisted), so fall back to an even
        // split rather than collapsing the pane.
        const auto splitSize = initialPaneSize > 0.0f && initialPaneSize < 1.0f ? initialPaneSize : 0.5f;
        // A hidden prewarm must not leave a size animation running on the visible sibling.
        tab->SplitPaneAtRoot(splitDirection, newPane, splitSize, !autoStash);
        closeOnFailure.release();
        if (!autoStash)
        {
            tab->AllowAgentPrewarm();
        }

        if (autoStash)
        {
            // Pre-warm path: spawn the helper conpty child NOW, then stash
            // the pane so the user doesn't see it.
            //
            // CRITICAL: `connection.Start()` (which spawns the wta-helper
            // process) is gated on the agent pane's SwapChainPanel firing
            // its first `LayoutUpdated` event — see
            // `TermControl.cpp:343-352`. `LayoutUpdated` is raised by XAML
            // during its layout pass, which runs *after* the UI thread
            // returns. If we stash synchronously after SplitPaneAtRoot,
            // `Pane::HidePane` strips the agent pane's border out of the
            // visual tree *before* layout runs, so `LayoutUpdated` never
            // fires, `_InitializeTerminal` never runs, `connection.Start()`
            // never runs, and the helper is never spawned. Pre-warm becomes
            // a no-op.
            //
            // Fix: force a synchronous layout pass via `UpdateLayout()` on
            // the agent pane's root grid before stashing. `UpdateLayout` is
            // XAML's official API for running measure+arrange synchronously;
            // `LayoutUpdated` is raised inside the call, the
            // TermControl handler runs, `connection.Start()` spawns the
            // helper. By the time `StashAgentPane` runs on the next line
            // the helper is already alive — `HidePane` just rewires the
            // grid while the conpty + helper keep running in the background.
            //
            // Everything stays in one UI-thread tick (no awaits), so XAML
            // never renders an intermediate frame. The user only sees the
            // post-stash state: terminal pane filling the tab.
            if (const auto root = newPane->GetRootElement())
            {
                root.UpdateLayout();
            }
            tab->StashAgentPane();
            _UpdateBottomBarState();
            sidebarBatch.Commit();
            _agentPaneLog("_AutoCreateHiddenAgentPaneShared: done — helper pre-warmed + stashed");
            return true;
        }

        if (!focusPane)
        {
            _agentPaneLog("_AutoCreateHiddenAgentPaneShared: done without changing pane focus");
            return true;
        }

        // Focus the new agent pane so the helper receives keyboard input.
        // The bookkeeping path (FocusPane) is synchronous; the actual
        // XAML Focus(Programmatic) is deferred to a low-priority dispatcher
        // tick because synchronous Focus on a just-spawned TermControl
        // silently drops (the element is in the tree but layout hasn't
        // completed, and Programmatic focus — unlike Pointer focus from a
        // mouse click — does not survive that race). Without this defer,
        // the hotkey is unresponsive during "connecting" and only works
        // after the user clicks the pane manually once.
        if (const auto paneId = newPane->Id())
        {
            tab->FocusPane(paneId.value());
        }
        if (const auto ctrl = newPane->GetTerminalControl())
        {
            if (auto dispatcher = winrt::Windows::System::DispatcherQueue::GetForCurrentThread())
            {
                auto weakCtrl = winrt::make_weak(ctrl);
                dispatcher.TryEnqueue(
                    winrt::Windows::System::DispatcherQueuePriority::Low,
                    [weakCtrl]() {
                        if (const auto c = weakCtrl.get())
                        {
                            c.Focus(winrt::Windows::UI::Xaml::FocusState::Programmatic);
                        }
                    });
            }
        }

        // The pane was just rooted into the active tab; refresh the
        // window-level bottom bar so the toggle/sessions buttons reflect
        // the new "agent pane open" state.
        _UpdateBottomBarState();

        _agentPaneLog("_AutoCreateHiddenAgentPaneShared: done — helper conpty child spawned");
        return true;
    }

    // Subscribe to a freshly-created AgentPaneContent's StateChanged event
    // so the window-level bottom bar refreshes when the firing pane is on
    // the active tab. The handler carries a weak ref to the page so it
    // survives tab close gracefully.
    void TerminalPage::_WireAgentPaneEvents(const winrt::TerminalApp::AgentPaneContent& content,
                                            const winrt::com_ptr<Tab>& ownerTab)
    {
        if (!content)
        {
            return;
        }
        auto weakSelf = get_weak();
        const auto weakOwner = ownerTab ? ownerTab->get_weak() : winrt::weak_ref<Tab>{};
        content.StateChanged([weakSelf, weakOwner](const winrt::TerminalApp::AgentPaneContent& sender,
                                                   const winrt::Windows::Foundation::IInspectable& /*args*/) {
            if (const auto self = weakSelf.get())
            {
                auto owner = weakOwner.get();
                if (!owner)
                {
                    for (const auto& candidate : self->_tabs)
                    {
                        const auto candidateImpl = self->_GetTabImpl(candidate);
                        if (candidateImpl && candidateImpl->FindAgentPaneContent() == sender)
                        {
                            owner = candidateImpl;
                            break;
                        }
                    }
                }
                if (owner)
                {
                    self->_UpdateTabIcon(*owner);
                    self->_RefreshRichTabForTab(*owner, false, false);
                    self->_ApplyTabListProjection(*owner);
                }

                const auto activeTab = self->_GetFocusedTabImpl();
                if (activeTab && activeTab->FindAgentPaneContent() == sender)
                {
                    self->_UpdateBottomBarState();
                }
            }
        });
    }

    // Window-level bottom-bar "agent toggle" click. Targets the active tab:
    //   - pane visible in sessions view → switch the view to chat
    //     (the user clicked the *chat* toggle; they want chat, not a
    //     close — mirror of the `_HandleOpenAgentPane` hotkey behavior,
    //     ported from upstream PR #66 onto the per-tab routing model)
    //   - else if active tab already has an AgentPaneContent → close it
    //   - else → open one on the active tab (in chat view)
    void TerminalPage::_AgentToggleButtonOnClick(const winrt::Windows::Foundation::IInspectable& /*sender*/,
                                                 const winrt::Windows::UI::Xaml::RoutedEventArgs& /*eventArgs*/)
    {
        if (const auto activeTab = _GetFocusedTabImpl())
        {
            if (const auto agentContent = activeTab->FindAgentPaneContent())
            {
                const auto agentPane = activeTab->FindAgentPane();
                const bool isStashed = agentPane && agentPane->IsHidden();
                if (!isStashed && agentContent.IsSessionsView())
                {
                    _RequestAgentStateForTab(activeTab, "chat", std::nullopt);
                    _UpdateBottomBarState();
                    return;
                }
            }
        }

        _OpenOrReuseAgentPane(/*intoSessionsView*/ false, L"BottomBarToggle");
        _UpdateBottomBarState();
    }

    void TerminalPage::_SessionToggleButtonOnClick(const winrt::Windows::Foundation::IInspectable& /*sender*/,
                                                   const winrt::Windows::UI::Xaml::RoutedEventArgs& /*eventArgs*/)
    {
        const auto activeTab = _GetFocusedTabImpl();
        const auto content = activeTab ? activeTab->FindAgentPaneContent() : nullptr;
        const auto pane = activeTab ? activeTab->FindAgentPane() : nullptr;
        const auto chatControl = content && pane && !pane->IsHidden() && !content.IsSessionsView() ?
                                     content.GetTermControl() :
                                     nullptr;

        _actionDispatch->DoAction(ActionAndArgs{ ShortcutAction::OpenAgentSessions, nullptr });
        _UpdateBottomBarState();

        // Pointer-up can restore focus to the button after the action has
        // focused the visible pane. Unstashing already defers its own focus.
        if (chatControl)
        {
            if (const auto dispatcher = winrt::Windows::System::DispatcherQueue::GetForCurrentThread())
            {
                dispatcher.TryEnqueue(
                    winrt::Windows::System::DispatcherQueuePriority::Low,
                    [weakControl = winrt::make_weak(chatControl)]() {
                        if (const auto control = weakControl.get())
                        {
                            control.Focus(FocusState::Programmatic);
                        }
                    });
            }
        }
    }

    // Window-level bottom-bar "diagnostics" click. Targets the active tab's
    // AgentPaneContent — fires the cached autofix for that tab, or asks
    // wta to execute / dismiss / re-trigger the diagnosis depending on
    // the autofix state.
    void TerminalPage::_DiagnosticsButtonOnClick(const winrt::Windows::Foundation::IInspectable& /*sender*/,
                                                 const winrt::Windows::UI::Xaml::RoutedEventArgs& /*eventArgs*/)
    {
        const auto activeTab = _GetFocusedTabImpl();
        if (!activeTab)
        {
            return;
        }
        const auto agentContent = activeTab->FindAgentPaneContent();
        if (!agentContent)
        {
            return;
        }
        const auto impl = winrt::get_self<winrt::TerminalApp::implementation::AgentPaneContent>(agentContent);
        if (!impl)
        {
            return;
        }
        using AS = winrt::TerminalApp::implementation::AgentPaneContent::AutofixState;
        const auto state = impl->GetAutofixState();
        const auto paneId = impl->GetLastErrorPaneId();
        // Open or focus the active tab's agent pane so the user can read the
        // analysis / result in chat. Shared by Detected ("ask") and Review.
        // Opening the pane dismisses Review; Detected remains actionable
        // until the requested analysis starts.
        const auto openAgentPaneForReview = [&]() {
            const auto agentPane = activeTab->FindAgentPane();
            if (agentPane && !agentPane->IsHidden())
            {
                if (agentContent.IsSessionsView())
                {
                    _RequestAgentStateForTab(activeTab, "chat", std::nullopt);
                }
            }
            else
            {
                _OpenOrReuseAgentPane(/*intoSessionsView*/ false, L"Autofix");
            }
        };

        switch (state)
        {
        case AS::Detected:
        {
            // "Ask the agent for a fix": open/focus the pane so the user
            // watches the analysis, then fire the LLM call. No auto-inject.
            openAgentPaneForReview();
            Json::Value params;
            params["pane_id"] = winrt::to_string(paneId);
            params["tab_id"] = winrt::to_string(activeTab->StableId());
            _RaiseProtocolEvent("autofix_execute_from_detected", params);
            break;
        }
        case AS::Review:
            // Result is ready in the pane chat — just open/focus the pane so
            // the user can review and act manually. No auto-inject.
            openAgentPaneForReview();
            break;
        case AS::Pending:
        case AS::Idle:
        default:
            // No action.
            break;
        }
    }

    // Recompute the window-level bottom bar's state from the active tab's
    // AgentPaneContent (or absence thereof). Called on:
    //   - tab switch (_UpdatedSelectedTab)
    //   - AgentPaneContent::StateChanged when the firing pane is the active tab
    //   - pane creation/teardown
    //
    // The bottom bar is hidden on non-terminal tabs (Settings, etc.); for a
    // terminal tab with no agent pane the bar shows the "open agent" affordance
    // with diagnostics disabled.
    // Visibility-only refresh — sets the bottom bar to Visible on
    // terminal/agent tabs and Collapsed on Settings/etc. Factored out
    // of `_UpdateBottomBarState` so `_UpdatedSelectedTab` can call it
    // synchronously on tab switch without also recomputing the
    // agent-state-dependent parts of the bar (toggle lit-state,
    // diagnostics) from the local AgentPaneContent mirror — those
    // remain owned by the wta-driven `OnAgentStateChanged` callback
    // path so the bar always reflects authoritative state.
    //
    // Hiding the bar collapses it (lets TabContent / Grid.Row=2 fill
    // the recovered space). The bar contains terminal-pane-oriented
    // controls (agent toggle, diagnostics, sessions) that have no
    // meaningful target on a non-terminal tab anyway.
    void TerminalPage::_UpdateBottomBarVisibility()
    {
        const auto focusedTabImpl = _GetFocusedTabImpl();
        bool isTerminalTab = true;
        if (focusedTabImpl)
        {
            if (const auto content = focusedTabImpl->GetActiveContent())
            {
                const bool isTerm = content.try_as<TerminalApp::TerminalPaneContent>() != nullptr;
                const bool isAgent = content.try_as<TerminalApp::AgentPaneContent>() != nullptr;
                isTerminalTab = isTerm || isAgent;
            }
        }
        if (auto barRoot = BottomBarRoot())
        {
            barRoot.Visibility(isTerminalTab ? Visibility::Visible : Visibility::Collapsed);
        }
    }

    void TerminalPage::_UpdateBottomBarState()
    {
        // Reuse the visibility helper so the show/hide decision lives
        // in exactly one place, then bail out for non-terminal tabs
        // (Settings, etc.) — the rest of this function only updates
        // agent-state-dependent UI on the bar.
        _UpdateBottomBarVisibility();

        const auto focusedTabImpl = _GetFocusedTabImpl();
        bool isTerminalTab = true;
        if (focusedTabImpl)
        {
            if (const auto content = focusedTabImpl->GetActiveContent())
            {
                const bool isTerm = content.try_as<TerminalApp::TerminalPaneContent>() != nullptr;
                const bool isAgent = content.try_as<TerminalApp::AgentPaneContent>() != nullptr;
                isTerminalTab = isTerm || isAgent;
            }
        }
        if (!isTerminalTab)
        {
            return;
        }

        // Look up the active tab's agent pane state. The pane is
        // window-level chrome, so when there's no AgentPaneContent on the
        // active tab the bar still shows with both toggles unhighlighted and
        // diagnostics disabled.
        winrt::TerminalApp::AgentPaneContent activeAgent{ nullptr };
        if (focusedTabImpl)
        {
            activeAgent = focusedTabImpl->FindAgentPaneContent();
        }

        // Each toggle is highlighted only while its view is visible. Use a
        // theme-aware neutral overlay so the selection remains visible on the
        // light toolbar background as well as the dark one.
        const auto lightTheme = BottomBarRoot().ActualTheme() == ElementTheme::Light;
        const auto kLitOverlay = winrt::Windows::UI::Xaml::Media::SolidColorBrush{
            lightTheme ?
                winrt::Windows::UI::ColorHelper::FromArgb(0x40, 0, 0, 0) :
                winrt::Windows::UI::ColorHelper::FromArgb(0x40, 255, 255, 255)
        };
        const auto kTransparent = winrt::Windows::UI::Xaml::Media::SolidColorBrush{
            winrt::Windows::UI::Colors::Transparent()
        };
        // "Pane open" for the bar means visible-and-in-tree. A stashed
        // (hidden) pane still exists in the tab tree (so its helper +
        // ACP session stay alive) but the bar should show "closed" so
        // the next toggle press unstashes it.
        bool paneOpen = activeAgent != nullptr;
        if (paneOpen && focusedTabImpl)
        {
            if (const auto agentPane = focusedTabImpl->FindAgentPane())
            {
                if (agentPane->IsHidden())
                {
                    paneOpen = false;
                }
            }
        }
        const bool sessionsView = paneOpen && activeAgent.IsSessionsView();
        const bool chatLit = paneOpen && !sessionsView;
        if (auto toggleBtn = AgentToggleButton())
        {
            toggleBtn.Background(chatLit ? kLitOverlay : kTransparent);
        }
        if (auto sessionsBtn = SessionToggleButton())
        {
            sessionsBtn.Background(sessionsView ? kLitOverlay : kTransparent);
        }

        // Swap the toggle icon to match the current pane position.
        {
            const auto globalPosition = _settings ? _settings.GlobalSettings().AgentPanePosition() : winrt::hstring{ L"bottom" };
            const auto position = focusedTabImpl ?
                                      focusedTabImpl->EffectiveAgentPanePosition(globalPosition) :
                                      globalPosition;
            const bool isVertical = (position == L"right" || position == L"left");
            if (auto iconBottom = AgentToggleIconBottom())
                iconBottom.Visibility(isVertical ? Visibility::Collapsed : Visibility::Visible);
            if (auto iconRight = AgentToggleIconRight())
                iconRight.Visibility(isVertical ? Visibility::Visible : Visibility::Collapsed);
        }

        // Diagnostics button reflects the active tab's autofix state
        // (Idle when there's no agent pane).
        using AS = winrt::TerminalApp::implementation::AgentPaneContent::AutofixState;
        AS autofixState = AS::Idle;
        winrt::hstring hotkeyHint;
        winrt::hstring detectedSummary;
        // Autofix-state read must NOT be gated on pane visibility. The
        // helper keeps running and detecting command failures even when
        // the agent pane is stashed (pre-warm path: helper is spawned
        // and observing from the moment the tab opens, even while ACP
        // connects). `OnAutofixStateChanged` writes the latest state into
        // AgentPaneContent's cache regardless of stash, so the bar
        // should reflect it regardless of stash too. (The toggle-button
        // highlights above DO gate on `paneOpen` — that's correct, they
        // mean "which view is currently shown.") Without this, the bar
        // shows Idle forever until the user opens the pane, which
        // defeats autofix-without-toggle.
        if (activeAgent)
        {
            if (const auto impl = winrt::get_self<winrt::TerminalApp::implementation::AgentPaneContent>(activeAgent))
            {
                autofixState = impl->GetAutofixState();
                hotkeyHint = impl->GetHotkeyHint();
                detectedSummary = impl->GetDetectedSummary();
            }
        }

        if (const auto usageGroup = UsageGroup())
        {
            usageGroup.Children().Clear();
            bool usageVisible = false;
            if (activeAgent)
            {
                const auto impl = winrt::get_self<winrt::TerminalApp::implementation::AgentPaneContent>(activeAgent);
                const auto display = ::TerminalApp::AgentUsage::BuildPrimaryDisplay(
                    impl->GetAgentUsage(),
                    RS_(L"Usage_TokensUnit"),
                    _settings && _settings.GlobalSettings().ShowTokenUsageAndCost(),
                    RS_(L"Usage_ContextWindowLabel"),
                    _settings ? _ResolveEffectiveLanguage(_settings.GlobalSettings()) : winrt::hstring{});
                usageVisible = display.visible;
                for (const auto& item : display.items)
                {
                    TextBlock block;
                    block.Text(item.text);
                    block.FontSize(12);
                    block.VerticalAlignment(VerticalAlignment::Center);
                    block.TextTrimming(TextTrimming::CharacterEllipsis);
                    block.MaxWidth(180);
                    if (!item.fullText.empty())
                    {
                        ToolTipService::SetToolTip(block, box_value(item.fullText));
                        Automation::AutomationProperties::SetHelpText(block, item.fullText);
                    }
                    usageGroup.Children().Append(block);
                }
            }
            usageGroup.Visibility(usageVisible ? Visibility::Visible : Visibility::Collapsed);
        }

        if (auto diagBtn = DiagnosticsButton())
        {
            // Detection remains actionable while ACP connects. The helper
            // owns the diagnostic state and queues requests until ready;
            // connection readiness gates dispatch, not this affordance.
            const bool detectionEnabled =
                _settings && _settings.GlobalSettings().EffectiveAutoErrorDetectionEnabled();
            const bool showGroup = ::TerminalApp::Autofix::ShouldShowDiagnostics(autofixState, detectionEnabled);
            if (const auto group = DiagnosticsGroup())
            {
                group.Visibility(showGroup ? Visibility::Visible : Visibility::Collapsed);
            }
            if (!showGroup)
            {
                return;
            }

            auto label = DiagnosticsLabel();

            switch (autofixState)
            {
            case AS::Pending:
            {
                diagBtn.Opacity(1.0);
                diagBtn.IsEnabled(false);
                ToolTipService::SetToolTip(
                    diagBtn,
                    box_value(RS_(L"Diagnostics_AnalyzingTooltip")));
                if (label)
                {
                    label.Text(RS_(L"Diagnostics_ErrorPendingLabel"));
                    label.Visibility(Visibility::Visible);
                }
                break;
            }
            case AS::Review:
            {
                // Analysis finished and a result is waiting in the agent
                // pane chat, which is currently closed. Invite the user to
                // open the pane and review. No auto-inject: clicking only
                // opens the pane (handled in _DiagnosticsButtonOnClick).
                diagBtn.Opacity(1.0);
                diagBtn.IsEnabled(true);

                const auto hotkey = hotkeyHint.empty() ? std::wstring{ L"Ctrl+Alt+." } : std::wstring{ hotkeyHint };
                if (label)
                {
                    label.Text(winrt::hstring{ RS_fmt(L"Diagnostics_ReviewLabelFormat", hotkey) });
                    label.Visibility(Visibility::Visible);
                }
                ToolTipService::SetToolTip(
                    diagBtn,
                    box_value(RS_(L"Diagnostics_ReviewTooltip")));
                break;
            }
            case AS::Detected:
            {
                diagBtn.Opacity(1.0);
                diagBtn.IsEnabled(true);

                const auto hotkey = hotkeyHint.empty() ? std::wstring{ L"Ctrl+Alt+." } : std::wstring{ hotkeyHint };
                std::wstring labelText = RS_fmt(L"Diagnostics_ErrorDetectedLabelFormat", hotkey);
                if (label)
                {
                    label.Text(winrt::hstring{ labelText });
                    label.Visibility(Visibility::Visible);
                }
                std::wstring tooltip = RS_fmt(L"Diagnostics_ErrorDetectedTooltipFormat", hotkey);
                if (!detectedSummary.empty())
                {
                    tooltip += L"\n\n";
                    tooltip += detectedSummary;
                }
                ToolTipService::SetToolTip(
                    diagBtn,
                    box_value(winrt::hstring{ tooltip }));
                break;
            }
            case AS::Idle:
            default:
            {
                diagBtn.IsEnabled(false);
                if (label)
                {
                    label.Visibility(Visibility::Collapsed);
                    label.Text(L"");
                }
                break;
            }
            }
        }
    }

    // Called whenever agent-identity settings may have changed. Built-in
    // global agent changes preserve the Pane/TermControl/ConPTY/helper and
    // replace only the helper's ACP connection after retiring its old
    // session. Other launch-identity changes keep the destructive path.
    void TerminalPage::_ReconcileAgentSettings(std::string requestId)
    {
        const auto current = _CaptureAgentSettingsSnapshot();

        {
            std::string diag = "_ReconcileAgentSettings: entered. current.acp=";
            diag += winrt::to_string(current.acpAgent);
            diag += " last.acp=";
            diag += winrt::to_string(_lastAgentSettings.acpAgent);
            diag += " initialized=";
            diag += (_agentSettingsSnapshotInitialized ? "true" : "false");
            diag += " operation_in_progress=";
            diag += (_agentLifecycleOperationInProgress ? "true" : "false");
            _agentPaneLog(diag);
        }

        // First call only establishes the baseline.
        if (!_agentSettingsSnapshotInitialized)
        {
            _lastAgentSettings = current;
            _agentSettingsSnapshotInitialized = true;
            _agentPaneLog("_ReconcileAgentSettings: seeded snapshot");
            return;
        }

        const auto changeKind = _ClassifyAgentSettingsChange(_lastAgentSettings, current);
        const auto hooksReconciliation =
            _ClassifyAgentHooksReconciliation(_lastAgentSettings, current);
        if (changeKind == AgentSettingsChangeKind::None &&
            hooksReconciliation == AgentHooksReconciliationScope::None)
        {
            _agentPaneLog("_ReconcileAgentSettings: no change");
            return;
        }
        const bool modelHotUpdate = changeKind == AgentSettingsChangeKind::ModelHotUpdate;
        const bool rebindAgentInPlace = changeKind == AgentSettingsChangeKind::AgentRebind;
        // Custom commands are trusted only when supplied on the master's own
        // argv. Helpers intentionally cannot ask the master to execute an
        // arbitrary command from pipe metadata, so entering/leaving a custom
        // selection or editing its command requires fresh trusted master args.
        const bool customMasterArgsChanged =
            (til::starts_with(_lastAgentSettings.acpAgent, L"custom:") || til::starts_with(current.acpAgent, L"custom:")) &&
            (_lastAgentSettings.acpAgent != current.acpAgent ||
             _lastAgentSettings.acpCustomCommand != current.acpCustomCommand);
        const bool customModelLaunchChanged =
            _lastAgentSettings.customModelLaunch != current.customModelLaunch;
        const bool cloudModelChanged =
            _lastAgentSettings.acpModel != current.acpModel;
        const bool agentPolicyChanged =
            _lastAgentSettings.allowedAgentIds != current.allowedAgentIds ||
            _lastAgentSettings.customAgentsAllowed != current.customAgentsAllowed;
        const bool masterConfigurationChanged =
            agentPolicyChanged ||
            (!modelHotUpdate &&
             (customMasterArgsChanged ||
              (!rebindAgentInPlace && (cloudModelChanged || customModelLaunchChanged))));
        const bool globalModelBindingChanged =
            cloudModelChanged || customModelLaunchChanged;
        const bool globalAgentChanged =
            _lastAgentSettings.acpAgent != current.acpAgent ||
            _lastAgentSettings.acpCustomCommand != current.acpCustomCommand;

        std::vector<winrt::guid> changedProfileBackends;
        const auto appendChangedProfile = [&](const winrt::guid& profileGuid) {
            if (std::find(changedProfileBackends.begin(), changedProfileBackends.end(), profileGuid) == changedProfileBackends.end())
            {
                changedProfileBackends.push_back(profileGuid);
            }
        };
        for (const auto& [profileGuid, backend] : current.profileBackends)
        {
            const auto previous = std::find_if(
                _lastAgentSettings.profileBackends.begin(),
                _lastAgentSettings.profileBackends.end(),
                [&](const auto& entry) { return entry.first == profileGuid; });
            if (previous == _lastAgentSettings.profileBackends.end() || previous->second != backend)
            {
                appendChangedProfile(profileGuid);
            }
        }
        for (const auto& entry : _lastAgentSettings.profileBackends)
        {
            const auto& profileGuid = entry.first;
            const auto stillPresent = std::find_if(
                current.profileBackends.begin(),
                current.profileBackends.end(),
                [&](const auto& entry) { return entry.first == profileGuid; });
            if (stillPresent == current.profileBackends.end())
            {
                appendChangedProfile(profileGuid);
            }
        }

        // Reentrancy guard.
        if (_agentLifecycleOperationInProgress)
        {
            _pendingAgentSettingsReconciliation = true;
            if (!requestId.empty())
            {
                _pendingAgentSettingsRequestId = std::move(requestId);
            }
            _agentPaneLog("_ReconcileAgentSettings: lifecycle operation in progress; queued reconciliation");
            return;
        }

        // Defer pane recreation when there's no terminal tab in focus:
        // newly created TermControls on non-active tabs never raise
        // SwapChainPanel.LayoutUpdated, so `connection.Start()` never runs and
        // wta.exe never launches. In-place rebinds reuse existing helpers and
        // must continue while Settings is focused.
        // _FlushPendingAgentSettingsReconciliation re-enters once a terminal tab becomes
        // active.
        // `_lastAgentSettings` stays unchanged so the dirty diff fires
        // again on next entry.
        const auto focusedTab = _GetFocusedTabImpl();
        // Only `==` auto-generates for projected WinRT types — `!=` doesn't.
        const bool canHostPane = focusedTab && !(*focusedTab == _settingsTab);
        if (_ShouldDeferAgentSettingsChange(changeKind, canHostPane, masterConfigurationChanged))
        {
            _pendingAgentSettingsReconciliation = true;
            if (!requestId.empty())
            {
                _pendingAgentSettingsRequestId = std::move(requestId);
            }
            return;
        }

        if (hooksReconciliation != AgentHooksReconciliationScope::None)
        {
            _ReconcileAgentHooksAsync(hooksReconciliation, current.acpAgent);
        }

        if (changeKind == AgentSettingsChangeKind::None)
        {
            _lastAgentSettings = current;
            _agentPaneLog("_ReconcileAgentSettings: hook reconciliation started");
            return;
        }

        _agentLifecycleOperationInProgress = true;

        if (modelHotUpdate)
        {
            _agentPaneLog("_ReconcileAgentSettings: native model changed");
        }
        else
        {
            _agentPaneLog(
                rebindAgentInPlace ?
                    "_ReconcileAgentSettings: rebinding existing helpers" :
                    "_ReconcileAgentSettings: recreating affected helpers");
        }

        // Reconcile only tabs whose effective Agent binding changed. A custom
        // command change restarts the shared master, so every local helper is
        // collected even when its tab has a runtime override. BYOK changes
        // rebind every launchable Host pane that consumed that bootstrap.
        bool hadAny = false;
        std::vector<std::pair<winrt::hstring, AgentPaneSettingsBinding>> modelHotUpdateTargets;
        std::vector<winrt::hstring> tabIdsThatHadAgentPane;
        std::vector<winrt::hstring> tabIdsToRetire;
        std::vector<std::pair<winrt::hstring, AgentPaneSettingsBinding>> rebindTargets;
        std::vector<std::pair<winrt::com_ptr<Tab>, AgentPaneRecreationOptions>> panesToRecreate;
        std::vector<std::pair<winrt::hstring, AgentPaneRecreationOptions>> panesToRecreateAfterRetirement;
        for (const auto& t : _tabs)
        {
            if (auto tabImpl = _GetTabImpl(t))
            {
                bool affected = masterConfigurationChanged;
                std::optional<AgentPaneSettingsBinding> rebindBinding;
                std::optional<AgentPaneSettingsBinding> restoredBinding;
                if (rebindAgentInPlace || modelHotUpdate)
                {
                    if (tabImpl->HasRestoredAgentOverride())
                    {
                        restoredBinding = _ResolveAgentPaneSettingsBindingForTab(tabImpl);
                    }
                    rebindBinding = _ResolveAgentPaneSettingsBindingForTab(tabImpl, /*forSettingsUpdate*/ true);
                    affected = modelHotUpdate ?
                                   rebindBinding->launchable && rebindBinding->followsGlobalAcpModel :
                                   affected ||
                                       _IsAgentPaneSettingsRebindAffected(
                                           *rebindBinding,
                                           globalAgentChanged,
                                           cloudModelChanged,
                                           customModelLaunchChanged) ||
                                       (restoredBinding &&
                                        _IsAgentPaneSettingsRebindAffected(
                                            *restoredBinding, false, false, customModelLaunchChanged));
                }
                else if (!affected && !tabImpl->HasExplicitAgentOverride())
                {
                    auto sourceProfileGuid = tabImpl->AgentSourceProfileGuid();
                    if (!sourceProfileGuid)
                    {
                        if (const auto sourceProfile = _ResolveAgentSourceProfile(tabImpl, _settings))
                        {
                            sourceProfileGuid = _AgentSourceProfileGuid(sourceProfile, _settings);
                            tabImpl->AgentSourceProfileGuid(*sourceProfileGuid);
                        }
                    }

                    if (sourceProfileGuid)
                    {
                        const auto profileBackendChanged =
                            std::find(
                                changedProfileBackends.begin(),
                                changedProfileBackends.end(),
                                *sourceProfileGuid) != changedProfileBackends.end();
                        const auto currentProfile = std::find_if(
                            current.profileBackends.begin(),
                            current.profileBackends.end(),
                            [&](const auto& entry) { return entry.first == *sourceProfileGuid; });
                        const auto followsGlobalAgent =
                            currentProfile == current.profileBackends.end() ||
                            currentProfile->second.empty();
                        affected = profileBackendChanged ||
                                   ((globalAgentChanged || globalModelBindingChanged) &&
                                    followsGlobalAgent);
                    }
                    else
                    {
                        affected = globalAgentChanged || globalModelBindingChanged;
                    }
                }

                if (affected && tabImpl->HasRestoredAgentOverride())
                {
                    tabImpl->ClearAgentOverride();
                }
                if (tabImpl->FindAgentPane() && affected)
                {
                    hadAny = true;
                    const auto tabId = tabImpl->StableId();
                    tabIdsThatHadAgentPane.push_back(tabId);
                    if (rebindAgentInPlace || modelHotUpdate)
                    {
                        const auto pane = tabImpl->FindAgentPane();
                        bool helperEventReady = false;
                        bool agentConnected = false;
                        if (const auto content = tabImpl->FindAgentPaneContent())
                        {
                            const auto contentImpl =
                                winrt::get_self<implementation::AgentPaneContent>(content);
                            helperEventReady = contentImpl->IsHelperEventReady();
                            agentConnected = contentImpl->IsAgentConnected();
                        }
                        std::optional<ConnectionState> connectionState;
                        if (const auto control = pane->GetTerminalControl())
                        {
                            connectionState = control.ConnectionState();
                        }

                        // A restored session can belong to a different agent/source
                        // than today's Settings. Do not send that agent a model
                        // intended for the newly selected backend.
                        const bool restoreBackendChanged =
                            restoredBinding && !_IsSameAgentPaneBackend(*restoredBinding, *rebindBinding);
                        if (modelHotUpdate && !restoreBackendChanged)
                        {
                            if (_ShouldRecreateAgentPaneForModelHotUpdate(
                                    rebindBinding,
                                    connectionState,
                                    helperEventReady,
                                    agentConnected))
                            {
                                panesToRecreate.emplace_back(
                                    tabImpl,
                                    _GetAgentPaneRecreationOptions(
                                        tabImpl->HasStashedAgentPane(),
                                        focusedTab && focusedTab == tabImpl));
                            }
                            else if (_IsAgentPaneModelHotUpdateTarget(
                                         rebindBinding,
                                         connectionState,
                                         helperEventReady,
                                         agentConnected))
                            {
                                modelHotUpdateTargets.emplace_back(tabId, *rebindBinding);
                            }
                            continue;
                        }

                        if (!helperEventReady)
                        {
                            panesToRecreate.emplace_back(
                                tabImpl,
                                _GetAgentPaneRecreationOptions(
                                    tabImpl->HasStashedAgentPane(),
                                    focusedTab && focusedTab == tabImpl));
                            continue;
                        }

                        if (restoredBinding &&
                            (!connectionState ||
                             !_CanSwitchAgentInPlace(*restoredBinding, *rebindBinding, *connectionState, helperEventReady)))
                        {
                            tabIdsToRetire.push_back(tabId);
                            panesToRecreateAfterRetirement.emplace_back(
                                tabId,
                                _GetAgentPaneRecreationOptions(
                                    tabImpl->HasStashedAgentPane(),
                                    focusedTab && focusedTab == tabImpl));
                            continue;
                        }

                        // A helper that reached ready may still have a
                        // master-side session after its ConPTY closes. Retire
                        // that session before revalidating the connection and
                        // falling back to pane recreation below.
                        tabIdsToRetire.push_back(tabId);
                        rebindTargets.emplace_back(tabId, std::move(*rebindBinding));
                    }
                }
            }
        }

        for (const auto& [tab, recreationOptions] : panesToRecreate)
        {
            _agentPaneLog("_ReconcileAgentSettings: recreating unready agent pane");
            _RecreateAgentPane(tab, recreationOptions);
        }

        if (modelHotUpdate)
        {
            for (const auto& [tabId, binding] : modelHotUpdateTargets)
            {
                _RaiseProtocolEvent(
                    "agent_config_changed",
                    _BuildAgentPaneModelHotUpdatePayload(binding, tabId, std::to_wstring(_WindowProperties.WindowId())));
            }

            _agentPaneLog("_ReconcileAgentSettings: native model reconciliation complete targets=" + std::to_string(modelHotUpdateTargets.size()));
            if (rebindTargets.empty() && panesToRecreateAfterRetirement.empty())
            {
                _lastAgentSettings = current;
                _agentLifecycleOperationInProgress = false;
                return;
            }
        }

        if (!hadAny && !masterConfigurationChanged)
        {
            _lastAgentSettings = current;
            _agentLifecycleOperationInProgress = false;
            _agentPaneLog("_ReconcileAgentSettings: no affected agent pane");
            return;
        }

        if (rebindAgentInPlace && rebindTargets.empty() && panesToRecreateAfterRetirement.empty())
        {
            _lastAgentSettings = current;
            _agentLifecycleOperationInProgress = false;
            _agentPaneLog("_ReconcileAgentSettings: recreated affected unready panes");
            return;
        }

        if (masterConfigurationChanged && requestId.empty())
        {
            requestId = winrt::TerminalApp::implementation::SharedWta::Instance().CreateRetirementRequestId();
        }

        const bool rebindExistingHelpers = rebindAgentInPlace || modelHotUpdate;
        if (!rebindExistingHelpers)
        {
            tabIdsToRetire = tabIdsThatHadAgentPane;
        }
        const auto rebindGeneration =
            rebindExistingHelpers ? ++_agentRebindGeneration : 0;
        _BeginAgentSessionRetirement(
            masterConfigurationChanged,
            std::move(tabIdsToRetire),
            masterConfigurationChanged ?
                "settings_master_configuration_changed" :
                (rebindExistingHelpers ?
                     (globalModelBindingChanged ? "settings_model_rebind" : "settings_agent_rebind") :
                     "settings_agent_changed"),
            masterConfigurationChanged ? std::move(requestId) : std::string{},
            [weakThis = get_weak(),
             current,
             tabIdsThatHadAgentPane,
             rebindTargets,
             panesToRecreateAfterRetirement,
             masterConfigurationChanged,
             rebindExistingHelpers,
             rebindGeneration](const std::string_view operationId) {
                if (const auto strongThis = weakThis.get())
                {
                    std::vector<winrt::com_ptr<Tab>> tabsToReopen;
                    const auto activeTab = strongThis->_GetFocusedTabImpl();
                    if (rebindExistingHelpers)
                    {
                        for (const auto& [tabId, binding] : rebindTargets)
                        {
                            if (const auto tab = strongThis->_FindTabByStableId(tabId);
                                tab && tab->FindAgentPane())
                            {
                                bool helperEventReady = false;
                                if (const auto content = tab->FindAgentPaneContent())
                                {
                                    helperEventReady =
                                        winrt::get_self<implementation::AgentPaneContent>(content)->IsHelperEventReady();
                                }
                                const auto control = tab->FindAgentPane()->GetTerminalControl();
                                if (!control ||
                                    !_CanRebindAgentPane(
                                        control.ConnectionState(),
                                        helperEventReady))
                                {
                                    const auto recreationOptions = _GetAgentPaneRecreationOptions(
                                        tab->HasStashedAgentPane(),
                                        activeTab && activeTab == tab);
                                    _agentPaneLog("_ReconcileAgentSettings: recreating unavailable agent pane");
                                    strongThis->_RecreateAgentPane(tab, recreationOptions);
                                    continue;
                                }

                                strongThis->_RaiseAgentPaneRebindRequest(
                                    tab,
                                    binding,
                                    operationId,
                                    rebindGeneration);
                            }
                        }
                        for (const auto& [tabId, options] : panesToRecreateAfterRetirement)
                        {
                            if (const auto tab = strongThis->_FindTabByStableId(tabId);
                                tab && tab->FindAgentPane())
                            {
                                strongThis->_RecreateAgentPane(tab, options);
                            }
                        }
                    }
                    else
                    {
                        for (const auto& tabId : tabIdsThatHadAgentPane)
                        {
                            if (const auto tab = strongThis->_FindTabByStableId(tabId);
                                tab && tab->FindAgentPane())
                            {
                                tabsToReopen.push_back(tab);
                                strongThis->_TeardownAgentPane(tab);
                            }
                        }
                    }

                    if (masterConfigurationChanged)
                    {
                        auto& sharedWta = winrt::TerminalApp::implementation::SharedWta::Instance();
                        if (sharedWta.ClaimRetirementAction(operationId, "restart_master"))
                        {
                            const auto wtaPath = strongThis->_DetectWtaPath();
                            const auto extraArgs = strongThis->_BuildSharedWtaExtraArgs();
                            const auto environment = strongThis->_BuildSharedWtaEnvironment();
                            if (wtaPath.empty() ||
                                !sharedWta.Restart(std::wstring_view{ wtaPath }, extraArgs, environment))
                            {
                                _agentPaneLog(
                                    "_ReconcileAgentSettings: SharedWta::Restart failed");
                            }
                        }
                    }

                    if (masterConfigurationChanged)
                    {
                        for (const auto& tab : tabsToReopen)
                        {
                            if (activeTab && activeTab == tab)
                            {
                                strongThis->_OpenOrReuseAgentPane(false, L"SettingsReload");
                            }
                            else
                            {
                                strongThis->_AutoCreateHiddenAgentPaneShared(
                                    tab,
                                    /*intoSessionsView*/ false,
                                    /*autoStash*/ true);
                            }
                        }
                    }
                    else if (activeTab)
                    {
                        if (const auto affected = std::find(tabsToReopen.begin(), tabsToReopen.end(), activeTab);
                            affected != tabsToReopen.end())
                        {
                            strongThis->_OpenOrReuseAgentPane(false, L"SettingsReload");
                        }
                    }

                    strongThis->_lastAgentSettings = current;
                    strongThis->_agentLifecycleOperationInProgress = false;
                    const auto latest = strongThis->_CaptureAgentSettingsSnapshot();
                    const bool settingsChangedAgain = TerminalPage::_AgentSettingsChanged(current, latest);
                    if (settingsChangedAgain && !operationId.empty())
                    {
                        winrt::TerminalApp::implementation::SharedWta::Instance().ExpireRetirement(operationId);
                    }
                    if (const auto pendingRestart = strongThis->_pendingAgentStackRestart.Take())
                    {
                        strongThis->_RestartAgentStack(*pendingRestart);
                    }
                    else if (std::exchange(strongThis->_pendingAgentSettingsReconciliation, false) ||
                             settingsChangedAgain)
                    {
                        auto pendingRequest = std::exchange(strongThis->_pendingAgentSettingsRequestId, std::nullopt);
                        strongThis->_ReconcileAgentSettings(pendingRequest ? std::move(*pendingRequest) : std::string{});
                    }
                }
            });
    }

    void TerminalPage::_FlushPendingAgentSettingsReconciliation()
    {
        if (!_pendingAgentSettingsReconciliation)
        {
            return;
        }
        const auto focusedTab = _GetFocusedTabImpl();
        if (!focusedTab || *focusedTab == _settingsTab)
        {
            return;
        }
        _pendingAgentSettingsReconciliation = false;
        auto pendingRequest = std::exchange(_pendingAgentSettingsRequestId, std::nullopt);
        _ReconcileAgentSettings(pendingRequest ? std::move(*pendingRequest) : std::string{});
    }

    void TerminalPage::_OpenOrReuseAgentPane(bool intoSessionsView, const wchar_t* triggerSource, std::wstring_view initialAuthAgent)
    {
        _agentPaneLog(std::string{ "_OpenOrReuseAgentPane called, intoSessionsView=" } + (intoSessionsView ? "true" : "false"));

        const auto emitAgentPaneOpened = [&]() {
#if defined(WT_BRANDING_RELEASE)
            constexpr uint8_t branding = 3;
#elif defined(WT_BRANDING_PREVIEW)
            constexpr uint8_t branding = 2;
#elif defined(WT_BRANDING_CANARY)
            constexpr uint8_t branding = 1;
#else
            constexpr uint8_t branding = 0;
#endif
            TraceLoggingWrite(
                g_hTerminalAppProvider,
                "AgentPaneOpened",
                TraceLoggingDescription("Event emitted when the agent pane is opened"),
                TraceLoggingWideString(triggerSource, "TriggerSource", "How the agent pane was triggered"),
                TraceLoggingValue(branding, "Branding"),
                TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
        };

        // Surface GPO policy / no-wta failures up-front so the user gets a
        // teaching tip instead of a silent no-op.
        const auto wtaPath = _DetectWtaPath();
        if (wtaPath.empty())
        {
            _agentPaneLog("EARLY RETURN: wta not found — no AI assistant configured");
            if (auto tip{ FindName(L"WindowIdToast").try_as<MUX::Controls::TeachingTip>() })
            {
                _UpdateTeachingTipTheme(tip.try_as<winrt::Windows::UI::Xaml::FrameworkElement>());
                tip.Title(RS_(L"AgentNotConfiguredTitle"));
                tip.Subtitle(RS_(L"AgentNotConfiguredSubtitle"));
                tip.IsOpen(true);
            }
            return;
        }
        if (AgentPolicy::IsAllowedAgentsPolicyConfigured() &&
            ::Microsoft::Terminal::Settings::Model::AgentRegistry::FilteredAcpAgents().empty())
        {
            _agentPaneLog("EARLY RETURN: all agents blocked by GPO policy");
            if (auto tip{ FindName(L"WindowIdToast").try_as<MUX::Controls::TeachingTip>() })
            {
                _UpdateTeachingTipTheme(tip.try_as<winrt::Windows::UI::Xaml::FrameworkElement>());
                tip.Title(RS_(L"AgentBlockedByPolicyTitle"));
                tip.Subtitle(RS_(L"AgentBlockedByPolicySubtitle"));
                tip.IsOpen(true);
            }
            return;
        }

        const auto focusedTab = _GetFocusedTabImpl();
        if (!focusedTab)
        {
            _agentPaneLog("_OpenOrReuseAgentPane: no focused tab");
            return;
        }

        // Per-tab model: check whether *this* tab already has an agent pane.
        if (const auto existingPane = focusedTab->FindAgentPane())
        {
            // Stashed (hidden) — user wants to show it again. Apply locally
            // FIRST so successive fast hotkey presses see the updated
            // `IsHidden()` immediately (the wta round-trip is too slow
            // otherwise — multiple rapid presses would all read the stale
            // pre-toggle state and "eat" each other). wta is still informed
            // so its tab.pane_open state stays in sync; the echo back into
            // `OnAgentStateChanged` is idempotent on the already-applied
            // local state.
            if (existingPane->IsHidden())
            {
                _agentPaneLog("found stashed agent pane on focused tab — unstashing locally + notifying wta");
                const auto splitDir = _AgentPanePositionToSplitDirection(
                    focusedTab->EffectiveAgentPanePosition(_settings.GlobalSettings().AgentPanePosition()));
                focusedTab->RestoreStashedAgentPane(splitDir);
                // ALWAYS specify view on unstash. If we left it `nullopt`,
                // wta would echo back its stored view (which is whatever
                // the pane was in when it got hidden) — so a Ctrl+Shift+.
                // (chat) unstash on a pane that was hidden in sessions view
                // would re-open in sessions view. Explicit view forces wta
                // to send the user-requested view in the echo.
                const std::string_view viewReq = intoSessionsView ? "sessions" : "chat";
                _RequestAgentStateForTab(focusedTab, viewReq, /*pane_open*/ true);
                // Eager local apply so the bottom bar + AgentPaneContent
                // header flip instantly without waiting for the wta echo.
                if (const auto agentContent = focusedTab->FindAgentPaneContent())
                {
                    agentContent.SetSessionsView(intoSessionsView);
                }
                _UpdateBottomBarState();
                emitAgentPaneOpened();
                return;
            }

            _agentPaneLog("found agent pane on focused tab");

            if (intoSessionsView)
            {
                // Open-into-sessions: never close, just flip the view +
                // ensure the pane is focused (it must be, by virtue of
                // existing in this tab).
                if (const auto& content{ existingPane->GetContent() })
                {
                    content.Focus(FocusState::Programmatic);
                }
                _RequestAgentStateForTab(focusedTab, "sessions", /*pane_open*/ true);
                emitAgentPaneOpened();
                return;
            }

            // Toggle close. Apply locally FIRST (see comment on the unstash
            // branch above for why we don't wait for wta's echo). wta echo
            // lands in OnAgentStateChanged and is idempotent against the
            // already-stashed pane.
            _agentPaneLog("toggle: stashing existing agent pane locally + notifying wta");
            focusedTab->StashAgentPane();
            _RequestAgentStateForTab(focusedTab, std::nullopt, /*pane_open*/ false);
            _UpdateBottomBarState();
            return;
        }

        _agentPaneLog("no agent pane on focused tab, creating new one");

        if (!_AutoCreateHiddenAgentPaneShared(focusedTab, intoSessionsView, /*autoStash*/ false, std::string_view{}, std::string_view{}, initialAuthAgent))
        {
            _agentPaneLog("_OpenOrReuseAgentPane: _AutoCreateHiddenAgentPaneShared failed");
            return;
        }
        emitAgentPaneOpened();
    }

    // Focus toggle: ensure the focused tab has an agent pane (creating one
    // if necessary), then cycle focus between it and the previously focused
    // pane. Never tears down — pressing while already focused on the agent
    // returns focus to the prior pane.
    void TerminalPage::_FocusAgentPane()
    {
        _agentPaneLog("_FocusAgentPane called");

        const auto activeTab = _GetFocusedTabImpl();
        if (!activeTab)
        {
            return;
        }

        const auto existingPane = activeTab->FindAgentPane();
        if (!existingPane)
        {
            // No agent pane on this tab — open one.
            _OpenOrReuseAgentPane(false, L"FocusAction");
            return;
        }

        const auto agentId = existingPane->Id();
        const auto activePane = activeTab->GetActivePane();
        const auto activeId = activePane ? activePane->Id() : std::nullopt;
        const bool agentIsFocused = agentId.has_value() &&
                                    activeId.has_value() &&
                                    agentId.value() == activeId.value();
        if (agentIsFocused)
        {
            const auto target = _FindSourceOfAgentPaneId(activeTab->GetRootPane());
            if (target.has_value())
            {
                activeTab->FocusPane(target.value());
            }
            return;
        }
        if (agentId.has_value())
        {
            activeTab->FocusPane(agentId.value());
        }
        if (const auto ctrl = existingPane->GetTerminalControl())
        {
            ctrl.Focus(winrt::Windows::UI::Xaml::FocusState::Programmatic);
        }
    }

    // Walk the pane tree and return the id of the pane currently flagged as
    // "source of agent pane" — i.e. the last non-agent pane the user was on
    // before focus moved to the agent. Tab::_UpdateActivePane keeps this in
    // sync for both hotkey and mouse focus changes, so it's the source of
    // truth for "where to go back to".
    std::optional<uint32_t> TerminalPage::_FindSourceOfAgentPaneId(const std::shared_ptr<Pane>& root)
    {
        std::optional<uint32_t> result;
        if (!root)
        {
            return result;
        }
        root->WalkTree([&](const std::shared_ptr<Pane>& p) {
            if (!result.has_value() && p->IsSourceOfAgentPane())
            {
                result = p->Id();
            }
        });
        return result;
    }

    // Method Description:
    // - This method is called once on startup, on the first LayoutUpdated event.
    //   We'll use this event to know that we have an ActualWidth and
    //   ActualHeight, so we can now attempt to process our list of startup
    //   actions.
    // - We'll remove this event handler when the event is first handled.
    // - If there are no startup actions, we'll open a single tab with the
    //   default profile.
    // Arguments:
    // - <unused>
    // Return Value:
    // - <none>
    void TerminalPage::_OnFirstLayout(const IInspectable& /*sender*/, const IInspectable& /*eventArgs*/)
    {
        if (!_startupKeptGroups.empty())
        {
            if ((_tabContent.ActualWidth() <= 0 && ActualWidth() <= 0) ||
                (_tabContent.ActualHeight() <= 0 && ActualHeight() <= 0))
            {
                return;
            }
            _layoutUpdatedRevoker.revoke();
            _startupState = StartupState::InStartup;
            _TryCompleteStartupTransfer();
            return;
        }

        // Only let this succeed once.
        _layoutUpdatedRevoker.revoke();

        // This event fires every time the layout changes, but it is always the
        // last one to fire in any layout change chain. That gives us great
        // flexibility in finding the right point at which to initialize our
        // renderer (and our terminal). Any earlier than the last layout update
        // and we may not know the terminal's starting size.
        if (_startupState == StartupState::NotInitialized)
        {
            _startupState = StartupState::InStartup;
            if (_startupTransferId)
            {
                _TryCompleteStartupTransfer();
                return;
            }

            // When FRE is required, defer tab creation until after FRE
            // completes. This ensures the first tab's ConptyConnection
            // is created AFTER winget installs any agent CLIs, so the
            // shell process inherits an environment with the updated
            // registry PATH (including WinGet\Links).  Without this
            // deferral, the first tab's ConptyConnection captures a
            // stale PATH at launch time, and child processes can't
            // find freshly-installed executables in the same session.
            if (_IsFreRequired())
            {
                _deferredStartupActions = std::move(_startupActions);
                _deferredStartupConnection = std::move(_startupConnection);
            }
            else
            {
                if (_startupConnection)
                {
                    CreateTabFromConnection(std::move(_startupConnection));
                }
                else if (!_startupActions.empty())
                {
                    ProcessStartupActions(std::move(_startupActions));
                }
            }

            _CompleteInitialization();
        }
    }

    void TerminalPage::ContentTransferReceiverReady()
    {
        _transferReceiverReady = true;
        _TryCompleteStartupTransfer();
    }

    void TerminalPage::_TryCompleteStartupTransfer()
    {
        if (!_startupKeptGroups.empty() && _transferReceiverReady && _startupState == StartupState::InStartup)
        {
            if (_restoringStartupKeptGroups)
            {
                return;
            }
            _restoringStartupKeptGroups = true;
            auto rollback = wil::scope_exit([&]() noexcept { _restoringStartupKeptGroups = false; });
            // LayoutUpdated can run before the new island's layout has settled.
            // Match ordinary startup replay by executing on a later UI turn.
            Dispatcher().RunAsync(CoreDispatcherPriority::Low, [weak = get_weak()]() {
                if (const auto self = weak.get(); self && !self->_windowPanesShutdown)
                {
                    if ((self->_tabContent.ActualWidth() <= 0 && self->ActualWidth() <= 0) ||
                        (self->_tabContent.ActualHeight() <= 0 && self->ActualHeight() <= 0))
                    {
                        self->_restoringStartupKeptGroups = false;
                        self->_layoutUpdatedRevoker = self->_tabContent.LayoutUpdated(winrt::auto_revoke, { self->get_weak(), &TerminalPage::_OnFirstLayout });
                        return;
                    }
                    self->_layoutUpdatedRevoker.revoke();
                    const auto groups = std::exchange(self->_startupKeptGroups, {});
                    const auto manager = winrt::get_self<ContentManager>(self->_manager);
                    std::vector<winrt::guid> selectionCandidates;
                    for (const auto& groupId : groups)
                    {
                        if (manager->WasKeptGroupSelectedOnWindowClose(groupId))
                        {
                            selectionCandidates.push_back(groupId);
                        }
                    }
                    _agentPaneLog(fmt::format("restoring kept startup tabs count={} content_width={} content_height={}",
                                              groups.size(),
                                              self->_tabContent.ActualWidth(),
                                              self->_tabContent.ActualHeight()));
                    for (const auto& groupId : groups)
                    {
                        const auto candidate = std::ranges::find(selectionCandidates, groupId);
                        const auto stableId = winrt::to_hstring(groupId);
                        const auto existingTab = candidate != selectionCandidates.end() ? self->_FindTabByStableId(stableId) : nullptr;
                        const bool alreadyPresent = existingTab && self->_GetTabIndex(*existingTab).has_value();
                        bool restored = false;
                        bool restoreThrew = false;
                        try
                        {
                            restored = self->RestoreKeptGroup(groupId);
                        }
                        catch (...)
                        {
                            restoreThrew = true;
                            LOG_CAUGHT_EXCEPTION();
                            _agentPaneLog(fmt::format("kept startup tab restore failed tab={}", winrt::to_string(winrt::to_hstring(groupId))));
                        }
                        // Notifications may throw after commit. Only a newly attached,
                        // consumed group can restore this batch's window selection.
                        if (candidate != selectionCandidates.end() &&
                            (alreadyPresent || (!restored && !restoreThrew) ||
                             self->_manager.KeptGroupOwner(groupId) || !self->_FindTabByStableId(stableId)))
                        {
                            selectionCandidates.erase(candidate);
                        }
                    }
                    for (const auto& groupId : selectionCandidates)
                    {
                        if (const auto tab = self->_FindTabByStableId(winrt::to_hstring(groupId)))
                        {
                            if (const auto index = self->_GetTabIndex(*tab))
                            {
                                self->_SelectTab(*index);
                                break;
                            }
                        }
                    }
                    self->_restoringStartupKeptGroups = false;
                    self->_CompleteInitialization();
                }
            });
            rollback.release();
            return;
        }
        if (_startupTransferId && _transferReceiverReady && _startupState == StartupState::InStartup)
        {
            // Both layout and host registration must precede the acknowledgement:
            // committing may close the source's last tab and its entire AppHost.
            const auto transferId = std::exchange(_startupTransferId, 0);
            AttachContent(winrt::single_threaded_vector<ActionAndArgs>(std::move(_startupActions)), 0, transferId);
            _CompleteInitialization();
        }
    }

    void TerminalPage::_SetVerticalRailColumnWidth(const double width)
    {
        const auto railLength = GridLengthHelper::FromValueAndType(width, GridUnitType::Pixel);
        const auto contentLength = GridLengthHelper::FromValueAndType(1, GridUnitType::Star);
        VerticalRailColumn().Width(_isRightToLeft ? contentLength : railLength);
        TrailingColumn().Width(_isRightToLeft ? railLength : contentLength);
    }

    // Spec A §5.1: give the vertical rail its column width and re-anchor
    // the primary content children on the opposite side. BottomBarRoot drops
    // its ColumnSpan so the bar only sits under the terminal content.
    void TerminalPage::_ApplyVerticalLayoutReshape(const bool initializeWidth)
    {
        if (!_isVerticalLayout)
        {
            return;
        }

        if (initializeWidth)
        {
            // Spec A §5.2: rail width comes from settings (default 220, clamped
            // 180..480). Persisted on drag-end via _OnRailSplitterPointerReleased.
            const double persistedWidth = static_cast<double>(_settings.GlobalSettings().TabLayoutVerticalWidth());
            _verticalRailWidth = std::clamp(persistedWidth, railMin, railMax);
        }
        _SetVerticalRailColumnWidth(_verticalRailWidth);
        const uint32_t railColumn = _isRightToLeft ? 1 : 0;
        const uint32_t contentColumn = _isRightToLeft ? 0 : 1;

        Grid::SetRow(_tabStrip, 0);
        Grid::SetRowSpan(_tabStrip, 4);
        Grid::SetColumn(_tabStrip, railColumn);
        Grid::SetColumnSpan(_tabStrip, 1);

        Grid::SetColumn(InfoBarsPanel(), contentColumn);
        Grid::SetColumnSpan(InfoBarsPanel(), 1);

        Grid::SetColumn(_tabContent, contentColumn);
        Grid::SetColumnSpan(_tabContent, 1);

        Grid::SetColumn(BottomBarRoot(), contentColumn);
        Grid::SetColumnSpan(BottomBarRoot(), 1);

        _InstallVerticalRailSplitter();
    }

    void TerminalPage::_ApplyHorizontalLayoutReshape()
    {
        _CancelRailSplitterDrag();
        _SetVerticalRailColumnWidth(0);

        Grid::SetRow(_tabRow, 0);
        Grid::SetRowSpan(_tabRow, 1);
        Grid::SetColumn(_tabRow, 0);
        Grid::SetColumnSpan(_tabRow, 2);

        Grid::SetColumn(InfoBarsPanel(), 0);
        Grid::SetColumnSpan(InfoBarsPanel(), 2);

        Grid::SetColumn(_tabContent, 0);
        Grid::SetColumnSpan(_tabContent, 2);

        Grid::SetColumn(BottomBarRoot(), 0);
        Grid::SetColumnSpan(BottomBarRoot(), 2);

        if (_verticalRailSplitter)
        {
            _verticalRailSplitter.IsHitTestVisible(false);
            _verticalRailSplitter.Visibility(Visibility::Collapsed);
        }

        _tabStrip.Visibility(Visibility::Collapsed);
        _tabRow.Visibility(Visibility::Visible);
    }

    void TerminalPage::_UpdateTabLayoutHost()
    {
        SessionToggleButton().Visibility(_isVerticalLayout ? Visibility::Collapsed : Visibility::Visible);
        _tabStrip.TopChromeContent(nullptr);
        if (_hasTitlebarHost)
        {
            SetTitleBarContent.raise(*this, nullptr);
        }

        uint32_t rootIndex = 0;
        const bool tabRowInRoot = Root().Children().IndexOf(_tabRow, rootIndex);

        if (_isVerticalLayout)
        {
            if (tabRowInRoot)
            {
                Root().Children().RemoveAt(rootIndex);
            }
            _tabStrip.Visibility(Visibility::Visible);

            if (const auto content = winrt::get_self<implementation::TabRowControl>(_tabRow)->VerticalTitleBarContent())
            {
                if (_hasTitlebarHost && !_verticalTitlebarKeyHandlerInstalled)
                {
                    // Hosted chrome is detached from TabRow, so its keys cannot reach TabRow.KeyUp.
                    content.KeyDown({ get_weak(), &TerminalPage::_KeyDownHandler });
                    _verticalTitlebarKeyHandlerInstalled = true;
                }
                if (_hasTitlebarHost)
                {
                    SetTitleBarContent.raise(*this, content);
                }
                else
                {
                    _tabStrip.TopChromeContent(content);
                }
            }
        }
        else if (_hasTitlebarHost)
        {
            _tabStrip.Visibility(Visibility::Collapsed);
            if (tabRowInRoot)
            {
                Root().Children().RemoveAt(rootIndex);
            }
            SetTitleBarContent.raise(*this, _tabRow);
        }
        else if (!tabRowInRoot)
        {
            _tabStrip.Visibility(Visibility::Collapsed);
            Root().Children().Append(_tabRow);
        }
    }

    void TerminalPage::_RequestTabLayoutChange(const TabLayout targetLayout)
    {
        const auto globals = _settings.GlobalSettings();
        const bool hadTabLayout = globals.HasTabLayout();
        const auto previousTabLayout = globals.TabLayout();

        globals.TabLayout(targetLayout);

        bool saved = false;
        try
        {
            saved = _settings.WriteSettingsToDisk();
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
        }

        if (!saved)
        {
            if (hadTabLayout)
            {
                globals.TabLayout(previousTabLayout);
            }
            else
            {
                globals.ClearTabLayout();
            }

            auto warnings = winrt::single_threaded_vector<SettingsLoadWarnings>();
            warnings.Append(SettingsLoadWarnings::FailedToWriteToSettings);
            ShowLoadWarningsDialog.raise(*this, warnings.GetView());
            return;
        }

        if (!_ApplyTabLayout(targetLayout))
        {
            if (const auto infoBar = FindName(L"TabLayoutRestartInfoBar").try_as<MUX::Controls::InfoBar>())
            {
                infoBar.IsOpen(true);
            }
        }
    }

    bool TerminalPage::_ApplyTabLayout(const TabLayout targetLayout)
    {
        const bool targetVertical = targetLayout == TabLayout::Vertical;
        if (_changingTabLayout)
        {
            _pendingTabLayout = targetLayout;
            return true;
        }

        if (targetVertical == _isVerticalLayout)
        {
            _pendingTabLayout.reset();
            if (const auto infoBar = FindName(L"TabLayoutRestartInfoBar").try_as<MUX::Controls::InfoBar>())
            {
                infoBar.IsOpen(false);
            }
            return true;
        }

        if (_rearranging || _receivingContentTransfer)
        {
            _pendingTabLayout = targetLayout;
            return true;
        }

        _changingTabLayout = true;
        ++_tabLayoutGeneration;
        _tabLayoutTransitionTarget = targetLayout;
        _tabLayoutTransitionPreviousVertical = _isVerticalLayout;
        _tabLayoutTransitionSelectedItem = _selectedTabItem();
        _pendingTabLayout.reset();

        try
        {
            if (const auto tip = SidebarIntroductionTip(); tip && tip.IsOpen())
            {
                _OnSidebarIntroductionPresented();
                _ReleaseSidebarIntroduction(false);
                tip.IsOpen(false);
            }
            if (_newTabButton && _newTabButton.Flyout())
            {
                _newTabButton.Flyout().Hide();
            }
            if (_workspaceFlyout)
            {
                _workspaceFlyout.Hide();
            }
            _DismissTabContextMenus();
            _CancelRailSplitterDrag();
            _tabItemMiddleClickPointerEntered.revoke();
            _tabItemMiddleClickPointerExited.revoke();
            _tabItemMiddleClickPointerCaptureLost.revoke();

            if (_tabLayoutTransitionPreviousVertical)
            {
                _tabStrip.IsRailCollapsed(false);
            }
            _tabStrip.TopChromeContent(nullptr);

            winrt::get_self<implementation::TabStrip>(_tabStrip)->SetVerticalPresentation(targetVertical);

            const auto source = _tabLayoutTransitionPreviousVertical ?
                                    _tabStrip.TabItems().as<Windows::Foundation::Collections::IVector<IInspectable>>() :
                                    _tabView.TabItems();
            source.Clear();

            // With no tabs to move, complete before startup can insert a
            // tab into the old layout and lose its selection during the switch.
            if (_tabs.Size() == 0)
            {
                _CompleteTabLayoutChange(_tabLayoutGeneration);
                return _isVerticalLayout == targetVertical;
            }

            const auto generation = _tabLayoutGeneration;
            Dispatcher().RunAsync(CoreDispatcherPriority::Low, [weakThis{ get_weak() }, generation]() {
                if (const auto page = weakThis.get())
                {
                    page->_CompleteTabLayoutChange(generation);
                }
            });
            return true;
        }
        catch (...)
        {
            const auto hr = wil::ResultFromCaughtException();
            LOG_HR(hr);
            std::string rollbackStage;
            try
            {
                _RebuildTabLayout(_tabLayoutTransitionPreviousVertical, _tabLayoutTransitionSelectedItem, rollbackStage);
            }
            catch (...)
            {
                const auto rollbackHr = wil::ResultFromCaughtException();
                LOG_HR(rollbackHr);
                _agentPaneLog("live tab layout preparation rollback failed at '" + rollbackStage + "' hr=" + fmt::format("{:#x}", static_cast<uint32_t>(rollbackHr)));
            }
            _changingTabLayout = false;
            _tabLayoutTransitionTarget.reset();
            _tabLayoutTransitionSelectedItem = nullptr;
            _ApplyTabListProjection();
            _ApplyPendingPinRequest();
            _EmitAgentRuntimeConfigIfChanged();
            return false;
        }
    }

    void TerminalPage::_RebuildTabLayout(const bool vertical, const IInspectable& selectedItem, std::string& stage)
    {
        winrt::get_self<implementation::TabStrip>(_tabStrip)->SetVerticalPresentation(vertical);

        std::vector<IInspectable> canonicalItems;
        canonicalItems.reserve(_tabs.Size());
        for (const auto& tab : _tabs)
        {
            canonicalItems.emplace_back(tab.TabViewItem());
        }

        const auto horizontalItems = _tabView.TabItems();
        const auto verticalItems = _tabStrip.TabItems();

        stage = "clear collections";
        horizontalItems.Clear();
        verticalItems.Clear();

        stage = "switch TabRow layout";
        _tabRow.IsVerticalLayout(vertical);
        _isVerticalLayout = vertical;
        _newTabButton = vertical ? _verticalNewTabButton : _horizontalNewTabButton;

        stage = "append tab items";
        auto destination = vertical ?
                               verticalItems.as<Windows::Foundation::Collections::IVector<IInspectable>>() :
                               horizontalItems;
        for (const auto& item : canonicalItems)
        {
            destination.Append(item);
        }
        if (vertical)
        {
            for (const auto& tab : _tabs)
            {
                _RefreshTabStripPaneItems(_GetTabImpl(tab));
            }
        }

        stage = "reshape page";
        if (vertical)
        {
            _ApplyVerticalLayoutReshape(false);
            _tabStrip.IsRailCollapsed(_isVerticalRailCollapsed);
        }
        else
        {
            _ApplyHorizontalLayoutReshape();
        }

        stage = "update layout host";
        _UpdateTabLayoutHost();
        if (selectedItem)
        {
            const auto selectedIndex = std::ranges::find_if(canonicalItems, [&](const auto& item) {
                return winrt::get_abi(item) == winrt::get_abi(selectedItem);
            });
            if (selectedIndex != canonicalItems.end())
            {
                stage = "restore selected item";
                const auto index = gsl::narrow_cast<int32_t>(std::distance(canonicalItems.begin(), selectedIndex));
                if (vertical)
                {
                    if (winrt::get_abi(_tabStrip.SelectedItem()) != winrt::get_abi(selectedItem))
                    {
                        _tabStrip.SelectedItem(selectedItem);
                    }
                }
                else if (winrt::get_abi(_tabView.SelectedItem()) != winrt::get_abi(selectedItem))
                {
                    _tabView.SelectedIndex(index);
                }
            }
        }

        stage = "update tab direction labels";
        for (const auto& tab : _tabs)
        {
            if (const auto tabImpl = _GetTabImpl(tab))
            {
                tabImpl->SetVerticalTabLayout(vertical);
            }
        }

        stage = "update close buttons";
        _updateAllTabCloseButtons();
        stage = "update tab visibility";
        _UpdateTabView();
        _ApplyTabListProjection();
        stage = "update theme";
        _updateThemeColors();
    }

    void TerminalPage::_CompleteTabLayoutChange(const uint64_t generation)
    {
        if (!_changingTabLayout ||
            generation != _tabLayoutGeneration ||
            !_tabLayoutTransitionTarget)
        {
            return;
        }

        const bool targetVertical = *_tabLayoutTransitionTarget == TabLayout::Vertical;
        const bool previousVertical = _tabLayoutTransitionPreviousVertical;
        const auto selectedItem = _tabLayoutTransitionSelectedItem;

        std::string stage;

        bool succeeded = false;
        try
        {
            _RebuildTabLayout(targetVertical, selectedItem, stage);
            succeeded = true;
        }
        catch (...)
        {
            const auto hr = wil::ResultFromCaughtException();
            LOG_HR(hr);
            _agentPaneLog("live tab layout switch failed at '" + stage + "' hr=" + fmt::format("{:#x}", static_cast<uint32_t>(hr)));
            try
            {
                stage = "rollback";
                _RebuildTabLayout(previousVertical, selectedItem, stage);
            }
            catch (...)
            {
                const auto rollbackHr = wil::ResultFromCaughtException();
                LOG_HR(rollbackHr);
                _agentPaneLog("live tab layout rollback failed at '" + stage + "' hr=" + fmt::format("{:#x}", static_cast<uint32_t>(rollbackHr)));
            }
        }

        if (succeeded && !targetVertical)
        {
            _UnpinAllTabs();
            _ClearTabSearch();
        }

        _changingTabLayout = false;
        _tabLayoutTransitionTarget.reset();
        _tabLayoutTransitionSelectedItem = nullptr;
        _ApplyTabListProjection();
        _UpdateRecentAgentSessionsVisibility();
        _ApplyPendingPinRequest();
        _EmitAgentRuntimeConfigIfChanged();

        if (const auto infoBar = FindName(L"TabLayoutRestartInfoBar").try_as<MUX::Controls::InfoBar>())
        {
            infoBar.IsOpen(!succeeded);
        }

        if (_pendingTabLayout)
        {
            Dispatcher().RunAsync(CoreDispatcherPriority::Low, [weakThis{ get_weak() }]() {
                if (const auto page = weakThis.get())
                {
                    page->_ApplyPendingTabLayout();
                }
            });
        }
    }

    void TerminalPage::_ApplyPendingTabLayout()
    {
        if (!_pendingTabLayout || _changingTabLayout || _rearranging || _receivingContentTransfer)
        {
            return;
        }

        const auto target = *_pendingTabLayout;
        _pendingTabLayout.reset();
        if (!_ApplyTabLayout(target))
        {
            if (const auto infoBar = FindName(L"TabLayoutRestartInfoBar").try_as<MUX::Controls::InfoBar>())
            {
                infoBar.IsOpen(true);
            }
        }
    }

    // Spec A §5.2: hand-rolled splitter mirroring the Pane splitter idiom
    // (Pane.cpp:3704). It lives in the content column and straddles the rail
    // boundary. Transparent Background keeps it visually hidden while still
    // receiving pointer hit-tests.
    void TerminalPage::_InstallVerticalRailSplitter()
    {
        if (!_verticalRailSplitter)
        {
            _verticalRailSplitter = Controls::Border{};
            _verticalRailSplitter.Background(Media::SolidColorBrush{ Windows::UI::Colors::Transparent() });
            _verticalRailSplitter.IsHitTestVisible(true);
            _verticalRailSplitter.Width(8.0);
            _verticalRailSplitter.VerticalAlignment(VerticalAlignment::Stretch);

            _verticalRailSplitter.PointerEntered({ this, &TerminalPage::_OnRailSplitterPointerEntered });
            _verticalRailSplitter.PointerExited({ this, &TerminalPage::_OnRailSplitterPointerExited });
            _verticalRailSplitter.PointerPressed({ this, &TerminalPage::_OnRailSplitterPointerPressed });
            _verticalRailSplitter.PointerMoved({ this, &TerminalPage::_OnRailSplitterPointerMoved });
            _verticalRailSplitter.PointerReleased({ this, &TerminalPage::_OnRailSplitterPointerReleased });
            _verticalRailSplitter.PointerCaptureLost({ this, &TerminalPage::_OnRailSplitterPointerCaptureLost });
            _verticalRailSplitter.PointerCanceled({ this, &TerminalPage::_OnRailSplitterPointerCaptureLost });

            Root().Children().Append(_verticalRailSplitter);
        }

        constexpr double half = 4.0;
        _verticalRailSplitter.HorizontalAlignment(_isRightToLeft ? HorizontalAlignment::Right : HorizontalAlignment::Left);
        _verticalRailSplitter.Margin(_isRightToLeft ? Thickness{ 0, 0, -half, 0 } : Thickness{ -half, 0, 0, 0 });
        Grid::SetColumn(_verticalRailSplitter, _isRightToLeft ? 0 : 1);
        Grid::SetRow(_verticalRailSplitter, 0);
        Grid::SetRowSpan(_verticalRailSplitter, 4);
    }

    static bool _IsVisibleControlInSubtree(const WUX::Controls::Control& control, const DependencyObject& root)
    {
        if (!control || !root || !control.IsEnabled() || !control.IsLoaded() ||
            control.ActualWidth() <= 0 || control.ActualHeight() <= 0)
        {
            return false;
        }
        for (auto element = control.as<DependencyObject>(); element; element = Media::VisualTreeHelper::GetParent(element))
        {
            if (const auto visual = element.try_as<UIElement>(); visual && visual.Visibility() != Visibility::Visible)
            {
                return false;
            }
            if (element == root)
            {
                return true;
            }
        }
        return false;
    }

    static void _AppendSplitSidebarControls(const DependencyObject& element,
                                            const DependencyObject& row,
                                            std::vector<WUX::Controls::Control>& controls)
    {
        if (const auto named = element.try_as<FrameworkElement>())
        {
            if (const auto name = named.Name();
                name == L"TabGroupToggleButton" || name == L"PaneActivateButton")
            {
                if (const auto control = named.try_as<WUX::Controls::Control>();
                    control && control.IsTabStop() && _IsVisibleControlInSubtree(control, row))
                {
                    controls.push_back(control);
                }
            }
        }
        for (int32_t index = 0; index < Media::VisualTreeHelper::GetChildrenCount(element); ++index)
        {
            _AppendSplitSidebarControls(Media::VisualTreeHelper::GetChild(element, index), row, controls);
        }
    }

    static WUX::Controls::ListViewItem _FocusedSidebarRow(const DependencyObject& focused,
                                                           const WUX::Controls::ListView& list)
    {
        for (auto element = focused; element && element != list; element = Media::VisualTreeHelper::GetParent(element))
        {
            if (const auto row = element.try_as<WUX::Controls::ListViewItem>())
            {
                return row;
            }
        }
        return nullptr;
    }

    bool TerminalPage::_IsVisibleSidebarControl(const WUX::Controls::Control& control) const
    {
        const auto titlebar = _tabRow ?
                                  winrt::get_self<implementation::TabRowControl>(_tabRow)->VerticalTitleBarContent() :
                                  nullptr;
        return _IsVisibleControlInSubtree(control, _tabStrip) ||
               _IsVisibleControlInSubtree(control, titlebar);
    }

    WUX::Controls::Control TerminalPage::_SidebarFocusedControl() const
    {
        if (_tabRow)
        {
            const auto railToggle = winrt::get_self<implementation::TabRowControl>(_tabRow)->VerticalRailToggleButton();
            if (railToggle && railToggle.FocusState() != FocusState::Unfocused)
            {
                return railToggle;
            }
        }
        if (const auto root = _tabStrip ? _tabStrip.XamlRoot() : nullptr)
        {
            const auto focused = WUX::Input::FocusManager::GetFocusedElement(root);
            const auto page = const_cast<TerminalPage*>(this);
            if (focused == _sidebarPaneFocusStop || focused == page->AgentToggleButton() || focused == page->DiagnosticsButton())
            {
                return focused.try_as<WUX::Controls::Control>();
            }
            for (auto element = focused.try_as<DependencyObject>(); element; element = Media::VisualTreeHelper::GetParent(element))
            {
                if (element == _tabStrip)
                {
                    return focused.try_as<WUX::Controls::Control>();
                }
            }
        }
        return nullptr;
    }

    bool TerminalPage::_FocusSidebarShellPaneStop()
    {
        if (const auto pane = _SourceTerminalPaneForTab(_GetFocusedTabImpl(), true))
        {
            const auto shell = pane->GetTerminalControl();
            if (shell && _IsVisibleControlInSubtree(shell, _tabContent))
            {
                const auto root = pane->GetRootElement();
                if (const auto parent = _sidebarPaneFocusStop.Parent().try_as<WUX::Controls::Grid>(); parent != root)
                {
                    if (parent)
                    {
                        uint32_t index;
                        if (parent.Children().IndexOf(_sidebarPaneFocusStop, index))
                        {
                            parent.Children().RemoveAt(index);
                        }
                    }
                    root.Children().Append(_sidebarPaneFocusStop);
                    root.UpdateLayout();
                }
                _sidebarPaneFocusShell = winrt::make_weak(shell);
                _sidebarPaneFocusStop.IsTabStop(true);
                if (_sidebarPaneFocusStop.Focus(FocusState::Keyboard))
                {
                    return true;
                }
                _sidebarPaneFocusStop.IsTabStop(false);
            }
        }
        return false;
    }

    void TerminalPage::_SidebarF6FocusKeyDown(const IInspectable&, const WUX::Input::KeyRoutedEventArgs& e)
    {
        if (!_isVerticalLayout || !_isVerticalRailVisible ||
            e.Handled() || e.OriginalKey() != Windows::System::VirtualKey::F6)
        {
            return;
        }

        const auto window = Windows::UI::Core::CoreWindow::GetForCurrentThread();
        if (!window)
        {
            return;
        }
        constexpr auto down = Windows::UI::Core::CoreVirtualKeyStates::Down;
        if (WI_IsFlagSet(window.GetKeyState(Windows::System::VirtualKey::Control), down) ||
            WI_IsFlagSet(window.GetKeyState(Windows::System::VirtualKey::Menu), down) ||
            WI_IsFlagSet(window.GetKeyState(Windows::System::VirtualKey::LeftWindows), down) ||
            WI_IsFlagSet(window.GetKeyState(Windows::System::VirtualKey::RightWindows), down))
        {
            return;
        }

        const auto shift = WI_IsFlagSet(window.GetKeyState(Windows::System::VirtualKey::Shift), down);
        if (const auto actionMap = _settings.ActionMap())
        {
            const KeyChord chord{ false, false, shift, false, VK_F6, gsl::narrow_cast<int32_t>(e.KeyStatus().ScanCode) };
            if (actionMap.GetActionByKeyChord(chord) || actionMap.IsKeyChordExplicitlyUnbound(chord))
            {
                return;
            }
        }

        const auto toggle = winrt::get_self<implementation::TabRowControl>(_tabRow)->VerticalRailToggleButton();
        const auto agentToggle = AgentToggleButton();
        const auto agentVisible = _IsVisibleControlInSubtree(agentToggle, BottomBarRoot());
        const auto focused = WUX::Input::FocusManager::GetFocusedElement(_tabStrip.XamlRoot());
        const auto tabStrip = winrt::get_self<implementation::TabStrip>(_tabStrip);
        const auto list = tabStrip->ItemsList();
        bool inList = false;
        for (auto element = focused.try_as<DependencyObject>(); element; element = Media::VisualTreeHelper::GetParent(element))
        {
            if (element == list)
            {
                inList = true;
                break;
            }
        }

        if (shift)
        {
            if (focused == _sidebarPaneFocusStop)
            {
                e.Handled(tabStrip->FocusActiveSidebarTab() || toggle.Focus(FocusState::Keyboard));
            }
            else if (focused == agentToggle)
            {
                e.Handled(_FocusSidebarShellPaneStop() || tabStrip->FocusActiveSidebarTab());
            }
            else if (focused == DiagnosticsButton())
            {
                e.Handled(_FocusSidebarShellPaneStop() || tabStrip->FocusActiveSidebarTab());
            }
            else if (focused == toggle)
            {
                e.Handled((agentVisible && agentToggle.Focus(FocusState::Keyboard)) ||
                          _FocusSidebarShellPaneStop() || tabStrip->FocusActiveSidebarTab());
            }
            else
            {
                e.Handled(toggle.Focus(FocusState::Keyboard));
            }
        }
        else if (focused == _sidebarPaneFocusStop)
        {
            e.Handled((agentVisible && agentToggle.Focus(FocusState::Keyboard)) ||
                      toggle.Focus(FocusState::Keyboard));
        }
        else if (focused == agentToggle)
        {
            e.Handled(toggle.Focus(FocusState::Keyboard));
        }
        else if (focused == DiagnosticsButton())
        {
            e.Handled(toggle.Focus(FocusState::Keyboard));
        }
        else if (inList)
        {
            e.Handled(_FocusSidebarShellPaneStop() ||
                      (agentVisible && agentToggle.Focus(FocusState::Keyboard)) || toggle.Focus(FocusState::Keyboard));
        }
        else if (focused == toggle || _IsVisibleSidebarControl(focused.try_as<WUX::Controls::Control>()))
        {
            e.Handled(tabStrip->FocusActiveSidebarTab() || _FocusSidebarShellPaneStop());
        }
        else
        {
            e.Handled(tabStrip->FocusActiveSidebarTab() || toggle.Focus(FocusState::Keyboard));
        }
    }

    void TerminalPage::_SidebarTabFocusKeyDown(const IInspectable&, const WUX::Input::KeyRoutedEventArgs& e)
    {
        if (!_isVerticalLayout || !_isVerticalRailVisible || _isVerticalRailCollapsed ||
            e.Handled() || e.OriginalKey() != Windows::System::VirtualKey::Tab)
        {
            return;
        }

        const auto window = Windows::UI::Core::CoreWindow::GetForCurrentThread();
        if (!window)
        {
            return;
        }
        constexpr auto down = Windows::UI::Core::CoreVirtualKeyStates::Down;
        if (WI_IsFlagSet(window.GetKeyState(Windows::System::VirtualKey::Control), down) ||
            WI_IsFlagSet(window.GetKeyState(Windows::System::VirtualKey::Menu), down))
        {
            return;
        }

        const auto toggle = winrt::get_self<implementation::TabRowControl>(_tabRow)->VerticalRailToggleButton();
        const auto last = WUX::Input::FocusManager::FindLastFocusableElement(_tabStrip).try_as<WUX::Controls::Control>();
        if (!toggle)
        {
            return;
        }

        const auto agentToggle = AgentToggleButton();
        const auto diagnostics = DiagnosticsButton();
        const auto agentVisible = _IsVisibleControlInSubtree(agentToggle, BottomBarRoot());
        const auto diagnosticsVisible = _IsVisibleControlInSubtree(diagnostics, BottomBarRoot());
        const auto focused = WUX::Input::FocusManager::GetFocusedElement(_tabStrip.XamlRoot());
        const auto shift = WI_IsFlagSet(window.GetKeyState(Windows::System::VirtualKey::Shift), down);
        const auto list = winrt::get_self<implementation::TabStrip>(_tabStrip)->ItemsList();
        const auto focusLastSidebarStop = [&]() {
            if (!winrt::get_self<implementation::TabStrip>(_tabStrip)->FocusLastSidebarStop())
            {
                return false;
            }
            const auto row = _FocusedSidebarRow(WUX::Input::FocusManager::GetFocusedElement(_tabStrip.XamlRoot()).try_as<DependencyObject>(), list);
            if (row)
            {
                std::vector<WUX::Controls::Control> controls;
                _AppendSplitSidebarControls(row, row, controls);
                if (!controls.empty())
                {
                    return controls.back().Focus(FocusState::Keyboard) || row.Focus(FocusState::Keyboard);
                }
            }
            return true;
        };
        if (shift && toggle.FocusState() != FocusState::Unfocused)
        {
            e.Handled((diagnosticsVisible && diagnostics.Focus(FocusState::Keyboard)) ||
                      (agentVisible && agentToggle.Focus(FocusState::Keyboard)) ||
                      _FocusSidebarShellPaneStop() ||
                      focusLastSidebarStop());
        }
        else if (shift && focused == diagnostics)
        {
            e.Handled((agentVisible && agentToggle.Focus(FocusState::Keyboard)) ||
                      _FocusSidebarShellPaneStop() ||
                      focusLastSidebarStop());
        }
        else if (shift && focused == agentToggle)
        {
            e.Handled(_FocusSidebarShellPaneStop() || focusLastSidebarStop());
        }
        else if (shift && focused == _sidebarPaneFocusStop)
        {
            e.Handled(focusLastSidebarStop());
        }
        else if (!shift && focused == agentToggle)
        {
            e.Handled((diagnosticsVisible && diagnostics.Focus(FocusState::Keyboard)) ||
                      toggle.Focus(FocusState::Keyboard));
        }
        else if (!shift && focused == _sidebarPaneFocusStop)
        {
            e.Handled((agentVisible && agentToggle.Focus(FocusState::Keyboard)) ||
                      (diagnosticsVisible && diagnostics.Focus(FocusState::Keyboard)) ||
                      toggle.Focus(FocusState::Keyboard));
        }
        else if (!shift && focused == diagnostics)
        {
            e.Handled(toggle.Focus(FocusState::Keyboard));
        }
        else
        {
            const auto row = _FocusedSidebarRow(focused.try_as<DependencyObject>(), list);
            if (row)
            {
                std::vector<WUX::Controls::Control> controls;
                _AppendSplitSidebarControls(row, row, controls);
                const auto current = std::find(controls.begin(), controls.end(), focused.try_as<WUX::Controls::Control>());
                if (shift && current != controls.end())
                {
                    e.Handled(current == controls.begin() ?
                                  row.Focus(FocusState::Keyboard) :
                                  (current - 1)->Focus(FocusState::Keyboard));
                    return;
                }
                if (!shift && !controls.empty() && focused == row)
                {
                    e.Handled(controls.front().Focus(FocusState::Keyboard));
                    return;
                }
                if (!shift && current != controls.end() && current + 1 != controls.end())
                {
                    e.Handled((*(current + 1)).Focus(FocusState::Keyboard));
                    return;
                }
            }
            if (!shift)
            {
                for (auto element = focused.try_as<DependencyObject>(); element; element = Media::VisualTreeHelper::GetParent(element))
                {
                    if (element == list || element == last)
                    {
                        e.Handled(_FocusSidebarShellPaneStop() ||
                                  (agentVisible && agentToggle.Focus(FocusState::Keyboard)) ||
                                  (diagnosticsVisible && diagnostics.Focus(FocusState::Keyboard)) ||
                                  toggle.Focus(FocusState::Keyboard));
                        break;
                    }
                }
            }
        }
    }

    bool TerminalPage::_TryFocusSidebarInput(const TermControl& control)
    {
        try
        {
            return _IsVisibleControlInSubtree(control, _tabContent) && control.Focus(FocusState::Programmatic);
        }
        catch (const winrt::hresult_error& error)
        {
            LOG_HR(error.code());
            return false;
        }
    }

    void TerminalPage::_FocusSidebarTerminalFallback()
    {
        if (_TryFocusSidebarInput(_GetActiveControl()))
        {
            return;
        }
        const auto tab = _GetFocusedTabImpl();
        const auto preferred = _SourceTerminalPaneForTab(tab);
        if (preferred && _TryFocusSidebarInput(preferred->GetTerminalControl()))
        {
            return;
        }
        if (const auto root = tab ? tab->GetRootPane() : nullptr)
        {
            root->WalkTree([&](const std::shared_ptr<Pane>& pane) {
                return !pane->IsAgentPane() && pane->GetContent().try_as<TerminalApp::TerminalPaneContent>() &&
                       _TryFocusSidebarInput(pane->GetTerminalControl());
            });
        }
    }

    static KeyChord _GetEffectiveKeyBindingForAction(const ActionMap& actionMap, const ShortcutAction action)
    {
        Command selectedCommand{ nullptr };
        KeyChord selectedChord{ nullptr };
        for (const auto& command : actionMap.AllCommands())
        {
            if (!command || !command.ActionAndArgs() || command.ActionAndArgs().Action() != action)
            {
                continue;
            }
            auto chord = actionMap.GetKeyBindingForAction(command.ID());
            const auto resolved = chord ? actionMap.GetActionByKeyChord(chord) : nullptr;
            if (!resolved || resolved.ID() != command.ID())
            {
                chord = nullptr;
                for (const auto& candidate : actionMap.AllKeyBindingsForAction(command.ID()))
                {
                    const auto effective = actionMap.GetActionByKeyChord(candidate);
                    if (effective && effective.ID() == command.ID() &&
                        (!chord || KeyChordSerialization::ToString(candidate) < KeyChordSerialization::ToString(chord)))
                    {
                        chord = candidate;
                    }
                }
            }
            if (!chord)
            {
                continue;
            }
            const auto isUserCommand = command.Origin() == OriginTag::User;
            const auto selectedIsUserCommand = selectedCommand && selectedCommand.Origin() == OriginTag::User;
            if (!selectedCommand || (isUserCommand && !selectedIsUserCommand) ||
                (isUserCommand == selectedIsUserCommand && command.ID() < selectedCommand.ID()))
            {
                selectedCommand = command;
                selectedChord = chord;
            }
        }
        return selectedChord;
    }

    void TerminalPage::_SetVerticalRailVisibility(const bool visible)
    {
        if (!_isVerticalLayout)
        {
            return;
        }

        const auto sidebarFocus = _SidebarFocusedControl();
        if (!visible)
        {
            _ClearTabSearch();
        }
        _isVerticalRailVisible = visible;

        if (_tabView)
        {
            _tabView.Visibility(Visibility::Collapsed);
        }
        if (_tabStrip)
        {
            _tabStrip.Visibility(visible ? Visibility::Visible : Visibility::Collapsed);
        }

        _tabStrip.IsRailCollapsed(_isVerticalRailCollapsed);
        _ApplyTabListProjection();
        _UpdateRecentAgentSessionsVisibility();

        const bool expanded = visible && !_isVerticalRailCollapsed;
        const auto width = visible ? (_isVerticalRailCollapsed ? railCollapsedWidth : _verticalRailWidth) : 0.0;
        const auto actionMap = _settings.ActionMap();
        const auto searchChord = _GetEffectiveKeyBindingForAction(actionMap, ShortcutAction::TabSearch);
        winrt::get_self<implementation::TabStrip>(_tabStrip)->SearchKeyChordText(
            searchChord ? KeyChordSerialization::ToString(searchChord) : winrt::hstring{});
        for (const auto& [elementName, action] : {
                 std::pair{ L"AgentsOnlyFilterMenuItem", ShortcutAction::ToggleSidebarAgentsOnly },
                 std::pair{ L"RecentAgentSessionsFilterMenuItem", ShortcutAction::OpenAgentSessions } })
        {
            if (const auto item = _tabStrip.FindName(elementName).try_as<WUX::Controls::ToggleMenuFlyoutItem>())
            {
                auto chord = _GetEffectiveKeyBindingForAction(actionMap, action);
                if (!chord && action == ShortcutAction::OpenAgentSessions)
                {
                    chord = _GetEffectiveKeyBindingForAction(actionMap, ShortcutAction::ToggleSidebarRecentAgentSessions);
                }
                winrt::hstring shortcut;
                if (chord)
                {
                    const auto key = MapVirtualKeyW(chord.Vkey(), MAPVK_VK_TO_CHAR);
                    if (key != 0)
                    {
                        shortcut = _FormatOverrideShortcutText(chord.Modifiers()) + gsl::narrow_cast<wchar_t>(key);
                    }
                }
                item.KeyboardAcceleratorTextOverride(shortcut);
                Automation::AutomationProperties::SetAcceleratorKey(item, shortcut);
            }
        }
        const auto sidebarChord = _GetEffectiveKeyBindingForAction(actionMap, ShortcutAction::ToggleSidebar);
        const auto sidebarKeyChordText = sidebarChord ?
                                             KeyChordSerialization::ToString(sidebarChord) :
                                             winrt::hstring{};
        const auto tabRow = winrt::get_self<implementation::TabRowControl>(_tabRow);
        tabRow->SidebarToggleKeyChordText(sidebarKeyChordText);
        tabRow->SetVerticalRailState(visible, _isVerticalRailCollapsed, width);
        if (!expanded)
        {
            if (_newTabButton && _newTabButton.Flyout())
            {
                _newTabButton.Flyout().Hide();
            }
            _DismissTabContextMenus();
            _CancelRailSplitterDrag();

        }

        if (visible)
        {
            _SetVerticalRailColumnWidth(width);
            if (_verticalRailSplitter && expanded)
            {
                _verticalRailSplitter.IsHitTestVisible(true);
                _verticalRailSplitter.Visibility(Visibility::Visible);
            }
            else if (_verticalRailSplitter)
            {
                _verticalRailSplitter.IsHitTestVisible(false);
                _verticalRailSplitter.Visibility(Visibility::Collapsed);
            }
        }
        else
        {
            if (_verticalRailSplitter)
            {
                _verticalRailSplitter.IsHitTestVisible(false);
                _verticalRailSplitter.Visibility(Visibility::Collapsed);
            }
            _SetVerticalRailColumnWidth(0);
        }
        if (sidebarFocus && !_IsVisibleSidebarControl(sidebarFocus))
        {
            _FocusSidebarTerminalFallback();
        }
    }

    void TerminalPage::_OnVerticalRailCollapseRequested(const IInspectable&, const IInspectable&)
    {
        if (!_isVerticalLayout || !_isVerticalRailVisible)
        {
            return;
        }

        const auto collapsing = !_isVerticalRailCollapsed;
        const auto sidebarFocus = collapsing ? _SidebarFocusedControl() : nullptr;
        if (collapsing)
        {
            _ClearTabSearch();
        }
        _isVerticalRailCollapsed = collapsing;
        _SetVerticalRailVisibility(true);
        _UpdateRecentAgentSessionsVisibility();
        const auto globals = _settings.GlobalSettings();
        const auto previous = globals.SidebarCollapsed();
        if (previous != collapsing)
        {
            const auto hadValue = globals.HasSidebarCollapsed();
            globals.SidebarCollapsed(collapsing);
            if (!_settings.WriteSettingsToDisk())
            {
                if (hadValue)
                {
                    globals.SidebarCollapsed(previous);
                }
                else
                {
                    globals.ClearSidebarCollapsed();
                }

                auto warnings = winrt::single_threaded_vector<SettingsLoadWarnings>();
                warnings.Append(SettingsLoadWarnings::FailedToWriteToSettings);
                ShowLoadWarningsDialog.raise(*this, warnings.GetView());
            }
        }
        if (sidebarFocus && !_IsVisibleSidebarControl(sidebarFocus))
        {
            _FocusSidebarTerminalFallback();
        }
    }

    void TerminalPage::_ApplySidebarFilterSettings()
    {
        if (!_tabStrip)
        {
            return;
        }

        const auto previousApplying = std::exchange(_applyingSidebarFilters, true);
        const auto restoreApplying = wil::scope_exit([&]() noexcept { _applyingSidebarFilters = previousApplying; });
        const auto globals = _settings.GlobalSettings();
        const auto filters = _tabStrip.SidebarFilters();
        filters.ShowAgentsOnly(globals.SidebarShowAgentsOnly());
        filters.ShowRecentAgentSessions(globals.SidebarShowRecentAgentSessions());
        _tabFilterMode = _tabStrip.FilterMode();
    }

    void TerminalPage::_OnSidebarFilterSettingsChanged(const IInspectable& sender,
                                                       const WUX::Data::PropertyChangedEventArgs& args)
    {
        const auto agentsOnlyChanged = args.PropertyName() == L"ShowAgentsOnly";
        if (!agentsOnlyChanged && args.PropertyName() != L"ShowRecentAgentSessions")
        {
            return;
        }

        const auto globals = _settings.GlobalSettings();
        const auto filters = sender.as<TerminalApp::SidebarFiltersViewModel>();
        const auto value = agentsOnlyChanged ? filters.ShowAgentsOnly() : filters.ShowRecentAgentSessions();
        const auto previous = agentsOnlyChanged ? globals.SidebarShowAgentsOnly() : globals.SidebarShowRecentAgentSessions();
        // Restoring settings must not write them back or save a temporary search projection.
        if (value == previous)
        {
            return;
        }

        const auto hadValue = agentsOnlyChanged ? globals.HasSidebarShowAgentsOnly() : globals.HasSidebarShowRecentAgentSessions();
        if (agentsOnlyChanged)
        {
            globals.SidebarShowAgentsOnly(value);
        }
        else
        {
            globals.SidebarShowRecentAgentSessions(value);
        }

        if (_settings.WriteSettingsToDisk())
        {
            if (!_applyingSidebarFilters && _isVerticalLayout && _isVerticalRailVisible)
            {
                const auto oldAgents = agentsOnlyChanged ? previous : globals.SidebarShowAgentsOnly();
                const auto oldRecent = agentsOnlyChanged ? globals.SidebarShowRecentAgentSessions() : previous;
                TraceLoggingWrite(
                    g_hTerminalAppProvider,
                    "SidebarViewSwitched",
                    TraceLoggingString(::TerminalApp::SidebarTelemetry::View(oldAgents, oldRecent), "from_view"),
                    TraceLoggingString(::TerminalApp::SidebarTelemetry::View(filters.ShowAgentsOnly(), filters.ShowRecentAgentSessions()), "to_view"),
                    TraceLoggingString(_sidebarViewMethod, "method"),
                    TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                    TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
            }
            return;
        }

        if (agentsOnlyChanged)
        {
            if (hadValue)
            {
                globals.SidebarShowAgentsOnly(previous);
            }
            else
            {
                globals.ClearSidebarShowAgentsOnly();
            }
            filters.ShowAgentsOnly(previous);
        }
        else
        {
            if (hadValue)
            {
                globals.SidebarShowRecentAgentSessions(previous);
            }
            else
            {
                globals.ClearSidebarShowRecentAgentSessions();
            }
            filters.ShowRecentAgentSessions(previous);
        }

        auto warnings = winrt::single_threaded_vector<SettingsLoadWarnings>();
        warnings.Append(SettingsLoadWarnings::FailedToWriteToSettings);
        ShowLoadWarningsDialog.raise(*this, warnings.GetView());
    }

    void TerminalPage::_UpdateRecentAgentSessionsVisibility()
    {
        if (_AreRecentAgentSessionsVisible())
        {
            const auto initialLoad = !_historyRefreshTimer || !_historyRefreshTimer.IsEnabled();
            _UpdateSidebarHistoryCurrentSession();
            _StartSidebarHistoryRefreshTimer();
            if (initialLoad)
            {
                _RequestSidebarHistoryRefresh(true);
            }
        }
        else
        {
            ++_historyActivationSerial;
            _StopSidebarHistoryRefreshTimer();
            if (_tabStrip)
            {
                _tabStrip.HistoryLoading(false);
                _tabStrip.HistoryActivating(false);
            }
        }
    }

    void TerminalPage::_UpdateSidebarHistoryCurrentSession()
    {
        // During selection's theme sweep, drop history refresh requests without
        // marking broad sidebar updates pending (which would force a full projection).
        // Successful selection requests the final refresh after restoring the flag.
        if (!_deferSidebarHistoryCurrentSessionRefresh && !_DeferSidebarUpdates())
        {
            _UpdateSidebarHistoryCurrentSessionCore();
        }
    }

    void TerminalPage::_UpdateSidebarHistoryCurrentSessionCore()
    {
        if (!_AreRecentAgentSessionsVisible())
        {
            return;
        }

        const auto strip = winrt::get_self<implementation::TabStrip>(_tabStrip);
        const auto manager = winrt::get_self<implementation::ContentManager>(_manager);
        strip->UpdateHistoryKeepRunning(
            [&](const winrt::hstring& paneSessionId) {
                const auto paneId = _TryParsePaneSessionId(winrt::to_string(paneSessionId));
                return paneId && manager->IsPaneKeepRunning(*paneId);
            },
            [&](const winrt::hstring& paneSessionId) {
                const auto paneId = _TryParsePaneSessionId(winrt::to_string(paneSessionId));
                return paneId && manager->KeptGroupForPane(*paneId) != winrt::guid{};
            });

        TerminalApp::TabStripHistoryItem current{ nullptr };
        MUX::Controls::TabViewItem tabItem{ nullptr };
        if (const auto tab = _GetFocusedTabImpl())
        {
            tabItem = tab->TabViewItem();
            if (const auto pane = tab->GetActivePane(); pane && pane->GetTerminalControl())
            {
                const auto paneId = pane->GetSessionId();
                const auto binding = _paneAgentSessions.find(paneId);
                for (const auto& item : _tabStrip.HistoryItems())
                {
                    if (paneId == winrt::guid{} || !item.IsLive() ||
                        _TryParsePaneSessionId(winrt::to_string(item.PaneSessionId())) != paneId)
                    {
                        continue;
                    }
                    if (binding != _paneAgentSessions.end() &&
                        (item.SessionId() != binding->second.sessionId ||
                         (!binding->second.agent.empty() && item.AgentId() != binding->second.agent)))
                    {
                        continue;
                    }
                    current = item;
                    break;
                }
            }
        }
        strip->SetCurrentHistoryItem(current, tabItem);
    }

    void TerminalPage::_StartSidebarHistoryRefreshTimer()
    {
        if (!_AreRecentAgentSessionsVisible())
        {
            _StopSidebarHistoryRefreshTimer();
            return;
        }
        if (!_historyRefreshTimer)
        {
            _historyRefreshTimer = Windows::UI::Xaml::DispatcherTimer{};
            _historyRefreshTimer.Interval(sidebarHistoryRefreshInterval);
            _historyRefreshTimer.Tick([weakThis{ get_weak() }](auto&&, auto&&) {
                if (const auto page = weakThis.get(); page && page->_AreRecentAgentSessionsVisible())
                {
                    page->_RequestSidebarHistoryRefresh(false);
                }
            });
        }
        _historyRefreshTimer.Start();
    }

    void TerminalPage::_StopSidebarHistoryRefreshTimer()
    {
        if (_historyRefreshTimer)
        {
            _historyRefreshTimer.Stop();
        }
        ++_historyRequestGeneration;
        _historyRefreshPending = false;
        _ResetSidebarHistoryMasterRecovery();
        if (_historyRefreshCancellation)
        {
            _historyRefreshCancellation->store(true, std::memory_order_relaxed);
        }
    }

    void TerminalPage::_ResetSidebarHistoryMasterRecovery()
    {
        if (_historyMasterRecoveryTimer)
        {
            _historyMasterRecoveryTimer.Stop();
        }
        _historyMasterUnavailableSince.reset();
    }

    bool TerminalPage::_ExpireSidebarHistoryMasterRecovery(const std::chrono::steady_clock::time_point now)
    {
        if (!_historyMasterUnavailableSince || !_AreRecentAgentSessionsVisible())
        {
            return false;
        }
        const auto remaining = *_historyMasterUnavailableSince + sidebarHistoryMasterRecoveryTimeout - now;
        if (remaining > std::chrono::steady_clock::duration::zero())
        {
            if (_historyMasterRecoveryTimer && _historyMasterRecoveryTimer.IsEnabled())
            {
                _historyMasterRecoveryTimer.Interval(std::chrono::ceil<Windows::Foundation::TimeSpan>(remaining));
            }
            return false;
        }
        if (_historyMasterRecoveryTimer)
        {
            if (!_historyMasterRecoveryTimer.IsEnabled())
            {
                return true;
            }
            _historyMasterRecoveryTimer.Stop();
        }
        // Expire the UI without releasing ownership of a capture that is still running.
        winrt::get_self<implementation::TabStrip>(_tabStrip)->HistoryRefreshError(RS_(L"VerticalTabsHistoryLoadError"));
        _tabStrip.HistoryLoading(false);
        if (_historyRefreshTimer)
        {
            _historyRefreshTimer.Interval(sidebarHistoryRefreshInterval);
        }
        return true;
    }

    void TerminalPage::_CloseSidebarHistory(const bool restoreFocus)
    {
        if (!_tabStrip || !_tabStrip.HistoryActive())
        {
            return;
        }

        _tabStrip.HistoryActive(false);
        if (restoreFocus && _tabSearchQuery.empty())
        {
            _FocusSidebarTerminalFallback();
        }
    }

    void TerminalPage::_RequestSidebarHistoryRefresh(const bool initialLoad)
    {
        if (!_AreRecentAgentSessionsVisible())
        {
            return;
        }
        if (_tabStrip.HistoryActivating())
        {
            _historyRefreshPending = true;
            return;
        }
        if (initialLoad)
        {
            _ResetSidebarHistoryMasterRecovery();
            _historyRetryDelay = std::chrono::seconds{ 0 };
            _historyNextRefresh = {};
            _tabStrip.HistoryError(L"");
            winrt::get_self<implementation::TabStrip>(_tabStrip)->HistoryRefreshError(L"");
            _tabStrip.HistoryLoading(true);
        }
        else
        {
            _ExpireSidebarHistoryMasterRecovery(std::chrono::steady_clock::now());
        }
        if (_historyRefreshInFlight)
        {
            _historyRefreshPending = true;
            return;
        }
        if (std::chrono::steady_clock::now() < _historyNextRefresh)
        {
            return;
        }

        _historyRefreshInFlight = true;
        _historyRefreshPending = false;
        ++_historyRequestGeneration;
        _historyRefreshCancellation = std::make_shared<std::atomic<bool>>(false);
        if (!_agentSnapshotRefreshInFlight)
        {
            _RequestAgentSnapshotRefresh();
        }
    }

    winrt::hstring TerminalPage::_SidebarHistoryStatusText(const std::string_view status)
    {
        if (status == "Complete")
        {
            return RS_(L"VerticalTabsHistoryStatusComplete");
        }
        if (status == "Idle")
        {
            return RS_(L"VerticalTabsHistoryStatusIdle");
        }
        if (status == "InUse")
        {
            return RS_(L"VerticalTabsHistoryStatusInUse");
        }
        if (status == "Working")
        {
            return RS_(L"VerticalTabsHistoryStatusWorking");
        }
        if (status == "Attention")
        {
            return RS_(L"VerticalTabsHistoryStatusAttention");
        }
        if (status == "Error")
        {
            return RS_(L"VerticalTabsHistoryStatusError");
        }
        if (status == "Ended" || status == "Historical")
        {
            return RS_(L"VerticalTabsHistoryStatusHistorical");
        }
        return RS_(L"VerticalTabsHistoryStatusUnknown");
    }

    static winrt::hstring _SidebarHistoryLanguageTag()
    {
        try
        {
            const auto context = winrt::Windows::ApplicationModel::Resources::Core::ResourceContext::GetForViewIndependentUse();
            const auto languages = context.Languages();
            if (languages.Size() > 0)
            {
                return languages.GetAt(0);
            }
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
        }

        return {};
    }

    winrt::hstring TerminalPage::_FormatLocalizedPercentValue(const uint32_t progressValue,
                                                              const std::wstring_view languageTag)
    {
        try
        {
            using namespace winrt::Windows::Globalization::NumberFormatting;

            const auto effectiveLanguage = languageTag.empty() ? _SidebarHistoryLanguageTag() :
                                                                 winrt::hstring{ languageTag };
            const auto formatter = effectiveLanguage.empty() ?
                                       PercentFormatter{} :
                                       PercentFormatter(winrt::single_threaded_vector<winrt::hstring>({ effectiveLanguage }), L"ZZ");
            return formatter.FormatDouble(static_cast<double>(progressValue) / 100.0);
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
        }

        return winrt::hstring{ fmt::format(FMT_COMPILE(L"{}%"), progressValue) };
    }

    winrt::hstring TerminalPage::_SidebarHistoryAgeText(const std::optional<uint64_t> lastActivityAtMs, const uint64_t nowMs, const std::wstring_view languageTag)
    {
        if (!lastActivityAtMs || *lastActivityAtMs == 0)
        {
            return RS_(L"VerticalTabsHistoryAgeUnknown");
        }

        constexpr auto endOfSupportedDates = std::chrono::sys_days{ std::chrono::year{ 9999 } / 12 / 31 } + std::chrono::days{ 1 };
        constexpr auto endOfSupportedMs = static_cast<uint64_t>(std::chrono::duration_cast<std::chrono::milliseconds>(endOfSupportedDates.time_since_epoch()).count());
        if (*lastActivityAtMs >= endOfSupportedMs || nowMs >= endOfSupportedMs)
        {
            LOG_HR(E_INVALIDARG);
            return RS_(L"VerticalTabsHistoryAgeUnknown");
        }

        // A future timestamp can result from clock skew; never let it underflow.
        const auto seconds = nowMs > *lastActivityAtMs ? (nowMs - *lastActivityAtMs) / 1000 : 0;
        if (seconds < 60)
        {
            return RS_(L"VerticalTabsHistoryAgeJustNow");
        }
        try
        {
            const auto effectiveLanguage = languageTag.empty() ? _SidebarHistoryLanguageTag() : winrt::hstring{ languageTag };
            auto unit = UDAT_REL_UNIT_MINUTE;
            auto count = static_cast<double>(seconds / 60);
            if (seconds >= 3600)
            {
                unit = UDAT_REL_UNIT_HOUR;
                count = static_cast<double>(seconds / 3600);
            }
            if (seconds >= 86400)
            {
                unit = UDAT_REL_UNIT_DAY;
                count = static_cast<double>(seconds / 86400);
            }
            UErrorCode status = U_ZERO_ERROR;
            const auto tag = winrt::to_string(effectiveLanguage);
            std::string locale(ULOC_FULLNAME_CAPACITY, '\0');
            if (!tag.empty())
            {
                int32_t parsedLength = 0;
                auto length = uloc_forLanguageTag(tag.c_str(), locale.data(), static_cast<int32_t>(locale.size()), &parsedLength, &status);
                if (status == U_BUFFER_OVERFLOW_ERROR)
                {
                    status = U_ZERO_ERROR;
                    locale.resize(static_cast<size_t>(length) + 1);
                    length = uloc_forLanguageTag(tag.c_str(), locale.data(), static_cast<int32_t>(locale.size()), &parsedLength, &status);
                }
                THROW_HR_IF_MSG(E_INVALIDARG, U_FAILURE(status) || parsedLength != static_cast<int32_t>(tag.size()), "Invalid ICU language tag: %hs", u_errorName(status));
                locale.resize(length);
            }
            if (seconds >= 7 * 86400)
            {
                using DateFormatter = wistd::unique_ptr<UDateFormat, wil::function_deleter<decltype(&udat_close), &udat_close>>;
                const UChar utc[]{ u'U', u'T', u'C' };
                DateFormatter formatter{ udat_open(UDAT_NONE, UDAT_LONG, tag.empty() ? nullptr : locale.c_str(), utc, ARRAYSIZE(utc), nullptr, 0, &status) };
                THROW_HR_IF_MSG(E_FAIL, U_FAILURE(status) != 0, "ICU calendar date formatter: %hs", u_errorName(status));
                std::vector<UChar> buffer(128);
                auto length = udat_format(formatter.get(), static_cast<UDate>(*lastActivityAtMs), buffer.data(), static_cast<int32_t>(buffer.size()), nullptr, &status);
                if (status == U_BUFFER_OVERFLOW_ERROR)
                {
                    status = U_ZERO_ERROR;
                    buffer.resize(static_cast<size_t>(length) + 1);
                    length = udat_format(formatter.get(), static_cast<UDate>(*lastActivityAtMs), buffer.data(), static_cast<int32_t>(buffer.size()), nullptr, &status);
                }
                THROW_HR_IF_MSG(E_FAIL, U_FAILURE(status) != 0, "ICU calendar date: %hs", u_errorName(status));
                return winrt::hstring{ std::wstring{ buffer.data(), buffer.data() + length } };
            }

            using Formatter = wistd::unique_ptr<URelativeDateTimeFormatter, wil::function_deleter<decltype(&ureldatefmt_close), &ureldatefmt_close>>;
            Formatter formatter{ ureldatefmt_open(tag.empty() ? nullptr : locale.c_str(), nullptr, UDAT_STYLE_LONG, UDISPCTX_CAPITALIZATION_NONE, &status) };
            THROW_HR_IF_MSG(E_FAIL, U_FAILURE(status) != 0, "ICU relative formatter: %hs", u_errorName(status));
            std::vector<UChar> buffer(128);
            auto length = ureldatefmt_formatNumeric(formatter.get(), -count, unit, buffer.data(), static_cast<int32_t>(buffer.size()), &status);
            if (status == U_BUFFER_OVERFLOW_ERROR)
            {
                status = U_ZERO_ERROR;
                buffer.resize(static_cast<size_t>(length) + 1);
                length = ureldatefmt_formatNumeric(formatter.get(), -count, unit, buffer.data(), static_cast<int32_t>(buffer.size()), &status);
            }
            THROW_HR_IF_MSG(E_FAIL, U_FAILURE(status) != 0, "ICU relative time: %hs", u_errorName(status));
            return winrt::hstring{ std::wstring{ buffer.data(), buffer.data() + length } };
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
        }
        return RS_(L"VerticalTabsHistoryAgeUnknown");
    }

    TerminalPage::_SidebarHistorySnapshot TerminalPage::_ParseSidebarHistorySnapshot(const std::string& output, const uint64_t currentWindowId)
    {
        _SidebarHistorySnapshot snapshot;
        snapshot.state = _SidebarHistorySnapshot::State::InvalidResponse;
        Json::Value response;
        Json::CharReaderBuilder builder;
        builder["failIfExtra"] = true;
        std::istringstream json{ output };
        std::string errors;
        if (!Json::parseFromStream(builder, json, &response, &errors) ||
            !response.isObject() || !response["sessions"].isArray() ||
            !response["history_status"].isString() ||
            (!response["history_error_kind"].isNull() && !response["history_error_kind"].isString()))
        {
            _agentPaneLog("invalid sidebar history snapshot: " + errors);
            return snapshot;
        }
        const auto historyStatus = response["history_status"].asString();
        if (historyStatus == "loading")
        {
            snapshot.state = _SidebarHistorySnapshot::State::Loading;
        }
        else if (historyStatus == "ready")
        {
            snapshot.state = _SidebarHistorySnapshot::State::Ready;
        }
        else if (historyStatus == "error")
        {
            snapshot.state = response["history_error_kind"].asString() == "timeout" ?
                                 _SidebarHistorySnapshot::State::Timeout :
                                 _SidebarHistorySnapshot::State::Error;
        }
        else
        {
            _agentPaneLog("invalid sidebar history loading status");
            return snapshot;
        }

        const auto nowMs = static_cast<uint64_t>(std::chrono::duration_cast<std::chrono::milliseconds>(
                                                     std::chrono::system_clock::now().time_since_epoch())
                                                     .count());
        for (const auto& row : response["sessions"])
        {
            const auto stringFields = { "session_id", "provider_id", "title", "cwd", "pane_session_id", "session_universe", "status", "origin" };
            if (!row.isObject() ||
                std::ranges::any_of(stringFields, [&](const auto key) {
                    return !row[key].isNull() && !row[key].isString();
                }))
            {
                _agentPaneLog("invalid sidebar history session row");
                snapshot.state = _SidebarHistorySnapshot::State::InvalidResponse;
                snapshot.items.clear();
                return snapshot;
            }

            const auto& cliSource = row["cli_source"];
            const auto& location = row["location"];
            const auto validCliSource = cliSource.isNull() || cliSource.isString() ||
                                        (cliSource.isObject() && cliSource.size() == 1 && cliSource["Unknown"].isString());
            const auto validLocation = location.isNull() ||
                                       (location.isString() && (location.asString() == "Host" || location.asString() == "Unknown")) ||
                                       (location.isObject() && location.size() == 1 &&
                                        location["Wsl"].isObject() && location["Wsl"]["distro"].isString());
            if (!validCliSource || !validLocation)
            {
                _agentPaneLog("invalid sidebar history session metadata");
                snapshot.state = _SidebarHistorySnapshot::State::InvalidResponse;
                snapshot.items.clear();
                return snapshot;
            }

            const auto sessionId = row.get("session_id", "").asString();
            if (row.get("origin", "").asString() == "AgentPane")
            {
                continue;
            }
            auto providerId = row.get("provider_id", "").asString();
            if (providerId.empty() && row["cli_source"].isString())
            {
                providerId = row["cli_source"].asString();
                std::ranges::transform(providerId, providerId.begin(), [](const unsigned char ch) {
                    return static_cast<char>(std::tolower(ch));
                });
            }
            if (sessionId.empty() || providerId.empty())
            {
                continue;
            }

            std::string agentSource;
            std::string wslDistro;
            if (location.isString() && location.asString() == "Host")
            {
                agentSource = "host";
            }
            else if (location.isObject() &&
                     location["Wsl"].isObject() &&
                     location["Wsl"]["distro"].isString())
            {
                agentSource = "wsl";
                wslDistro = location["Wsl"]["distro"].asString();
                if (wslDistro.empty())
                {
                    continue;
                }
            }
            else
            {
                continue;
            }

            const auto status = row["status"].isString() ? row["status"].asString() : std::string{};
            const auto isLive = status == "Idle" ||
                                status == "Working" ||
                                status == "Attention" ||
                                status == "Error";
            const auto isHistorical = status == "Ended" ||
                                      status == "Historical";
            const auto origin = row["origin"].isString() ? row["origin"].asString() : std::string{};
            const auto isAgentPane = origin == "AgentPane";
            const auto providerDisplayName = [&]() -> std::string {
                if (providerId == "copilot")
                {
                    return "Copilot";
                }
                if (providerId == "claude")
                {
                    return "Claude";
                }
                if (providerId == "codex")
                {
                    return "Codex";
                }
                if (providerId == "gemini")
                {
                    return "Gemini";
                }
                if (providerId == "opencode")
                {
                    return "OpenCode";
                }
                return providerId;
            }();

            auto title = row.get("title", "").asString();
            if (const auto lineBreak = title.find_first_of("\r\n"); lineBreak != std::string::npos)
            {
                title.resize(lineBreak);
            }
            const auto cwd = row.get("cwd", "").asString();
            if (title.empty() && isLive && isAgentPane)
            {
                title = winrt::to_string(winrt::hstring{
                    RS_fmt(L"VerticalTabsHistoryLiveAgentTitleFormat", winrt::to_hstring(providerDisplayName)) });
            }
            else if (title.empty() && !cwd.empty())
            {
                title = winrt::to_string(winrt::hstring{
                    std::filesystem::path{ winrt::to_hstring(cwd).c_str() }.filename().native() });
            }
            if (title.empty())
            {
                title = providerId + " session " + sessionId.substr(0, (std::min)(sessionId.size(), size_t{ 8 }));
            }

            auto item = winrt::make<TerminalApp::implementation::TabStripHistoryItem>();
            item.SessionId(winrt::to_hstring(sessionId));
            item.Title(winrt::to_hstring(title));
            const auto& lastActivity = row["last_activity_at_ms"];
            const auto lastActivityAtMs = lastActivity.isUInt64() ? std::optional<uint64_t>{ lastActivity.asUInt64() } : std::nullopt;
            item.Subtitle(_SidebarHistoryAgeText(lastActivityAtMs, nowMs));
            auto statusText = _SidebarHistoryStatusText(status);
            const auto& ownerWindow = row["owner_window_id"];
            const auto& backgroundTab = row["background_tab"];
            const auto background = isLive && backgroundTab.isBool() && backgroundTab.asBool();
            const auto otherWindow = isLive && backgroundTab.isBool() && !backgroundTab.asBool() &&
                currentWindowId != 0 && ownerWindow.isUInt64() &&
                ownerWindow.asUInt64() != 0 && ownerWindow.asUInt64() != currentWindowId;
            item.Cwd(winrt::to_hstring(cwd));
            item.PaneSessionId(winrt::to_hstring(row.get("pane_session_id", "").asString()));
            item.AgentId(winrt::to_hstring(providerId));
            item.ProviderDisplayName(winrt::to_hstring(providerDisplayName));
            item.AgentSource(winrt::to_hstring(agentSource));
            item.WslDistro(winrt::to_hstring(wslDistro));
            item.SessionUniverse(winrt::to_hstring(row.get("session_universe", "").asString()));
            item.Status(winrt::to_hstring(status));
            item.IsLive(isLive || status == "InUse");
            item.IsHistorical(isHistorical);
            item.IsAgentPane(isAgentPane);
            const auto nativeItem = winrt::get_self<TerminalApp::implementation::TabStripHistoryItem>(item);
            nativeItem->LastActivityAtMs(lastActivityAtMs);
            nativeItem->BackgroundTab(background);
            nativeItem->OtherWindow(otherWindow);
            if constexpr (Feature_ProgramStatusProtocol::IsEnabled())
            {
                const auto& pane = row["pane_status"];
                if (isLive && pane.isObject() && pane["provider_id"] == providerId &&
                    pane["location"] == location &&
                    pane["session_universe"] == row["session_universe"] &&
                    (pane["agent_session_id"].isNull() || pane["agent_session_id"] == sessionId) &&
                    pane["pane_id"].isString() &&
                    _TryParsePaneSessionId(pane["pane_id"].asString()) == _TryParsePaneSessionId(row.get("pane_session_id", "").asString()) &&
                    _TryParsePaneSessionId(pane["pane_id"].asString()).has_value())
                {
                    nativeItem->ProgramStatus(_ParseHistoryProgramStatus(pane));
                }
            }
            nativeItem->UpdateStatusText(statusText);
            snapshot.items.emplace_back(std::move(item));
        }
        return snapshot;
    }

    std::wstring TerminalPage::_BuildSessionsListArguments(const std::wstring_view masterPipe)
    {
        std::wstring arguments{ L"sessions list --json --include-status" };
        arguments.append(L" --master \"");
        arguments.append(masterPipe);
        arguments.push_back(L'"');
        return arguments;
    }

    TerminalPage::_SidebarHistorySnapshot TerminalPage::_ParseSidebarHistoryFailure(const std::string& output)
    {
        _SidebarHistorySnapshot snapshot;
        Json::Value response;
        Json::CharReaderBuilder builder;
        builder["failIfExtra"] = true;
        std::istringstream json{ output };
        std::string errors;
        if (Json::parseFromStream(builder, json, &response, &errors) &&
            response.isObject() && response["error"].isObject() &&
            response["error"]["kind"].isString() &&
            response["error"]["kind"].asString() == "master_unavailable")
        {
            snapshot.state = _SidebarHistorySnapshot::State::MasterUnavailable;
        }
        return snapshot;
    }

    Profile TerminalPage::_FindNativeAgentProfile(const winrt::hstring& providerId,
                                                  const winrt::hstring& sessionId,
                                                  const std::optional<winrt::guid> requestedGuid)
    {
        namespace Profiles = ::Microsoft::Terminal::AgentProfiles;
        namespace Registry = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
        if (requestedGuid)
        {
            const auto profile = _settings.FindProfile(*requestedGuid);
            return profile && Registry::AgentIdEquals(profile.AgentProfileId(), providerId) ? profile : nullptr;
        }
        if (!sessionId.empty())
        {
            for (const auto& [paneId, binding] : _paneAgentSessions)
            {
                if (binding.sessionId != sessionId || !Registry::AgentIdEquals(binding.agent, providerId) ||
                    (!binding.backend.empty() && !std::wstring_view{ binding.backend }.starts_with(L"host:")))
                {
                    continue;
                }
                for (const auto& tab : _RuntimeTabs())
                {
                    const auto tabImpl = _GetTabImpl(tab);
                    const auto root = tabImpl ? tabImpl->GetRootPane() : nullptr;
                    if (const auto pane = root ? root->FindPaneBySessionId(paneId) : nullptr)
                    {
                        const auto candidate = pane->GetProfile();
                        if (candidate && Registry::AgentIdEquals(candidate.AgentProfileId(), providerId))
                        {
                            if (const auto profile = _settings.FindProfile(candidate.Guid()))
                            {
                                return profile;
                            }
                        }
                    }
                }
            }
        }
        return Profiles::FindOriginal(_settings.AllProfiles(), providerId);
    }

    winrt::hstring TerminalPage::_ResolveSidebarHistoryIconPath(const TerminalApp::TabStripHistoryItem& item)
    {
        if (const auto profile = _FindNativeAgentProfile(item.AgentId(), item.AgentSource() == L"host" ? item.SessionId() : winrt::hstring{}))
        {
            return profile.Icon().Resolved();
        }
        return L"ms-appx:///AgentIcons/generic.svg";
    }

    void TerminalPage::_CompleteSidebarHistoryRefresh(const uint64_t generation, _SidebarHistorySnapshot snapshot)
    {
        _historyRefreshInFlight = false;
        _historyRefreshCancellation.reset();
        if (_historyRequestGeneration != generation || !_AreRecentAgentSessionsVisible() || _tabStrip.HistoryActivating())
        {
            if (_historyRefreshPending && _AreRecentAgentSessionsVisible() && !_tabStrip.HistoryActivating())
            {
                _historyRefreshPending = false;
                _RequestSidebarHistoryRefresh(_tabStrip.HistoryLoading());
            }
            return;
        }

        using State = _SidebarHistorySnapshot::State;
        const auto strip = winrt::get_self<implementation::TabStrip>(_tabStrip);
        if (snapshot.state != State::Ready)
        {
            strip->InvalidateHistorySnapshotReadiness();
        }
        if (snapshot.state == State::Cancelled)
        {
            _ResetSidebarHistoryMasterRecovery();
            return;
        }
        const auto now = std::chrono::steady_clock::now();
        if (snapshot.state == State::MasterUnavailable)
        {
            if (!_historyMasterUnavailableSince)
            {
                _historyMasterUnavailableSince = now;
                if (!_historyMasterRecoveryTimer)
                {
                    _historyMasterRecoveryTimer = Windows::UI::Xaml::DispatcherTimer{};
                    _historyMasterRecoveryTimer.Tick([weakThis{ get_weak() }](auto&&, auto&&) {
                        if (const auto page = weakThis.get())
                        {
                            page->_ExpireSidebarHistoryMasterRecovery(std::chrono::steady_clock::now());
                        }
                    });
                }
                _historyMasterRecoveryTimer.Interval(std::chrono::ceil<Windows::Foundation::TimeSpan>(
                    *_historyMasterUnavailableSince + sidebarHistoryMasterRecoveryTimeout - std::chrono::steady_clock::now()));
                _historyMasterRecoveryTimer.Start();
            }
            if (now - *_historyMasterUnavailableSince >= sidebarHistoryMasterRecoveryTimeout)
            {
                _historyMasterRecoveryTimer.Stop();
                snapshot.state = State::Error;
                _agentPaneLog("sidebar history master recovery timed out");
            }
        }
        else
        {
            _ResetSidebarHistoryMasterRecovery();
        }
        if (_historyRefreshTimer)
        {
            _historyRefreshTimer.Interval(snapshot.state == State::MasterUnavailable || snapshot.state == State::Loading ?
                                              sidebarHistoryFastRefreshInterval :
                                              sidebarHistoryRefreshInterval);
        }
        if (snapshot.state == State::Timeout)
        {
            _agentPaneLog("sidebar history refresh timed out; retaining the current snapshot");
        }
        if (snapshot.state == State::Ready ||
            (snapshot.state != State::InvalidResponse && !snapshot.items.empty()))
        {
            for (const auto& item : snapshot.items)
            {
                winrt::get_self<TabStripHistoryItem>(item)->SyncIcon(_ResolveSidebarHistoryIconPath(item));
            }
            strip->CommitHistorySnapshot(std::move(snapshot.items), snapshot.state == State::Ready);
        }
        if (snapshot.state == State::Error)
        {
            strip->HistoryRefreshError(RS_(L"VerticalTabsHistoryLoadError"));
        }
        else if (snapshot.state == State::InvalidResponse)
        {
            strip->HistoryRefreshError(RS_(L"VerticalTabsHistoryInvalidResponse"));
        }
        else
        {
            strip->HistoryRefreshError(L"");
        }
        if (snapshot.state == State::MasterUnavailable)
        {
            _agentPaneLog("sidebar history master temporarily unavailable; retrying");
            _historyRetryDelay = sidebarHistoryFastRefreshInterval;
            _historyNextRefresh = now + _historyRetryDelay;
            _historyRefreshPending = false;
        }
        else if (snapshot.state == State::Error || snapshot.state == State::InvalidResponse || snapshot.state == State::Timeout)
        {
            _historyRetryDelay = (std::min)((std::max)(_historyRetryDelay * 2, std::chrono::seconds{ 5 }), std::chrono::seconds{ 60 });
            _historyNextRefresh = std::chrono::steady_clock::now() + _historyRetryDelay;
            _historyRefreshPending = false;
        }
        else if (snapshot.state == State::Ready || snapshot.state == State::Loading)
        {
            _historyRetryDelay = std::chrono::seconds{ 0 };
            _historyNextRefresh = {};
        }
        _tabStrip.HistoryLoading(snapshot.state == State::Loading || snapshot.state == State::Timeout || snapshot.state == State::MasterUnavailable);
        strip->TryCompleteAgentFilterTelemetry();
        if (_historyRefreshPending)
        {
            _historyRefreshPending = false;
            _RequestSidebarHistoryRefresh(false);
        }
    }

    TerminalPage::_SidebarHistoryActivationRequest TerminalPage::_PrepareSidebarHistoryActivation(TerminalApp::TabStripHistoryItem const& item, const std::wstring_view masterPipe)
    {
        const auto windowId = _WindowProperties.WindowId();
        const auto quote = [](std::wstring_view value) {
            std::wstring quoted{ L"\"" };
            size_t slashes = 0;
            for (const auto ch : value)
            {
                if (ch == L'\\')
                {
                    ++slashes;
                    continue;
                }
                if (ch == L'"')
                {
                    quoted.append(slashes * 2 + 1, L'\\');
                    quoted.push_back(L'"');
                    slashes = 0;
                    continue;
                }
                quoted.append(slashes, L'\\');
                slashes = 0;
                quoted.push_back(ch);
            }
            quoted.append(slashes * 2, L'\\');
            quoted.push_back(L'"');
            return quoted;
        };

        std::wstring args{
            L"sessions activate --json --master " + quote(masterPipe) +
            L" --session-id " + quote(item.SessionId()) +
            L" --provider " + quote(item.AgentId()) +
            L" --location " + quote(item.AgentSource()) +
            L" --window-id " + std::to_wstring(windowId)
        };
        if (!item.WslDistro().empty())
        {
            args.append(L" --wsl-distro ").append(quote(item.WslDistro()));
        }
        if (!item.SessionUniverse().empty())
        {
            args.append(L" --universe ").append(quote(item.SessionUniverse()));
        }

        if (const auto pending = _historyUnresolvedActivations.find(args); pending != _historyUnresolvedActivations.end())
        {
            const auto age = _historyActivationAges.find(pending->second);
            return { std::move(args), pending->second, true, age == _historyActivationAges.end() ? -1 : age->second };
        }
        winrt::guid activationGuid{};
        THROW_IF_FAILED(CoCreateGuid(reinterpret_cast<GUID*>(&activationGuid)));
        const auto activationId = winrt::to_hstring(activationGuid);
        _historyUnresolvedActivations.emplace(args, activationId);
        const auto nowMs = static_cast<uint64_t>(std::chrono::duration_cast<std::chrono::milliseconds>(
                                                     std::chrono::system_clock::now().time_since_epoch())
                                                     .count());
        const auto ageDays = ::TerminalApp::SidebarTelemetry::AgeDays(
            winrt::get_self<TabStripHistoryItem>(item)->LastActivityAtMs(), nowMs);
        if (_historyActivationAges.size() >= 512)
        {
            _historyActivationAges.clear();
        }
        _historyActivationAges.emplace(activationId, ageDays);
        return { std::move(args), activationId, false, ageDays };
    }

    TerminalPage::_SidebarHistoryActivationResult TerminalPage::_ParseSidebarHistoryActivation(const std::string& output, const winrt::hstring& activationId)
    {
        Json::Value response;
        Json::CharReaderBuilder builder;
        std::istringstream json{ output };
        std::string errors;
        if (!Json::parseFromStream(builder, json, &response, &errors) || !response.isObject() ||
            !response["activation_id"].isString() || response["activation_id"].asString() != winrt::to_string(activationId) ||
            !response["accepted"].isBool() || !response["action"].isString() ||
            (response.isMember("launched") && !response["launched"].isBool()) ||
            (response.isMember("state") && !response["state"].isString()) ||
            (!response["detail"].isNull() && !response["detail"].isString()))
        {
            _agentPaneLog("invalid sidebar activation receipt: " + errors);
            return {};
        }

        using State = _SidebarHistoryActivationResult::State;
        const auto state = response.get("state", "complete").asString();
        if (state == "complete")
        {
            const auto accepted = response["accepted"].asBool();
            const auto action = response["action"].asString();
            const auto launched = response.get("launched", accepted && action == "resume_cli").asBool();
            return { State::Complete, accepted, winrt::to_hstring(response.get("detail", "").asString()), action, launched };
        }
        if (state == "pending" && !response["accepted"].asBool())
        {
            return { State::Pending, false, {} };
        }
        _agentPaneLog("sidebar activation outcome unavailable: " + state);
        if (state == "unknown" && !response["accepted"].asBool())
        {
            return { State::Unknown, false, winrt::to_hstring(response.get("detail", "").asString()) };
        }
        return {};
    }

    void TerminalPage::_ReconcileSidebarHistoryActivation(const _SidebarHistoryActivationRequest& request, const _SidebarHistoryActivationResult& result)
    {
        if (result.state == _SidebarHistoryActivationResult::State::Complete)
        {
            const auto pending = _historyUnresolvedActivations.find(request.arguments);
            if (pending != _historyUnresolvedActivations.end() && pending->second == request.id)
            {
                _historyUnresolvedActivations.erase(pending);
                if (result.launched && result.action == "resume_cli")
                {
                    _LogSidebarSessionResumed(request.ageDays, "cli", "launched");
                }
                if (!result.accepted || result.action != "resume_agent_pane")
                {
                    _historyActivationAges.erase(request.id);
                }
            }
        }
    }

    void TerminalPage::_LogSidebarSessionResumed(const int64_t ageDays, const char* route, const char* outcome) const
    {
        TraceLoggingWrite(
            g_hTerminalAppProvider,
            "SidebarSessionResumed",
            TraceLoggingInt64(ageDays, "age_days"),
            TraceLoggingString(route, "Route"),
            TraceLoggingString(outcome, "Outcome"),
            TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
            TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
    }

    safe_void_coroutine TerminalPage::_ActivateSidebarHistoryItem(TerminalApp::TabStripHistoryItem item)
    {
        if (!item || !_AreRecentAgentSessionsVisible() || _tabStrip.HistoryActivating())
        {
            co_return;
        }

        const auto weakThis = get_weak();
        const auto dispatcher = Dispatcher();
        const auto request = _PrepareSidebarHistoryActivation(item, SharedWta::Instance().MasterPipeName());
        auto args = request.arguments;
        args.append(L" --activation-id \"").append(request.id.c_str()).append(L"\"");
        if (request.statusOnly)
        {
            args.append(L" --status-only");
        }
        const auto activationSerial = ++_historyActivationSerial;
        _StopSidebarHistoryRefreshTimer();
        _tabStrip.HistoryActivating(true);
        _tabStrip.HistoryError(L"");

        co_await winrt::resume_background();
        namespace Wta = ::Microsoft::Terminal::WtaProcess;
        const auto wtaPath = Wta::ResolveWtaExePath();
        const auto capture = [&](const DWORD timeout) {
            const auto result = Wta::RunWtaCapture(wtaPath, args, timeout, nullptr, false);
            if (result.completed && result.exitCode == 0)
            {
                return _ParseSidebarHistoryActivation(result.output, request.id);
            }
            _agentPaneLog("sidebar activation response unavailable completed=" + std::to_string(result.completed) +
                          " exit=" + std::to_string(result.exitCode));
            return _SidebarHistoryActivationResult{};
        };
        auto result = capture(request.statusOnly ? 5'000 : 15'000);
        if (!request.statusOnly && result.state != _SidebarHistoryActivationResult::State::Complete)
        {
            // A timeout may follow a successful mutation. Never redispatch it.
            args.append(L" --status-only");
            result = capture(5'000);
        }

        co_await wil::resume_foreground(dispatcher);
        if (const auto page = weakThis.get())
        {
            // Closing/reopening invalidates the UI callback, not the operation ID.
            page->_ReconcileSidebarHistoryActivation(request, result);
            if (page->_CompleteSidebarHistoryActivation(activationSerial, result.accepted, result.detail))
            {
                page->_StartSidebarHistoryRefreshTimer();
                page->_RequestSidebarHistoryRefresh(false);
            }
        }
    }

    bool TerminalPage::_CompleteSidebarHistoryActivation(const uint64_t activationSerial, const bool accepted, const winrt::hstring& detail)
    {
        if (!accepted)
        {
            _agentPaneLog("sidebar activation not accepted serial=" + std::to_string(activationSerial) +
                          " detail=" + (detail.empty() ? std::string{ "unavailable" } : winrt::to_string(detail)));
        }
        if (_historyActivationSerial != activationSerial || !_AreRecentAgentSessionsVisible())
        {
            return false;
        }
        _tabStrip.HistoryActivating(false);
        _tabStrip.HistoryError(L"");
        return true;
    }

    void TerminalPage::_ClearTabSearch()
    {
        if (!_tabSearchActive && _tabSearchQuery.empty())
        {
            return;
        }

        if (_tabStrip)
        {
            _tabStrip.SearchActive(false);
            _tabStrip.SearchQuery(L"");
        }
        _tabSearchActive = false;
        _tabSearchQuery.clear();
    }

    void TerminalPage::_CancelRailSplitterDrag()
    {
        const auto pointer = std::exchange(_railSplitterPointer, nullptr);
        if (pointer && _verticalRailSplitter)
        {
            _verticalRailSplitter.ReleasePointerCapture(pointer);
        }
        _RestoreRailSplitterCursor();
    }

    void TerminalPage::_SetRailSplitterCursor()
    {
        const auto cw = CoreWindow::GetForCurrentThread();
        if (!cw)
        {
            return;
        }
        if (!_railSplitterCursorSaved)
        {
            _railSplitterPriorCursor = cw.PointerCursor();
            _railSplitterCursorSaved = true;
        }
        cw.PointerCursor(CoreCursor{ CoreCursorType::SizeWestEast, 0 });
    }

    void TerminalPage::_RestoreRailSplitterCursor()
    {
        if (!_railSplitterCursorSaved)
        {
            return;
        }
        if (const auto cw = CoreWindow::GetForCurrentThread())
        {
            cw.PointerCursor(_railSplitterPriorCursor);
        }
        _railSplitterPriorCursor = nullptr;
        _railSplitterCursorSaved = false;
    }

    void TerminalPage::_OnRailSplitterPointerEntered(const IInspectable&, const WUX::Input::PointerRoutedEventArgs&)
    {
        _SetRailSplitterCursor();
    }

    void TerminalPage::_OnRailSplitterPointerExited(const IInspectable&, const WUX::Input::PointerRoutedEventArgs&)
    {
        if (!_railSplitterPointer)
        {
            _RestoreRailSplitterCursor();
        }
    }

    void TerminalPage::_OnRailSplitterPointerPressed(const IInspectable&, const WUX::Input::PointerRoutedEventArgs& e)
    {
        if (!_verticalRailSplitter ||
            _verticalRailSplitter.Visibility() != Visibility::Visible ||
            !_verticalRailSplitter.IsHitTestVisible() ||
            _railSplitterPointer)
        {
            return;
        }
        const auto point = e.GetCurrentPoint(Root());
        if (point.Properties().IsRightButtonPressed() || point.Properties().IsMiddleButtonPressed())
        {
            return;
        }
        const auto pointer = e.Pointer();
        if (!_verticalRailSplitter.CapturePointer(pointer))
        {
            return;
        }
        _railSplitterPointer = pointer;
        _railSplitterStartWidth = _verticalRailWidth;
        _railSplitterStartPointer = point.Position();
        _SetRailSplitterCursor();
        e.Handled(true);
    }

    void TerminalPage::_OnRailSplitterPointerMoved(const IInspectable&, const WUX::Input::PointerRoutedEventArgs& e)
    {
        const auto pointer = e.Pointer();
        if (!_railSplitterPointer ||
            !pointer ||
            pointer.PointerId() != _railSplitterPointer.PointerId() ||
            !_verticalRailSplitter ||
            _verticalRailSplitter.Visibility() != Visibility::Visible)
        {
            return;
        }
        const auto point = e.GetCurrentPoint(Root()).Position();
        auto delta = static_cast<double>(point.X - _railSplitterStartPointer.X);
        if (_isRightToLeft)
        {
            delta = -delta;
        }
        const auto requested = std::clamp(_railSplitterStartWidth + delta, railMin, railMax);
        if (std::isfinite(requested))
        {
            _verticalRailWidth = requested;
            _SetVerticalRailColumnWidth(_verticalRailWidth);
            winrt::get_self<implementation::TabRowControl>(_tabRow)->SetVerticalRailState(true, false, _verticalRailWidth);
        }
        e.Handled(true);
    }

    void TerminalPage::_OnRailSplitterPointerReleased(const IInspectable&, const WUX::Input::PointerRoutedEventArgs& e)
    {
        const auto pointer = e.Pointer();
        if (!_railSplitterPointer ||
            !pointer ||
            pointer.PointerId() != _railSplitterPointer.PointerId() ||
            !_verticalRailSplitter ||
            _verticalRailSplitter.Visibility() != Visibility::Visible ||
            !std::isfinite(_verticalRailWidth))
        {
            return;
        }

        const auto finalWidth = std::clamp(_verticalRailWidth, railMin, railMax);
        const auto capturedPointer = std::exchange(_railSplitterPointer, nullptr);
        _verticalRailSplitter.ReleasePointerCapture(capturedPointer);
        _RestoreRailSplitterCursor();

        const auto persistedWidth = static_cast<int32_t>(std::lround(finalWidth));
        if (persistedWidth != _settings.GlobalSettings().TabLayoutVerticalWidth())
        {
            _settings.GlobalSettings().TabLayoutVerticalWidth(persistedWidth);
            _settings.WriteSettingsToDisk();
        }
        e.Handled(true);
    }

    void TerminalPage::_OnRailSplitterPointerCaptureLost(const IInspectable&, const WUX::Input::PointerRoutedEventArgs& e)
    {
        const auto pointer = e.Pointer();
        if (_railSplitterPointer &&
            pointer &&
            pointer.PointerId() != _railSplitterPointer.PointerId())
        {
            return;
        }
        _railSplitterPointer = nullptr;
        _RestoreRailSplitterCursor();
    }

    // Method Description:
    // - Process all the startup actions in the provided list of startup
    //   actions. We'll do this all at once here.
    // Arguments:
    // - actions: a winrt vector of actions to process. Note that this must NOT
    //   be an IVector&, because we need the collection to be accessible on the
    //   other side of the co_await.
    // - initial: if true, we're parsing these args during startup, and we
    //   should fire an Initialized event.
    // - cwd: If not empty, we should try switching to this provided directory
    //   while processing these actions. This will allow something like `wt -w 0
    //   nt -d .` from inside another directory to work as expected.
    // Return Value:
    // - <none>
    safe_void_coroutine TerminalPage::ProcessStartupActions(std::vector<ActionAndArgs> actions,
                                                            const winrt::hstring cwd,
                                                            const winrt::hstring env,
                                                            const bool forceFirstActionSynchronous)
    {
        const auto strong = get_strong();

        // If the caller provided a CWD, "switch" to that directory, then switch
        // back once we're done.
        auto originalVirtualCwd{ _WindowProperties.VirtualWorkingDirectory() };
        auto originalVirtualEnv{ _WindowProperties.VirtualEnvVars() };
        auto restoreCwd = wil::scope_exit([&]() {
            if (!cwd.empty())
            {
                // ignore errors, we'll just power on through. We'd rather do
                // something rather than fail silently if the directory doesn't
                // actually exist.
                _WindowProperties.VirtualWorkingDirectory(originalVirtualCwd);
                _WindowProperties.VirtualEnvVars(originalVirtualEnv);
            }
        });
        if (!cwd.empty())
        {
            _WindowProperties.VirtualWorkingDirectory(cwd);
            _WindowProperties.VirtualEnvVars(env);
        }

        // The current TerminalWindow & TerminalPage architecture is rather instable
        // and fails to start up if the first tab isn't created synchronously.
        //
        // While that's a fair assumption in on itself, simultaneously WinUI will
        // not assign tab contents a size if they're not shown at least once,
        // which we need however in order to initialize ControlCore with a size.
        //
        // So, we do two things here:
        // * DO NOT suspend if this is the first tab.
        // * DO suspend between the creation of panes (or tabs) in order to allow
        //   WinUI to layout the new controls and for ControlCore to get a size.
        //
        // This same logic is also applied to CreateTabFromConnection.
        //
        // See GH#13136.
        auto suspend = _tabs.Size() > 0 && !forceFirstActionSynchronous;

        ++_startupActionReplayDepth;
        auto clearReplaying = wil::scope_exit([this]() noexcept {
            if (_startupActionReplayDepth > 0)
            {
                --_startupActionReplayDepth;
            }
            if (_startupActionReplayDepth == 0)
            {
                _ScheduleStartupStructureSettled();
            }
        });

        for (size_t i = 0; i < actions.size(); ++i)
        {
            if (suspend)
            {
                co_await wil::resume_foreground(Dispatcher(), CoreDispatcherPriority::Low);
            }

            _actionDispatch->DoAction(actions[i]);
            suspend = true;
        }

        clearReplaying.reset();

        // GH#6586: now that we're done processing all startup commands,
        // focus the active control. This will work as expected for both
        // commandline invocations and for `wt` action invocations.
        if (const auto& tabImpl{ _GetFocusedTabImpl() })
        {
            if (const auto& content{ tabImpl->GetActiveContent() })
            {
                content.Focus(FocusState::Programmatic);
            }
        }
    }

    void TerminalPage::_ScheduleStartupStructureSettled() noexcept
    {
        if (_startupStructureSettleQueued)
        {
            return;
        }

        try
        {
            const auto dispatcher = winrt::Windows::System::DispatcherQueue::GetForCurrentThread();
            if (!dispatcher)
            {
                return;
            }

            _startupStructureSettleQueued = true;
            const auto queued = dispatcher.TryEnqueue(
                winrt::Windows::System::DispatcherQueuePriority::Low,
                [weakSelf = get_weak()]() {
                    if (const auto self{ weakSelf.get() })
                    {
                        self->_startupStructureSettleQueued = false;
                        self->_OnStartupStructureSettled();
                    }
                });
            if (!queued)
            {
                _startupStructureSettleQueued = false;
                _agentPaneLog("_ScheduleStartupStructureSettled: dispatcher is shutting down");
            }
        }
        catch (...)
        {
            _startupStructureSettleQueued = false;
            LOG_CAUGHT_EXCEPTION();
        }
    }

    void TerminalPage::_OnStartupStructureSettled()
    {
        if (_startupActionReplayDepth > 0)
        {
            return;
        }

        for (const auto& tabId : std::exchange(_tabsAwaitingRestoredBindings, {}))
        {
            if (const auto tab = _FindTabByStableId(tabId))
            {
                _ReplayRestoredSessionBindings(tab);
            }
        }

        _CompletePendingFreAgentPaneVisibility();
        _PrewarmAgentPanesAfterStartup();
    }

    // Give the tabs that skipped their own pre-warm — because a replay was in
    // flight when they were created — a stashed helper now, unless the replay
    // already restored one. Pre-warm is deferred for the duration of a replay
    // so a blank helper cannot race a persisted agent pane that is still
    // queued behind the tab that owns it.
    void TerminalPage::_PrewarmAgentPanesAfterStartup()
    {
        // Re-check rather than trust the caller: this now runs off a dispatcher
        // tick, so a batch handed to this window by `ExecuteCommandline` can
        // have started between the queue and the tick. That batch owns the
        // agent panes of the tabs it is restoring, and its own completion
        // re-queues this drain once it is done.
        if (_startupActionReplayDepth > 0)
        {
            return;
        }

        auto pending = std::exchange(_tabsAwaitingPrewarm, {});
        for (const auto& weakTab : pending)
        {
            const auto tabImpl = weakTab.get();
            if (!tabImpl || !_GetTabIndex(*tabImpl) || tabImpl->FindAgentPane() || tabImpl->AgentPrewarmSuppressed())
            {
                continue;
            }

            _agentPaneLog(
                std::string{ "_PrewarmAgentPanesAfterStartup: pre-warming stashed agent pane on tab " } +
                winrt::to_string(tabImpl->StableId()));
            _AutoCreateHiddenAgentPaneShared(tabImpl, /*intoSessionsView*/ false, /*autoStash*/ true);
        }
    }

    void TerminalPage::_CompletePendingFreAgentPaneVisibility()
    {
        if (!_pendingFreEnsureAgentPaneVisible || _startupActionReplayDepth > 0)
        {
            return;
        }

        // Consume the visibility request before any pane operation can re-enter
        // page state. The separate installation request is either reserved to
        // this focused tab or expired below.
        _pendingFreEnsureAgentPaneVisible = false;
        const bool requestAutoInstall = std::exchange(_pendingFreAutoInstallCopilot, false);
        _freAutoInstallTargetTabId = {};

        if (_tabs.Size() == 0)
        {
            CloseWindowRequested.raise(*this, nullptr);
            return;
        }

        const auto focusedTab = _GetFocusedTabImpl();
        if (!focusedTab)
        {
            return;
        }

        if (const auto existingPane = focusedTab->FindAgentPane())
        {
            if (existingPane->IsHidden())
            {
                const auto splitDirection = _AgentPanePositionToSplitDirection(
                    focusedTab->EffectiveAgentPanePosition(_settings.GlobalSettings().AgentPanePosition()));
                if (focusedTab->RestoreStashedAgentPane(splitDirection))
                {
                    _RequestAgentStateForTab(focusedTab, std::nullopt, /*pane_open*/ true);
                    _UpdateBottomBarState();
                }
            }
            return;
        }

        if (requestAutoInstall)
        {
            const auto binding = _ResolveAgentPaneSettingsBindingForTab(focusedTab);
            if (binding.followsGlobalAgent &&
                binding.agentId == L"copilot" &&
                binding.agentSource == L"host")
            {
                _freAutoInstallTargetTabId = focusedTab->StableId();
            }
        }

        _OpenOrReuseAgentPane(false, L"FirstRunExperience");
        if (!_freAutoInstallTargetTabId.empty() && !focusedTab->FindAgentPane())
        {
            _freAutoInstallTargetTabId = {};
        }
    }

    safe_void_coroutine TerminalPage::CreateTabFromConnection(ITerminalConnection connection)
    {
        const auto strong = get_strong();
        auto settleStartupStructure = wil::scope_exit([this]() noexcept {
            _ScheduleStartupStructureSettled();
        });

        // This is the exact same logic as in ProcessStartupActions.
        if (_tabs.Size() > 0)
        {
            co_await wil::resume_foreground(Dispatcher(), CoreDispatcherPriority::Low);
        }

        NewTerminalArgs newTerminalArgs;

        if (const auto conpty = connection.try_as<ConptyConnection>())
        {
            newTerminalArgs.Commandline(conpty.Commandline());
            newTerminalArgs.TabTitle(conpty.StartingTitle());
        }

        // GH #12370: We absolutely cannot allow a defterm connection to
        // auto-elevate. Defterm doesn't work for elevated scenarios in the
        // first place. If we try accepting the connection, the spawning an
        // elevated version of the Terminal with that profile... that's a
        // recipe for disaster. We won't ever open up a tab in this window.
        newTerminalArgs.Elevate(false);

        const auto newPane = _MakePane(newTerminalArgs, nullptr, std::move(connection));
        newPane->WalkTree([](const auto& pane) {
            pane->FinalizeConfigurationGivenDefault();
        });
        _CreateNewTabFromPane(newPane);
    }

    // Method Description:
    // - Perform and steps that need to be done once our initial state is all
    //   set up. This includes entering fullscreen mode and firing our
    //   Initialized event.
    // Arguments:
    // - <none>
    // Return Value:
    // - <none>
    safe_void_coroutine TerminalPage::_CompleteInitialization()
    {
        _startupState = StartupState::Initialized;
        if (!_sidebarIntroductionTimer && !ApplicationState::SharedInstance().SidebarIntroductionShown())
        {
            _sidebarIntroductionTimer = Windows::UI::Xaml::DispatcherTimer{};
            _sidebarIntroductionTimer.Interval(std::chrono::seconds{ 1 });
            _sidebarIntroductionTimer.Tick([weak = get_weak()](auto&&, auto&&) {
                if (const auto page = weak.get())
                {
                    page->_TryShowSidebarIntroduction();
                }
            });
            _sidebarIntroductionTimer.Start();
        }

        // No auto-create-on-first-tab pre-warm under the per-tab model.
        // Each tab independently spawns an agent pane on user request.

        // GH#632 - It's possible that the user tried to create the terminal
        // with only one tab, with only an elevated profile. If that happens,
        // we'll create _another_ process to host the elevated version of that
        // profile. This can happen from the jumplist, or if the default profile
        // is `elevate:true`, or from the commandline.
        //
        // However, we need to make sure to close this window in that scenario.
        // Since there aren't any _tabs_ in this window, we won't ever get a
        // closed event. So do it manually.
        //
        // GH#12267: Make sure that we don't instantly close ourselves when
        // we're readying to accept a defterm connection. In that case, we don't
        // have a tab yet, but will once we're initialized.
        if (_tabs.Size() == 0 && !_IsFreRequired())
        {
            CloseWindowRequested.raise(*this, nullptr);
            co_return;
        }
        else
        {
            // GH#11561: When we start up, our window is initially just a frame
            // with a transparent content area. We're gonna do all this startup
            // init on the UI thread, so the UI won't actually paint till it's
            // all done. This results in a few frames where the frame is
            // visible, before the page paints for the first time, before any
            // tabs appears, etc.
            //
            // To mitigate this, we're gonna wait for the UI thread to finish
            // everything it's gotta do for the initial init, and _then_ fire
            // our Initialized event. By waiting for everything else to finish
            // (CoreDispatcherPriority::Low), we let all the tabs and panes
            // actually get created. In the window layer, we're gonna cloak the
            // window till this event is fired, so we don't actually see this
            // frame until we're actually all ready to go.
            //
            // This will result in the window seemingly not loading as fast, but
            // it will actually take exactly the same amount of time before it's
            // usable.
            //
            // We also experimented with drawing a solid BG color before the
            // initialization is finished. However, there are still a few frames
            // after the frame is displayed before the XAML content first draws,
            // so that didn't actually resolve any issues.
            // Show the first-run experience overlay on the very first launch.
            // This covers the terminal content until the user clicks Next.
            if (_IsFreRequired())
            {
                _ShowFreOverlay();
            }

            Dispatcher().RunAsync(CoreDispatcherPriority::Low, [weak = get_weak()]() {
                if (auto self{ weak.get() })
                {
                    self->Initialized.raise(*self, nullptr);
                }
            });
        }
    }

    // Method Description:
    // - Show a dialog with "About" information. Displays the app's Display
    //   Name, version, getting started link, source code link, documentation link, release
    //   Notes link, send feedback link and privacy policy link.
    void TerminalPage::_ShowAboutDialog()
    {
        _ShowDialogHelper(L"AboutDialog");
    }

    bool TerminalPage::_ReleaseSidebarIntroduction(const bool shown)
    {
        _sidebarIntroductionLayoutRevoker.revoke();
        _sidebarIntroductionPopup = nullptr;
        _sidebarIntroductionDismissed |= shown;
        if (_sidebarIntroductionClaim)
        {
            try
            {
                ApplicationState::SharedInstance().EndSidebarIntroduction(_sidebarIntroductionClaim, _sidebarIntroductionDismissed);
                _sidebarIntroductionClaim = 0;
                _sidebarIntroductionPresented = false;
                _sidebarIntroductionDismissed = false;
                return true;
            }
            catch (...)
            {
                LOG_CAUGHT_EXCEPTION();
                _NotifySidebarPersistenceFailure();
                return false;
            }
        }
        return true;
    }

    void TerminalPage::_NotifySidebarPersistenceFailure()
    {
        if (_sidebarIntroductionShuttingDown || _windowPanesShutdown || _sidebarIntroductionWarningShown)
        {
            return;
        }
        _sidebarIntroductionWarningShown = true;
        auto warnings = winrt::single_threaded_vector<SettingsLoadWarnings>();
        warnings.Append(SettingsLoadWarnings::FailedToWriteToSettings);
        ShowLoadWarningsDialog.raise(*this, warnings.GetView());
    }

    void TerminalPage::_TryShowSidebarIntroduction()
    try
    {
        // The Win32 host closes Popup directly on WM_MOVE without closing TeachingTip.
        if (_sidebarIntroductionClaim && SidebarIntroductionTip().IsOpen() &&
            _sidebarIntroductionPopup && !_sidebarIntroductionPopup.IsOpen())
        {
            SidebarIntroductionTip().IsOpen(false);
            _ReleaseSidebarIntroduction(false);
            return;
        }
        if (_sidebarIntroductionClaim && _sidebarIntroductionDismissed)
        {
            if (_ReleaseSidebarIntroduction(true))
            {
                _sidebarIntroductionTimer.Stop();
            }
            return;
        }
        if (_sidebarIntroductionShuttingDown || _windowPanesShutdown || ApplicationState::SharedInstance().SidebarIntroductionShown())
        {
            _sidebarIntroductionTimer.Stop();
            _ReleaseSidebarIntroduction(false);
            return;
        }
        if (_sidebarIntroductionClaim)
        {
            // A popup that could not find a placement must leave this eligible
            // for another window (or a later usable layout).
            if (!SidebarIntroductionTip().IsOpen())
            {
                _ReleaseSidebarIntroduction(false);
            }
            else
            {
                _OnSidebarIntroductionPresented();
                if (_sidebarIntroductionClaim && !_sidebarIntroductionPresented && ++_sidebarIntroductionPresentationAttempts >= 3)
                {
                    SidebarIntroductionTip().IsOpen(false);
                    _ReleaseSidebarIntroduction(false);
                }
            }
            return;
        }
        if (!_visible || !_activated || _startupState != StartupState::Initialized ||
            _changingTabLayout || _tabs.Size() == 0 || _IsFreRequired())
        {
            return;
        }
        if (const auto overlay = FreOverlayElement();
            overlay && overlay.Visibility() == Visibility::Visible)
        {
            return;
        }
        if ((CommandPaletteElement() && CommandPaletteElement().Visibility() == Visibility::Visible) ||
            (SuggestionsElement() && SuggestionsElement().Visibility() == Visibility::Visible))
        {
            return;
        }
        const auto root = XamlRoot();
        if (!root || Media::VisualTreeHelper::GetOpenPopupsForXamlRoot(root).Size() != 0)
        {
            return;
        }
        const auto tip = _PrepareSidebarIntroduction();
        if (!tip)
        {
            return;
        }
        try
        {
            _sidebarIntroductionClaim = ApplicationState::SharedInstance().TryBeginSidebarIntroduction();
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
            _NotifySidebarPersistenceFailure();
            return;
        }
        if (!_sidebarIntroductionClaim)
        {
            return;
        }
        _sidebarIntroductionWarningShown = false;
        _sidebarIntroductionPresentationAttempts = 0;
        _UpdateTeachingTipTheme(tip);
        tip.IsOpen(true);
        for (const auto& popup : Media::VisualTreeHelper::GetOpenPopupsForXamlRoot(root))
        {
            if (const auto content = popup.Child().try_as<FrameworkElement>())
            {
                _sidebarIntroductionLayoutRevoker = content.LayoutUpdated(winrt::auto_revoke, [weak = get_weak()](auto&&, auto&&) {
                    if (const auto page = weak.get())
                    {
                        page->_OnSidebarIntroductionPresented();
                    }
                });
                break;
            }
        }
        _OnSidebarIntroductionPresented();
    }
    catch (...)
    {
        LOG_CAUGHT_EXCEPTION();
        _ReleaseSidebarIntroduction(false);
    }

    MUX::Controls::TeachingTip TerminalPage::_PrepareSidebarIntroduction()
    {
        if ((_isVerticalLayout && !_tabStrip) ||
            (!_isVerticalLayout && (!_tabView || !_tabRow || _tabRow.Visibility() != Visibility::Visible)))
        {
            return nullptr;
        }
        const FrameworkElement tabBar = _isVerticalLayout ? _tabStrip.as<FrameworkElement>() : _tabView.as<FrameworkElement>();
        if (!tabBar || tabBar.Visibility() != Visibility::Visible ||
            tabBar.ActualWidth() <= 0 || tabBar.ActualHeight() <= 0)
        {
            return nullptr;
        }
        // Horizontal tabs can be hosted in the titlebar outside the page Root.
        const auto root = XamlRoot().Content().as<FrameworkElement>();
        const auto bounds = tabBar.TransformToVisual(root).TransformBounds(
            Windows::Foundation::Rect{ 0, 0, static_cast<float>(tabBar.ActualWidth()), static_cast<float>(tabBar.ActualHeight()) });
        if (bounds.X < 0 || bounds.Y < 0 || bounds.X + bounds.Width > root.ActualWidth() ||
            bounds.Y + bounds.Height > root.ActualHeight())
        {
            return nullptr;
        }
        const auto target = _isVerticalLayout ?
                                winrt::get_self<implementation::TabStrip>(_tabStrip)->SidebarIntroductionTarget() :
                                winrt::get_self<implementation::TabRowControl>(_tabRow)->HorizontalTabsIntroductionTarget();
        if (!target || target.Visibility() != Visibility::Visible ||
            target.ActualWidth() <= 0 || target.ActualHeight() <= 0)
        {
            return nullptr;
        }
        if (!_isVerticalLayout)
        {
            const auto items = _tabView.TabItems();
            const auto firstTab = items.Size() ? items.GetAt(0).try_as<FrameworkElement>() : nullptr;
            if (!firstTab || firstTab.Visibility() != Visibility::Visible ||
                firstTab.ActualWidth() <= 0 || firstTab.ActualHeight() <= 0)
            {
                return nullptr;
            }
            const auto firstTabBounds = firstTab.TransformToVisual(target.Parent().as<UIElement>()).TransformBounds(Windows::Foundation::Rect{ 0, 0, static_cast<float>(firstTab.ActualWidth()), static_cast<float>(firstTab.ActualHeight()) });
            Media::TranslateTransform position;
            position.X(_isRightToLeft ? firstTabBounds.X + firstTabBounds.Width - target.ActualWidth() : firstTabBounds.X);
            position.Y(firstTabBounds.Y + firstTabBounds.Height - target.ActualHeight());
            target.RenderTransform(position);
        }
        const auto titleKey = _isVerticalLayout ? L"SidebarIntroductionTitle" : L"HorizontalTabsIntroductionTitle";
        const auto descriptionKey = _isVerticalLayout ? L"SidebarIntroductionDescription" : L"HorizontalTabsIntroductionDescription";
        if (!HasLibraryResourceWithName(titleKey) || !HasLibraryResourceWithName(descriptionKey) ||
            !HasLibraryResourceWithName(L"SidebarIntroductionNewBadge") ||
            (!_isVerticalLayout && !HasLibraryResourceWithName(L"SwitchToVerticalTabsText")))
        {
            return nullptr;
        }
        const auto titleText = _isVerticalLayout ? RS_(L"SidebarIntroductionTitle") : RS_(L"HorizontalTabsIntroductionTitle");
        const auto description = _isVerticalLayout ?
                                     RS_(L"SidebarIntroductionDescription") :
                                     winrt::hstring{ RS_fmt(L"HorizontalTabsIntroductionDescription", RS_(L"SwitchToVerticalTabsText")) };
        const auto badge = RS_(L"SidebarIntroductionNewBadge");
        if (titleText.empty() || description.empty() || badge.empty())
        {
            return nullptr;
        }
        const auto tip = FindName(L"SidebarIntroductionTip").as<MUX::Controls::TeachingTip>();
        const auto content = tip.Content().as<FrameworkElement>();
        content.Width(_isVerticalLayout ? 290 : 300);
        const auto title = content.FindName(L"SidebarIntroductionTitleText").as<TextBlock>();
        title.MaxWidth(_isVerticalLayout ? 185 : 230);
        title.Text(titleText);
        content.FindName(L"SidebarIntroductionDescriptionText").as<TextBlock>().Text(description);
        content.FindName(L"SidebarIntroductionNewBadge").as<TextBlock>().Text(badge);
        tip.Target(target);
        tip.PreferredPlacement(_isVerticalLayout ? MUX::Controls::TeachingTipPlacementMode::Right : MUX::Controls::TeachingTipPlacementMode::BottomRight);
        return tip;
    }

    void TerminalPage::_OnSidebarIntroductionPresented()
    try
    {
        if (!_sidebarIntroductionClaim || _sidebarIntroductionPresented || !_visible || !_activated || !SidebarIntroductionTip().IsOpen())
        {
            return;
        }
        const auto content = SidebarIntroductionTip().Content().as<FrameworkElement>();
        const auto title = content.FindName(L"SidebarIntroductionTitleText").as<TextBlock>().Text();
        const auto subtitle = content.FindName(L"SidebarIntroductionDescriptionText").as<TextBlock>().Text();
        // WinUI 2 TeachingTip has no Opened event. Observe its popup's layout,
        // and verify the rendered title/subtitle without private template names.
        const auto popups = Media::VisualTreeHelper::GetOpenPopupsForXamlRoot(XamlRoot());
        for (const auto& popup : popups)
        {
            const auto content = popup.Child().try_as<FrameworkElement>();
            if (!popup.IsOpen() || !content || content.ActualWidth() <= 0 || content.ActualHeight() <= 0)
            {
                continue;
            }
            bool titleVisible = false;
            bool subtitleVisible = false;
            std::vector<DependencyObject> pending{ content };
            for (auto visited = 0; !pending.empty() && visited < 512; ++visited)
            {
                const auto element = pending.back();
                pending.pop_back();
                if (const auto text = element.try_as<TextBlock>();
                    text && text.Visibility() == Visibility::Visible && text.ActualWidth() > 0 && text.ActualHeight() > 0)
                {
                    titleVisible |= text.Text() == title;
                    subtitleVisible |= text.Text() == subtitle;
                }
                const auto children = Media::VisualTreeHelper::GetChildrenCount(element);
                for (auto child = 0; child < children; ++child)
                {
                    pending.emplace_back(Media::VisualTreeHelper::GetChild(element, child));
                }
            }
            if (titleVisible && subtitleVisible)
            {
                _sidebarIntroductionPopup = popup;
                _sidebarIntroductionPresented = true;
                _sidebarIntroductionLayoutRevoker.revoke();
                return;
            }
        }
    }
    catch (...)
    {
        LOG_CAUGHT_EXCEPTION();
        _ReleaseSidebarIntroduction(false);
    }

    void TerminalPage::_OnSidebarIntroductionClosed(const MUX::Controls::TeachingTip&, const IInspectable& args)
    {
        if (!_sidebarIntroductionClaim)
        {
            return;
        }
        const auto closed = args.try_as<MUX::Controls::TeachingTipClosedEventArgs>();
        const bool dismissed = closed && closed.Reason() != MUX::Controls::TeachingTipCloseReason::Programmatic;
        if (_ReleaseSidebarIntroduction(dismissed) && dismissed && _sidebarIntroductionTimer)
        {
            _sidebarIntroductionTimer.Stop();
        }
    }

    void TerminalPage::_OnSidebarIntroductionCloseButtonClick(const MUX::Controls::TeachingTip&, const IInspectable&)
    {
        if (_sidebarIntroductionClaim)
        {
            _sidebarIntroductionDismissed = true;
        }
    }

    void TerminalPage::WindowMoved()
    {
        if (_sidebarIntroductionClaim)
        {
            if (const auto tip = SidebarIntroductionTip(); tip && tip.IsOpen())
            {
                tip.IsOpen(false);
            }
            _ReleaseSidebarIntroduction(false);
        }
    }

    winrt::hstring TerminalPage::ApplicationDisplayName()
    {
        return CascadiaSettings::ApplicationDisplayName();
    }

    winrt::hstring TerminalPage::ApplicationVersion()
    {
        return CascadiaSettings::ApplicationVersion();
    }

    // Method Description:
    // - Helper to show a content dialog
    // - We only open a content dialog if there isn't one open already
    winrt::Windows::Foundation::IAsyncOperation<ContentDialogResult> TerminalPage::_ShowDialogHelper(const std::wstring_view& name)
    {
        if (auto presenter{ _dialogPresenter.get() })
        {
            co_return co_await presenter.ShowDialog(FindName(name).try_as<WUX::Controls::ContentDialog>());
        }
        co_return ContentDialogResult::None;
    }

    // Method Description:
    // - Displays the unified close confirmation dialog configured for the
    //   given scenario. Resets the "don't ask me again" checkbox before showing.
    //   If the user confirms and checked "don't ask me again", sets
    //   confirmOnClose to Never and writes settings to disk.
    // - Only one dialog can be visible at a time. If another dialog is visible
    //   when this is called, nothing happens. See _ShowDialog for details
    winrt::Windows::Foundation::IAsyncOperation<ContentDialogResult> TerminalPage::_ShowConfirmCloseDialog(ConfirmCloseDialogKind kind)
    {
        // Load the dialog (triggers x:Load) and configure its strings.
        const auto dialog = FindName(L"ConfirmCloseDialog").as<ContentDialog>();

        winrt::hstring title;
        winrt::hstring primary;
        switch (kind)
        {
        case ConfirmCloseDialogKind::CloseAll:
            title = RS_(L"ConfirmCloseDialog_CloseAllTitle");
            primary = RS_(L"ConfirmCloseDialog_CloseAllPrimary");
            break;
        case ConfirmCloseDialogKind::Window:
            title = RS_(L"ConfirmCloseDialog_WindowTitle");
            primary = RS_(L"ConfirmCloseDialog_WindowPrimary");
            break;
        case ConfirmCloseDialogKind::Tab:
            title = RS_(L"ConfirmCloseDialog_TabTitle");
            primary = RS_(L"ConfirmCloseDialog_TabPrimary");
            break;
        case ConfirmCloseDialogKind::MultiplePanes:
            title = RS_(L"ConfirmCloseDialog_MultiplePanesTitle");
            primary = RS_(L"ConfirmCloseDialog_MultiplePanesPrimary");
            break;
        case ConfirmCloseDialogKind::MultipleTabs:
            title = RS_(L"ConfirmCloseDialog_MultipleTabsTitle");
            primary = RS_(L"ConfirmCloseDialog_MultipleTabsPrimary");
            break;
        case ConfirmCloseDialogKind::Pane:
            title = RS_(L"ConfirmCloseDialog_PaneTitle");
            primary = RS_(L"ConfirmCloseDialog_PanePrimary");
            break;
        }
        dialog.Title(winrt::box_value(title));
        dialog.PrimaryButtonText(primary);
        dialog.CloseButtonText(RS_(L"ConfirmCloseDialog_Cancel"));

        // BODGY: After a ContentDialog is dismissed, FindName() can no longer
        // resolve children inside it. Use Content() to get the checkbox directly.
        const auto checkbox = dialog.Content().as<CheckBox>();
        checkbox.IsChecked(false);

        auto result = ContentDialogResult::None;
        if (auto presenter{ _dialogPresenter.get() })
        {
            const auto weak = get_weak();
            result = co_await presenter.ShowDialog(dialog);

            // ShowDialog blocks until the dialog is dismissed, so it is
            // possible for `this` to be torn down while we wait. Re-acquire
            // a strong reference before touching any of our state.
            const auto strong = weak.get();
            if (!strong)
            {
                co_return ContentDialogResult::None;
            }

            if (result == ContentDialogResult::Primary && checkbox.IsChecked().Value())
            {
                _settings.GlobalSettings().ConfirmOnClose(ConfirmOnClose::Never);
                _settings.WriteSettingsToDisk();
            }
        }

        co_return result;
    }

    // Method Description:
    // - Displays a dialog for warnings found while closing the terminal tab marked as read-only
    winrt::Windows::Foundation::IAsyncOperation<ContentDialogResult> TerminalPage::_ShowCloseReadOnlyDialog()
    {
        return _ShowDialogHelper(L"CloseReadOnlyDialog");
    }

    // Method Description:
    // - Displays a dialog to warn the user about the fact that the text that
    //   they are trying to paste contains the "new line" character which can
    //   have the effect of starting commands without the user's knowledge if
    //   it is pasted on a shell where the "new line" character marks the end
    //   of a command.
    // - Only one dialog can be visible at a time. If another dialog is visible
    //   when this is called, nothing happens. See _ShowDialog for details
    winrt::Windows::Foundation::IAsyncOperation<ContentDialogResult> TerminalPage::_ShowMultiLinePasteWarningDialog()
    {
        return _ShowDialogHelper(L"MultiLinePasteDialog");
    }

    // Method Description:
    // - Displays a dialog to warn the user about the fact that the text that
    //   they are trying to paste is very long, in case they did not mean to
    //   paste it but pressed the paste shortcut by accident.
    // - Only one dialog can be visible at a time. If another dialog is visible
    //   when this is called, nothing happens. See _ShowDialog for details
    winrt::Windows::Foundation::IAsyncOperation<ContentDialogResult> TerminalPage::_ShowLargePasteWarningDialog()
    {
        return _ShowDialogHelper(L"LargePasteDialog");
    }

    // Method Description:
    // - Builds the flyout (dropdown) attached to the new tab button, and
    //   attaches it to the button. Populates the flyout with one entry per
    //   Profile, displaying the profile's name. Clicking each flyout item will
    //   open a new tab with that profile.
    //   Below the profiles are the static menu items: settings, command palette
    void TerminalPage::_CreateNewTabFlyout()
    {
        auto newTabFlyout = WUX::Controls::MenuFlyout{};
        newTabFlyout.Placement(WUX::Controls::Primitives::FlyoutPlacementMode::BottomEdgeAlignedLeft);

        // Create profile entries from the NewTabMenu configuration using a
        // recursive helper function. This returns a std::vector of FlyoutItemBases,
        // that we then add to our Flyout.
        auto entries = ::Microsoft::Terminal::NewTabMenu::GroupDefaultProfiles(_settings.GlobalSettings().NewTabMenu());
        auto items = _CreateNewTabFlyoutItems(entries);
        for (const auto& item : items)
        {
            newTabFlyout.Items().Append(item);
        }

        // add menu separator
        auto separatorItem = WUX::Controls::MenuFlyoutSeparator{};
        newTabFlyout.Items().Append(separatorItem);

        // add static items
        {
            // Create the settings button.
            auto settingsItem = WUX::Controls::MenuFlyoutItem{};
            settingsItem.Text(RS_(L"SettingsMenuItem"));
            const auto settingsToolTip = RS_(L"SettingsToolTip");

            WUX::Controls::ToolTipService::SetToolTip(settingsItem, box_value(settingsToolTip));
            Automation::AutomationProperties::SetHelpText(settingsItem, settingsToolTip);

            WUX::Controls::SymbolIcon ico{};
            ico.Symbol(WUX::Controls::Symbol::Setting);
            settingsItem.Icon(ico);

            settingsItem.Click({ this, &TerminalPage::_SettingsButtonOnClick });
            newTabFlyout.Items().Append(settingsItem);

            auto actionMap = _settings.ActionMap();
            const auto settingsKeyChord{ actionMap.GetKeyBindingForAction(L"Terminal.OpenSettingsUI") };
            if (settingsKeyChord)
            {
                _SetAcceleratorForMenuItem(settingsItem, settingsKeyChord);
            }

            // Create the command palette button.
            auto commandPaletteFlyout = WUX::Controls::MenuFlyoutItem{};
            commandPaletteFlyout.Text(RS_(L"CommandPaletteMenuItem"));
            const auto commandPaletteToolTip = RS_(L"CommandPaletteToolTip");

            WUX::Controls::ToolTipService::SetToolTip(commandPaletteFlyout, box_value(commandPaletteToolTip));
            Automation::AutomationProperties::SetHelpText(commandPaletteFlyout, commandPaletteToolTip);

            WUX::Controls::FontIcon commandPaletteIcon{};
            commandPaletteIcon.Glyph(L"\xE945");
            commandPaletteIcon.FontFamily(Media::FontFamily{ L"Segoe Fluent Icons, Segoe MDL2 Assets" });
            commandPaletteFlyout.Icon(commandPaletteIcon);

            commandPaletteFlyout.Click({ this, &TerminalPage::_CommandPaletteButtonOnClick });
            newTabFlyout.Items().Append(commandPaletteFlyout);

            const auto commandPaletteKeyChord{ actionMap.GetKeyBindingForAction(L"Terminal.ToggleCommandPalette") };
            if (commandPaletteKeyChord)
            {
                _SetAcceleratorForMenuItem(commandPaletteFlyout, commandPaletteKeyChord);
            }

            // Create the about button.
            auto aboutFlyout = WUX::Controls::MenuFlyoutItem{};
            aboutFlyout.Text(RS_(L"AboutMenuItem"));
            const auto aboutToolTip = RS_(L"AboutToolTip");

            WUX::Controls::ToolTipService::SetToolTip(aboutFlyout, box_value(aboutToolTip));
            Automation::AutomationProperties::SetHelpText(aboutFlyout, aboutToolTip);

            WUX::Controls::SymbolIcon aboutIcon{};
            aboutIcon.Symbol(WUX::Controls::Symbol::Help);
            aboutFlyout.Icon(aboutIcon);

            aboutFlyout.Click({ this, &TerminalPage::_AboutButtonOnClick });
            newTabFlyout.Items().Append(aboutFlyout);
        }

        // Before opening the fly-out set focus on the current tab
        // so no matter how fly-out is closed later on the focus will return to some tab.
        // We cannot do it on closing because if the window loses focus (alt+tab)
        // the closing event is not fired.
        // It is important to set the focus on the tab
        // Since the previous focus location might be discarded in the background,
        // e.g., the command palette will be dismissed by the menu,
        // and then closing the fly-out will move the focus to wrong location.
        newTabFlyout.Opening([weakThis{ get_weak() }](auto&&, auto&&) {
            if (auto page{ weakThis.get() })
            {
                page->_FocusCurrentTab(true);

                TraceLoggingWrite(
                    g_hTerminalAppProvider,
                    "NewTabMenuOpened",
                    TraceLoggingDescription("Event emitted when the new tab menu is opened"),
                    TraceLoggingValue(page->NumberOfTabs(), "TabCount", "The Count of tabs currently opened in this window"),
                    TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                    TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
            }
        });
        // Necessary for fly-out sub items to get focus on a tab before collapsing. Related to #15049
        newTabFlyout.Closing([weakThis{ get_weak() }](auto&&, auto&&) {
            if (auto page{ weakThis.get() })
            {
                if (!page->_commandPaletteIs(Visibility::Visible))
                {
                    page->_FocusCurrentTab(true);
                }

                TraceLoggingWrite(
                    g_hTerminalAppProvider,
                    "NewTabMenuClosed",
                    TraceLoggingDescription("Event emitted when the new tab menu is closed"),
                    TraceLoggingValue(page->NumberOfTabs(), "TabCount", "The Count of tabs currently opened in this window"),
                    TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                    TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
            }
        });
        _horizontalNewTabButton.Flyout(newTabFlyout);
        _verticalNewTabButton.Flyout(newTabFlyout);
    }

    // Method Description:
    // - For a given list of tab menu entries, this method will create the corresponding
    //   list of flyout items. This is a recursive method that calls itself when it comes
    //   across a folder entry.
    std::vector<WUX::Controls::MenuFlyoutItemBase> TerminalPage::_CreateNewTabFlyoutItems(IVector<NewTabMenuEntry> entries)
    {
        std::vector<WUX::Controls::MenuFlyoutItemBase> items;

        if (entries == nullptr || entries.Size() == 0)
        {
            return items;
        }

        for (const auto& entry : entries)
        {
            if (entry == nullptr)
            {
                continue;
            }

            switch (entry.Type())
            {
            case NewTabMenuEntryType::Separator:
            {
                items.push_back(WUX::Controls::MenuFlyoutSeparator{});
                break;
            }
            // A folder has a custom name and icon, and has a number of entries that require
            // us to call this method recursively.
            case NewTabMenuEntryType::Folder:
            {
                const auto folderEntry = entry.as<FolderEntry>();
                const auto folderEntries = folderEntry.Entries();

                // If the folder is empty, we should skip the entry if AllowEmpty is false, or
                // when the folder should inline.
                // The IsEmpty check includes semantics for nested (empty) folders
                if (folderEntries.Size() == 0 && (!folderEntry.AllowEmpty() || folderEntry.Inlining() == FolderEntryInlining::Auto))
                {
                    break;
                }

                // Recursively generate flyout items
                auto folderEntryItems = _CreateNewTabFlyoutItems(folderEntries);

                // If the folder should auto-inline and there is only one item, do so.
                if (folderEntry.Inlining() == FolderEntryInlining::Auto && folderEntryItems.size() == 1)
                {
                    for (auto const& folderEntryItem : folderEntryItems)
                    {
                        items.push_back(folderEntryItem);
                    }

                    break;
                }

                // Otherwise, create a flyout
                auto folderItem = WUX::Controls::MenuFlyoutSubItem{};
                folderItem.Text(folderEntry.Name());

                auto icon = _CreateNewTabFlyoutIcon(folderEntry.Icon().Resolved());
                folderItem.Icon(icon);

                for (const auto& folderEntryItem : folderEntryItems)
                {
                    folderItem.Items().Append(folderEntryItem);
                }

                // If the folder is empty, and by now we know we set AllowEmpty to true,
                // create a placeholder item here
                if (folderEntries.Size() == 0)
                {
                    auto placeholder = WUX::Controls::MenuFlyoutItem{};
                    placeholder.Text(RS_(L"NewTabMenuFolderEmpty"));
                    placeholder.IsEnabled(false);

                    folderItem.Items().Append(placeholder);
                }

                items.push_back(folderItem);
                break;
            }
            // Any "collection entry" will simply make us add each profile in the collection
            // separately. This collection is stored as a map <int, Profile>, so the correct
            // profile index is already known.
            case NewTabMenuEntryType::RemainingProfiles:
            case NewTabMenuEntryType::MatchProfiles:
            {
                const auto remainingProfilesEntry = entry.as<ProfileCollectionEntry>();
                if (remainingProfilesEntry.Profiles() == nullptr)
                {
                    break;
                }

                for (auto&& [profileIndex, remainingProfile] : remainingProfilesEntry.Profiles())
                {
                    items.push_back(_CreateNewTabFlyoutProfile(remainingProfile, profileIndex, {}));
                }

                break;
            }
            // A single profile, the profile index is also given in the entry
            case NewTabMenuEntryType::Profile:
            {
                const auto profileEntry = entry.as<ProfileEntry>();
                if (profileEntry.Profile() == nullptr)
                {
                    break;
                }

                auto profileItem = _CreateNewTabFlyoutProfile(profileEntry.Profile(), profileEntry.ProfileIndex(), profileEntry.Icon().Resolved());
                items.push_back(profileItem);
                break;
            }
            case NewTabMenuEntryType::Action:
            {
                const auto actionEntry = entry.as<ActionEntry>();
                const auto actionId = actionEntry.ActionId();
                if (_settings.ActionMap().GetActionByID(actionId))
                {
                    auto actionItem = _CreateNewTabFlyoutAction(actionId, actionEntry.Icon().Resolved());
                    items.push_back(actionItem);
                }

                break;
            }
            }
        }

        return items;
    }

    // Method Description:
    // - This method creates a flyout menu item for a given profile with the given index.
    //   It makes sure to set the correct icon, keybinding, and click-action.
    WUX::Controls::MenuFlyoutItem TerminalPage::_CreateNewTabFlyoutProfile(const Profile profile, int profileIndex, const winrt::hstring& iconPathOverride)
    {
        auto profileMenuItem = WUX::Controls::MenuFlyoutItem{};

        // Add the keyboard shortcuts based on the number of profiles defined
        // Look for a keychord that is bound to the equivalent
        // NewTab(ProfileIndex=N) action
        NewTerminalArgs newTerminalArgs{ profileIndex };
        NewTabArgs newTabArgs{ newTerminalArgs };
        const auto id = fmt::format(FMT_COMPILE(L"Terminal.OpenNewTabProfile{}"), profileIndex);
        const auto profileKeyChord{ _settings.ActionMap().GetKeyBindingForAction(id) };

        // make sure we find one to display
        if (profileKeyChord)
        {
            _SetAcceleratorForMenuItem(profileMenuItem, profileKeyChord);
        }

        auto profileName = profile.Name();
        profileMenuItem.Text(profileName);

        // If a custom icon path has been specified, set it as the icon for
        // this flyout item. Otherwise, if an icon is set for this profile, set that icon
        // for this flyout item.
        const auto& iconPath = iconPathOverride.empty() ? profile.Icon().Resolved() : iconPathOverride;
        if (!iconPath.empty())
        {
            const auto icon = _CreateNewTabFlyoutIcon(iconPath);
            profileMenuItem.Icon(icon);
            if (const auto image = icon.try_as<winrt::MUX::Controls::ImageIcon>())
            {
                if (const auto source = image.Source().try_as<WUX::Media::Imaging::SvgImageSource>())
                {
                    // The menu's IconContent foreground states must not tint SVG artwork.
                    profileMenuItem.Loaded([source](const auto& sender, const auto&) {
                        const auto item = sender.template as<WUX::Controls::MenuFlyoutItem>();
                        const auto root = WUX::Media::VisualTreeHelper::GetChild(item, 0).as<FrameworkElement>();
                        const auto host = root.FindName(L"IconContent").as<ContentPresenter>();
                        WUX::Controls::Image artwork;
                        artwork.Source(source);
                        ::Microsoft::Terminal::BindAgentIconTheme(artwork, source);
                        artwork.Width(16);
                        artwork.Height(16);
                        artwork.Stretch(WUX::Media::Stretch::Uniform);
                        artwork.IsHitTestVisible(false);
                        Automation::AutomationProperties::SetAccessibilityView(artwork, Automation::Peers::AccessibilityView::Raw);
                        host.Content(artwork);
                        _agentPaneLog("New-tab SVG image presented: " + winrt::to_string(source.UriSource().AbsoluteUri()), AgentPaneLogLevel::Debug);
                    });
                }
            }
        }

        if (profile.Guid() == _settings.GlobalSettings().DefaultProfile())
        {
            // Contrast the default profile with others in font weight.
            profileMenuItem.FontWeight(FontWeights::Bold());
        }

        auto newTabRun = WUX::Documents::Run();
        newTabRun.Text(RS_(L"NewTabRun/Text"));
        auto newPaneRun = WUX::Documents::Run();
        newPaneRun.Text(RS_(L"NewPaneRun/Text"));
        newPaneRun.FontStyle(FontStyle::Italic);
        auto newWindowRun = WUX::Documents::Run();
        newWindowRun.Text(RS_(L"NewWindowRun/Text"));
        newWindowRun.FontStyle(FontStyle::Italic);
        auto elevatedRun = WUX::Documents::Run();
        elevatedRun.Text(RS_(L"ElevatedRun/Text"));
        elevatedRun.FontStyle(FontStyle::Italic);

        auto textBlock = WUX::Controls::TextBlock{};
        textBlock.Inlines().Append(newTabRun);
        textBlock.Inlines().Append(WUX::Documents::LineBreak{});
        textBlock.Inlines().Append(newPaneRun);
        textBlock.Inlines().Append(WUX::Documents::LineBreak{});
        textBlock.Inlines().Append(newWindowRun);
        textBlock.Inlines().Append(WUX::Documents::LineBreak{});
        textBlock.Inlines().Append(elevatedRun);

        auto toolTip = WUX::Controls::ToolTip{};
        toolTip.Content(textBlock);
        WUX::Controls::ToolTipService::SetToolTip(profileMenuItem, toolTip);

        profileMenuItem.Click([profileIndex, weakThis{ get_weak() }](auto&&, auto&&) {
            if (auto page{ weakThis.get() })
            {
                TraceLoggingWrite(
                    g_hTerminalAppProvider,
                    "NewTabMenuItemClicked",
                    TraceLoggingDescription("Event emitted when an item from the new tab menu is invoked"),
                    TraceLoggingValue(page->NumberOfTabs(), "TabCount", "The count of tabs currently opened in this window"),
                    TraceLoggingValue("Profile", "ItemType", "The type of item that was clicked in the new tab menu"),
                    TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                    TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));

                NewTerminalArgs newTerminalArgs{ profileIndex };
                page->_OpenNewTerminalViaDropdown(newTerminalArgs);
            }
        });

        // Using the static method on the base class seems to do what we want in terms of placement.
        WUX::Controls::Primitives::FlyoutBase::SetAttachedFlyout(profileMenuItem, _CreateRunAsAdminFlyout(profileIndex));

        // Since we are not setting the ContextFlyout property of the item we have to handle the ContextRequested event
        // and rely on the base class to show our menu.
        profileMenuItem.ContextRequested([profileMenuItem](auto&&, auto&&) {
            WUX::Controls::Primitives::FlyoutBase::ShowAttachedFlyout(profileMenuItem);
        });

        return profileMenuItem;
    }

    // Method Description:
    // - This method creates a flyout menu item for a given action
    //   It makes sure to set the correct icon, keybinding, and click-action.
    WUX::Controls::MenuFlyoutItem TerminalPage::_CreateNewTabFlyoutAction(const winrt::hstring& actionId, const winrt::hstring& iconPathOverride)
    {
        auto actionMenuItem = WUX::Controls::MenuFlyoutItem{};
        const auto action{ _settings.ActionMap().GetActionByID(actionId) };
        const auto actionKeyChord{ _settings.ActionMap().GetKeyBindingForAction(actionId) };

        if (actionKeyChord)
        {
            _SetAcceleratorForMenuItem(actionMenuItem, actionKeyChord);
        }

        actionMenuItem.Text(action.Name());

        // If a custom icon path has been specified, set it as the icon for
        // this flyout item. Otherwise, if an icon is set for this action, set that icon
        // for this flyout item.
        const auto& iconPath = iconPathOverride.empty() ? action.Icon().Resolved() : iconPathOverride;
        if (!iconPath.empty())
        {
            const auto icon = _CreateNewTabFlyoutIcon(iconPath);
            actionMenuItem.Icon(icon);
        }

        actionMenuItem.Click([action, weakThis{ get_weak() }](auto&&, auto&&) {
            if (auto page{ weakThis.get() })
            {
                TraceLoggingWrite(
                    g_hTerminalAppProvider,
                    "NewTabMenuItemClicked",
                    TraceLoggingDescription("Event emitted when an item from the new tab menu is invoked"),
                    TraceLoggingValue(page->NumberOfTabs(), "TabCount", "The count of tabs currently opened in this window"),
                    TraceLoggingValue("Action", "ItemType", "The type of item that was clicked in the new tab menu"),
                    TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                    TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));

                page->_actionDispatch->DoAction(action.ActionAndArgs());
            }
        });

        return actionMenuItem;
    }

    // Method Description:
    // - Helper method to create an IconElement that can be passed to MenuFlyoutItems and
    //   MenuFlyoutSubItems
    IconElement TerminalPage::_CreateNewTabFlyoutIcon(const winrt::hstring& iconSource)
    {
        if (iconSource.empty())
        {
            return nullptr;
        }

        auto icon = UI::IconPathConverter::IconWUX(iconSource);
        if (std::wstring_view{ iconSource }.starts_with(L"ms-appx:///AgentIcons/"))
        {
            _agentPaneLog("New-tab agent icon: " + winrt::to_string(iconSource) +
                              " control=" + winrt::to_string(winrt::get_class_name(icon)),
                          AgentPaneLogLevel::Debug);
            if (const auto image = icon.try_as<winrt::MUX::Controls::ImageIcon>())
            {
                if (const auto svg = image.Source().try_as<winrt::Windows::UI::Xaml::Media::Imaging::SvgImageSource>())
                {
                    svg.Opened([iconSource](auto&&, auto&&) {
                        _agentPaneLog("New-tab agent SVG loaded: " + winrt::to_string(iconSource), AgentPaneLogLevel::Debug);
                    });
                    svg.OpenFailed([iconSource](auto&&, auto&& args) {
                        _agentPaneLog("New-tab agent SVG failed: " + winrt::to_string(iconSource) +
                                      " status=" + std::to_string(static_cast<int>(args.Status())));
                        LOG_HR_MSG(E_FAIL, "New-tab agent SVG failed to load");
                    });
                }
            }
        }
        Automation::AutomationProperties::SetAccessibilityView(icon, Automation::Peers::AccessibilityView::Raw);

        return icon;
    }

    // Function Description:
    // Called when the openNewTabDropdown keybinding is used.
    // Shows the dropdown flyout.
    void TerminalPage::_OpenNewTabDropdown()
    {
        _newTabButton.Flyout().ShowAt(_newTabButton);
    }

    void TerminalPage::_OpenNewTerminalViaDropdown(const NewTerminalArgs newTerminalArgs)
    {
        // if alt is pressed, open a pane
        const auto window = CoreWindow::GetForCurrentThread();
        const auto rAltState = window.GetKeyState(VirtualKey::RightMenu);
        const auto lAltState = window.GetKeyState(VirtualKey::LeftMenu);
        const auto altPressed = WI_IsFlagSet(lAltState, CoreVirtualKeyStates::Down) ||
                                WI_IsFlagSet(rAltState, CoreVirtualKeyStates::Down);

        const auto shiftState{ window.GetKeyState(VirtualKey::Shift) };
        const auto rShiftState = window.GetKeyState(VirtualKey::RightShift);
        const auto lShiftState = window.GetKeyState(VirtualKey::LeftShift);
        const auto shiftPressed{ WI_IsFlagSet(shiftState, CoreVirtualKeyStates::Down) ||
                                 WI_IsFlagSet(lShiftState, CoreVirtualKeyStates::Down) ||
                                 WI_IsFlagSet(rShiftState, CoreVirtualKeyStates::Down) };

        const auto ctrlState{ window.GetKeyState(VirtualKey::Control) };
        const auto rCtrlState = window.GetKeyState(VirtualKey::RightControl);
        const auto lCtrlState = window.GetKeyState(VirtualKey::LeftControl);
        const auto ctrlPressed{ WI_IsFlagSet(ctrlState, CoreVirtualKeyStates::Down) ||
                                WI_IsFlagSet(rCtrlState, CoreVirtualKeyStates::Down) ||
                                WI_IsFlagSet(lCtrlState, CoreVirtualKeyStates::Down) };

        // Check for DebugTap
        auto debugTap = this->_settings.GlobalSettings().DebugFeaturesEnabled() &&
                        WI_IsFlagSet(lAltState, CoreVirtualKeyStates::Down) &&
                        WI_IsFlagSet(rAltState, CoreVirtualKeyStates::Down);

        const auto dispatchToElevatedWindow = ctrlPressed && !IsRunningElevated();

        _OpenNewTerminalViaDropdown(newTerminalArgs, altPressed, shiftPressed, dispatchToElevatedWindow, debugTap);
    }

    void TerminalPage::_OpenNewTerminalViaDropdown(const NewTerminalArgs newTerminalArgs,
                                                   const bool altPressed,
                                                   const bool shiftPressed,
                                                   const bool dispatchToElevatedWindow,
                                                   const bool debugTap)
    {
        auto sessionType = "";
        if ((shiftPressed || dispatchToElevatedWindow) && !debugTap)
        {
            // Manually fill in the evaluated profile.
            if (newTerminalArgs.ProfileIndex() != nullptr)
            {
                // We want to promote the index to a GUID because there is no "launch to profile index" command.
                const auto profile = _settings.GetProfileForArgs(newTerminalArgs);
                if (profile)
                {
                    newTerminalArgs.Profile(::Microsoft::Console::Utils::GuidToString(profile.Guid()));
                    newTerminalArgs.StartingDirectory(_evaluatePathForCwd(profile.EvaluatedStartingDirectory()));
                }
            }

            if (dispatchToElevatedWindow)
            {
                _OpenElevatedWT(newTerminalArgs);
                sessionType = "ElevatedWindow";
            }
            else
            {
                _OpenNewWindow(newTerminalArgs);
                sessionType = "Window";
            }
        }
        else
        {
            const auto split = altPressed && !debugTap;
            const auto contentArgs = split ?
                                         _PrepareSplitDirectory(_GetFocusedTabImpl(), newTerminalArgs, false) :
                                         newTerminalArgs.as<INewContentArgs>();
            const auto previousSource = std::exchange(_sidebarLaunchSource,
                                                      _isVerticalLayout && _isVerticalRailVisible && _startupActionReplayDepth == 0 ? (split ? "split" : "plus") : "other");
            auto restoreSource = wil::scope_exit([&]() noexcept { _sidebarLaunchSource = previousSource; });
            const auto newPane = _MakePane(contentArgs);
            restoreSource.reset();
            // If the newTerminalArgs caused us to open an elevated window
            // instead of creating a pane, it may have returned nullptr. Just do
            // nothing then.
            if (!newPane)
            {
                return;
            }
            if (split)
            {
                this->_SplitPane(_GetFocusedTabImpl(),
                                 SplitDirection::Automatic,
                                 0.5f,
                                 newPane);
                sessionType = "Pane";
            }
            else
            {
                if (_CreateNewTabFromPane(newPane) && _isVerticalLayout)
                {
                    _ClearTabSearch();
                }
                sessionType = "Tab";
            }
        }

        TraceLoggingWrite(
            g_hTerminalAppProvider,
            "NewTabMenuCreatedNewTerminalSession",
            TraceLoggingDescription("Event emitted when a new terminal was created via the new tab menu"),
            TraceLoggingUInt32(NumberOfTabs(), "NewTabCount", "The count of tabs currently opened in this window"),
            TraceLoggingValue(sessionType, "SessionType", "The type of session that was created"),
            TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
            TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
    }

    std::wstring TerminalPage::_evaluatePathForCwd(const std::wstring_view path)
    {
        return Utils::EvaluateStartingDirectory(_WindowProperties.VirtualWorkingDirectory(), path);
    }

    // Method Description:
    // - Creates a new connection based on the profile settings
    // Arguments:
    // - the profile we want the settings from
    // - the terminal settings
    // Return value:
    // - the desired connection
    TerminalConnection::ITerminalConnection TerminalPage::_CreateConnectionFromSettings(Profile profile,
                                                                                        IControlSettings settings,
                                                                                        const bool inheritCursor)
    {
        static const auto textMeasurement = [&]() -> std::wstring_view {
            switch (_settings.GlobalSettings().TextMeasurement())
            {
            case TextMeasurement::Graphemes:
                return L"graphemes";
            case TextMeasurement::Wcswidth:
                return L"wcswidth";
            case TextMeasurement::Console:
                return L"console";
            default:
                return {};
            }
        }();
        static const auto ambiguousIsWide = [&]() -> bool {
            return _settings.GlobalSettings().AmbiguousWidth() == AmbiguousWidth::Wide;
        }();

        TerminalConnection::ITerminalConnection connection{ nullptr };
        bool managedAgent = false;

        auto connectionType = profile.ConnectionType();
        Windows::Foundation::Collections::ValueSet valueSet;

        if (connectionType == TerminalConnection::AzureConnection::ConnectionType() &&
            TerminalConnection::AzureConnection::IsAzureConnectionAvailable())
        {
            connection = TerminalConnection::AzureConnection{};
            valueSet = TerminalConnection::ConptyConnection::CreateSettings(winrt::hstring{},
                                                                            L".",
                                                                            L"Azure",
                                                                            false,
                                                                            L"",
                                                                            nullptr,
                                                                            settings.InitialRows(),
                                                                            settings.InitialCols(),
                                                                            winrt::guid(),
                                                                            profile.Guid());
        }

        else
        {
            auto settingsInternal{ winrt::get_self<Settings::TerminalSettings>(settings) };
            managedAgent = settingsInternal->UsesManagedAgentCommand();
            auto environment = settingsInternal->EnvironmentVariables();
            HRESULT startupError = S_OK;
            winrt::hstring startupErrorMessage;
            if (settingsInternal->UsesManagedAgentCommand())
            {
                try
                {
                    settingsInternal->Commandline(winrt::hstring{
                        settingsInternal->NativeAgentSessionId().empty() ?
                            ::Microsoft::Terminal::AgentProfiles::Command(profile, true) :
                            ::Microsoft::Terminal::AgentProfiles::ResumeCommand(profile, settingsInternal->NativeAgentSessionId(), true) });
                }
                catch (const wil::ResultException& e)
                {
                    startupError = e.GetErrorCode();
                    if (const auto message = e.GetFailureInfo().pszMessage)
                    {
                        startupErrorMessage = message;
                    }
                }
                catch (const winrt::hresult_error& e)
                {
                    startupError = e.code();
                    startupErrorMessage = e.message();
                }
                catch (...)
                {
                    startupError = wil::ResultFromCaughtException();
                    startupErrorMessage = winrt::hresult_error{ startupError }.message();
                }
                LOG_IF_FAILED(startupError);
            }

            // Update the path to be relative to whatever our CWD is.
            //
            // Refer to the examples in
            // https://en.cppreference.com/w/cpp/filesystem/path/append
            //
            // We need to do this here, to ensure we tell the ConptyConnection
            // the correct starting path. If we're being invoked from another
            // terminal instance (e.g. `wt -w 0 -d .`), then we have switched our
            // CWD to the provided path. We should treat the StartingDirectory
            // as relative to the current CWD.
            //
            // The connection must be informed of the current CWD on
            // construction, because the connection might not spawn the child
            // process until later, on another thread, after we've already
            // restored the CWD to its original value.
            auto newWorkingDirectory{ _evaluatePathForCwd(settings.StartingDirectory()) };
            if (settingsInternal->UsesManagedAgentCommand())
            {
                const std::filesystem::path path{ newWorkingDirectory.empty() ? L"." : newWorkingDirectory };
                newWorkingDirectory = std::filesystem::absolute(path).wstring();
            }
            connection = TerminalConnection::ConptyConnection{};
            valueSet = TerminalConnection::ConptyConnection::CreateSettings(settings.Commandline(),
                                                                            newWorkingDirectory,
                                                                            settings.StartingTitle(),
                                                                            settingsInternal->ReloadEnvironmentVariables(),
                                                                            _WindowProperties.VirtualEnvVars(),
                                                                            environment,
                                                                            settings.InitialRows(),
                                                                            settings.InitialCols(),
                                                                            winrt::guid(),
                                                                            profile.Guid());

            if (FAILED(startupError))
            {
                // Defer the failure until Start so the pane can display it without launching a process.
                valueSet.Insert(L"startupError", Windows::Foundation::PropertyValue::CreateInt32(startupError));
                valueSet.Insert(L"startupErrorMessage", Windows::Foundation::PropertyValue::CreateString(startupErrorMessage));
            }

            if (inheritCursor)
            {
                valueSet.Insert(L"inheritCursor", Windows::Foundation::PropertyValue::CreateBoolean(true));
            }
        }

        if (!textMeasurement.empty())
        {
            valueSet.Insert(L"textMeasurement", Windows::Foundation::PropertyValue::CreateString(textMeasurement));
        }
        if (ambiguousIsWide)
        {
            valueSet.Insert(L"ambiguousIsWide", Windows::Foundation::PropertyValue::CreateBoolean(true));
        }

        if (const auto id = settings.SessionId(); id != winrt::guid{})
        {
            valueSet.Insert(L"sessionId", Windows::Foundation::PropertyValue::CreateGuid(id));
        }

        connection.Initialize(valueSet);
        const auto agentId = managedAgent ? AgentSessionTelemetry::AgentId(winrt::to_string(profile.AgentProfileId())) : "none";
        const auto defaultProfile = profile.Guid() == _settings.GlobalSettings().DefaultProfile();
        if (managedAgent && std::string_view{ _sidebarLaunchSource } != "other")
        {
            const auto source = _sidebarLaunchSource;
            auto sent = std::make_shared<std::atomic<bool>>(false);
            connection.StateChanged([source, agentId, defaultProfile, sent](const auto& sender, auto&&) {
                if (sender.State() == TerminalConnection::ConnectionState::Connected && !sent->exchange(true))
                {
                    TraceLoggingWrite(
                        g_hTerminalAppProvider,
                        "SidebarAgentStarted",
                        TraceLoggingString(source, "source"),
                        TraceLoggingString(agentId, "profile"),
                        TraceLoggingBool(defaultProfile, "IsDefaultProfile"),
                        TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                        TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
                }
            });
        }

        TraceLoggingWrite(
            g_hTerminalAppProvider,
            "ConnectionCreated",
            TraceLoggingDescription("Event emitted upon the creation of a connection"),
            TraceLoggingGuid(connectionType, "ConnectionTypeGuid", "The type of the connection"),
            TraceLoggingGuid(profile.Guid(), "ProfileGuid", "The profile's GUID"),
            TraceLoggingGuid(connection.SessionId(), "SessionGuid", "The WT_SESSION's GUID"),
            TraceLoggingString(_sidebarLaunchSource, "LaunchSource"),
            TraceLoggingString(managedAgent ? "agent" : "shell", "ProfileKind"),
            TraceLoggingString(agentId, "AgentId"),
            TraceLoggingBool(defaultProfile, "IsDefaultProfile"),
            TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
            TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));

        return connection;
    }

    TerminalConnection::ITerminalConnection TerminalPage::_duplicateConnectionForRestart(const TerminalApp::TerminalPaneContent& paneContent)
    {
        if (paneContent == nullptr)
        {
            return nullptr;
        }

        const auto& control{ paneContent.GetTermControl() };
        if (control == nullptr)
        {
            return nullptr;
        }
        const auto& connection = control.Connection();
        auto profile{ paneContent.GetProfile() };

        Settings::TerminalSettingsCreateResult controlSettings{ nullptr };

        if (profile)
        {
            // TODO GH#5047 If we cache the NewTerminalArgs, we no longer need to do this.
            profile = GetClosestProfileForDuplicationOfProfile(profile);
            controlSettings = Settings::TerminalSettings::CreateWithProfile(_settings, profile);
            if (::Microsoft::Terminal::Settings::Model::AgentRegistry::AgentIdEquals(
                    winrt::get_self<ContentManager>(_manager)->NativeAgentProviderId(control.ContentId()), profile.AgentProfileId()))
            {
                controlSettings.DefaultSettings()->NativeAgentSessionId(
                    winrt::get_self<TerminalPaneContent>(paneContent)->NativeAgentSessionId());
            }
            controlSettings.DefaultSettings()->UsesManagedAgentCommand(
                controlSettings.DefaultSettings()->UsesManagedAgentCommand() &&
                winrt::get_self<Settings::TerminalSettings>(control.Settings())->UsesManagedAgentCommand());

            // Replace the Starting directory with the CWD, if given
            const auto workingDirectory = control.WorkingDirectory();
            if (Utils::IsValidDirectory(workingDirectory.c_str()))
            {
                controlSettings.DefaultSettings()->StartingDirectory(workingDirectory);
            }

            // To facilitate restarting defterm connections: grab the original
            // commandline out of the connection and shove that back into the
            // settings.
            if (const auto& conpty{ connection.try_as<TerminalConnection::ConptyConnection>() })
            {
                controlSettings.DefaultSettings()->Commandline(conpty.Commandline());
            }
        }

        return _CreateConnectionFromSettings(profile, *controlSettings.DefaultSettings(), true);
    }

    // Method Description:
    // - Called when the settings button is clicked. Launches a background
    //   thread to open the settings file in the default JSON editor.
    // Arguments:
    // - <none>
    // Return Value:
    // - <none>
    void TerminalPage::_SettingsButtonOnClick(const IInspectable&,
                                              const RoutedEventArgs&)
    {
        const auto window = CoreWindow::GetForCurrentThread();

        // check alt state
        const auto rAltState{ window.GetKeyState(VirtualKey::RightMenu) };
        const auto lAltState{ window.GetKeyState(VirtualKey::LeftMenu) };
        const auto altPressed{ WI_IsFlagSet(lAltState, CoreVirtualKeyStates::Down) ||
                               WI_IsFlagSet(rAltState, CoreVirtualKeyStates::Down) };

        // check shift state
        const auto shiftState{ window.GetKeyState(VirtualKey::Shift) };
        const auto lShiftState{ window.GetKeyState(VirtualKey::LeftShift) };
        const auto rShiftState{ window.GetKeyState(VirtualKey::RightShift) };
        const auto shiftPressed{ WI_IsFlagSet(shiftState, CoreVirtualKeyStates::Down) ||
                                 WI_IsFlagSet(lShiftState, CoreVirtualKeyStates::Down) ||
                                 WI_IsFlagSet(rShiftState, CoreVirtualKeyStates::Down) };

        auto target{ SettingsTarget::SettingsUI };
        if (shiftPressed)
        {
            target = SettingsTarget::SettingsFile;
        }
        else if (altPressed)
        {
            target = SettingsTarget::DefaultsFile;
        }

        const auto targetAsString = [&target]() {
            switch (target)
            {
            case SettingsTarget::SettingsFile:
                return "SettingsFile";
            case SettingsTarget::DefaultsFile:
                return "DefaultsFile";
            case SettingsTarget::SettingsUI:
            default:
                return "UI";
            }
        }();

        TraceLoggingWrite(
            g_hTerminalAppProvider,
            "NewTabMenuItemClicked",
            TraceLoggingDescription("Event emitted when an item from the new tab menu is invoked"),
            TraceLoggingUInt32(NumberOfTabs(), "TabCount", "The count of tabs currently opened in this window"),
            TraceLoggingValue("Settings", "ItemType", "The type of item that was clicked in the new tab menu"),
            TraceLoggingValue(targetAsString, "SettingsTarget", "The target settings file or UI"),
            TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
            TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));

        _LaunchSettings(target);
    }

    // Method Description:
    // - Called when the command palette button is clicked. Opens the command palette.
    void TerminalPage::_CommandPaletteButtonOnClick(const IInspectable&,
                                                    const RoutedEventArgs&)
    {
        auto p = LoadCommandPalette();
        p.EnableCommandPaletteMode(CommandPaletteLaunchMode::Action);
        p.Visibility(Visibility::Visible);

        TraceLoggingWrite(
            g_hTerminalAppProvider,
            "NewTabMenuItemClicked",
            TraceLoggingDescription("Event emitted when an item from the new tab menu is invoked"),
            TraceLoggingUInt32(NumberOfTabs(), "TabCount", "The count of tabs currently opened in this window"),
            TraceLoggingValue("CommandPalette", "ItemType", "The type of item that was clicked in the new tab menu"),
            TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
            TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
    }

    // Method Description:
    // - Called when the about button is clicked. See _ShowAboutDialog for more info.
    // Arguments:
    // - <unused>
    // Return Value:
    // - <none>
    void TerminalPage::_AboutButtonOnClick(const IInspectable&,
                                           const RoutedEventArgs&)
    {
        _ShowAboutDialog();

        TraceLoggingWrite(
            g_hTerminalAppProvider,
            "NewTabMenuItemClicked",
            TraceLoggingDescription("Event emitted when an item from the new tab menu is invoked"),
            TraceLoggingUInt32(NumberOfTabs(), "TabCount", "The count of tabs currently opened in this window"),
            TraceLoggingValue("About", "ItemType", "The type of item that was clicked in the new tab menu"),
            TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
            TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
    }

    // (Window-level bottom bar — click handlers above target the active
    // tab's AgentPaneContent. AgentPaneContent::StateChanged fires when
    // a tab's autofix/sessions/position state mutates; the page subscribes
    // via _WireAgentPaneEvents and refreshes the bar when the firing pane
    // is on the active tab.)

    // Inbound event from WTA carrying an autofix_state update. Routed
    // by `tab_id` from the JSON to that tab's AgentPaneContent. Pages
    // (or tabs) without a matching AgentPaneContent no-op.
    void TerminalPage::OnAutofixStateChanged(hstring eventJson)
    {
        Json::Value evt;
        Json::CharReaderBuilder rb;
        std::istringstream ss(winrt::to_string(eventJson));
        std::string errs;
        if (!Json::parseFromStream(rb, ss, &evt, &errs))
        {
            return;
        }
        const auto& params = evt["params"];
        if (!params.isObject() || !params.isMember("state"))
        {
            return;
        }
        const auto stateStr = params["state"].asString();

        using AS = winrt::TerminalApp::implementation::AgentPaneContent::AutofixState;
        AS state = AS::Idle;
        if (stateStr == "pending")
        {
            state = AS::Pending;
#if defined(WT_BRANDING_RELEASE)
            constexpr uint8_t branding = 3;
#elif defined(WT_BRANDING_PREVIEW)
            constexpr uint8_t branding = 2;
#elif defined(WT_BRANDING_CANARY)
            constexpr uint8_t branding = 1;
#else
            constexpr uint8_t branding = 0;
#endif
            TraceLoggingWrite(
                g_hTerminalAppProvider,
                "ErrorDetected",
                TraceLoggingDescription("Event emitted when an error is auto-detected in a terminal pane"),
                TraceLoggingValue(branding, "Branding"),
                TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
        }
        else if (stateStr == "review")
            state = AS::Review;
        else if (stateStr == "detected")
            state = AS::Detected;
        else if (stateStr == "cleared")
            state = AS::Idle;

        const auto pickStr = [&](const char* key) -> winrt::hstring {
            if (params.isMember(key) && params[key].isString())
            {
                return winrt::to_hstring(params[key].asString());
            }
            return {};
        };
        const auto paneId = pickStr("pane_id");
        const auto summary = pickStr("summary");
        const auto fixPreview = pickStr("fix_preview");
        const auto hotkeyHint = pickStr("hotkey_hint");
        const auto suggestionTitle = pickStr("suggestion_title");

        // Route by tab_id if present. Falls back to all tabs (no
        // routing) when wta omits it; in that case the event is
        // broadcast — last-write-wins.
        const auto tabId = pickStr("tab_id");
        if (!tabId.empty())
        {
            if (const auto tab = _FindTabByStableId(tabId))
            {
                if (const auto content = tab->FindAgentPaneContent())
                {
                    if (const auto impl = winrt::get_self<winrt::TerminalApp::implementation::AgentPaneContent>(content))
                    {
                        impl->ApplyAutofixState(state, paneId, summary, fixPreview, hotkeyHint, suggestionTitle);
                    }
                }
            }
            return;
        }
        // No tab_id — fan out to every agent pane in this window.
        for (const auto& t : _tabs)
        {
            if (auto tabImpl = _GetTabImpl(t))
            {
                if (const auto content = tabImpl->FindAgentPaneContent())
                {
                    if (const auto impl = winrt::get_self<winrt::TerminalApp::implementation::AgentPaneContent>(content))
                    {
                        impl->ApplyAutofixState(state, paneId, summary, fixPreview, hotkeyHint, suggestionTitle);
                    }
                }
            }
        }
    }

    // Inbound event from WTA: {method:"agent_status", params:{name,version,model,state}}.
    // Find the agent leaf and forward the values to AgentPaneContent so the
    // XAML bar can refresh its label / future status indicator.
    void TerminalPage::OnAgentStatusChanged(hstring eventJson)
    {
        Json::Value evt;
        Json::CharReaderBuilder rb;
        std::istringstream ss(winrt::to_string(eventJson));
        std::string errs;
        if (!Json::parseFromStream(rb, ss, &evt, &errs))
        {
            return;
        }

        const auto& params = evt["params"];
        if (!params.isObject())
        {
            return;
        }

        const auto pickStr = [&](const char* key) -> winrt::hstring {
            if (!params.isMember(key))
            {
                return {};
            }
            const auto& v = params[key];
            if (v.isString())
            {
                return winrt::to_hstring(v.asString());
            }
            return {};
        };
        const auto name = pickStr("name");
        const auto version = pickStr("version");
        const auto model = pickStr("model");
        const auto state = pickStr("state");
        const auto backend = pickStr("backend");
        const auto statusTabId = pickStr("tab_id");
        if (_receivingContentTransfer && statusTabId == _receivingContentTransfer->sourceTab->StableId())
        {
            return;
        }

        _agentPaneLog("OnAgentStatusChanged: payload=" + winrt::to_string(eventJson).substr(0, 600));

        // A transferred helper can still be starting while WT moves its
        // TermControl to another window. In that race, the one-shot
        // tab_renamed event precedes the helper's WT event subscription, so
        // its first status still carries the source StableId. Match that
        // temporary alias to the destination wrapper, then replay the rename
        // now that this status proves the helper listener is ready.
        winrt::com_ptr<Tab> statusTab;
        bool recoveredTransferredTab = false;
        if (!statusTabId.empty())
        {
            statusTab = _FindTabByStableId(statusTabId);
            if (statusTab)
            {
                if (const auto content = statusTab->FindAgentPaneContent())
                {
                    const auto impl = winrt::get_self<implementation::AgentPaneContent>(content);
                    // Kept tabs retain their StableId, but a helper that missed
                    // the restore event still needs its new window identity.
                    recoveredTransferredTab = impl->TransferSourceTabId() == statusTabId;
                }
            }
            else
            {
                for (const auto& candidate : _tabs)
                {
                    const auto candidateImpl = _GetTabImpl(candidate);
                    if (!candidateImpl)
                    {
                        continue;
                    }
                    const auto content = candidateImpl->FindAgentPaneContent();
                    if (!content)
                    {
                        continue;
                    }
                    const auto contentImpl = winrt::get_self<winrt::TerminalApp::implementation::AgentPaneContent>(content);
                    if (contentImpl->TransferSourceTabId() == statusTabId)
                    {
                        statusTab = candidateImpl;
                        recoveredTransferredTab = true;
                        break;
                    }
                }
            }
        }

        const auto effectiveStatusTabId = statusTab ? statusTab->StableId() : statusTabId;
        if (recoveredTransferredTab)
        {
            Json::Value renameParams;
            renameParams["old_tab_id"] = winrt::to_string(statusTabId);
            renameParams["new_tab_id"] = winrt::to_string(effectiveStatusTabId);
            renameParams["window_id"] = std::to_string(_WindowProperties.WindowId());
            _agentPaneLog(
                std::string{ "OnAgentStatusChanged: replaying tab_renamed after helper readiness old=" } +
                winrt::to_string(statusTabId) + " new=" + winrt::to_string(effectiveStatusTabId));
            _RaiseProtocolEvent("tab_renamed", renameParams);
            if (const auto content = statusTab->FindAgentPaneContent())
            {
                if (const auto contentImpl = winrt::get_self<winrt::TerminalApp::implementation::AgentPaneContent>(content))
                {
                    contentImpl->ClearTransferSourceTabId();
                }
            }
        }

        // If WTA signals a new agent selection (e.g. from FRE or preflight),
        // persist it to settings so the next launch uses the same agent.
        // BUT: never let a tab that the user pinned to a per-tab agent
        // write that choice back to the global default — otherwise picking
        // Gemini for one tab would silently change every other (non-pinned)
        // tab's default. Tabs without an override still persist (legacy FRE
        // behavior); a missing tab_id (broadcast context) also persists.
        const auto selectedAgent = pickStr("selected_agent");
        bool emittingTabHasOverride = false;
        if (statusTab)
        {
            emittingTabHasOverride = statusTab->HasAgentOverride();
        }
        if (!selectedAgent.empty() && !emittingTabHasOverride)
        {
            const auto& globals = _settings.GlobalSettings();
            if (globals.AcpAgent() != selectedAgent)
            {
                globals.AcpAgent(selectedAgent);
                globals.ClearAgentPaneYoloModeIfUnavailableDefault();
                // Update the snapshot so settings reconciliation (triggered by
                // the file-watcher after WriteSettingsToDisk) sees no diff
                // and does not rebind a helper that already connected to the
                // selected Agent.
                _lastAgentSettings.acpAgent = std::wstring{ selectedAgent };
                try
                {
                    _settings.WriteSettingsToDisk();
                }
                catch (...)
                {
                    LOG_CAUGHT_EXCEPTION();
                }
                _agentPaneLog("OnAgentStatusChanged: persisted acpAgent=" + winrt::to_string(selectedAgent));
            }
        }
        // Sync this agent's process-wide model-list cache. The Settings UI's
        // AIAgentsViewModel reads from this on construction, so any new
        // dropdown opened after this point sees the freshest list.
        const auto agentIdSpecified = params.isMember("agent_id");
        const auto agentId = pickStr("agent_id");
        if (statusTab && agentIdSpecified)
        {
            statusTab->AgentCurrentId(agentId);
        }
        const bool usesHostCatalog =
            ::Microsoft::Terminal::AcpModels::StatusUsesHostCatalog(params);
        if (usesHostCatalog && state == L"connected" && !agentId.empty())
        {
            const auto catalog = ::Microsoft::Terminal::AcpModels::ParseModelCatalog(
                params,
                { .excludeCustomSelectionIds = true });
            if (catalog)
            {
                _agentPaneLog("OnAgentStatusChanged: parsed available_models has " +
                              std::to_string(catalog->availableModels.size()) + " entries");
                std::vector<winrt::Microsoft::Terminal::Settings::Model::AcpModelInfo> entries;
                entries.reserve(catalog->availableModels.size());
                for (const auto& model : catalog->availableModels)
                {
                    entries.push_back(winrt::Microsoft::Terminal::Settings::Model::AcpModelInfo{
                        winrt::to_hstring(model.id),
                        winrt::to_hstring(model.name),
                        winrt::to_hstring(model.description) });
                }

                const auto currentId = catalog->currentModelId ?
                                           winrt::to_hstring(*catalog->currentModelId) :
                                           winrt::hstring{};
                const auto& globals = _settings.GlobalSettings();
                if (!entries.empty() || !_IsAgentByokConfigured(agentId, globals))
                {
                    winrt::Microsoft::Terminal::Settings::Model::AcpRuntimeState::Current()
                        .SetAvailableModels(
                            agentId,
                            winrt::single_threaded_vector(std::move(entries)).GetView(),
                            currentId);
                }
            }
        }

        // Full model catalogs are intentionally not placed on the helper
        // command line. Once this specific helper reports Connected without a
        // host catalog, deliver the credential-free catalogs over the existing
        // protocol event channel. Every Connected status resends the current
        // Yolo default/policy and Autofix state in case this helper missed a one-shot hot update
        // between argv capture and event subscription. Applying unchanged
        // values is idempotent and emits no follow-up status. The tab id scopes
        // the broadcast to the requesting helper; its follow-up status marks
        // the catalog ready and prevents a catalog response loop.
        const bool hostCatalogReady =
            params.isMember("host_catalog_ready") &&
            params["host_catalog_ready"].isBool() &&
            params["host_catalog_ready"].asBool();
        const bool helperNeedsRuntimeConfig = state == L"connected";
        const bool helperNeedsHostCatalog =
            usesHostCatalog && !hostCatalogReady && !agentId.empty();
        if (state == L"connected" &&
            !effectiveStatusTabId.empty() &&
            statusTab &&
            (helperNeedsRuntimeConfig || helperNeedsHostCatalog))
        {
            const auto& globals = _settings.GlobalSettings();
            auto runtimeConfig = _CaptureAgentRuntimeConfig();
            const auto binding = _ResolveAgentPaneSettingsBindingForTab(statusTab);
            const auto currentAgentId = agentId.empty() ?
                                            binding.agentId :
                                            std::wstring{ agentId };
            runtimeConfig.yoloEnabled = AgentYoloPolicy::ShouldRequestAutomaticEnable(
                runtimeConfig.yoloEnabled,
                runtimeConfig.yoloPolicyBlocked,
                runtimeConfig.defaultAgentId,
                currentAgentId);
            auto config = helperNeedsRuntimeConfig ?
                              _BuildAgentReadyRuntimeConfigPayload(
                                  winrt::to_string(effectiveStatusTabId),
                                  std::to_string(_WindowProperties.WindowId()),
                                  runtimeConfig) :
                              Json::Value{ Json::objectValue };
            config["tab_id"] = winrt::to_string(effectiveStatusTabId);
            if (helperNeedsHostCatalog)
            {
                const auto customModels =
                    ::Microsoft::Terminal::CustomModels::CaptureCatalog(
                        globals.CustomModelProviders());
                config["target_agent_id"] = winrt::to_string(agentId);
                config["cloud_models"] = _CloudModelOptionsToJson(agentId);
                config["custom_models"] =
                    ::Microsoft::Terminal::CustomModels::CatalogToJson(customModels);
                config["custom_model_selection"] =
                    _FindSelectedCustomModel(globals) ?
                        winrt::to_string(globals.CustomModelSelection()) :
                        std::string{};
            }
            _agentPaneLog("OnAgentStatusChanged: delivering helper runtime config over protocol");
            _RaiseProtocolEvent("agent_config_changed", config);
        }

        // Route by tab_id when present; otherwise fan out to every
        // agent pane in this window (e.g. settings broadcasts).
        const auto tabId = statusTabId;
        const auto update = [&](const winrt::com_ptr<Tab>& tabImpl) {
            if (const auto content = tabImpl->FindAgentPaneContent())
            {
                const auto impl = winrt::get_self<winrt::TerminalApp::implementation::AgentPaneContent>(content);
                const bool helperWasReady = impl->IsHelperEventReady();
                // UpdateAgentStatus also caches helper-event readiness. In
                // helper startup, subscribe_events precedes App construction
                // and every publish_agent_status call, so the first routed
                // status proves this pane can receive later settings events.
                content.UpdateAgentStatus(name, version, model, state, backend);
                if (!helperWasReady)
                {
                    // The user can open or switch this pane before the helper
                    // subscribes to WT protocol events. Re-send the locally
                    // applied state when the first agent_status proves the
                    // listener is ready, before a startup projection with the
                    // helper's default pane_open=false can re-stash it.
                    const std::string_view view = impl->IsSessionsView() ? "sessions" : "chat";
                    const bool paneOpen = !tabImpl->HasStashedAgentPane();
                    _RequestAgentStateForTab(tabImpl, view, paneOpen);

                    if (!_freAutoInstallTargetTabId.empty() &&
                        tabImpl->StableId() == _freAutoInstallTargetTabId)
                    {
                        if (agentId == L"copilot")
                        {
                            Json::Value installParams;
                            installParams["tab_id"] = winrt::to_string(tabImpl->StableId());
                            installParams["agent_id"] = "copilot";
                            _agentPaneLog(
                                "OnAgentStatusChanged: delivering one-shot FRE Copilot install request");
                            _RaiseProtocolEvent("fre_auto_install_selected_agent", installParams);
                        }
                        _freAutoInstallTargetTabId = {};
                    }
                }
            }
        };
        if (!tabId.empty())
        {
            if (statusTab)
            {
                update(statusTab);
            }
            return;
        }
        for (const auto& t : _tabs)
        {
            if (auto tabImpl = _GetTabImpl(t))
            {
                update(tabImpl);
            }
        }
    }

    // Inbound event from WTA:
    //   {method:"agent_state_changed", params:{view, pane_open}}
    //
    // **Single-writer handler** for all per-tab agent-pane UI state that
    // C++ caches as global per-pane state. wta is the sole owner of every
    // field carried here; we never write the mirrors from any other code
    // path (the lone exception is the pane-Closed handler, where wta is
    // dead and there is no one left to send projections). This is what
    // makes view-state / pane-visibility desync architecturally
    // impossible — a single writer means the mirrors can only ever
    // reflect wta's last reported snapshot.
    //
    // wta pushes this event whenever active-tab state changes:
    //   - `tab_changed` (active tab swap; via `project_active_tab_state`
    //     in `switch_tab_session`).
    //   - `set_agent_state` (C++-originated request; wta echoes back).
    //   - Esc out of agent session view, `/sessions` slash command,
    //     `load_session`, Ctrl+C×2 reset, and once at startup after
    //     `--initial-view`.
    //
    // Don't send anything back here. The mirror updates below are the
    // terminal state of the round-trip; emitting `set_agent_state` would
    // just bounce the same snapshot back.
    //
    // Future per-tab UI state plugs in as another field on `params` —
    // parse it here, update its mirror, no new IDL route or handler needed.
    void TerminalPage::OnAgentAvailabilityChanged(hstring eventJson)
    {
        Json::Value evt;
        Json::CharReaderBuilder rb;
        std::istringstream ss(winrt::to_string(eventJson));
        std::string errs;
        if (!Json::parseFromStream(rb, ss, &evt, &errs))
        {
            return;
        }

        const auto& params = evt["params"];
        if (!params.isObject() ||
            !params["agent_id"].isString() ||
            !params["tab_id"].isString())
        {
            return;
        }

        const auto agentId = winrt::to_hstring(params["agent_id"].asString());
        const auto tabId = winrt::to_hstring(params["tab_id"].asString());
        const auto tab = _FindTabByStableId(tabId);
        if (agentId.empty() || tabId.empty() || !tab)
        {
            return;
        }

        const auto& globals = _settings.GlobalSettings();
        if (!globals.EffectiveAgentSessionManagementEnabled())
        {
            return;
        }

        namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
        const auto binding = _ResolveAgentPaneSettingsBindingForTab(tab);
        if (!Reg::AgentIdEquals(binding.agentId, agentId))
        {
            return;
        }
        const auto allowed = std::ranges::any_of(Reg::FilteredAcpAgents(), [&](const auto& agent) {
            return Reg::AgentIdEquals(agent.id, agentId);
        });
        if (!allowed)
        {
            return;
        }

        _ReconcileAgentHooksAsync(
            AgentHooksReconciliationScope::SelectedAgent,
            std::wstring{ agentId });
    }

    void TerminalPage::OnAgentStateChanged(hstring eventJson)
    {
        Json::Value evt;
        Json::CharReaderBuilder rb;
        std::istringstream ss(winrt::to_string(eventJson));
        std::string errs;
        if (!Json::parseFromStream(rb, ss, &evt, &errs))
        {
            return;
        }
        const auto& params = evt["params"];
        if (!params.isObject())
        {
            return;
        }

        // Route by `tab_id`. wta always sends one with these snapshots.
        winrt::hstring tabId;
        if (params.isMember("tab_id") && params["tab_id"].isString())
        {
            tabId = winrt::to_hstring(params["tab_id"].asString());
        }
        if (tabId.empty())
        {
            // No routing info — drop silently. Each pane is tab-local; we
            // don't know which to update.
            _agentPaneLog("OnAgentStateChanged: missing tab_id, dropping");
            return;
        }
        const auto targetTab = _FindTabByStableId(tabId);
        if (!targetTab)
        {
            // Tab is unknown in this window — likely belongs to another window.
            return;
        }

        std::string logSuffix = " tab_id=" + winrt::to_string(tabId);

        std::optional<winrt::hstring> agentSessionId;
        if (params.isMember("agent_session_id"))
        {
            agentSessionId = params["agent_session_id"].isString() ?
                                 winrt::to_hstring(params["agent_session_id"].asString()) :
                                 winrt::hstring{};
        }
        std::optional<winrt::hstring> yoloControlOwner;
        if (params.isMember("yolo_control_owner"))
        {
            yoloControlOwner = params["yolo_control_owner"].isString() ?
                                   winrt::to_hstring(params["yolo_control_owner"].asString()) :
                                   winrt::hstring{};
        }

        std::optional<bool> wantOpen;
        if (params.isMember("pane_open") && params["pane_open"].isBool())
        {
            wantOpen = params["pane_open"].asBool();
            logSuffix += std::string{ " pane_open=" } + (*wantOpen ? "true" : "false");
        }
        std::optional<std::string> view;
        if (params.isMember("view") && params["view"].isString())
        {
            view = params["view"].asString();
            logSuffix += " view=" + *view;
        }
        // Before the first agent_status, the helper may not have subscribed
        // when C++ sent the user's latest pane/view intent. During that narrow
        // startup window, the locally applied physical state is authoritative;
        // applying the helper's default projection can undo an open/close or
        // view switch. The first status replays the physical state to WTA,
        // after which normal single-writer projections resume.
        if (const auto content = targetTab->FindAgentPaneContent())
        {
            const auto impl = winrt::get_self<implementation::AgentPaneContent>(content);
            if (!impl->IsHelperEventReady())
            {
                wantOpen.reset();
                view.reset();
                logSuffix += " pre_ready_local_state_authoritative";
            }
        }
        bool panePositionSpecified = false;
        std::optional<winrt::hstring> panePositionOverride;
        if (params.isMember("pane_position"))
        {
            if (params["pane_position"].isString())
            {
                const auto requested = winrt::to_hstring(params["pane_position"].asString());
                if (requested == L"left" || requested == L"right" ||
                    requested == L"up" || requested == L"bottom")
                {
                    panePositionSpecified = true;
                    panePositionOverride = requested;
                    logSuffix += " pane_position=" + winrt::to_string(requested);
                }
            }
            else if (params["pane_position"].isNull())
            {
                logSuffix += " pane_position=unchanged";
            }
        }
        std::optional<Json::Value> usage;
        if (params.isMember("usage"))
        {
            const auto& value = params["usage"];
            usage = value;
            logSuffix += value.isNull()   ? " usage=null" :
                         value.isObject() ? " usage=present" :
                                            " usage=invalid";
        }
        _agentPaneLog(std::string{ "OnAgentStateChanged:" } + logSuffix);

        // Cache the WTA-owned runtime override on the Tab before applying
        // pane_open. Creation and restoration below must use the position
        // carried by this same snapshot, not the global fallback.
        if (panePositionSpecified)
        {
            targetTab->AgentPanePositionOverride(panePositionOverride);
        }

        if (params.isMember("session_started"))
        {
            const auto start = AgentSessionTelemetry::Parse(params["session_started"]);
            if (!start)
            {
                _agentPaneLog("OnAgentStateChanged: invalid session-start telemetry payload");
            }
            else
            {
                const auto globals = _settings.GlobalSettings();
                const auto position = targetTab->EffectiveAgentPanePosition(globals.AgentPanePosition());
                const auto firstWindow = globals.FirstWindowPreference();
                const auto firstWindowName = firstWindow == Settings::Model::FirstWindowPreference::PersistedLayout ? "persistedLayout" :
                                             firstWindow == Settings::Model::FirstWindowPreference::PersistedLayoutAndContent ? "persistedLayoutAndContent" :
                                                                                                                     "defaultProfile";
#if defined(WT_BRANDING_RELEASE)
                constexpr uint8_t branding = 3;
#elif defined(WT_BRANDING_PREVIEW)
                constexpr uint8_t branding = 2;
#elif defined(WT_BRANDING_CANARY)
                constexpr uint8_t branding = 1;
#else
                constexpr uint8_t branding = 0;
#endif
                const uint8_t distribution = IsPackaged() ? 2 : (_settings.IsPortableMode() ? 1 : 0);
                TraceLoggingWrite(
                    g_hTerminalAppProvider,
                    "AgentSessionStarted",
                    TraceLoggingDescription("Effective settings snapshot after successful ACP session creation or load"),
                    TraceLoggingString(start->startId.c_str(), "StartId"),
                    TraceLoggingString(start->telemetrySessionId.c_str(), "TelemetrySessionId"),
                    TraceLoggingBool(targetTab->KeepRunning(), "KeepRunningEnabled"),
                    TraceLoggingWideString(targetTab->KeepRunningTelemetryId().c_str(), "KeepId"),
                    TraceLoggingString(start->kind, "StartKind"),
                    TraceLoggingString(start->agentId, "AgentId"),
                    TraceLoggingString(start->source, "AgentSource"),
                    TraceLoggingString(start->delegateAgentId, "DelegateAgentId"),
                    TraceLoggingString(start->modelSource, "ModelSource"),
                    TraceLoggingBool(globals.EffectiveAutoErrorDetectionEnabled(), "AutoErrorDetection"),
                    TraceLoggingBool(start->autofix && globals.EffectiveAutoFixEnabled(), "AutoFix"),
                    TraceLoggingBool(globals.EffectiveAgentSessionManagementEnabled(), "AgentSessionManagement"),
                    TraceLoggingWideString(AgentSessionTelemetry::Bucket<wchar_t>(std::wstring_view{ position }, { L"left", L"right", L"up", L"bottom" }, L"unknown"), "AgentPanePosition"),
                    TraceLoggingBool(globals.ShowTokenUsageAndCost(), "ShowTokenUsageAndCost"),
                    TraceLoggingBool(globals.TabLayout() == Settings::Model::TabLayout::Vertical, "VerticalTabs"),
                    TraceLoggingString(firstWindowName, "FirstWindowPreference"),
                    TraceLoggingString(start->automaticYolo, "AutomaticYolo"),
                    TraceLoggingBool(start->yoloPolicyBlocked, "YoloPolicyBlocked"),
                    TraceLoggingString(start->yoloControlOwner, "YoloControlOwner"),
                    TraceLoggingBool(globals.AiCoordinatorEnabled(), "CoordinatorConfigured"),
                    TraceLoggingWideString(AgentSessionTelemetry::Bucket<wchar_t>(std::wstring_view{ globals.AiConfirmationReadOps() }, { L"auto", L"prompt" }, L"unknown"), "ReadConfirmationConfigured"),
                    TraceLoggingWideString(AgentSessionTelemetry::Bucket<wchar_t>(std::wstring_view{ globals.AiConfirmationCreateOps() }, { L"auto", L"prompt" }, L"unknown"), "CreateConfirmationConfigured"),
                    TraceLoggingWideString(AgentSessionTelemetry::Bucket<wchar_t>(std::wstring_view{ globals.AiConfirmationInputOps() }, { L"auto", L"prompt" }, L"unknown"), "InputConfirmationConfigured"),
                    TraceLoggingString("user", "SessionMcpConfirmation"),
                    TraceLoggingValue(branding, "Branding"),
                    TraceLoggingValue(distribution, "Distribution"),
                    TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                    TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
                if (const auto pane = targetTab->FindAgentPaneContent(); pane && agentSessionId)
                {
                    winrt::get_self<AgentPaneContent>(pane)->SetTelemetrySessionId(*agentSessionId, winrt::to_hstring(start->telemetrySessionId));
                }
                if (const auto pending = _pendingSidebarResumeTelemetry.find(targetTab->StableId());
                    pending != _pendingSidebarResumeTelemetry.end() && agentSessionId)
                {
                    if (std::string_view{ start->kind } == "Load" && winrt::to_string(*agentSessionId) == pending->second.first)
                    {
                        _LogSidebarSessionResumed(pending->second.second, "agentPane", "loaded");
                        _pendingSidebarResumeTelemetry.erase(pending);
                    }
                    else if (std::string_view{ start->kind } == "New")
                    {
                        _pendingSidebarResumeTelemetry.erase(pending);
                    }
                }
            }
        }

        // Apply projected identity and view to the existing AgentPaneContent.
        if (const auto agentContent = targetTab->FindAgentPaneContent())
        {
            const auto impl = winrt::get_self<implementation::AgentPaneContent>(agentContent);
            if (agentSessionId.has_value())
            {
                agentContent.SetAgentSessionId(*agentSessionId);
                // Stamp the agent that owns this session at the moment it is
                // recorded. A save later compares it against the tab's current
                // agent, so a session left behind by `/agent` is never paired
                // with the agent that replaced it.
                impl->SetAgentSessionOwner(_GetAgentPaneIdentity(targetTab.get()));
            }
            if (params.isMember("telemetry_session_id"))
            {
                impl->SetTelemetrySessionId(
                    impl->AgentSessionId(),
                    winrt::to_hstring(AgentSessionTelemetry::ParseTelemetrySessionId(params["telemetry_session_id"])));
            }
            if (yoloControlOwner.has_value())
            {
                impl->SetYoloControlOwner(*yoloControlOwner);
            }
            if (view.has_value())
            {
                agentContent.SetSessionsView(*view == "sessions");
            }
        }

        // Apply pane_open as detach/reattach (NOT destroy/recreate). On
        // pane_open=false we detach the agent pane out of the tab's tree
        // and stash it on the Tab — the sibling terminal pane expands to
        // fill the recovered space, but the agent pane's TermControl +
        // conpty + wta-helper process stay alive in the stash. On
        // pane_open=true we re-attach the stash via SplitPane so the helper
        // keeps its ACP session and TUI history across toggles. The pane
        // is only truly destroyed when the tab itself closes (the Tab
        // destructor releases the stash) or by an explicit
        // `OnCloseAgentPaneRequested` (Ctrl+C×2 in TUI).
        if (wantOpen.has_value())
        {
            if (*wantOpen)
            {
                if (targetTab->HasStashedAgentPane())
                {
                    const auto splitDir = _AgentPanePositionToSplitDirection(
                        targetTab->EffectiveAgentPanePosition(_settings.GlobalSettings().AgentPanePosition()));
                    targetTab->RestoreStashedAgentPane(splitDir);
                }
                else if (!targetTab->FindAgentPane())
                {
                    // No pane on this tab yet — first toggle-open is the
                    // spawn path. View defaults to chat unless `view=sessions`.
                    const bool intoSessions = view.has_value() && *view == "sessions";

                    // Plan-C: consume any pending load-session hint for
                    // this tab. Set by `OnResumeInNewAgentTabRequested`
                    // when the user pressed Enter on a Historical/Ended
                    // row in session management view — the new helper boots straight into a
                    // `session/load` of the requested session id instead
                    // of creating a fresh session. One-shot: the entry
                    // is moved out and erased here so a later
                    // `agent_state_changed` for the same tab (e.g. a
                    // tab_changed echo) doesn't accidentally re-spawn.
                    std::string pendingSid;
                    std::string pendingCwd;
                    bool resumedPendingSession = false;
                    if (const auto it = _pendingLoadSessions.find(tabId); it != _pendingLoadSessions.end())
                    {
                        pendingSid = std::move(it->second.sessionId);
                        pendingCwd = std::move(it->second.cwd);
                        _pendingLoadSessions.erase(it);
                        resumedPendingSession = true;
                        _agentPaneLog("OnAgentStateChanged: consuming pending load_session for tab " + winrt::to_string(tabId));
                    }
                    _AutoCreateHiddenAgentPaneShared(targetTab, intoSessions, /*autoStash*/ false, pendingSid, pendingCwd);
                    if (resumedPendingSession)
                    {
                        _selectedTabItem(targetTab->TabViewItem());
                    }
                }
            }
            else
            {
                if (targetTab->FindAgentPane())
                {
                    // The agent pane is being hidden — drop any chip
                    // override so the chip doesn't stay pinned on a
                    // background pane while the agent is out of sight.
                    targetTab->SetAgentChipOverride(std::nullopt);
                    targetTab->StashAgentPane();
                }
            }
        }

        // Apply a per-tab `/move` override. A null projection means WTA has no
        // override to contribute; it must not erase the Tab's runtime mirror
        // after a helper restart. Never mutate GlobalSettings or other tabs.
        if (panePositionSpecified)
        {
            const auto panePosition = targetTab->EffectiveAgentPanePosition(
                _settings.GlobalSettings().AgentPanePosition());
            const auto agentPane = targetTab->FindAgentPane();
            const auto focusedTab = _GetFocusedTabImpl();
            const bool restoreAgentFocus = agentPane &&
                                           !agentPane->IsHidden() &&
                                           focusedTab &&
                                           focusedTab->StableId() == tabId &&
                                           targetTab->GetActivePane() == agentPane;
            bool repositioned = false;
            if (const auto rootPane = targetTab->GetRootPane())
            {
                repositioned = rootPane->RepositionAgentPane(_AgentPanePositionToSplitDirection(panePosition));
                if (repositioned)
                {
                    _RefreshTabStripPaneItems(targetTab);
                }
            }
            if (const auto agentContent = targetTab->FindAgentPaneContent())
            {
                agentContent.SetAgentPanePosition(_AgentPanePositionToContentPosition(panePosition));

                // RepositionAgentPane rebuilds the split's XAML visual tree,
                // which clears focus. `/move` originates in this TermControl,
                // so restore it after the next layout pass, but only if this
                // pane was focused before the move.
                if (repositioned && restoreAgentFocus)
                {
                    if (const auto termControl = agentContent.GetTermControl())
                    {
                        if (const auto dispatcher = DispatcherQueue::GetForCurrentThread())
                        {
                            const auto weakControl = winrt::make_weak(termControl);
                            dispatcher.TryEnqueue(DispatcherQueuePriority::Low, [weakControl]() {
                                if (const auto ctrl = weakControl.get())
                                {
                                    ctrl.Focus(FocusState::Programmatic);
                                }
                            });
                        }
                    }
                }
            }
        }

        if (usage.has_value())
        {
            if (const auto agentContent = targetTab->FindAgentPaneContent())
            {
                if (!winrt::get_self<implementation::AgentPaneContent>(agentContent)->ApplyAgentUsage(*usage))
                {
                    _agentPaneLog("OnAgentStateChanged: invalid usage hidden");
                }
            }
        }

        // wta has finished projecting this tab's agent state, so the pane is
        // now showing everything a restore has to reproduce.

        // Bottom-bar catch-all. AgentPaneContent::SetSessionsView is idempotent
        // and skips `StateChanged` when the view didn't change — so a pure
        // `tab_changed` echo (same state, just routed to the now-focused tab)
        // would never re-render the bar without this. Cheap and idempotent.
        if (const auto activeTab = _GetFocusedTabImpl())
        {
            if (activeTab->StableId() == tabId)
            {
                _UpdateBottomBarState();
            }
        }
        _ApplyTabListProjection(*targetTab);
    }

    // Inbound event from WTA: {method:"close_agent_pane", params:{tab_id}}.
    // User pressed Ctrl+C twice in the agent pane TUI on a specific tab.
    // Tear down that tab's agent pane.
    void TerminalPage::OnCloseAgentPaneRequested(hstring eventJson)
    {
        _agentPaneLog("OnCloseAgentPaneRequested: user requested close from wta");
        Json::Value evt;
        Json::CharReaderBuilder rb;
        std::istringstream ss(winrt::to_string(eventJson));
        std::string errs;
        if (!Json::parseFromStream(rb, ss, &evt, &errs))
        {
            return;
        }
        winrt::hstring tabId;
        if (evt.isMember("params") && evt["params"].isObject() &&
            evt["params"].isMember("tab_id") && evt["params"]["tab_id"].isString())
        {
            tabId = winrt::to_hstring(evt["params"]["tab_id"].asString());
        }
        if (tabId.empty())
        {
            _agentPaneLog("OnCloseAgentPaneRequested: missing tab_id, dropping");
            return;
        }
        const auto ownerTab = _FindTabByStableId(tabId);
        if (!ownerTab)
        {
            // Tab is unknown in this window — belongs to another window.
            return;
        }
        const auto tabKey = winrt::to_string(tabId);
        ownerTab->SuppressAgentPrewarm();
        if (!_agentTabRetirements.RequestClose(tabKey))
        {
            _agentPaneLog("OnCloseAgentPaneRequested: deferred behind pending retirement");
            return;
        }
        _BeginAgentSessionRetirement(
            false,
            { tabId },
            "close_agent_pane",
            {},
            [weakThis = get_weak(), tabId, tabKey](const std::string_view) {
                if (const auto strongThis = weakThis.get())
                {
                    strongThis->_agentTabRetirements.Complete(tabKey);
                    if (const auto currentTab = strongThis->_FindTabByStableId(tabId))
                    {
                        currentTab->SetAgentChipOverride(std::nullopt);
                        strongThis->_TeardownAgentPane(currentTab);
                    }
                }
            });
    }

    void TerminalPage::OnAgentContextMenuRequested(hstring eventJson)
    {
        Json::Value event;
        Json::CharReaderBuilder reader;
        std::istringstream stream{ winrt::to_string(eventJson) };
        std::string errors;
        if (!Json::parseFromStream(reader, stream, &event, &errors) || !event["params"].isObject())
        {
            _agentPaneLog("Agent context menu: malformed request");
            return;
        }
        const auto& params = event["params"];
        if (!params["window_id"].isString() || !params["tab_id"].isString() ||
            !params["pane_id"].isString() || !params["epoch"].isString() || !params["action"].isString())
        {
            _agentPaneLog("Agent context menu: missing request identity");
            return;
        }
        if (params["window_id"].asString() != std::to_string(_WindowProperties.WindowId()))
        {
            return;
        }
        const auto tab = _FindTabByStableId(winrt::to_hstring(params["tab_id"].asString()));
        const auto requestedPane = _TryParsePaneSessionId(params["pane_id"].asString());
        const auto pane = tab ? tab->FindAgentPane() : nullptr;
        if (!pane || !requestedPane || pane->GetSessionId() != *requestedPane)
        {
            _agentPaneLog("Agent context menu: stale owner connection");
            return;
        }
        const auto control = pane->GetTerminalControl();
        if (!control)
        {
            return;
        }
        const auto action = params["action"].asString();
        if (action == "ready")
        {
            control.RegisterAgentContextMenu(winrt::to_hstring(params["epoch"].asString()));
            return;
        }
        const auto focused = _GetFocusedTabImpl();
        if (!focused || focused->StableId() != tab->StableId() || pane->IsHidden())
        {
            _agentPaneLog("Agent context menu: owner is not visible and active");
            return;
        }
        if (action == "complete")
        {
            if (!params["success"].isBool() || !params["success"].asBool())
            {
                _agentPaneLog("Agent context menu: clipboard operation failed");
            }
            return;
        }
        if (action != "show" || !params["sequence"].isUInt64() || !params["token"].isString() ||
            !params["has_selection"].isBool() || !params["column"].isInt() || !params["row"].isInt())
        {
            _agentPaneLog("Agent context menu: invalid menu request");
            return;
        }
        control.ShowAgentContextMenu(
            winrt::to_hstring(params["epoch"].asString()), params["sequence"].asUInt64(), winrt::to_hstring(params["token"].asString()), params["has_selection"].asBool(), params["column"].asInt(), params["row"].asInt());
    }

    void TerminalPage::OnDefaultPasteRequested(hstring eventJson)
    {
        _agentPaneLog("OnDefaultPasteRequested: received");
        Json::Value evt;
        Json::CharReaderBuilder rb;
        std::istringstream ss(winrt::to_string(eventJson));
        std::string errs;
        if (!Json::parseFromStream(rb, ss, &evt, &errs) ||
            !evt.isMember("params") || !evt["params"].isObject())
        {
            _agentPaneLog("OnDefaultPasteRequested: malformed event");
            return;
        }

        const auto& params = evt["params"];
        if (!params.isMember("window_id") || !params["window_id"].isString() ||
            !params.isMember("tab_id") || !params["tab_id"].isString() ||
            !params.isMember("pane_id") || !params["pane_id"].isString())
        {
            _agentPaneLog("OnDefaultPasteRequested: missing identity fields");
            return;
        }
        if (params["window_id"].asString() != std::to_string(_WindowProperties.WindowId()))
        {
            _agentPaneLog("OnDefaultPasteRequested: window mismatch");
            return;
        }

        const auto tabId = winrt::to_hstring(params["tab_id"].asString());
        const auto ownerTab = _FindTabByStableId(tabId);
        const auto focusedTab = _GetFocusedTabImpl();
        if (!ownerTab || !focusedTab || focusedTab->StableId() != tabId)
        {
            _agentPaneLog("OnDefaultPasteRequested: owner tab is not focused");
            return;
        }

        const auto ownerPane = ownerTab->FindAgentPane();
        if (!ownerPane || ownerPane->IsHidden())
        {
            _agentPaneLog("OnDefaultPasteRequested: owner pane missing or hidden");
            return;
        }
        const auto rawPaneId = params["pane_id"].asString();
        try
        {
            const auto widePaneId = winrt::to_hstring(rawPaneId);
            const auto requestedPaneId = (rawPaneId.size() >= 2 && rawPaneId.front() == '{') ? winrt::guid{ ::Microsoft::Console::Utils::GuidFromString(widePaneId.c_str()) } : winrt::guid{ ::Microsoft::Console::Utils::GuidFromPlainString(widePaneId.c_str()) };
            if (ownerPane->GetSessionId() != requestedPaneId)
            {
                _agentPaneLog("OnDefaultPasteRequested: pane mismatch");
                return;
            }
        }
        catch (...)
        {
            _agentPaneLog("OnDefaultPasteRequested: invalid pane identity");
            return;
        }

        if (const auto control = ownerPane->GetTerminalControl())
        {
            _agentPaneLog("OnDefaultPasteRequested: requesting clipboard paste");
            control.PasteTextFromClipboard();
        }
    }

    bool TerminalPage::_HandleAgentModelSwitch(
        const hstring& agentId,
        const Json::Value& params)
    {
        namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
        if (params.isMember("model_id"))
        {
            if (!params["model_id"].isString())
            {
                _agentPaneLog("OnAgentSwitchRequested: malformed cloud model");
                return true;
            }

            const auto modelId = winrt::to_hstring(params["model_id"].asString());
            bool found = false;
            for (const auto& model :
                 winrt::Microsoft::Terminal::Settings::Model::AcpRuntimeState::Current().AvailableModels(agentId))
            {
                if (model.Id() == modelId)
                {
                    found = true;
                    break;
                }
            }
            if (!found)
            {
                _agentPaneLog("OnAgentSwitchRequested: unknown cloud model");
                return true;
            }

            auto globals = _settings.GlobalSettings();
            if (globals.CustomModelSelection().empty() && globals.AcpModel() == modelId)
            {
                return true;
            }
            globals.CustomModelSelection(L"");
            globals.AcpModel(modelId);
            try
            {
                _settings.WriteSettingsToDisk();
            }
            catch (...)
            {
                LOG_CAUGHT_EXCEPTION();
                return true;
            }
            _agentPaneLog("OnAgentSwitchRequested: persisted cloud model selection");
            _ReconcileAgentSettings(
                winrt::TerminalApp::implementation::SharedWta::Instance().CreateRetirementRequestId());
            return true;
        }

        if (params.isMember("custom_model_selection"))
        {
            if (!params["custom_model_selection"].isString())
            {
                _agentPaneLog("OnAgentSwitchRequested: malformed BYOK selection");
                return true;
            }
            if (!Reg::SupportsByok(std::wstring_view{ agentId }))
            {
                _agentPaneLog("OnAgentSwitchRequested: BYOK selection rejected for unsupported agent");
                return true;
            }

            const auto selection = winrt::to_hstring(params["custom_model_selection"].asString());
            std::wstring providerId;
            std::wstring modelId;
            if (!::Microsoft::Terminal::CustomModels::TryParseSelectionId(
                    std::wstring_view{ selection },
                    providerId,
                    modelId))
            {
                _agentPaneLog("OnAgentSwitchRequested: malformed BYOK selection");
                return true;
            }

            bool found = false;
            for (const auto& provider : _settings.GlobalSettings().CustomModelProviders())
            {
                if (provider.Id() != providerId)
                {
                    continue;
                }
                if (!::Microsoft::Terminal::CustomModels::IsSupportedApiContract(
                        std::wstring_view{ provider.ApiContract() }))
                {
                    break;
                }
                for (const auto& model : provider.Models())
                {
                    if (model.Id() == modelId)
                    {
                        found = true;
                        break;
                    }
                }
                break;
            }
            if (!found)
            {
                _agentPaneLog("OnAgentSwitchRequested: unknown BYOK selection");
                return true;
            }

            auto globals = _settings.GlobalSettings();
            if (globals.CustomModelSelection() == selection)
            {
                return true;
            }
            globals.CustomModelSelection(selection);
            globals.AcpModel(L"");
            try
            {
                _settings.WriteSettingsToDisk();
            }
            catch (...)
            {
                LOG_CAUGHT_EXCEPTION();
                return true;
            }
            _agentPaneLog("OnAgentSwitchRequested: persisted BYOK model selection");
            _ReconcileAgentSettings(
                winrt::TerminalApp::implementation::SharedWta::Instance().CreateRetirementRequestId());
            return true;
        }

        return false;
    }

    // Inbound `/agent` selection from WTA. SendEvent fans out to every page;
    // window_id plus the stable tab id ensure only the owning page applies it.
    void TerminalPage::OnAgentSwitchRequested(hstring eventJson)
    {
        Json::Value evt;
        Json::CharReaderBuilder rb;
        std::istringstream ss(winrt::to_string(eventJson));
        std::string errs;
        if (!Json::parseFromStream(rb, ss, &evt, &errs))
        {
            return;
        }
        const auto& params = evt["params"];
        if (!params.isObject() ||
            !params.isMember("window_id") || !params["window_id"].isString() ||
            !params.isMember("tab_id") || !params["tab_id"].isString() ||
            !params.isMember("agent_id") || !params["agent_id"].isString())
        {
            _agentPaneLog("OnAgentSwitchRequested: malformed payload");
            return;
        }
        if (params["window_id"].asString() != std::to_string(_WindowProperties.WindowId()))
        {
            return;
        }

        const auto tab = _FindTabByStableId(winrt::to_hstring(params["tab_id"].asString()));
        const auto agentId = winrt::to_hstring(params["agent_id"].asString());
        const auto source = params.isMember("agent_source") && params["agent_source"].isString() ?
                                winrt::to_hstring(params["agent_source"].asString()) :
                                winrt::hstring{ L"host" };
        const auto wslDistro = params.isMember("wsl_distro") && params["wsl_distro"].isString() ?
                                   winrt::to_hstring(params["wsl_distro"].asString()) :
                                   winrt::hstring{};
        if (!tab)
        {
            _agentPaneLog("OnAgentSwitchRequested: target tab not found");
            return;
        }
        if (agentId.empty())
        {
            _agentPaneLog("OnAgentSwitchRequested: empty agent id");
            return;
        }

        if (source != L"host" && source != L"wsl")
        {
            _agentPaneLog("OnAgentSwitchRequested: unknown agent source");
            return;
        }
        if (source == L"wsl")
        {
            if (wslDistro.empty())
            {
                _agentPaneLog("OnAgentSwitchRequested: WSL source missing distro");
                return;
            }

            auto effectivePane = tab->GetActivePane();
            if (effectivePane && effectivePane->IsAgentPane())
            {
                if (const auto rootPane = tab->GetRootPane())
                {
                    rootPane->WalkTree([&](const auto& pane) {
                        if (pane->IsSourceOfAgentPane())
                        {
                            effectivePane = pane;
                        }
                    });
                }
            }
            winrt::Microsoft::Terminal::Control::TermControl control{ nullptr };
            if (effectivePane)
            {
                control = effectivePane->GetTerminalControl();
            }
            std::wstring expectedShell{ L"wsl:" };
            expectedShell.append(std::wstring_view{ wslDistro });
            if (!control || control.ShellName() != expectedShell)
            {
                _agentPaneLog("OnAgentSwitchRequested: WSL source does not match the tab working pane");
                return;
            }
        }

        namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
        const auto allowed = std::ranges::any_of(Reg::FilteredAcpAgents(), [&](const auto& agent) {
            return agent.id == std::wstring_view{ agentId };
        });
        if (!allowed)
        {
            _agentPaneLog("OnAgentSwitchRequested: unknown or policy-blocked agent");
            return;
        }
        if (_HandleAgentModelSwitch(agentId, params))
        {
            return;
        }

        const auto currentBinding = _ResolveAgentPaneSettingsBindingForTab(tab);
        const bool sameBackend =
            currentBinding.agentId == std::wstring_view{ agentId } &&
            currentBinding.agentSource == std::wstring_view{ source } &&
            currentBinding.agentWslDistro == std::wstring_view{ wslDistro };
        if (sameBackend && !tab->HasRestoredAgentOverride())
        {
            return;
        }

        tab->SetAgentOverride(agentId, winrt::hstring{}, winrt::hstring{}, source, wslDistro);
        if (sameBackend)
        {
            return;
        }

        // An ACP session belongs to the agent that created it — a codex thread
        // is meaningless to copilot and vice versa — so the recorded session
        // has to go with the agent that owned it. Keeping it would let a save
        // pair the old agent's session id with the new agent's identity, and
        // the restore would then ask the new agent to load a conversation it
        // has never heard of. wta records a fresh id once the new agent's
        // conversation becomes resumable; until then the pane restores empty,
        // which is the truth.
        if (const auto agentContent = tab->FindAgentPaneContent())
        {
            winrt::get_self<implementation::AgentPaneContent>(agentContent)->SetAgentSessionId({});
        }

        const auto targetBinding = _ResolveAgentPaneSettingsBindingForTab(tab);
        _ApplyAgentPaneBindingForTab(tab, currentBinding, targetBinding);
    }

    // `/restart` replaces the shared master and its agent CLI pool while
    // preserving each viable pane, TermControl, ConPTY, and helper. All pages
    // receive the same request ID, join one all-window session-retirement
    // barrier, and then ask their helpers to reconnect over the stable master
    // pipe using their existing immutable binding. Only panes whose ConPTY is
    // already unavailable retain the scoped recreation fallback.
    void TerminalPage::OnRestartAgentStackRequested(hstring eventJson)
    {
        Json::Value event;
        Json::CharReaderBuilder reader;
        std::istringstream stream{ winrt::to_string(eventJson) };
        std::string errors;
        if (!Json::parseFromStream(reader, stream, &event, &errors) ||
            !event.isMember("params") || !event["params"].isObject() ||
            !event["params"].isMember("request_id") || !event["params"]["request_id"].isString() ||
            event["params"]["request_id"].asString().empty())
        {
            _agentPaneLog("OnRestartAgentStackRequested: missing request_id, dropping");
            return;
        }
        _RestartAgentStack(event["params"]["request_id"].asString());
    }

    void TerminalPage::_RestartAgentStack(std::string requestId)
    {
        _agentPaneLog("OnRestartAgentStackRequested: /restart received from wta");

        if (_agentLifecycleOperationInProgress)
        {
            _pendingAgentStackRestart.Queue(std::move(requestId));
            _agentPaneLog("OnRestartAgentStackRequested: lifecycle operation pending; queued restart");
            return;
        }
        _agentLifecycleOperationInProgress = true;

        std::vector<winrt::hstring> tabIds;
        for (const auto& t : _tabs)
        {
            if (auto tabImpl = _GetTabImpl(t))
            {
                if (tabImpl->FindAgentPane())
                {
                    tabIds.push_back(tabImpl->StableId());
                }
            }
        }

        _BeginAgentSessionRetirement(
            true,
            tabIds,
            "restart_agent_stack",
            requestId,
            [weakThis = get_weak(), tabIds, requestId](const std::string_view operationId) {
                if (const auto strongThis = weakThis.get())
                {
                    auto& sharedWta = winrt::TerminalApp::implementation::SharedWta::Instance();
                    if (sharedWta.ClaimRetirementAction(operationId, "restart_master"))
                    {
                        if (!sharedWta.Restart())
                        {
                            _agentPaneLog("OnRestartAgentStackRequested: SharedWta::Restart returned false");
                        }
                        else
                        {
                            Json::Value params{ Json::objectValue };
                            params["operation_id"] = std::string{ operationId };
                            params["request_id"] = requestId;
                            strongThis->_RaiseProtocolEvent("agent_master_restarted", params);
                        }
                    }

                    const auto activeTab = strongThis->_GetFocusedTabImpl();
                    for (const auto& tabId : tabIds)
                    {
                        const auto tab = strongThis->_FindTabByStableId(tabId);
                        const auto pane = tab ? tab->FindAgentPane() : nullptr;
                        const auto control = pane ? pane->GetTerminalControl() : nullptr;
                        if (control &&
                            _CanRetainAgentPaneForMasterRestart(control.ConnectionState()))
                        {
                            _agentPaneLog(
                                "OnRestartAgentStackRequested: retained helper will reconnect to replacement master");
                            continue;
                        }

                        if (tab && pane)
                        {
                            const auto recreationOptions = _GetAgentPaneRecreationOptions(
                                tab->HasStashedAgentPane(),
                                activeTab && activeTab == tab);
                            _agentPaneLog(
                                "OnRestartAgentStackRequested: recreating pane with unavailable helper process");
                            strongThis->_RecreateAgentPane(tab, recreationOptions);
                        }
                    }

                    strongThis->_agentLifecycleOperationInProgress = false;
                    if (const auto pendingRestart = strongThis->_pendingAgentStackRestart.Take())
                    {
                        strongThis->_RestartAgentStack(*pendingRestart);
                    }
                    else if (std::exchange(strongThis->_pendingAgentSettingsReconciliation, false))
                    {
                        auto pendingRequest = std::exchange(strongThis->_pendingAgentSettingsRequestId, std::nullopt);
                        strongThis->_ReconcileAgentSettings(pendingRequest ? std::move(*pendingRequest) : std::string{});
                    }
                }
            });
    }

    // Inbound event from WTA: {method:"set_agent_chip_target",
    //                          params:{tab_id, pane_session_id?}}.
    // Selects which pane in the tab shows the blue "Agent" chip. When
    // pane_session_id is missing or null the tab reverts to the default
    // chip behavior (driven by IsSourceOfAgentPane on each pane).
    void TerminalPage::OnAgentChipTargetChanged(hstring eventJson)
    {
        Json::Value evt;
        Json::CharReaderBuilder rb;
        std::istringstream ss(winrt::to_string(eventJson));
        std::string errs;
        if (!Json::parseFromStream(rb, ss, &evt, &errs))
        {
            return;
        }
        const auto& params = evt["params"];
        if (!params.isObject())
        {
            return;
        }

        winrt::hstring tabId;
        if (params.isMember("tab_id") && params["tab_id"].isString())
        {
            tabId = winrt::to_hstring(params["tab_id"].asString());
        }
        if (tabId.empty())
        {
            return;
        }
        const auto targetTab = _FindTabByStableId(tabId);
        if (!targetTab)
        {
            // Tab not in this window — fan-out will hit the right one.
            return;
        }

        std::optional<winrt::guid> sessionId;
        if (params.isMember("pane_session_id") &&
            params["pane_session_id"].isString())
        {
            const auto raw = params["pane_session_id"].asString();
            if (!raw.empty())
            {
                const auto wide = winrt::to_hstring(raw);
                try
                {
                    // Accept both braced ({…}) and plain GUID encodings.
                    sessionId = (raw.size() >= 2 && raw.front() == '{') ? winrt::guid{ ::Microsoft::Console::Utils::GuidFromString(wide.c_str()) } : winrt::guid{ ::Microsoft::Console::Utils::GuidFromPlainString(wide.c_str()) };
                }
                catch (...)
                {
                    sessionId = std::nullopt;
                }
            }
        }

        targetTab->SetAgentChipOverride(sessionId);
    }

    // Resume requests preserve their ACP owner, execution source, and caller.
    // Inbound event from WTA: {method:"resume_in_new_agent_tab",
    //                          params:{window_id, session_id, cwd, agent_id,
    //                                  agent_model, agent_source, wsl_distro, tab_id?}}.
    // Sent by the session view's Enter handler on a Historical/Ended row
    // (Plan-C ResumeInAgentPane path). We:
    //   1. Reserve the exact Agent provider and load request before creating
    //      a new tab, suppressing its ordinary deferred Agent pre-warm.
    //   2. Bind the reservation to the new tab's StableId during
    //      `_InitializeTab`.
    //   3. Ask wta to mark the new tab's agent pane as open. wta echoes
    //      `agent_state_changed{pane_open:true, tab_id:<new>}` which
    //      lands in `OnAgentStateChanged`; the pending entry is consumed
    //      there and passed to `_AutoCreateHiddenAgentPaneShared` so the
    //      newly-spawned helper boots with `--initial-load-session-id`
    //      (atomic spawn + `session/load` via main.rs Plan-C glue).
    //
    // No separate `load_session` VT broadcast — the prior design had a
    // race where the broadcast often arrived at the WRONG helper because
    // every helper subscribes to the same shared COM event stream and
    // the new helper's pipe attach hadn't completed yet when the
    // broadcast fired.
    //
    void TerminalPage::OnResumeInNewAgentTabRequested(hstring eventJson)
    {
        _OnResumeInNewAgentTabRequested(eventJson, nullptr);
    }

    Windows::Foundation::IAsyncOperation<hstring> TerminalPage::CreateNativeProfileResumeTab(hstring eventJson)
    {
        auto strong = get_strong();
        co_await wil::resume_foreground(Dispatcher());

        Json::Value receipt;
        receipt["success"] = false;
        receipt["error"] = "Invalid native profile resume request.";
        // The receipt belongs to this operation and survives absent, dropped,
        // or exhausted background event subscriptions.
        _OnResumeInNewAgentTabRequested(eventJson, &receipt);
        Json::StreamWriterBuilder writer;
        writer["indentation"] = "";
        co_return winrt::to_hstring(Json::writeString(writer, receipt));
    }

    void TerminalPage::_OnResumeInNewAgentTabRequested(hstring eventJson, Json::Value* creationReceipt)
    {
        _agentPaneLog("OnResumeInNewAgentTabRequested: received from wta");

        Json::Value evt;
        Json::CharReaderBuilder rb;
        std::string errs;
        const auto jsonStr = winrt::to_string(eventJson);
        std::istringstream is{ jsonStr };
        if (!Json::parseFromStream(rb, is, &evt, &errs))
        {
            _agentPaneLog("OnResumeInNewAgentTabRequested: failed to parse JSON: " + errs);
            return;
        }
        if (!evt.isMember("params") || !evt["params"].isObject())
        {
            _agentPaneLog("OnResumeInNewAgentTabRequested: missing params object");
            return;
        }
        const auto& params = evt["params"];
        for (const auto* key : { "session_id", "cwd", "agent_id", "agent_model", "agent_source", "wsl_distro", "tab_id", "window_id", "profile_id", "resume_target", "title", "request_id" })
        {
            if (params.isMember(key) && !params[key].isString())
            {
                _agentPaneLog("OnResumeInNewAgentTabRequested: non-string field " + std::string{ key });
                return;
            }
        }
        if (creationReceipt)
        {
            (*creationReceipt)["request_id"] = params.get("request_id", "");
            if (params.get("request_id", "").asString().empty() ||
                params.get("resume_target", "").asString() != "native" ||
                params.get("agent_source", "").asString() != "host")
            {
                return;
            }
        }
        if (params.isMember("tab_id") && !params["tab_id"].asString().empty() &&
            !_FindTabByStableId(winrt::to_hstring(params["tab_id"].asString())))
        {
            return;
        }
        const std::string sessionIdStr = params.get("session_id", "").asString();
        const std::string cwdStr = params.get("cwd", "").asString();
        const std::string windowIdStr = params.get("window_id", "").asString();
        const std::string agentIdStr = params.get("agent_id", "").asString();
        const std::string agentModelStr = params.get("agent_model", "").asString();
        const std::string agentSourceStr = params.get("agent_source", "").asString();
        const std::string agentWslDistroStr = params.get("wsl_distro", "").asString();
        // A foreign window must not answer this request, even when tab_id is omitted.
        if (windowIdStr != std::to_string(_WindowProperties.WindowId()))
        {
            _agentPaneLog("OnResumeInNewAgentTabRequested: window mismatch");
            return;
        }
        if (sessionIdStr.empty() || agentIdStr.empty())
        {
            _agentPaneLog("OnResumeInNewAgentTabRequested: missing session or agent identity");
            return;
        }
        if (agentSourceStr != "host" && agentSourceStr != "wsl")
        {
            _agentPaneLog("OnResumeInNewAgentTabRequested: invalid agent source");
            return;
        }
        if (agentSourceStr == "wsl" && agentWslDistroStr.empty())
        {
            _agentPaneLog("OnResumeInNewAgentTabRequested: WSL source missing distro");
            return;
        }

        if (params.get("resume_target", "").asString() == "native" && agentSourceStr == "host")
        {
            Json::Value receipt;
            receipt["request_id"] = params.get("request_id", "");
            receipt["success"] = false;
            receipt["error"] = "Could not launch the selected native agent profile.";
            const auto reply = wil::scope_exit([&]() noexcept {
                try
                {
                    if (creationReceipt)
                    {
                        *creationReceipt = std::move(receipt);
                    }
                    else if (!receipt["request_id"].asString().empty())
                    {
                        _RaiseProtocolEvent("native_profile_resume_result", receipt);
                    }
                }
                CATCH_LOG()
            });
            if (_changingTabLayout)
            {
                receipt["error"] = winrt::to_string(winrt::hresult_error{ HRESULT_FROM_WIN32(ERROR_RETRY) }.message());
                return;
            }
            namespace Registry = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
            namespace Policy = ::Microsoft::Terminal::Settings::Model::AgentPolicy;
            Policy::Reload();
            // IsNativeAgentProviderAllowed canonicalizes and validates the incoming ID internally.
            if (!Registry::IsNativeAgentProviderAllowed(winrt::to_hstring(agentIdStr), *Policy::_GetSnapshot()))
            {
                receipt["error"] = "The native agent provider is invalid or blocked by policy.";
                return;
            }
            const auto requested = winrt::to_hstring(params.get("profile_id", "").asString());
            const auto requestedGuid = requested.empty() ? std::optional<winrt::guid>{} : _TryParsePaneSessionId(winrt::to_string(requested));
            if (!requested.empty() && !requestedGuid)
            {
                receipt["error"] = "The requested native agent profile_id is not a valid GUID.";
                return;
            }
            const auto selected = _FindNativeAgentProfile(winrt::to_hstring(agentIdStr), winrt::to_hstring(sessionIdStr), requestedGuid);
            if (!selected)
            {
                _agentPaneLog("Native profile resume: no corresponding profile");
                receipt["error"] = "No corresponding native agent profile was found. Check the selected profile and its agentProfile.id.";
                return;
            }
            const auto selectedProvider = selected.AgentProfileId();
            if (Registry::CanonicalNativeAgentProviderId(std::wstring_view{ selectedProvider }).starts_with(L"custom:") &&
                selected.Commandline().empty())
            {
                receipt["error"] = "Configure the native interactive command for this custom agent profile.";
                return;
            }
            if (selected.Elevate() && !IsRunningElevated())
            {
                receipt["error"] = winrt::to_string(winrt::hresult_error{ HRESULT_FROM_WIN32(ERROR_ELEVATION_REQUIRED) }.message());
                return;
            }
            Settings::Model::NewTerminalArgs args;
            args.Profile(Utils::GuidToString(selected.Guid()));
            args.NativeAgentSessionId(winrt::to_hstring(sessionIdStr));
            args.TabTitle(winrt::to_hstring(params.get("title", "").asString()));
            if (!cwdStr.empty() && Utils::IsValidDirectory(winrt::to_hstring(cwdStr).c_str()))
            {
                args.StartingDirectory(winrt::to_hstring(cwdStr));
            }
            const auto previousTab = _GetFocusedTabImpl();
            const auto hr = _OpenNewTab(args, false);
            if (FAILED(hr))
            {
                LOG_HR(hr);
                receipt["error"] = winrt::to_string(winrt::hresult_error{ hr }.message());
                return;
            }
            if (const auto tab = _GetFocusedTabImpl(); tab && tab != previousTab)
            {
                const auto paneId = _FindSessionIdForControl(tab->GetActiveTerminalControl());
                if (!paneId.empty())
                {
                    receipt["success"] = true;
                    receipt["result"]["session_id"] = paneId;
                    receipt["result"]["tab_id"] = winrt::to_string(tab->StableId());
                }
            }
            return;
        }

        namespace Model = ::Microsoft::Terminal::Settings::Model;
        auto backend = Model::AgentPaneBackend::Parse(
            agentSourceStr == "wsl" ?
                Model::AgentPaneBackend::Wsl(winrt::to_hstring(agentWslDistroStr), winrt::to_hstring(agentIdStr)) :
                Model::AgentPaneBackend::Host(winrt::to_hstring(agentIdStr)));
        if (!backend)
        {
            _agentPaneLog("OnResumeInNewAgentTabRequested: invalid agent backend");
            return;
        }
        const auto allowed = Model::AgentRegistry::FilteredAcpAgents();
        const auto agent = std::find_if(allowed.begin(), allowed.end(), [&](const auto& candidate) {
            return Model::AgentRegistry::AgentIdEquals(candidate.id, backend->agentId);
        });
        if (agent == allowed.end())
        {
            _agentPaneLog("OnResumeInNewAgentTabRequested: unknown or policy-blocked agent");
            return;
        }
        backend->agentId = agent->id;

        // Step 1: create a new tab.
        Settings::Model::NewTerminalArgs newTerminalArgs{};
        if (backend->source == Model::AgentPaneBackendSource::Wsl)
        {
            if (!cwdStr.empty() && cwdStr.front() != '/')
            {
                _agentPaneLog("OnResumeInNewAgentTabRequested: WSL cwd must be an absolute Linux path");
                return;
            }
            namespace Restore = ::Microsoft::Terminal::AgentPaneRestore;
            std::wstring command{ L"wsl.exe -d " };
            Restore::AppendArgument(command, backend->wslDistro);
            if (!cwdStr.empty())
            {
                Restore::AppendFlag(command, L"--cd", winrt::to_hstring(cwdStr));
            }
            command.append(L" --exec bash -l");
            newTerminalArgs.Commandline(winrt::hstring{ command });
        }
        else if (!cwdStr.empty())
        {
            newTerminalArgs.StartingDirectory(winrt::to_hstring(cwdStr));
        }

        // Reserve the provider before `_InitializeTab` queues ordinary pre-warm.
        _pendingNewTabLoadSession = _PendingLoadSession{
            sessionIdStr,
            cwdStr,
            winrt::hstring{ backend->agentId },
            winrt::to_hstring(agentModelStr),
            winrt::to_hstring(agentSourceStr),
            winrt::hstring{ backend->wslDistro },
        };
        const auto clearReservation = wil::scope_exit([&]() {
            _pendingNewTabLoadSession.reset();
        });
        const auto hr = _OpenNewTab(newTerminalArgs, /*openInBackground*/ false);
        if (FAILED(hr))
        {
            _agentPaneLog("OnResumeInNewAgentTabRequested: _OpenNewTab failed");
            return;
        }

        // Step 2: ask wta to mark the new tab as having an open agent pane.
        // `_InitializeTab` already moved the reservation into
        // `_pendingLoadSessions` before queueing ordinary pre-warm. The resulting
        // `agent_state_changed{pane_open:true}` lands in
        // `OnAgentStateChanged`, which consumes the pending entry and
        // spawns the helper with the bundled resume request.
        const auto newTab = _GetFocusedTabImpl();
        if (!newTab)
        {
            _agentPaneLog("OnResumeInNewAgentTabRequested: no focused tab after _OpenNewTab");
            return;
        }
        const auto newStableId = newTab->StableId();
        if (params["sidebar_activation_id"].isString())
        {
            const auto activationId = winrt::to_hstring(params["sidebar_activation_id"].asString());
            if (const auto age = _historyActivationAges.find(activationId); age != _historyActivationAges.end())
            {
                _pendingSidebarResumeTelemetry.insert_or_assign(newStableId, std::pair{ sessionIdStr, age->second });
                _historyActivationAges.erase(age);
            }
        }
        if (newStableId.empty())
        {
            _agentPaneLog("OnResumeInNewAgentTabRequested: new tab has empty StableId");
            return;
        }
        if (!_pendingLoadSessions.contains(newStableId))
        {
            _agentPaneLog("OnResumeInNewAgentTabRequested: reservation was not bound to new tab");
            return;
        }
        _agentPaneLog("OnResumeInNewAgentTabRequested: bound pending load_session for tab " +
                      winrt::to_string(newStableId) + " session_id=" + sessionIdStr);
        _RequestAgentStateForTab(newTab, std::nullopt, /*pane_open*/ true);
    }

    void TerminalPage::_NotifyRestoredSessionBindings(const winrt::com_ptr<Tab>& tab)
    {
        // Call only after attachment: a subscribed helper may immediately
        // request replay, which resolves the binding through this tab's tree.
        if (const auto root = tab->GetRootPane())
        {
            root->WalkTree([&](const auto& pane) {
                if (const auto control = pane->GetTerminalControl())
                {
                    _PublishNativeAgentObservation(control, "reset");
                }
                return false;
            });
            _ReplayRestoredSessionBindings(tab, /*helperSubscribed*/ false);
            for (const auto& [paneId, binding] : _pendingRestoredSessionBindings)
            {
                if (root->FindPaneBySessionId(paneId))
                {
                    Json::Value params;
                    params["tab_id"] = winrt::to_string(tab->StableId());
                    params["window_id"] = std::to_string(_WindowProperties.WindowId());
                    _RaiseProtocolEvent("restore_bindings_available", params);
                    return;
                }
            }
        }
    }

    void TerminalPage::_ReplayRestoredSessionBindings(const winrt::com_ptr<Tab>& tab, const bool helperSubscribed)
    {
        if (!helperSubscribed && _pendingRestoredSessionBindings.empty())
        {
            return;
        }
        // Startup yields between panes. A restored helper can subscribe before
        // its tab's remaining shell panes have been created.
        if (helperSubscribed && _startupActionReplayDepth > 0)
        {
            _tabsAwaitingRestoredBindings.insert(tab->StableId());
            return;
        }
        const auto receiverGeneration = SharedWta::Instance().MasterGeneration();
        const auto masterReady = receiverGeneration != 0 &&
                                 _lastReadyNativeAgentReceiverGeneration == receiverGeneration;
        if (!helperSubscribed && !masterReady)
        {
            if (receiverGeneration != 0)
            {
                _RequestAgentSnapshotRefresh();
            }
            return;
        }
        const auto root = tab->GetRootPane();
        if (!root)
        {
            return;
        }
        if (helperSubscribed)
        {
            root->WalkTree([&](const auto& pane) {
                if (const auto control = pane->GetTerminalControl())
                {
                    _PublishNativeAgentObservation(control, "reset", true);
                }
                return false;
            });
        }
        for (auto it = _pendingRestoredSessionBindings.begin(); it != _pendingRestoredSessionBindings.end();)
        {
            if (!root->FindPaneBySessionId(it->first) ||
                (!helperSubscribed && it->second.publishedReceiverGeneration == receiverGeneration))
            {
                ++it;
                continue;
            }
            Json::Value params;
            params["pane_id"] = winrt::to_string(::Microsoft::Console::Utils::GuidToPlainString(it->first));
            params["agent_session_id"] = winrt::to_string(it->second.sessionId);
            params["agent"] = winrt::to_string(it->second.agent);
            params["cwd"] = winrt::to_string(it->second.cwd);
            if (const auto backend = ::Microsoft::Terminal::Settings::Model::AgentPaneBackend::Parse(
                    std::wstring_view{ it->second.backend });
                backend && backend->source == ::Microsoft::Terminal::Settings::Model::AgentPaneBackendSource::Wsl)
            {
                params["wsl_distro"] = winrt::to_string(winrt::hstring{ backend->wslDistro });
            }
            params["tab_id"] = winrt::to_string(tab->StableId());
            params["window_id"] = std::to_string(_WindowProperties.WindowId());
            if (receiverGeneration != 0)
            {
                params["receiver_generation"] = Json::UInt64{ receiverGeneration };
            }
            if (helperSubscribed)
            {
                it->second.helperReplayed = true;
            }
            if (masterReady)
            {
                it->second.publishedReceiverGeneration = receiverGeneration;
            }
            if (it->second.helperReplayed &&
                (receiverGeneration == 0 || it->second.publishedReceiverGeneration == receiverGeneration))
            {
                it = _pendingRestoredSessionBindings.erase(it);
            }
            else
            {
                ++it;
            }
            _agentPaneLog("_ReplayRestoredSessionBindings: publishing restored session " + params["agent_session_id"].asString() +
                          " receiver=" + std::to_string(receiverGeneration) +
                          " consumer=" + (helperSubscribed ? "helper" : "master"));
            _RaiseProtocolEvent("session_born_bound", params);
        }
    }

    void TerminalPage::_TryPublishInteractiveResumeBinding(
        const TermControl& control,
        const std::string_view paneId,
        const std::string_view tabId,
        const std::wstring_view agent,
        const std::wstring_view sessionId)
    {
        const auto paneSessionId = _TryParsePaneSessionId(paneId);
        const auto resumeCommandline = ::Microsoft::Terminal::AgentPaneRestore::BuildResumeCommandline(agent, sessionId);
        if (!paneSessionId || resumeCommandline.empty())
        {
            return;
        }

        _PaneAgentSession binding{
            winrt::hstring{ sessionId },
            winrt::hstring{ agent },
            winrt::hstring{ resumeCommandline } };
        if (const auto existing = _interactiveResumeSessions.find(*paneSessionId);
            existing != _interactiveResumeSessions.end() &&
            existing->second.sessionId == binding.sessionId &&
            existing->second.agent == binding.agent)
        {
            return;
        }

        _paneAgentSessions.insert_or_assign(*paneSessionId, binding);
        _interactiveResumeSessions.insert_or_assign(*paneSessionId, binding);
        _explicitNativeAgentSessions.insert(*paneSessionId);
        winrt::get_self<ContentManager>(_manager)->SetExplicitNativeAgentProvider(control.ContentId(), binding.agent);
        const auto nativeFallback = !_settings.GlobalSettings().EffectiveAgentSessionManagementEnabled();
        _PublishNativeAgentObservation(control, "reset", true, std::nullopt, nativeFallback);
        if (nativeFallback)
        {
            _ApplyTabListProjection();
            return;
        }

        Json::Value params;
        params["pane_id"] = std::string{ paneId };
        params["agent_session_id"] = winrt::to_string(binding.sessionId);
        params["agent"] = winrt::to_string(binding.agent);
        params["cwd"] = winrt::to_string(control.WorkingDirectory());
        if (!tabId.empty())
        {
            params["tab_id"] = std::string{ tabId };
        }
        params["window_id"] = std::to_string(_WindowProperties.WindowId());
        _RaiseProtocolEvent("session_born_bound", params);
        _ApplyTabListProjection();
    }

    void TerminalPage::_CompleteInteractiveResumeBinding(
        const std::string_view paneId,
        const std::string_view tabId)
    {
        if (!_settings.GlobalSettings().EffectiveAgentSessionManagementEnabled())
        {
            return;
        }
        const auto paneSessionId = _TryParsePaneSessionId(paneId);
        if (!paneSessionId)
        {
            return;
        }
        const auto found = _interactiveResumeSessions.find(*paneSessionId);
        if (found == _interactiveResumeSessions.end())
        {
            return;
        }

        const auto binding = found->second;
        _interactiveResumeSessions.erase(found);

        Json::Value params;
        params["event"] = "agent.session.end";
        params["pane_id"] = std::string{ paneId };
        params["agent_session_id"] = winrt::to_string(binding.sessionId);
        params["agent"] = winrt::to_string(binding.agent);
        params["resume_commandline"] = winrt::to_string(binding.resumeCommandline);

        Json::Value localEvent;
        localEvent["params"] = params;
        OnPaneAgentSessionChanged(winrt::to_hstring(Json::writeString(Json::StreamWriterBuilder{}, localEvent)));

        if (!tabId.empty())
        {
            params["tab_id"] = std::string{ tabId };
        }
        _RaiseProtocolEvent("agent_event", params);
    }

    void TerminalPage::_ReconcileShellPromptAgentExit(const TermControl& control)
    {
        const auto paneId = _TryParsePaneSessionId(_FindSessionIdForControl(control));
        if (!paneId)
        {
            return;
        }
        const auto active = _activeCliAgentPanes.find(*paneId);
        if (active == _activeCliAgentPanes.end() ||
            !winrt::get_self<ContentManager>(_manager)->NativeAgentProviderId(control.ContentId()).empty())
        {
            return;
        }
        for (const auto& runtimeTab : _RuntimeTabs())
        {
            if (const auto tab = _GetTabImpl(runtimeTab))
            {
                if (const auto rootPane = tab->GetRootPane())
                {
                    if (const auto ownerPane = rootPane->FindPaneBySessionId(*paneId);
                        ownerPane && ownerPane->GetContent().try_as<AgentPaneContent>())
                    {
                        return;
                    }
                }
            }
        }

        // The prompt retires activity, not the resumable binding used to restore this pane.
        _richTabEndedSessionByPaneId.insert_or_assign(*paneId, winrt::to_string(active->second.sessionId));
        _activeCliAgentPanes.erase(active);
        _ApplyTabListProjection();
    }

    static Json::Value _ReadProgramStatus(const TermControl& control);

    void TerminalPage::OnPaneAgentSessionChanged(hstring eventJson)
    {
        _OnPaneAgentSessionChanged(std::move(eventJson), std::nullopt);
    }

    void TerminalPage::OnVerifiedNativeHook(hstring eventJson, const winrt::guid paneId, const uint64_t rootProcessHandle)
    {
        std::optional<uint64_t> verifiedHostContentId;
        const auto verifiedRoot = reinterpret_cast<HANDLE>(rootProcessHandle);
        for (const auto& runtimeTab : _RuntimeTabs())
        {
            if (const auto tab = _GetTabImpl(runtimeTab))
            {
                if (const auto root = tab->GetRootPane())
                {
                    if (const auto pane = root->FindPaneBySessionId(paneId))
                    {
                        if (const auto control = pane->GetTerminalControl())
                        {
                            if (const auto connection = control.Connection().try_as<TerminalConnection::ConptyConnection>())
                            {
                                const auto currentRoot = reinterpret_cast<HANDLE>(connection.RootProcessHandle());
                                if (currentRoot && verifiedRoot && CompareObjectHandles(currentRoot, verifiedRoot) &&
                                    WaitForSingleObject(verifiedRoot, 0) == WAIT_TIMEOUT)
                                {
                                    verifiedHostContentId = control.ContentId();
                                }
                            }
                        }
                        break;
                    }
                }
            }
        }
        _OnPaneAgentSessionChanged(std::move(eventJson), verifiedHostContentId);
    }

    void TerminalPage::_OnPaneAgentSessionChanged(hstring eventJson, const std::optional<uint64_t> verifiedHostContentId)
    {
        // COM ingress updates the manager once through TrackPaneAgentSession.
        // Page fan-out and restore replay must not write older bindings back.
        Json::Value evt;
        Json::CharReaderBuilder reader;
        std::string errors;
        std::istringstream stream{ winrt::to_string(eventJson) };
        if (!Json::parseFromStream(reader, stream, &evt, &errors) ||
            !evt.isMember("params") ||
            !evt["params"].isObject())
        {
            return;
        }

        const auto& params = evt["params"];
        if (params.get("event", "").asString() == "restore_bindings_requested")
        {
            if (params.get("window_id", "").asString() == std::to_string(_WindowProperties.WindowId()))
            {
                if (const auto tab = _FindTabByStableId(winrt::to_hstring(params.get("tab_id", "").asString())))
                {
                    _ReplayRestoredSessionBindings(tab);
                }
            }
            return;
        }
        const auto paneId = params.get("pane_id", "").asString();
        const auto agentSessionId = params.get("agent_session_id", "").asString();
        // An empty `pane_id` means "source pane unknown" — wtcli publishes that
        // rather than substituting the focused pane, so a hook bridge that
        // never inherited WT_SESSION cannot bind its ACP session to whatever
        // pane the user happens to be looking at. Rejecting it here is what
        // keeps a persisted snapshot from recording a stranger's agent.
        const auto paneSessionId = _TryParsePaneSessionId(paneId);
        if (!paneSessionId)
        {
            return;
        }

        if (params["event"].isString() && params["event"].asString() == "agent.pane.launch.source")
        {
            std::string location;
            const auto& value = params["location"];
            if (value.isString() && value.asString() == "Host")
            {
                location = "Host";
            }
            else if (value.isObject() && value["Wsl"].isObject() &&
                     value["Wsl"]["distro"].isString() && !value["Wsl"]["distro"].asString().empty())
            {
                location = "wsl:" + value["Wsl"]["distro"].asString();
            }
            if (!params["agent"].isString() || location.empty())
            {
                _agentPaneLog("invalid native agent launch source");
                return;
            }
            _SyncNativeAgentStatusMode();
            const auto manager = winrt::get_self<ContentManager>(_manager);
            for (const auto& tab : _RuntimeTabs())
            {
                if (const auto tabImpl = _GetTabImpl(tab))
                {
                    if (const auto root = tabImpl->GetRootPane())
                    {
                        if (const auto pane = root->FindPaneBySessionId(*paneSessionId))
                        {
                            if (const auto control = pane->GetTerminalControl();
                                control && manager->RefineNativeAgentLaunchLocation(
                                    control.ContentId(), winrt::to_hstring(params["agent"].asString()), location))
                            {
                                _PublishNativeAgentObservation(control, "reset");
                                _RaiseProtocolEvent("agent_event", params);
                            }
                            return;
                        }
                    }
                }
            }
            return;
        }

        _SyncNativeAgentStatusMode();
        if (!winrt::get_self<ContentManager>(_manager)->AcceptsAgentSessionEvents(*paneSessionId))
        {
            return;
        }
        const auto eventName = params.get("event", "").asString();
        const bool sessionEnded = eventName == "agent.session.stopped" ||
                                  eventName == "agent.session.end";
        const bool sessionUnbound = eventName == "agent.session.unbind";
        const bool sessionStarted = eventName == "agent.session.started" ||
                                    eventName == "agent.session.start";
        const bool promptSubmitted = eventName == "agent.prompt.submit";
        const auto agent = params.get("agent", params.get("cli_source", "")).asString();
        const auto& payload = params["payload"];
        const auto paneOwner = payload.isObject() ? payload.get("pane_owner", Json::Value{}) : Json::Value{};
        if (agent == "opencode" && paneOwner.isBool() && !paneOwner.asBool())
        {
            return;
        }
        auto resumeCommandline = params.get("resume_commandline", "").asString();
        if (resumeCommandline.empty() && !agent.empty() && !agentSessionId.empty())
        {
            resumeCommandline = winrt::to_string(_BuildAgentResumeCommandline(agent, agentSessionId));
        }
        if (!eventName.empty() && !sessionEnded && !sessionStarted && !promptSubmitted && !sessionUnbound)
        {
            return;
        }
        if (sessionEnded && !agent.empty())
        {
            if (const auto binding = _paneAgentSessions.find(*paneSessionId);
                binding != _paneAgentSessions.end() && binding->second.sessionId == winrt::to_hstring(agentSessionId) &&
                !::Microsoft::Terminal::Settings::Model::AgentRegistry::AgentIdEquals(binding->second.agent, winrt::to_hstring(agent)))
            {
                return;
            }
        }
        for (const auto& tab : _RuntimeTabs())
        {
            if (const auto tabImpl = _GetTabImpl(tab))
            {
                if (const auto rootPane = tabImpl->GetRootPane();
                    rootPane && rootPane->FindPaneBySessionId(*paneSessionId))
                {
                    const auto clearExplicitResume = [&]() {
                        _explicitNativeAgentSessions.erase(*paneSessionId);
                        _interactiveResumeSessions.erase(*paneSessionId);
                        if (const auto pane = rootPane->FindPaneBySessionId(*paneSessionId))
                        {
                            if (const auto control = pane->GetTerminalControl())
                            {
                                winrt::get_self<ContentManager>(_manager)->SetExplicitNativeAgentProvider(control.ContentId(), {});
                            }
                        }
                    };
                    if (sessionUnbound)
                    {
                        const auto binding = _paneAgentSessions.find(*paneSessionId);
                        if (agent != "opencode" || agentSessionId.empty() ||
                            binding == _paneAgentSessions.end() ||
                            binding->second.agent != L"opencode" ||
                            binding->second.sessionId != winrt::to_hstring(agentSessionId))
                        {
                            return;
                        }
                        const auto interactiveOwner = _interactiveResumeSessions.find(*paneSessionId);
                        if (interactiveOwner == _interactiveResumeSessions.end() ||
                            (interactiveOwner->second.agent == L"opencode" &&
                             interactiveOwner->second.sessionId == winrt::to_hstring(agentSessionId)))
                        {
                            clearExplicitResume();
                        }
                        _paneAgentSessions.erase(binding);
                        if (const auto interactive = _interactiveResumeSessions.find(*paneSessionId);
                            interactive != _interactiveResumeSessions.end() &&
                            interactive->second.agent == L"opencode" &&
                            interactive->second.sessionId == winrt::to_hstring(agentSessionId))
                        {
                            _interactiveResumeSessions.erase(interactive);
                        }
                        if (const auto active = _activeCliAgentPanes.find(*paneSessionId);
                            active != _activeCliAgentPanes.end() &&
                            active->second.sessionId == winrt::to_hstring(agentSessionId))
                        {
                            _activeCliAgentPanes.erase(active);
                        }
                        if (const auto pending = _pendingRestoredSessionBindings.find(*paneSessionId);
                            pending != _pendingRestoredSessionBindings.end() &&
                            pending->second.sessionId == winrt::to_hstring(agentSessionId))
                        {
                            _pendingRestoredSessionBindings.erase(pending);
                        }
                        if (const auto ended = _richTabEndedSessionByPaneId.find(*paneSessionId);
                            ended != _richTabEndedSessionByPaneId.end() && ended->second == agentSessionId)
                        {
                            _richTabEndedSessionByPaneId.erase(ended);
                        }
                        if (_RichTabCwdDependentFieldsVisible())
                        {
                            if (const auto control = rootPane->FindPaneBySessionId(*paneSessionId)->GetTerminalControl())
                            {
                                _UpdateRichTabFirstPartyFields(control);
                            }
                            _RequestAgentSnapshotRefresh();
                        }
                        _UpdateTabIcon(*tabImpl);
                        _ApplyTabListProjection(tab);
                        return;
                    }
                    if (sessionEnded)
                    {
                        if (const auto active = _activeCliAgentPanes.find(*paneSessionId);
                            active != _activeCliAgentPanes.end())
                        {
                            const auto endedSessionId = winrt::to_hstring(agentSessionId);
                            const auto superseded = std::find(active->second.supersededSessionIds.begin(),
                                                              active->second.supersededSessionIds.end(),
                                                              endedSessionId) != active->second.supersededSessionIds.end();
                            if (agentSessionId.empty() ||
                                active->second.sessionId == endedSessionId ||
                                (active->second.sessionId.empty() && !superseded))
                            {
                                _activeCliAgentPanes.erase(active);
                            }
                        }
                    }
                    else if ((sessionStarted || promptSubmitted) && !agent.empty())
                    {
                        const auto sessionId = winrt::to_hstring(agentSessionId);
                        if (sessionStarted)
                        {
                            auto marker = _ActiveCliAgentPane{ sessionId };
                            if (const auto active = _activeCliAgentPanes.find(*paneSessionId);
                                active != _activeCliAgentPanes.end())
                            {
                                marker.supersededSessionIds = std::move(active->second.supersededSessionIds);
                                if (!active->second.sessionId.empty() && active->second.sessionId != sessionId)
                                {
                                    marker.supersededSessionIds.emplace_back(active->second.sessionId);
                                }
                            }
                            if (const auto binding = _paneAgentSessions.find(*paneSessionId);
                                binding != _paneAgentSessions.end() &&
                                !binding->second.sessionId.empty() &&
                                binding->second.sessionId != sessionId &&
                                std::find(marker.supersededSessionIds.begin(),
                                          marker.supersededSessionIds.end(),
                                          binding->second.sessionId) == marker.supersededSessionIds.end())
                            {
                                marker.supersededSessionIds.emplace_back(binding->second.sessionId);
                            }
                            _activeCliAgentPanes.insert_or_assign(*paneSessionId, std::move(marker));
                            if (agentSessionId.empty())
                            {
                                _pendingRestoredSessionBindings.erase(*paneSessionId);
                                _paneAgentSessions.erase(*paneSessionId);
                                clearExplicitResume();
                            }
                        }
                        else if (const auto active = _activeCliAgentPanes.find(*paneSessionId);
                                 active == _activeCliAgentPanes.end())
                        {
                            _activeCliAgentPanes.insert_or_assign(*paneSessionId, _ActiveCliAgentPane{ sessionId });
                        }
                        else if (active->second.sessionId.empty() &&
                                 std::find(active->second.supersededSessionIds.begin(),
                                           active->second.supersededSessionIds.end(),
                                           sessionId) == active->second.supersededSessionIds.end())
                        {
                            active->second.sessionId = sessionId;
                        }
                    }

                    if (!sessionEnded &&
                        (agentSessionId.empty() ||
                         agentSessionId.starts_with("sidekick-") ||
                         (agent.empty() && resumeCommandline.empty())))
                    {
                        if (sessionStarted)
                        {
                            _richTabEndedSessionByPaneId.erase(*paneSessionId);
                            if (_RichTabCwdDependentFieldsVisible())
                            {
                                if (const auto ownerPane = rootPane->FindPaneBySessionId(*paneSessionId))
                                {
                                    if (const auto control = ownerPane->GetTerminalControl())
                                    {
                                        _UpdateRichTabFirstPartyFields(control);
                                    }
                                }
                                _RequestAgentSnapshotRefresh();
                            }
                        }
                        _UpdateTabIcon(*tabImpl);
                        _ApplyTabListProjection(tab);
                        return;
                    }

                    if (sessionEnded)
                    {
                        if (const auto pending = _pendingRestoredSessionBindings.find(*paneSessionId);
                            pending != _pendingRestoredSessionBindings.end() &&
                            (agentSessionId.empty() || pending->second.sessionId == winrt::to_hstring(agentSessionId)))
                        {
                            _pendingRestoredSessionBindings.erase(pending);
                        }
                        // The agent exited, so there is nothing left to resume:
                        // drop the binding and let the pane restore as the
                        // plain shell it now is. Match the id when the event
                        // carries one, so a late end from a previous session
                        // cannot clear a newer binding.
                        if (const auto binding = _paneAgentSessions.find(*paneSessionId);
                            binding != _paneAgentSessions.end() &&
                            (agentSessionId.empty() ||
                             binding->second.sessionId == winrt::to_hstring(agentSessionId)))
                        {
                            _paneAgentSessions.erase(binding);
                            clearExplicitResume();
                        }
                    }
                    else
                    {
                        // Copilot nested agents submit prompts with their own
                        // non-resumable IDs. Preserve the established pane owner,
                        // while leaving other providers' existing behavior unchanged.
                        const bool preserveCopilotOwner = promptSubmitted &&
                                                          agent == "copilot" &&
                                                          _paneAgentSessions.contains(*paneSessionId);
                        if (!preserveCopilotOwner)
                        {
                            namespace Backend = ::Microsoft::Terminal::Settings::Model;
                            const auto ownerPane = rootPane->FindPaneBySessionId(*paneSessionId);
                            const auto control = ownerPane ? ownerPane->GetTerminalControl() : nullptr;
                            winrt::hstring bindingBackend;
                            if (params.isMember("wsl_distro"))
                            {
                                if (!params["wsl_distro"].isString() || params["wsl_distro"].asString().empty())
                                {
                                    _agentPaneLog("OnPaneAgentSessionChanged: invalid WSL distro");
                                    return;
                                }
                                bindingBackend = winrt::hstring{ Backend::AgentPaneBackend::Wsl(
                                    winrt::to_hstring(params["wsl_distro"].asString()),
                                    winrt::to_hstring(agent)) };
                            }
                            if (params.isMember("agent_backend"))
                            {
                                if (!params["agent_backend"].isString())
                                {
                                    _agentPaneLog("OnPaneAgentSessionChanged: invalid agent backend type");
                                    return;
                                }
                                const auto parsed = Backend::AgentPaneBackend::Parse(
                                    std::wstring_view{ winrt::to_hstring(params["agent_backend"].asString()) });
                                if (!parsed || !Backend::AgentRegistry::AgentIdEquals(parsed->agentId, winrt::to_hstring(agent)))
                                {
                                    _agentPaneLog("OnPaneAgentSessionChanged: backend does not match the CLI owner");
                                    return;
                                }
                                bindingBackend = winrt::to_hstring(params["agent_backend"].asString());
                            }
                            const auto shellName = control ? control.ShellName() : winrt::hstring{};
                            const std::wstring_view shell{ shellName };
                            if (shell.starts_with(L"wsl:"))
                            {
                                bindingBackend = winrt::hstring{ Backend::AgentPaneBackend::Wsl(
                                    shell.substr(4), std::wstring_view{ winrt::to_hstring(agent) }) };
                            }
                            const auto& payload = params["payload"];
                            const auto cwd = params.isMember("cwd") ? params["cwd"] :
                                             payload.isObject()     ? payload.get("cwd", Json::Value{}) :
                                                                      Json::Value{};
                            const winrt::hstring bindingCwd = cwd.isString() ? winrt::to_hstring(cwd.asString()) : winrt::hstring{};
                            if (!bindingBackend.empty())
                            {
                                resumeCommandline = winrt::to_string(winrt::hstring{
                                    ::Microsoft::Terminal::AgentPaneRestore::BuildResumeCommandline(
                                        bindingBackend, winrt::to_hstring(agentSessionId), bindingCwd) });
                            }
                            if (sessionStarted)
                            {
                                _pendingRestoredSessionBindings.erase(*paneSessionId);
                            }
                            const auto previous = _paneAgentSessions.find(*paneSessionId);
                            const auto sameOwner = previous != _paneAgentSessions.end() &&
                                                   previous->second.sessionId == winrt::to_hstring(agentSessionId) &&
                                                   previous->second.agent == winrt::to_hstring(agent);
                            const auto hostFence = sameOwner && bindingBackend.empty() ?
                                                       previous->second.verifiedHost : std::nullopt;
                            if (!sameOwner)
                            {
                                clearExplicitResume();
                            }
                            _paneAgentSessions.insert_or_assign(
                                *paneSessionId,
                                _PaneAgentSession{
                                    winrt::to_hstring(agentSessionId),
                                    winrt::to_hstring(agent),
                                    winrt::to_hstring(resumeCommandline),
                                    bindingBackend,
                                    bindingCwd,
                                    hostFence });
                            if (control)
                            {
                                // Accepted ownership must fence parser receipts even before the receiver is ready.
                                winrt::get_self<ContentManager>(_manager)->ConfirmNativeAgentOwner(
                                    control.ContentId(), winrt::to_hstring(agent), agentSessionId, _NativeAgentObservationSource(control, bindingBackend));
                            }
                            _agentPaneLog("OnPaneAgentSessionChanged: bound pane " + paneId + " to session " + agentSessionId);
                        }
                        else
                        {
                            _agentPaneLog("OnPaneAgentSessionChanged: ignored prompt session " + agentSessionId + " for already-bound pane " + paneId);
                        }
                    }
                    if (sessionStarted)
                    {
                        _richTabEndedSessionByPaneId.erase(*paneSessionId);
                    }
                    else if (sessionEnded)
                    {
                        const auto endedId = winrt::to_hstring(agentSessionId);
                        const auto active = _activeCliAgentPanes.find(*paneSessionId);
                        const auto binding = _paneAgentSessions.find(*paneSessionId);
                        const auto hasDifferentOwner =
                            (active != _activeCliAgentPanes.end() && !active->second.sessionId.empty() &&
                             active->second.sessionId != endedId) ||
                            (binding != _paneAgentSessions.end() && !binding->second.sessionId.empty() &&
                             binding->second.sessionId != endedId);
                        if (!hasDifferentOwner)
                        {
                            _richTabEndedSessionByPaneId.insert_or_assign(*paneSessionId, agentSessionId);
                        }
                    }
                    if (const auto ownerPane = rootPane->FindPaneBySessionId(*paneSessionId))
                    {
                        if (const auto control = ownerPane->GetTerminalControl())
                        {
                            if ((sessionStarted || promptSubmitted) && agent == "copilot" &&
                                verifiedHostContentId == control.ContentId() &&
                                _settings.GlobalSettings().EffectiveAgentSessionManagementEnabled() &&
                                !winrt::get_self<Settings::TerminalSettings>(control.Settings())->UsesManagedAgentCommand() &&
                                !params.isMember("wsl_distro") && !params.isMember("agent_backend"))
                            {
                                if (const auto binding = _paneAgentSessions.find(*paneSessionId);
                                    binding != _paneAgentSessions.end() && binding->second.agent == L"copilot" &&
                                    binding->second.sessionId == winrt::to_hstring(agentSessionId) &&
                                    !binding->second.verifiedHost &&
                                    _NativeAgentObservationSource(control, binding->second.backend).empty())
                                {
                                    const auto snapshot = _ReadProgramStatus(control);
                                    const auto revision = snapshot["revision"].isUInt64() ? snapshot["revision"].asUInt64() : 0;
                                    binding->second.verifiedHost = _PaneAgentSession::VerifiedHost{ control.ContentId(), revision };
                                }
                            }
                            _PublishNativeAgentObservation(control, "reset");
                        }
                    }
                    if (_RichTabCwdDependentFieldsVisible())
                    {
                        if (const auto ownerPane = rootPane->FindPaneBySessionId(*paneSessionId))
                        {
                            if (const auto control = ownerPane->GetTerminalControl())
                            {
                                _UpdateRichTabFirstPartyFields(control);
                            }
                        }
                        _RequestAgentSnapshotRefresh();
                    }
                    _UpdateTabIcon(*tabImpl);
                    _ApplyTabListProjection(tab);
                    return;
                }
            }
        }
    }

    // Method Description:
    // - Called when the users pressed keyBindings while CommandPaletteElement is open.
    // - As of GH#8480, this is also bound to the TabRowControl's KeyUp event.
    //   That should only fire when focus is in the tab row, which is hard to
    //   do. Notably, that's possible:
    //   - When you have enough tabs to make the little scroll arrows appear,
    //     click one, then hit tab
    //   - When Narrator is in Scan mode (which is the a11y bug we're fixing here)
    // - This method is effectively an extract of TermControl::_KeyHandler and TermControl::_TryHandleKeyBinding.
    // Arguments:
    // - e: the KeyRoutedEventArgs containing info about the keystroke.
    // Return Value:
    // - <none>
    void TerminalPage::_KeyDownHandler(const Windows::Foundation::IInspectable& /*sender*/, const Windows::UI::Xaml::Input::KeyRoutedEventArgs& e)
    {
        _DispatchKeyEvent(e, KeyDispatchScope::All);
    }

    void TerminalPage::_SidebarNavigationKeyDown(const Windows::Foundation::IInspectable& /*sender*/, const Windows::UI::Xaml::Input::KeyRoutedEventArgs& e)
    {
        _DispatchKeyEvent(e, KeyDispatchScope::SidebarNavigation);
    }

    bool TerminalPage::_IsSidebarElement(const IInspectable& element) const
    {
        if (!_isVerticalLayout || !_isVerticalRailVisible)
        {
            return false;
        }
        for (auto current = element.try_as<DependencyObject>(); current; current = Media::VisualTreeHelper::GetParent(current))
        {
            if (current == _tabStrip || current == _tabRow)
            {
                return true;
            }
        }
        return false;
    }

    void TerminalPage::_DispatchKeyEvent(const Windows::UI::Xaml::Input::KeyRoutedEventArgs& e, const KeyDispatchScope scope)
    {
        const auto keyStatus = e.KeyStatus();
        const auto vkey = gsl::narrow_cast<WORD>(e.OriginalKey());
        const auto scanCode = gsl::narrow_cast<WORD>(keyStatus.ScanCode);
        const auto modifiers = _GetPressedModifierKeys();

        // GH#11076:
        // For some weird reason we sometimes receive a WM_KEYDOWN
        // message without vkey or scanCode if a user drags a tab.
        // The KeyChord constructor has a debug assertion ensuring that all KeyChord
        // either have a valid vkey/scanCode. This is important, because this prevents
        // accidental insertion of invalid KeyChords into classes like ActionMap.
        if (!vkey && !scanCode)
        {
            return;
        }

        // Alt-Numpad# input will send us a character once the user releases
        // Alt, so we should be ignoring the individual keydowns. The character
        // will be sent through the TSFInputControl. See GH#1401 for more
        // details
        if (modifiers.IsAltPressed() && (vkey >= VK_NUMPAD0 && vkey <= VK_NUMPAD9))
        {
            return;
        }

        // GH#2235: Terminal::Settings hasn't been modified to differentiate
        // between AltGr and Ctrl+Alt yet.
        // -> Don't check for key bindings if this is an AltGr key combination.
        if (modifiers.IsAltGrPressed())
        {
            return;
        }

        const auto actionMap = _settings.ActionMap();
        if (!actionMap)
        {
            return;
        }

        const KeyChord chord{
            modifiers.IsCtrlPressed(),
            modifiers.IsAltPressed(),
            modifiers.IsShiftPressed(),
            modifiers.IsWinPressed(),
            vkey,
            scanCode,
        };
        const auto cmd = actionMap.GetActionByKeyChord(chord);
        if (!cmd)
        {
            return;
        }

        const auto action = cmd.ActionAndArgs();
        const auto sidebarNavigation = action.Action() == ShortcutAction::NextSidebarTab ||
                                       action.Action() == ShortcutAction::PrevSidebarTab;
        const auto sidebarFilter = action.Action() == ShortcutAction::ToggleSidebarAgentsOnly ||
                                   action.Action() == ShortcutAction::OpenAgentSessions ||
                                   action.Action() == ShortcutAction::ToggleSidebarRecentAgentSessions;
        // TabRow forwards KeyUp for legacy commands; navigation already ran on PreviewKeyDown.
        if ((scope == KeyDispatchScope::SidebarNavigation && !sidebarNavigation) ||
            (scope == KeyDispatchScope::SidebarFilters && !sidebarFilter) ||
            ((sidebarNavigation || scope == KeyDispatchScope::SidebarFilters) && keyStatus.IsKeyReleased))
        {
            return;
        }
        const auto handled = (action.Action() == ShortcutAction::ToggleSidebar ||
                              action.Action() == ShortcutAction::SwitchToTab ||
                              action.Action() == ShortcutAction::OpenAgentSessions ||
                              action.Action() == ShortcutAction::TabSearch || sidebarFilter) ?
                                 _actionDispatch->DoAction(chord, action) :
                                 _actionDispatch->DoAction(action);
        if (!handled)
        {
            return;
        }

        if (_commandPaletteIs(Visibility::Visible) &&
            action.Action() != ShortcutAction::ToggleCommandPalette &&
            action.Action() != ShortcutAction::TabSearch)
        {
            CommandPaletteElement().Visibility(Visibility::Collapsed);
        }
        if (_suggestionsControlIs(Visibility::Visible) &&
            action.Action() != ShortcutAction::ToggleCommandPalette)
        {
            SuggestionsElement().Visibility(Visibility::Collapsed);
        }

        // Let's assume the user has bound the dead key "^" to a sendInput command that sends "b".
        // If the user presses the two keys "^a" it'll produce "bâ", despite us marking the key event as handled.
        // The following is used to manually "consume" such dead keys and clear them from the keyboard state.
        _ClearKeyboardState(vkey, scanCode);
        e.Handled(true);
    }

    bool TerminalPage::OnDirectKeyEvent(const uint32_t vkey, const uint8_t scanCode, const bool down)
    {
        const auto modifiers = _GetPressedModifierKeys();
        if (vkey == VK_SPACE && modifiers.IsAltPressed() && down)
        {
            if (const auto actionMap = _settings.ActionMap())
            {
                const KeyChord chord{
                    modifiers.IsCtrlPressed(),
                    modifiers.IsAltPressed(),
                    modifiers.IsShiftPressed(),
                    modifiers.IsWinPressed(),
                    gsl::narrow_cast<int32_t>(vkey),
                    scanCode,
                };
                if (const auto cmd = actionMap.GetActionByKeyChord(chord))
                {
                    const auto action = cmd.ActionAndArgs();
                    return (action.Action() == ShortcutAction::ToggleSidebar ||
                            action.Action() == ShortcutAction::SwitchToTab ||
                            action.Action() == ShortcutAction::ToggleSidebarAgentsOnly ||
                            action.Action() == ShortcutAction::ToggleSidebarRecentAgentSessions ||
                            action.Action() == ShortcutAction::OpenAgentSessions ||
                            action.Action() == ShortcutAction::TabSearch) ?
                               _actionDispatch->DoAction(chord, action) :
                               _actionDispatch->DoAction(action);
                }
            }
        }
        return false;
    }

    // Method Description:
    // - Get the modifier keys that are currently pressed. This can be used to
    //   find out which modifiers (ctrl, alt, shift) are pressed in events that
    //   don't necessarily include that state.
    // - This is a copy of TermControl::_GetPressedModifierKeys.
    // Return Value:
    // - The Microsoft::Terminal::Core::ControlKeyStates representing the modifier key states.
    ControlKeyStates TerminalPage::_GetPressedModifierKeys() noexcept
    {
        const auto window = CoreWindow::GetForCurrentThread();
        // DONT USE
        //      != CoreVirtualKeyStates::None
        // OR
        //      == CoreVirtualKeyStates::Down
        // Sometimes with the key down, the state is Down | Locked.
        // Sometimes with the key up, the state is Locked.
        // IsFlagSet(Down) is the only correct solution.

        struct KeyModifier
        {
            VirtualKey vkey;
            ControlKeyStates flags;
        };

        constexpr std::array<KeyModifier, 7> modifiers{ {
            { VirtualKey::RightMenu, ControlKeyStates::RightAltPressed },
            { VirtualKey::LeftMenu, ControlKeyStates::LeftAltPressed },
            { VirtualKey::RightControl, ControlKeyStates::RightCtrlPressed },
            { VirtualKey::LeftControl, ControlKeyStates::LeftCtrlPressed },
            { VirtualKey::Shift, ControlKeyStates::ShiftPressed },
            { VirtualKey::RightWindows, ControlKeyStates::RightWinPressed },
            { VirtualKey::LeftWindows, ControlKeyStates::LeftWinPressed },
        } };

        ControlKeyStates flags;

        for (const auto& mod : modifiers)
        {
            const auto state = window.GetKeyState(mod.vkey);
            const auto isDown = WI_IsFlagSet(state, CoreVirtualKeyStates::Down);

            if (isDown)
            {
                flags |= mod.flags;
            }
        }

        return flags;
    }

    // Method Description:
    // - Discards currently pressed dead keys.
    // - This is a copy of TermControl::_ClearKeyboardState.
    // Arguments:
    // - vkey: The vkey of the key pressed.
    // - scanCode: The scan code of the key pressed.
    void TerminalPage::_ClearKeyboardState(const WORD vkey, const WORD scanCode) noexcept
    {
        std::array<BYTE, 256> keyState;
        if (!GetKeyboardState(keyState.data()))
        {
            return;
        }

        // As described in "Sometimes you *want* to interfere with the keyboard's state buffer":
        //   http://archives.miloush.net/michkap/archive/2006/09/10/748775.html
        // > "The key here is to keep trying to pass stuff to ToUnicode until -1 is not returned."
        std::array<wchar_t, 16> buffer;
        while (ToUnicodeEx(vkey, scanCode, keyState.data(), buffer.data(), gsl::narrow_cast<int>(buffer.size()), 0b1, nullptr) < 0)
        {
        }
    }

    // Method Description:
    // - Configure the AppKeyBindings to use our ShortcutActionDispatch and the updated ActionMap
    //    as the object to handle dispatching ShortcutAction events.
    // Arguments:
    // - bindings: An IActionMapView object to wire up with our event handlers
    void TerminalPage::_HookupKeyBindings(const IActionMapView& actionMap) noexcept
    {
        _bindings->SetDispatch(*_actionDispatch);
        _bindings->SetActionMap(actionMap);
    }

    // Method Description:
    // - Register our event handlers with our ShortcutActionDispatch. The
    //   ShortcutActionDispatch is responsible for raising the appropriate
    //   events for an ActionAndArgs. WE'll handle each possible event in our
    //   own way.
    // Arguments:
    // - <none>
    void TerminalPage::_RegisterActionCallbacks()
    {
        // Hook up the ShortcutActionDispatch object's events to our handlers.
        // They should all be hooked up here, regardless of whether or not
        // there's an actual keychord for them.
#define ON_ALL_ACTIONS(action) HOOKUP_ACTION(action);
        ALL_SHORTCUT_ACTIONS
        INTERNAL_SHORTCUT_ACTIONS
#undef ON_ALL_ACTIONS
    }

    // Method Description:
    // - Get the title of the currently focused terminal control. If this tab is
    //   the focused tab, then also bubble this title to any listeners of our
    //   TitleChanged event.
    // Arguments:
    // - tab: the Tab to update the title for.
    void TerminalPage::_UpdateTitle(const Tab& tab)
    {
        if (tab == _GetFocusedTab())
        {
            TitleChanged.raise(*this, nullptr);
        }
    }

    // Method Description:
    // - Connects event handlers to the TermControl for events that we want to
    //   handle. This includes:
    //    * the Copy and Paste events, for setting and retrieving clipboard data
    //      on the right thread
    // Arguments:
    // - term: The newly created TermControl to connect the events for
    static std::string _FormatRichTabSessionId(const winrt::guid& sessionId)
    {
        wchar_t buffer[40]{};
        StringFromGUID2(sessionId, buffer, ARRAYSIZE(buffer));
        std::wstring value{ buffer };
        if (value.size() > 2 && value.front() == L'{' && value.back() == L'}')
        {
            value = value.substr(1, value.size() - 2);
        }
        return winrt::to_string(winrt::hstring{ value });
    }

    std::string TerminalPage::_FindSessionIdForControl(const TermControl& control)
    {
        if (const auto conn = control.Connection())
        {
            const auto sid = conn.SessionId();
            if (sid != winrt::guid{})
            {
                return _FormatRichTabSessionId(sid);
            }
        }
        return {};
    }

    void TerminalPage::_AttachOrUpdateRichTabControl(const TermControl& control)
    {
        if constexpr (!Feature_RichTabProviders::IsEnabled())
        {
            return;
        }
        if (!control)
        {
            return;
        }
        if (control.ConnectionState() != ConnectionState::Connected &&
            !winrt::get_self<ContentManager>(_manager)->UsesNativeAgentFallback(control.ContentId()))
        {
            return;
        }

        const auto sessionId = _FindSessionIdForControl(control);
        if (sessionId.empty())
        {
            return;
        }

        const auto key = reinterpret_cast<uintptr_t>(winrt::get_abi(control));
        const auto workingDirectory = std::filesystem::path{ control.WorkingDirectory().c_str() };
        const auto authoritative = control.WorkingDirectoryReportedByShell();
        const auto shellName = control.ShellName();
        std::optional<std::string> shellType;
        if (!shellName.empty())
        {
            shellType = winrt::to_string(shellName);
        }

        auto& broker = ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::Instance();
        std::optional<::Microsoft::Terminal::RichTab::Provider::ProviderBroker::AttachmentId> existing;
        std::optional<::Microsoft::Terminal::RichTab::Provider::ProviderBroker::AttachmentId> staleAttachment;
        uint64_t reservation = 0;
        {
            std::lock_guard lock{ _richTabAttachmentsMutex };
            if (const auto found = _richTabAttachments.find(key); found != _richTabAttachments.end())
            {
                if (found->second.sessionId == sessionId)
                {
                    existing = found->second.id;
                }
                else
                {
                    staleAttachment = found->second.id;
                    const auto staleSessionId = found->second.sessionId;
                    _richTabAttachments.erase(found);
                    const auto sessionStillAttached = std::ranges::any_of(
                        _richTabAttachments,
                        [&](const auto& pair) {
                            return pair.second.sessionId == staleSessionId;
                        });
                    if (!sessionStillAttached)
                    {
                        _richTabPresentations.erase(staleSessionId);
                    }
                }
            }
            reservation = _nextRichTabAttachmentReservation++;
        }
        if (staleAttachment)
        {
            broker.Detach(*staleAttachment);
        }

        if (existing)
        {
            broker.UpdateContext(*existing, workingDirectory, authoritative, shellType);
            if (_RichTabCwdDependentFieldsVisible())
            {
                _UpdateRichTabFirstPartyFields(control);
            }
            return;
        }

        auto firstPartyFields = _BuildRichTabFirstPartyFields(control);
        ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::VisibleFieldMap visibleFields;
        visibleFields.emplace("com.microsoft.intelligent-terminal.git-status",
                              std::unordered_set<std::string>{ _richTabVisibleFields.begin(), _richTabVisibleFields.end() });
        const auto attachment = broker.Attach(
            {
                sessionId,
                workingDirectory,
                authoritative,
                shellType,
                std::move(firstPartyFields),
            },
            [weakThis = get_weak(), key, reservation](const auto& update) {
                if (const auto page = weakThis.get())
                {
                    page->Dispatcher().RunAsync(
                        winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
                        [weakThis, key, reservation, update]() {
                            if (const auto page = weakThis.get())
                            {
                                page->_ApplyRichTabUpdate(key, reservation, update);
                            }
                        });
                }
            },
            std::move(visibleFields));
        if (attachment != 0)
        {
            std::lock_guard lock{ _richTabAttachmentsMutex };
            _richTabAttachments.insert_or_assign(
                key,
                RichTabAttachment{ attachment, sessionId, reservation });
        }
        if (attachment != 0 && _RichTabCwdDependentFieldsVisible())
        {
            _UpdateRichTabFirstPartyFields(control);
        }
    }

    void TerminalPage::_DetachRichTabControl(const TermControl& control)
    {
        if constexpr (!Feature_RichTabProviders::IsEnabled())
        {
            return;
        }
        if (!control)
        {
            return;
        }

        const auto key = reinterpret_cast<uintptr_t>(winrt::get_abi(control));
        std::optional<RichTabAttachment> attachment;
        {
            std::lock_guard lock{ _richTabAttachmentsMutex };
            if (const auto found = _richTabAttachments.find(key); found != _richTabAttachments.end())
            {
                attachment = std::move(found->second);
                _richTabAttachments.erase(found);
                const auto sessionStillAttached = std::ranges::any_of(
                    _richTabAttachments,
                    [&](const auto& pair) {
                        return pair.second.sessionId == attachment->sessionId;
                    });
                if (!sessionStillAttached)
                {
                    _richTabPresentations.erase(attachment->sessionId);
                }
            }
        }
        if (attachment)
        {
            ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::Instance().Detach(attachment->id);
        }
    }

    void TerminalPage::_NotifyRichTabControl(
        const TermControl& control,
        const ::Microsoft::Terminal::RichTab::Provider::ActivationEvent reason)
    {
        if constexpr (!Feature_RichTabProviders::IsEnabled())
        {
            return;
        }
        if (!control)
        {
            return;
        }

        const auto key = reinterpret_cast<uintptr_t>(winrt::get_abi(control));
        ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::AttachmentId attachment{ 0 };
        {
            std::lock_guard lock{ _richTabAttachmentsMutex };
            if (const auto found = _richTabAttachments.find(key); found != _richTabAttachments.end())
            {
                attachment = found->second.id;
            }
        }
        if (attachment != 0)
        {
            ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::Instance().Notify(attachment, reason);
        }
    }

    void TerminalPage::_ReleaseRichTabAttachments(const std::shared_ptr<Pane>& rootPane)
    {
        if (!rootPane)
        {
            return;
        }
        rootPane->WalkTree([&](const auto& pane) {
            if (const auto control = pane->GetTerminalControl())
            {
                _DetachRichTabControl(control);
            }
            return false;
        });
    }

    void TerminalPage::_SyncNativeAgentStatusMode()
    {
        const auto enabled = _settings.GlobalSettings().EffectiveAgentSessionManagementEnabled();
        if (_lastEffectiveAgentSessionManagementEnabled != enabled)
        {
            _lastEffectiveAgentSessionManagementEnabled = enabled;
            const auto manager = winrt::get_self<ContentManager>(_manager);
            manager->SetNativeAgentSessionEventsEnabled(enabled);
            if (!enabled)
            {
                std::erase_if(_paneAgentSessions, [&](const auto& entry) {
                    return !_explicitNativeAgentSessions.contains(entry.first) &&
                           !manager->AcceptsAgentSessionEvents(entry.first);
                });
                std::erase_if(_activeCliAgentPanes, [&](const auto& entry) {
                    return !manager->AcceptsAgentSessionEvents(entry.first);
                });
            }
            for (const auto& runtimeTab : _RuntimeTabs())
            {
                if (const auto tab = _GetTabImpl(runtimeTab); tab && tab->GetRootPane())
                {
                    tab->GetRootPane()->WalkTree([&](const auto& pane) {
                        if (const auto control = pane->GetTerminalControl())
                        {
                            _PublishNativeAgentObservation(control, "reset", true);
                        }
                        return false;
                    });
                }
            }
        }
    }

    std::string TerminalPage::_NativeAgentObservationSource(const TermControl& control, const winrt::hstring& backendId)
    {
        const auto shellName = winrt::to_string(control.ShellName());
        if (shellName.starts_with("wsl:") && shellName.size() > 4)
        {
            return shellName;
        }
        if (backendId.empty())
        {
            return {};
        }
        if (const auto backend = ::Microsoft::Terminal::Settings::Model::AgentPaneBackend::Parse(std::wstring_view{ backendId }))
        {
            return backend->source == ::Microsoft::Terminal::Settings::Model::AgentPaneBackendSource::Wsl ?
                       "wsl:" + winrt::to_string(winrt::hstring{ backend->wslDistro }) : "Host";
        }
        return {};
    }

    Json::Value TerminalPage::_NativeAgentObservationLocation(const std::string_view source)
    {
        if (source == "Host")
        {
            return Json::Value{ "Host" };
        }
        Json::Value location;
        if (source.starts_with("wsl:") && source.size() > 4)
        {
            location["Wsl"]["distro"] = std::string{ source.substr(4) };
        }
        return location;
    }

    bool TerminalPage::_NativeAgentReceiverSnapshotReady(
        const Json::Value& response, const uint64_t capturedGeneration, const uint64_t currentGeneration)
    {
        return response.isObject() && capturedGeneration != 0 && capturedGeneration == currentGeneration &&
            response["native_observation_receiver_generation"].isUInt64() &&
            response["native_observation_receiver_generation"].asUInt64() == capturedGeneration &&
            response["native_observation_listener_ready"].isBool() &&
            response["native_observation_listener_ready"].asBool();
    }

    void TerminalPage::_PreserveNativeAgentIdentity(const TermControl& control)
    {
        const auto paneId = _TryParsePaneSessionId(_FindSessionIdForControl(control));
        const auto manager = winrt::get_self<ContentManager>(_manager);
        const auto identity = manager->NativeAgentObservationForContent(control.ContentId());
        if (!paneId || !identity || identity->receiverGeneration != _nativeAgentStatusSnapshotReceiverGeneration)
        {
            return;
        }
        const auto row = _richTabAgentStatusByPaneId.find(*paneId);
        if (row == _richTabAgentStatusByPaneId.end())
        {
            return;
        }
        const auto& info = row->second;
        if (info.sessionId.empty() || info.paneSessionId != paneId || info.modeEpoch != identity->modeEpoch ||
            !::Microsoft::Terminal::Settings::Model::AgentRegistry::AgentIdEquals(
                winrt::to_hstring(info.providerId), identity->providerId) ||
            info.windowId != identity->windowId || info.tabId != identity->tabId ||
            (!identity->agentSessionId.empty() && info.sessionId != identity->agentSessionId) ||
            (!identity->location.empty() && info.location != _NativeAgentObservationLocation(identity->location)))
        {
            return;
        }
        std::string location;
        if (info.location.isString() && info.location.asString() == "Host")
        {
            location = "Host";
        }
        else if (info.location.isObject() && info.location["Wsl"].isObject() &&
                 info.location["Wsl"]["distro"].isString() && !info.location["Wsl"]["distro"].asString().empty())
        {
            location = "wsl:" + info.location["Wsl"]["distro"].asString();
        }
        if (!location.empty())
        {
            manager->RetainQualifiedNativeAgentIdentity(control.ContentId(), identity->modeEpoch, info.sessionId, location);
        }
    }

    void TerminalPage::_ReplayNativeAgentObservationsForReceiver(const uint64_t receiverGeneration)
    {
        if (receiverGeneration == 0 || receiverGeneration != SharedWta::Instance().MasterGeneration())
        {
            return;
        }
        const auto replacement = _lastReadyNativeAgentReceiverGeneration != receiverGeneration;
        _lastReadyNativeAgentReceiverGeneration = receiverGeneration;
        if (replacement && _settings.GlobalSettings().EffectiveAgentSessionManagementEnabled())
        {
            for (const auto& runtimeTab : _RuntimeTabs())
            {
                if (const auto tab = _GetTabImpl(runtimeTab); tab && tab->GetRootPane())
                {
                    for (const auto& [paneId, binding] : _paneAgentSessions)
                    {
                        const auto active = _activeCliAgentPanes.find(paneId);
                        const auto interactive = _interactiveResumeSessions.find(paneId);
                        const auto confirmed = active != _activeCliAgentPanes.end() ?
                                                   active->second.sessionId == binding.sessionId :
                                                   interactive != _interactiveResumeSessions.end() &&
                                                       interactive->second.sessionId == binding.sessionId &&
                                                       interactive->second.agent == binding.agent;
                        if (binding.sessionId.empty() || binding.agent.empty() ||
                            !confirmed)
                        {
                            continue;
                        }
                        if (const auto pane = tab->GetRootPane()->FindPaneBySessionId(paneId))
                        {
                            if (const auto control = pane->GetTerminalControl();
                                control && control.ConnectionState() == ConnectionState::Connected)
                            {
                                // Replay only a confirmed, still-live shell binding.
                                // This registers identity; it never launches or resumes a CLI.
                                _pendingRestoredSessionBindings.try_emplace(
                                    paneId,
                                    _PendingRestoredSessionBinding{
                                        binding.sessionId,
                                        binding.agent,
                                        binding.cwd.empty() ? control.WorkingDirectory() : binding.cwd,
                                        binding.backend,
                                        0,
                                        true });
                            }
                        }
                    }
                }
            }
        }
        for (const auto& tabId : std::exchange(_tabsAwaitingRestoredBindings, {}))
        {
            if (const auto tab = _FindTabByStableId(tabId))
            {
                _ReplayRestoredSessionBindings(tab);
            }
        }
        for (const auto& runtimeTab : _RuntimeTabs())
        {
            if (const auto tab = _GetTabImpl(runtimeTab))
            {
                _ReplayRestoredSessionBindings(tab, /*helperSubscribed*/ false);
            }
        }
        for (const auto& runtimeTab : _RuntimeTabs())
        {
            if (const auto tab = _GetTabImpl(runtimeTab); tab && tab->GetRootPane())
            {
                tab->GetRootPane()->WalkTree([&](const auto& pane) {
                    if (const auto control = pane->GetTerminalControl())
                    {
                        const auto manager = winrt::get_self<ContentManager>(_manager);
                        if (!replacement && _settings.GlobalSettings().EffectiveAgentSessionManagementEnabled() &&
                            !manager->UsesNativeAgentFallback(control.ContentId()))
                        {
                            return false;
                        }
                        const auto identity = manager->NativeAgentObservationForContent(control.ContentId());
                        const auto paneId = _TryParsePaneSessionId(_FindSessionIdForControl(control));
                        if (!replacement && identity && paneId)
                        {
                            const auto row = _richTabAgentStatusByPaneId.find(*paneId);
                            if (row != _richTabAgentStatusByPaneId.end() &&
                                identity->receiverGeneration == receiverGeneration &&
                                row->second.modeEpoch == identity->modeEpoch &&
                                row->second.windowId == identity->windowId && row->second.tabId == identity->tabId &&
                                ::Microsoft::Terminal::Settings::Model::AgentRegistry::AgentIdEquals(
                                    winrt::to_hstring(row->second.providerId), identity->providerId) &&
                                (identity->agentSessionId.empty() || row->second.sessionId == identity->agentSessionId) &&
                                (identity->location.empty() || row->second.location == _NativeAgentObservationLocation(identity->location)))
                            {
                                return false;
                            }
                        }
                        if (replacement)
                        {
                            if (!manager->UsesNativeAgentFallback(control.ContentId()))
                            {
                                _PublishNativeAgentObservation(control, "reset", true, std::nullopt, true);
                            }
                            else
                            {
                                _PublishNativeAgentObservation(control, "progress", true, control.TaskbarState(), true);
                            }
                        }
                        else
                        {
                            // Retry an unacknowledged admission without replaying old activity.
                            _PublishNativeAgentObservation(control, "reset", false, std::nullopt, true);
                        }
                    }
                    return false;
                });
            }
        }
    }

    static Json::Value _ReadProgramStatus(const TermControl& control)
    {
        const auto encoded = winrt::to_string(control.ProgramStatusJson());
        Json::Value snapshot;
        Json::CharReaderBuilder builder;
        std::string errors;
        const std::unique_ptr<Json::CharReader> reader{ builder.newCharReader() };
        if (!reader->parse(encoded.data(), encoded.data() + encoded.size(), &snapshot, &errors) || !snapshot.isObject())
        {
            LOG_HR_MSG(E_UNEXPECTED, "Invalid terminal program status snapshot");
            return {};
        }
        return snapshot;
    }

    static winrt::hstring _ProgramStatusLabel(const ::Microsoft::Terminal::ProgramStatusPresentation::Category category)
    {
        using Category = ::Microsoft::Terminal::ProgramStatusPresentation::Category;
        switch (category)
        {
        case Category::InputRequest:
        case Category::Blocked:
        case Category::Attention:
            return RS_(L"VerticalTabsHistoryStatusAttention");
        case Category::Error:
            return RS_(L"VerticalTabsHistoryStatusError");
        case Category::Working:
            return RS_(L"VerticalTabsHistoryStatusWorking");
        case Category::Done:
            return RS_(L"ProgramStatusCompleted");
        case Category::Idle:
            return RS_(L"VerticalTabsHistoryStatusIdle");
        default:
            return {};
        }
    }

    static void _ProgramTaskDescription(::Microsoft::Terminal::ProgramStatusPresentation::PaneStatus& status, const Json::Value& snapshot)
    {
        status.taskState = snapshot.get("state", "").isString() ? snapshot["state"].asString() : std::string{};
        status.blockKind = snapshot.get("kind", "").isString() ? snapshot["kind"].asString() : std::string{};
        status.title = snapshot["title"].isString() ? std::wstring{ winrt::to_hstring(snapshot["title"].asString()) } : std::wstring{};
        status.message = snapshot["message"].isString() ? std::wstring{ winrt::to_hstring(snapshot["message"].asString()) } : std::wstring{};
    }

    ::Microsoft::Terminal::ProgramStatusPresentation::PaneStatus TerminalPage::_ProgramPaneStatus(const Json::Value& snapshot, const TermControl& control)
    {
        ::Microsoft::Terminal::ProgramStatusPresentation::PaneStatus result;
        result.observed = snapshot.get("observed", false).asBool();
        result.nativeLeaseActive = snapshot.get("native_lease_active", result.observed).asBool();
        result.working = snapshot.get("working", 0).asUInt();
        result.blocked = snapshot.get("blocked", 0).asUInt();
        result.error = snapshot.get("error", 0).asUInt();
        result.unseenDone = snapshot.get("unseen_done", 0).asUInt();
        result.unseenError = snapshot.get("unseen_error", 0).asUInt();
        const auto receiver = SharedWta::Instance().MasterGeneration();
        const auto manager = winrt::get_self<ContentManager>(_manager);
        result.suppressLegacyProgress = manager->SuppressesNativeAgentLegacyBadge(control.ContentId(), receiver);
        _ProgramTaskDescription(result, snapshot);
        if (const auto connection = control.Connection())
        {
            result.connectionError = connection.State() == ConnectionState::Failed;
        }
        if (const auto canonical = _RichTabAgentInfoForControl(control))
        {
            if (canonical->oscAuthoritySinceRevision)
            {
                result.oscOwned = _nativeAgentStatusSnapshotReceiverGeneration == receiver &&
                                  canonical->paneSessionId == _TryParsePaneSessionId(_FindSessionIdForControl(control)) &&
                                  manager->MatchesNativeAgentProgramAuthority(
                                      control.ContentId(), canonical->oscAuthorityModeEpoch, receiver, *canonical->oscAuthoritySinceRevision);
            }
            else if (!manager->SuppressesNativeAgentLegacyBadge(control.ContentId(), receiver, false))
            {
                result.canonicalInput = canonical->inputRequired;
                result.canonicalAttention = canonical->status == "Attention";
                result.connectionError = result.connectionError || canonical->canonicalError;
                result.canonicalWorking = canonical->canonicalWorking;
                result.inputMessage = winrt::to_hstring(canonical->inputMessage);
            }
        }
        if (snapshot["progress"].isUInt() && snapshot["progress"].asUInt() <= 100)
        {
            result.progress = snapshot["progress"].asUInt();
        }
        return result;
    }

    std::optional<::Microsoft::Terminal::ProgramStatusPresentation::PaneStatus> TerminalPage::_ParseHistoryProgramStatus(const Json::Value& pane)
    {
        Json::Value response;
        response["pane_statuses"].append(pane);
        const auto statuses = _ParsePaneAgentStatuses(response);
        const auto& program = pane["program_status"];
        const auto counts = { "working", "blocked", "unseen_done", "unseen_error" };
        const auto strings = { "state", "kind", "title", "message", "task_id" };
        if (statuses.size() != 1 || !program.isObject() || !program["observed"].isBool() ||
            (!program["native_lease_active"].isNull() && !program["native_lease_active"].isBool()) ||
            (!program["error"].isNull() && (!program["error"].isUInt() || program["error"].asUInt() > 256)) ||
            std::ranges::any_of(counts, [&](const auto key) { return !program[key].isUInt() || program[key].asUInt() > 256; }) ||
            std::ranges::any_of(strings, [&](const auto key) { return !program[key].isNull() && !program[key].isString(); }) ||
            (!program["progress"].isNull() && (!program["progress"].isUInt() || program["progress"].asUInt() > 100)))
        {
            LOG_HR_MSG(E_INVALIDARG, "WTA history program status has an invalid facet");
            return std::nullopt;
        }
        if (!program["observed"].asBool())
        {
            return std::nullopt;
        }
        const auto& canonical = statuses.front();
        auto result = ::Microsoft::Terminal::ProgramStatusPresentation::PaneStatus{
            true,
            program.get("native_lease_active", program["observed"]).asBool(),
            program["working"].asUInt(),
            program["blocked"].asUInt(),
            program["unseen_done"].asUInt(),
            program["unseen_error"].asUInt(),
            canonical.inputRequired,
            canonical.status == "Attention",
            canonical.canonicalError,
            program["progress"].isUInt() ? std::optional<uint32_t>{ program["progress"].asUInt() } : std::nullopt,
            canonical.canonicalWorking,
        };
        result.error = program.get("error", 0).asUInt();
        _ProgramTaskDescription(result, program);
        result.inputMessage = winrt::to_hstring(canonical.inputMessage);
        return result;
    }

    winrt::hstring TerminalPage::_ProgramSummaryText(const ::Microsoft::Terminal::ProgramStatusPresentation::Summary& summary)
    {
        using Category = ::Microsoft::Terminal::ProgramStatusPresentation::Category;
        if (summary.category == Category::None)
        {
            return {};
        }
        auto text = std::wstring{ _ProgramStatusLabel(summary.category) };
        if (summary.category == Category::Blocked && summary.blockKind == "permission")
        {
            text = RS_(L"ProgramStatusPermissionRequested");
        }
        else if (summary.category == Category::Blocked && summary.blockKind == "auth")
        {
            text = RS_(L"ProgramStatusWaitingAuthentication");
        }
        return winrt::hstring{ ::Microsoft::Terminal::ProgramStatusPresentation::FormatText(
            summary, text, summary.progress ? _FormatLocalizedPercentValue(*summary.progress) : winrt::hstring{}) };
    }

    enum class ProgramStatusDetailsSurface
    {
        TabHover,
        PaneList,
    };

    static winrt::hstring _ProgramStatusDetails(const Json::Value& snapshot,
                                              const ::Microsoft::Terminal::ProgramStatusPresentation::PaneStatus& status,
                                              const ProgramStatusDetailsSurface surface)
    {
        using Category = ::Microsoft::Terminal::ProgramStatusPresentation::Category;
        const auto showSourceLabels = surface == ProgramStatusDetailsSurface::PaneList;
        std::wstring details;
        if (showSourceLabels && (status.canonicalInput || status.canonicalWorking))
        {
            details.append(L"Hook/ACP: ");
            details.append(_ProgramStatusLabel(status.canonicalInput ? Category::InputRequest : Category::Working));
            if (status.canonicalInput && !status.inputMessage.empty())
            {
                details.append(L" | \u2068");
                details.append(::Microsoft::Terminal::ProgramStatusPresentation::DisplayText(status.inputMessage));
                details.append(L"\u2069");
            }
        }
        if (showSourceLabels)
        {
            if (!details.empty())
            {
                details.append(L"\n");
            }
            details.append(L"OSC 7501:");
        }
        else if (status.canonicalInput && !status.inputMessage.empty())
        {
            details.append(L"\u2068");
            details.append(::Microsoft::Terminal::ProgramStatusPresentation::DisplayText(status.inputMessage));
            details.append(L"\u2069");
        }
        for (const bool archived : { false, true })
        {
            for (const auto& record : snapshot[archived ? "results" : "records"])
            {
                if (archived &&
                    (!record.get("unread", false).asBool() ||
                     std::any_of(snapshot["records"].begin(), snapshot["records"].end(), [&](const auto& current) {
                         return current["id"] == record["id"] && current["state"] == record["state"];
                     })))
                {
                    continue;
                }
                const auto state = record["state"].asString();
                const auto showResult = state == "done" || state == "error";
                if (!showSourceLabels &&
                    ((showResult && !record.get("unread", false).asBool()) ||
                     (!showResult && record["title"].asString().empty() && record["message"].asString().empty())))
                {
                    continue;
                }
                const auto category = state == "working" ? Category::Working :
                                      state == "blocked" ? Category::Blocked :
                                      state == "done"    ? Category::Done :
                                      state == "error"   ? Category::Error :
                                                           Category::Idle;
                if (!details.empty())
                {
                    details.append(L"\n");
                }
                if (showSourceLabels)
                {
                    details.append(L"/");
                    details.append(winrt::to_hstring(record.get("id", "").asString()));
                    details.append(L": ");
                }
                if (archived)
                {
                    details.append(RS_(L"ProgramStatusPreviousResult"));
                    details.append(L" - ");
                }
                auto hasText = showSourceLabels || showResult;
                if (hasText)
                {
                    details.append(_ProgramStatusLabel(category));
                }
                if (showSourceLabels && record["progress"].isUInt())
                {
                    details.append(fmt::format(FMT_COMPILE(L" {}%"), record["progress"].asUInt()));
                }
                for (const auto* field : { "app", "title", "kind", "message" })
                {
                    if (!showSourceLabels && (std::string_view{ field } == "app" || std::string_view{ field } == "kind"))
                    {
                        continue;
                    }
                    if (record[field].isString() && !record[field].asString().empty())
                    {
                        const auto value = winrt::to_hstring(record[field].asString());
                        details.append(hasText ? L" | \u2068" : L"\u2068");
                        details.append(::Microsoft::Terminal::ProgramStatusPresentation::DisplayText(std::wstring_view{ value.c_str(), value.size() }));
                        details.append(L"\u2069");
                        hasText = true;
                    }
                }
                if (details.size() > 16384)
                {
                    return winrt::hstring{ details };
                }
            }
        }
        return winrt::hstring{ details };
    }

    void TerminalPage::_UpdateProgramStatusForTab(Tab& tab)
    {
        if constexpr (!Feature_ProgramStatusProtocol::IsEnabled())
        {
            return;
        }
        using namespace ::Microsoft::Terminal::ProgramStatusPresentation;
        std::vector<PaneStatus> panes;
        std::vector<std::pair<uint32_t, TermControl>> controls;
        std::wstring details;
        if (const auto root = tab.GetRootPane())
        {
            root->WalkTree([&](const auto& pane) {
                if (const auto control = pane->GetTerminalControl())
                {
                    const auto snapshot = _ReadProgramStatus(control);
                    auto status = _ProgramPaneStatus(snapshot, control);
                    panes.push_back(status);
                    controls.emplace_back(pane->ContentId().value(), control);
                    if (status.observed && details.size() < 32768)
                    {
                        const auto paneDetails = _ProgramStatusDetails(snapshot, status, ProgramStatusDetailsSurface::TabHover);
                        if (!paneDetails.empty())
                        {
                            if (!details.empty())
                            {
                                details.append(L"\n\n");
                            }
                            const auto title = control.Title();
                            if (std::wstring_view{ title }.find_first_not_of(L" \t\r\n") != std::wstring_view::npos)
                            {
                                details.append(title);
                                details.append(L"\n");
                            }
                            details.append(paneDetails);
                        }
                    }
                }
                return false;
            });
        }
        const auto summary = std::any_of(panes.begin(), panes.end(), [](const auto& pane) { return pane.observed; }) ? Reduce(panes) : Summary{};
        auto text = _ProgramSummaryText(summary);
        std::vector<Pane::TaskbarStateWithContentId> states;
        for (size_t i = 0; i < panes.size(); ++i)
        {
            const auto& pane = panes[i];
            const auto canonicalOverlay = pane.canonicalInput || pane.canonicalAttention || pane.connectionError || pane.canonicalWorking;
            // WTA's qualified ownership can outlast the local native lease.
            const auto& [contentId, control] = controls[i];
            if (!pane.SuppressesLegacyBadge() && !pane.nativeLeaseActive && !canonicalOverlay)
            {
                if (winrt::get_self<ContentManager>(_manager)->SuppressesNativeAgentLegacyPercent(control.ContentId()))
                {
                    states.push_back({
                        .CombinedState = winrt::make<implementation::TaskbarState>(control.TaskbarState(), 0),
                        .ContentId = contentId,
                    });
                }
                continue;
            }
            const auto category = Reduce(std::span{ &pane, 1 }).category;
            const auto state = category == Category::InputRequest || category == Category::Blocked ? 4u :
                               category == Category::Error                                         ? 2u :
                               category == Category::Attention                                     ? 4u :
                               category == Category::Working                                       ? (summary.progress ? 1u : 3u) :
                                                                                                     0u;
            states.push_back({
                .CombinedState = winrt::make<implementation::TaskbarState>(state, summary.progress.value_or(0)),
                .ContentId = contentId,
                // Synthesized error/paused states are meaningful to the taskbar, but have no progress to draw in the header.
                .StatusOnly = state == 2 || state == 4,
            });
        }
        tab.SetProgramStatusPresentation(text, winrt::hstring{ details }, std::move(states), StatusId(summary.category), _tabStrip.RichTabAgentStatusVisible());
    }

    void TerminalPage::_PublishNativeAgentObservation(const TermControl& control, const std::string_view kind, const bool reset, const std::optional<uint64_t> progressState, const bool birthBeforeReset, Json::Value* const promptContext, const uint64_t promptProgressReceipt)
    {
        const auto retiring = kind == "foreground_retired";
        if (!retiring)
        {
            _SyncNativeAgentStatusMode();
        }
        const auto paneId = _FindSessionIdForControl(control);
        const auto tabId = _FindTabIdForControl(control);
        if (paneId.empty() || tabId.empty())
        {
            return;
        }
        const auto manager = winrt::get_self<ContentManager>(_manager);
        if (!retiring)
        {
            _PreserveNativeAgentIdentity(control);
        }
        const auto receiverGeneration = SharedWta::Instance().MasterGeneration();
        if (receiverGeneration != 0 && _lastReadyNativeAgentReceiverGeneration != receiverGeneration)
        {
            if (!retiring)
            {
                _RequestAgentSnapshotRefresh();
            }
            return;
        }
        const auto previous = manager->NativeAgentObservationForContent(control.ContentId());
        if (retiring && (!previous || previous->receiverGeneration != receiverGeneration ||
                         previous->agentSessionId.empty() || previous->location.empty() ||
                         previous->windowId != _WindowProperties.WindowId() || previous->tabId != tabId))
        {
            return;
        }
        const auto paneSessionId = _TryParsePaneSessionId(paneId);
        const auto enabled = _settings.GlobalSettings().EffectiveAgentSessionManagementEnabled() &&
                             !manager->UsesNativeAgentFallback(control.ContentId());
        std::string agentSessionId;
        std::string source;
        bool explicitBinding = false;
        if (paneSessionId)
        {
            if (const auto binding = _paneAgentSessions.find(*paneSessionId);
                binding != _paneAgentSessions.end() && _explicitNativeAgentSessions.contains(*paneSessionId))
            {
                explicitBinding = true;
                agentSessionId = winrt::to_string(binding->second.sessionId);
                if (!agentSessionId.empty())
                {
                    source = _NativeAgentObservationSource(control, binding->second.backend);
                }
            }
        }
        if (!explicitBinding && previous &&
            ::Microsoft::Terminal::Settings::Model::AgentRegistry::AgentIdEquals(
                previous->providerId, manager->NativeAgentProviderId(control.ContentId())))
        {
            agentSessionId = previous->receiverGeneration != receiverGeneration && !previous->qualifiedSessionId.empty() ?
                                 previous->qualifiedSessionId :
                                 previous->agentSessionId;
            source = previous->location;
        }
        if (!retiring && explicitBinding && agentSessionId.empty() && previous)
        {
            manager->RetainQualifiedNativeAgentIdentity(control.ContentId(), previous->modeEpoch, {}, {});
        }
        winrt::hstring hookProviderId;
        _PaneAgentSession::VerifiedHost* verifiedHost = nullptr;
        if (enabled && paneSessionId)
        {
            if (const auto binding = _paneAgentSessions.find(*paneSessionId);
                binding != _paneAgentSessions.end() && !binding->second.sessionId.empty())
            {
                hookProviderId = binding->second.agent;
                agentSessionId = winrt::to_string(binding->second.sessionId);
                source = _NativeAgentObservationSource(control, binding->second.backend);
                if (source.empty() && binding->second.verifiedHost &&
                    binding->second.verifiedHost->contentId == control.ContentId())
                {
                    source = "Host";
                    verifiedHost = &*binding->second.verifiedHost;
                }
            }
        }
        if (!enabled && paneSessionId && source == "Host")
        {
            if (const auto binding = _paneAgentSessions.find(*paneSessionId);
                binding != _paneAgentSessions.end() && binding->second.verifiedHost &&
                binding->second.verifiedHost->contentId == control.ContentId() &&
                winrt::to_string(binding->second.sessionId) == agentSessionId)
            {
                verifiedHost = &*binding->second.verifiedHost;
            }
        }
        const auto oldBadgeSuppressed = manager->SuppressesNativeAgentLegacyBadge(control.ContentId(), receiverGeneration);
        const auto identity = (kind == "removed" || retiring) && previous ?
                                  *previous :
                                  manager->AdmitNativeAgentObservation(
                                      control.ContentId(), _WindowProperties.WindowId(), tabId, agentSessionId, source, reset, receiverGeneration, hookProviderId);
        if (identity.modeEpoch == 0)
        {
            return;
        }
        if (verifiedHost && previous && previous->location == "Host" &&
            previous->modeEpoch != identity.modeEpoch)
        {
            const auto snapshot = _ReadProgramStatus(control);
            verifiedHost->afterRevision = snapshot.get("revision", Json::UInt64{ 0 }).asUInt64();
        }
        const auto verifiedHostAfterRevision = verifiedHost ?
                                                   std::optional{ verifiedHost->afterRevision } : std::nullopt;
        Json::Value params;
        params["pane_id"] = paneId;
        params["provider_id"] = winrt::to_string(identity.providerId);
        params["window_id"] = Json::UInt64{ identity.windowId };
        params["tab_id"] = identity.tabId;
        params["mode_epoch"] = Json::UInt64{ identity.modeEpoch };
        if (identity.receiverGeneration != 0)
        {
            params["receiver_generation"] = Json::UInt64{ identity.receiverGeneration };
        }
        if (!identity.agentSessionId.empty())
        {
            params["agent_session_id"] = identity.agentSessionId;
        }
        const auto observationLocation = _NativeAgentObservationLocation(identity.location);
        if (!observationLocation.isNull())
        {
            params["location"] = observationLocation;
        }
        const auto refreshRetiredOverlay = [&] {
            if (const auto tab = _FindTabByStableId(winrt::to_hstring(tabId)))
            {
                _UpdateProgramStatusForTab(*tab);
                _RefreshTabStripPaneItems(tab);
            }
        };
        if (retiring)
        {
            manager->RecordNativeAgentProgramPublication(control.ContentId(), identity.modeEpoch, std::nullopt);
            manager->RetireNativeAgentBadge(control.ContentId(), identity.modeEpoch, promptProgressReceipt);
            params["kind"] = "foreground_retired";
            params["cause"] = "shell_prompt";
            params["prompt_id"] = Json::UInt64{ ++_nativeAgentPromptSequence };
            params["program_revision"] = Json::UInt64{ identity.publishedProgramRevision };
            if (promptContext)
            {
                *promptContext = params;
            }
            _RaiseProtocolEvent("native_agent_observation", params);
            refreshRetiredOverlay();
            return;
        }
        const auto publishProgram = [&](Json::Value& params, Json::Value snapshot) {
            const auto reportRevision = snapshot.get("report_revision", Json::UInt64{ 0 }).asUInt64();
            snapshot.removeMember("report_revision");
            if (verifiedHostAfterRevision &&
                ((snapshot.get("native_lease_active", false).asBool() && reportRevision <= *verifiedHostAfterRevision) ||
                 (!snapshot.get("native_lease_active", false).asBool() &&
                  identity.publishedProgramRevision <= *verifiedHostAfterRevision)))
            {
                return;
            }
            const auto revision = snapshot["revision"].asUInt64();
            manager->RecordNativeAgentProgramPublication(control.ContentId(), identity.modeEpoch, revision);
            const auto candidate = _programBadgeDispositionReceiver == receiverGeneration &&
                !identity.agentSessionId.empty() && !observationLocation.isNull() &&
                snapshot.get("observed", false).asBool() &&
                snapshot.get("native_lease_active", false).asBool() && snapshot["state"].isString() &&
                manager->BeginProgramBadgeCandidate(control.ContentId(), identity.modeEpoch, revision);
            if (candidate)
            {
                params["resolve_program_badge"] = true;
                // Install the overlay before publishing to WTA.
                refreshRetiredOverlay();
            }
            params["program_status"] = std::move(snapshot);
            const auto sent = _RaiseProtocolEvent("native_agent_observation", params);
            if (sent && candidate)
            {
                auto probe = params;
                probe.removeMember("launch_cwd");
                probe["program_status"] = Json::Value{ Json::objectValue };
                probe["program_status"]["revision"] = Json::UInt64{ revision };
                probe["program_status"]["observed"] = false;
                const auto contentId = control.ContentId();
                std::erase_if(_programBadgeRetries, [&](const auto& retry) {
                    return retry.contentId == contentId &&
                           !manager->HasPendingProgramBadgeCandidate(contentId, retry.receiver, retry.epoch, retry.revision);
                });
                _programBadgeRetries.push_back({ std::move(probe), contentId, receiverGeneration, identity.modeEpoch, revision });
                _ScheduleProgramBadgeRetry();
            }
            else if (candidate)
            {
                manager->ResolveProgramBadgeCandidate(control.ContentId(), identity, revision, false, false);
                refreshRetiredOverlay();
            }
        };
        const auto cachedOscAuthority = paneSessionId && [&] {
            const auto row = _richTabAgentStatusByPaneId.find(*paneSessionId);
            return row != _richTabAgentStatusByPaneId.end() && row->second.oscAuthoritySinceRevision.has_value();
        }();
        params["pane_created_at_ms"] = Json::UInt64{ identity.paneCreatedAtMs };
        params["pane_creation_sequence"] = Json::UInt64{ identity.paneCreationSequence };
        if (!previous || previous->modeEpoch != identity.modeEpoch || birthBeforeReset)
        {
            if (const auto connection = control.Connection().try_as<TerminalConnection::ConptyConnection>();
                connection && winrt::get_self<Settings::TerminalSettings>(control.Settings())->UsesManagedAgentCommand())
            {
                if (const auto cwd = connection.StartingDirectory(); !cwd.empty())
                {
                    params["launch_cwd"] = winrt::to_string(cwd);
                }
            }
            if (birthBeforeReset && !enabled && !identity.agentSessionId.empty() &&
                (explicitBinding || !identity.qualifiedLocation.empty()))
            {
                auto birth = params;
                birth["agent"] = winrt::to_string(identity.providerId);
                birth["cwd"] = winrt::to_string(control.WorkingDirectory());
                birth["window_id"] = std::to_string(identity.windowId);
                const auto& location = identity.location.empty() ? identity.qualifiedLocation : identity.location;
                if (location.starts_with("wsl:") && location.size() > 4)
                {
                    birth["wsl_distro"] = location.substr(4);
                }
                const auto setPredecessor = [&](const std::string& sessionId, const uint64_t epoch) {
                    birth["expected_previous_binding"]["agent_session_id"] = sessionId;
                    birth["expected_previous_binding"]["mode_epoch"] = Json::UInt64{ epoch };
                };
                if (previous && previous->receiverGeneration == receiverGeneration &&
                    previous->modeEpoch < identity.modeEpoch)
                {
                    const auto& previousSession = previous->agentSessionId.empty() ? previous->qualifiedSessionId : previous->agentSessionId;
                    const auto& previousLocation = previous->location.empty() ? previous->qualifiedLocation : previous->location;
                    if (!previousSession.empty() &&
                        (previousSession != identity.agentSessionId || previous->providerId != identity.providerId ||
                         (previousLocation.empty() ? "Host" : previousLocation) != (location.empty() ? "Host" : location)))
                    {
                        setPredecessor(previousSession, previous->modeEpoch);
                    }
                }
                if (!birth.isMember("expected_previous_binding") && paneSessionId &&
                    _lastReadyNativeAgentReceiverGeneration == receiverGeneration)
                {
                    if (const auto row = _richTabAgentStatusByPaneId.find(*paneSessionId);
                        row != _richTabAgentStatusByPaneId.end() && row->second.modeEpoch && *row->second.modeEpoch != 0 &&
                        *row->second.modeEpoch < identity.modeEpoch && !row->second.sessionId.empty() &&
                        row->second.windowId == identity.windowId && row->second.tabId == identity.tabId &&
                        (row->second.sessionId != identity.agentSessionId ||
                         row->second.providerId != winrt::to_string(identity.providerId) ||
                         row->second.location != _NativeAgentObservationLocation(location.empty() ? "Host" : location)))
                    {
                        setPredecessor(row->second.sessionId, *row->second.modeEpoch);
                    }
                }
                _RaiseProtocolEvent("session_born_bound", birth);
            }
            params["kind"] = "reset";
            params["tracking_enabled"] = enabled;
            if (enabled)
            {
                const auto parsedProgress = progressState ? progressState : manager->NativeAgentProgressForContent(control.ContentId());
                if (parsedProgress)
                {
                    params["current_progress_state"] = Json::UInt64{ *parsedProgress };
                }
            }
            if (paneSessionId && (!enabled ||
                                  (_richTabAgentStatusByPaneId.contains(*paneSessionId) && _richTabAgentStatusByPaneId.at(*paneSessionId).modeEpoch)))
            {
                _richTabAgentStatusByPaneId.erase(*paneSessionId);
            }
            _RaiseProtocolEvent("native_agent_observation", params);
            if constexpr (Feature_ProgramStatusProtocol::IsEnabled())
            {
                auto snapshot = _ReadProgramStatus(control);
                if (!verifiedHostAfterRevision && snapshot.isObject() && snapshot.get("observed", false).asBool() && kind != "program_status")
                {
                    snapshot.removeMember("records");
                    snapshot.removeMember("results");
                    auto program = params;
                    program.removeMember("tracking_enabled");
                    program["kind"] = "program_status";
                    publishProgram(program, std::move(snapshot));
                }
            }
            if (!enabled && !birthBeforeReset && identity.initialAdmission && control.TaskbarState() != 0)
            {
                auto initialProgress = params;
                initialProgress.removeMember("tracking_enabled");
                initialProgress["kind"] = "progress";
                initialProgress["progress_state"] = Json::UInt64{ control.TaskbarState() };
                _RaiseProtocolEvent("native_agent_observation", initialProgress);
            }
            if (!enabled && (!previous || previous->modeEpoch != identity.modeEpoch) &&
                SharedWta::Instance().IsRunning())
            {
                _RequestAgentSnapshotRefresh();
            }
            if ((cachedOscAuthority || oldBadgeSuppressed) && previous && previous->modeEpoch != identity.modeEpoch)
            {
                refreshRetiredOverlay();
            }
        }
        if (kind != "reset" && (!enabled || kind == "progress" || kind == "removed" || kind == "program_status"))
        {
            params.removeMember("tracking_enabled");
            params["kind"] = std::string{ kind };
            if (kind == "progress")
            {
                params["progress_state"] = Json::UInt64{ progressState.value_or(control.TaskbarState()) };
            }
            else if (kind == "program_status")
            {
                auto snapshot = _ReadProgramStatus(control);
                if (!snapshot.isObject())
                {
                    return;
                }
                snapshot.removeMember("records");
                snapshot.removeMember("results");
                publishProgram(params, std::move(snapshot));
                return;
            }
            _RaiseProtocolEvent("native_agent_observation", params);
            if (kind == "removed")
            {
                manager->RemoveNativeAgentObservation(control.ContentId());
                if (paneSessionId)
                {
                    _richTabAgentStatusByPaneId.erase(*paneSessionId);
                }
                if (cachedOscAuthority || oldBadgeSuppressed)
                {
                    refreshRetiredOverlay();
                }
            }
        }
    }

    void TerminalPage::_PublishNativeAgentSignal(const TermControl& control, const bool attention, const uint64_t progressState)
    {
        _SyncNativeAgentStatusMode();
        if (!_lastEffectiveAgentSessionManagementEnabled.value() || !attention ||
            winrt::get_self<ContentManager>(_manager)->UsesNativeAgentFallback(control.ContentId()))
        {
            _PublishNativeAgentObservation(control, attention ? "bell" : "progress", false, progressState);
        }
    }

    std::optional<TerminalPage::_RichTabAgentInfo> TerminalPage::_ManagedProfileLaunchInfoForControl(const TermControl& control)
    {
        const auto connection = control.Connection().try_as<TerminalConnection::ConptyConnection>();
        if (!connection || connection.State() > ConnectionState::Connected ||
            !winrt::get_self<Settings::TerminalSettings>(control.Settings())->UsesManagedAgentCommand())
        {
            return std::nullopt;
        }
        const auto paneId = _TryParsePaneSessionId(_FindSessionIdForControl(control));
        const auto manager = winrt::get_self<ContentManager>(_manager);
        const auto provider = manager->NativeAgentProviderId(control.ContentId());
        if (!paneId || provider.empty() || _richTabEndedSessionByPaneId.contains(*paneId) ||
            manager->HasReportedAgentStatus(control.ContentId()))
        {
            return std::nullopt;
        }
        _RichTabAgentInfo info{ {}, "Idle", winrt::to_string(provider), std::nullopt, paneId };
        if (const auto binding = _paneAgentSessions.find(*paneId);
            binding != _paneAgentSessions.end())
        {
            info.sessionId = winrt::to_string(binding->second.sessionId);
        }
        if (const auto cwd = connection.StartingDirectory(); !cwd.empty())
        {
            info.cwd = winrt::to_string(cwd);
        }
        info.launchMetadata = true;
        return info;
    }

    std::optional<TerminalPage::_RichTabAgentInfo> TerminalPage::_RichTabAgentInfoForControl(const TermControl& control)
    {
        const auto paneSessionId = _TryParsePaneSessionId(_FindSessionIdForControl(control));
        if (!paneSessionId)
        {
            return std::nullopt;
        }
        if (!_settings.GlobalSettings().EffectiveAgentSessionManagementEnabled() ||
            winrt::get_self<ContentManager>(_manager)->UsesNativeAgentFallback(control.ContentId()))
        {
            const auto identity = winrt::get_self<ContentManager>(_manager)->NativeAgentObservationForContent(control.ContentId());
            if (identity)
            {
                if (identity->receiverGeneration != _nativeAgentStatusSnapshotReceiverGeneration ||
                    identity->receiverGeneration != SharedWta::Instance().MasterGeneration())
                {
                    return _ManagedProfileLaunchInfoForControl(control);
                }
                if (const auto info = _richTabAgentStatusByPaneId.find(*paneSessionId);
                    info != _richTabAgentStatusByPaneId.end() &&
                    info->second.modeEpoch == identity->modeEpoch &&
                    ::Microsoft::Terminal::Settings::Model::AgentRegistry::AgentIdEquals(
                        winrt::to_hstring(info->second.providerId), identity->providerId) &&
                    info->second.windowId == identity->windowId && info->second.tabId == identity->tabId)
                {
                    if (!identity->agentSessionId.empty())
                    {
                        if (info->second.sessionId != identity->agentSessionId ||
                            (!identity->location.empty() &&
                             info->second.location != _NativeAgentObservationLocation(identity->location)))
                        {
                            return std::nullopt;
                        }
                    }
                    return info->second;
                }
                return _ManagedProfileLaunchInfoForControl(control);
            }
            // ACP helper panes retain their direct status; an ordinary shell
            // must not acquire native-agent status from historical/hook caches.
            if (!winrt::get_self<ContentManager>(_manager)->AcceptsAgentSessionEvents(*paneSessionId))
            {
                return _ManagedProfileLaunchInfoForControl(control);
            }
        }
        if (const auto info = _richTabAgentStatusByPaneId.find(*paneSessionId);
            info != _richTabAgentStatusByPaneId.end() && !info->second.modeEpoch)
        {
            return info->second;
        }
        const auto findSessionInfo = [&](const winrt::hstring& sessionId, const winrt::hstring& agent) -> std::optional<_RichTabAgentInfo> {
            if (sessionId.empty())
            {
                return std::nullopt;
            }
            const auto sessionIdString = winrt::to_string(sessionId);
            if (const auto info = _richTabAgentStatusBySessionId.find(sessionIdString);
                info != _richTabAgentStatusBySessionId.end() &&
                (info->second.paneSessionId == paneSessionId ||
                 (!info->second.paneSessionId && !agent.empty() && info->second.providerId == winrt::to_string(agent))))
            {
                return info->second;
            }
            return std::nullopt;
        };
        if (const auto binding = _paneAgentSessions.find(*paneSessionId);
            binding != _paneAgentSessions.end())
        {
            if (const auto info = findSessionInfo(binding->second.sessionId, binding->second.agent))
            {
                return info;
            }
        }
        if (const auto active = _activeCliAgentPanes.find(*paneSessionId);
            active != _activeCliAgentPanes.end())
        {
            if (const auto info = findSessionInfo(active->second.sessionId, {}))
            {
                return info;
            }
        }
        return _ManagedProfileLaunchInfoForControl(control);
    }

    std::pair<bool, std::optional<std::string>> TerminalPage::_RichTabAgentCwdForControl(const TermControl& control)
    {
        const auto paneId = _TryParsePaneSessionId(_FindSessionIdForControl(control));
        if (!paneId)
        {
            return { false, std::nullopt };
        }
        const auto info = _RichTabAgentInfoForControl(control);
        if (info && info->launchMetadata)
        {
            return { true, info->cwd };
        }
        std::optional<std::string> expectedSession;
        bool hasOwner = false;
        if (const auto marker = _activeCliAgentPanes.find(*paneId);
            marker != _activeCliAgentPanes.end())
        {
            hasOwner = true;
            if (!marker->second.sessionId.empty())
            {
                expectedSession = winrt::to_string(marker->second.sessionId);
            }
        }
        else if (const auto binding = _paneAgentSessions.find(*paneId);
                 binding != _paneAgentSessions.end())
        {
            hasOwner = true;
            if (!binding->second.sessionId.empty())
            {
                expectedSession = winrt::to_string(binding->second.sessionId);
            }
        }
        if (!_activeCliAgentPanes.contains(*paneId) &&
            _paneAgentSessions.contains(*paneId))
        {
            if (const auto ended = _richTabEndedSessionByPaneId.find(*paneId);
                ended != _richTabEndedSessionByPaneId.end() &&
                (!expectedSession || ended->second.empty() || ended->second == *expectedSession))
            {
                return { false, std::nullopt };
            }
        }
        if (hasOwner && !expectedSession)
        {
            return { true, std::nullopt };
        }
        if (!hasOwner)
        {
            hasOwner = !winrt::get_self<ContentManager>(_manager)->NativeAgentProviderId(control.ContentId()).empty();
            if (!hasOwner)
            {
                for (const auto& runtimeTab : _RuntimeTabs())
                {
                    if (const auto tab = _GetTabImpl(runtimeTab))
                    {
                        if (const auto rootPane = tab->GetRootPane();
                            rootPane && rootPane->WalkTree([&](const auto& pane) {
                                return pane->GetTerminalControl() == control &&
                                       static_cast<bool>(pane->GetContent().try_as<AgentPaneContent>());
                            }))
                        {
                            hasOwner = true;
                            break;
                        }
                    }
                }
            }
        }
        const auto live = info &&
                          (info->status == "Idle" || info->status == "Working" ||
                           info->status == "Attention" || info->status == "Error") &&
                          info->paneSessionId == paneId;
        if (!live)
        {
            return { hasOwner, std::nullopt };
        }
        if (const auto ended = _richTabEndedSessionByPaneId.find(*paneId);
            ended != _richTabEndedSessionByPaneId.end() &&
            (ended->second.empty() || ended->second == info->sessionId))
        {
            return { expectedSession.has_value(), std::nullopt };
        }
        if (expectedSession && info->sessionId != *expectedSession)
        {
            return { true, std::nullopt };
        }
        if (!_richTabAgentCwdAvailable)
        {
            return { true, std::nullopt };
        }
        return { true, info->cwd };
    }

    bool TerminalPage::_RichTabCwdDependentFieldsVisible() const
    {
        return _tabStrip.RichTabWorkingDirectoryVisible() ||
               _tabStrip.RichTabRepositoryVisible() ||
               _tabStrip.RichTabBranchVisible() ||
               _tabStrip.RichTabChangesVisible();
    }

    std::vector<std::string> TerminalPage::_SelectedRichTabVisibleFields() const
    {
        std::vector<std::string> fields;
        for (const auto& [visible, name] : {
                 std::pair{ _tabStrip.RichTabAgentStatusVisible(), "agentStatus" },
                 std::pair{ _tabStrip.RichTabWorkingDirectoryVisible(), "workingDirectory" },
                 std::pair{ _tabStrip.RichTabRepositoryVisible(), "repository" },
                 std::pair{ _tabStrip.RichTabBranchVisible(), "branch" },
                 std::pair{ _tabStrip.RichTabChangesVisible(), "changes" } })
        {
            if (visible)
            {
                fields.emplace_back(name);
            }
        }
        return fields;
    }

    void TerminalPage::_UpdateAgentCompletions()
    {
        const auto manager = winrt::get_self<ContentManager>(_manager);
        for (const auto& runtimeTab : _RuntimeTabs())
        {
            if (const auto tab = _GetTabImpl(runtimeTab))
            {
                const auto activeControl = tab->GetActiveTerminalControl();
                const auto focusedControl = _CanAcknowledgePaneActivity(*tab, activeControl) ? activeControl : nullptr;
                if (const auto root = tab->GetRootPane())
                {
                    root->WalkTree([&](const auto& pane) {
                        if (const auto control = pane->GetTerminalControl();
                            control && control.TransferState() == Microsoft::Terminal::Control::ContentTransferState::Owned)
                        {
                            const auto focused = focusedControl &&
                                                 focusedControl.TransferState() == Microsoft::Terminal::Control::ContentTransferState::Owned &&
                                                 focusedControl.ContentId() == control.ContentId();
                            if (const auto info = _RichTabAgentInfoForControl(control); info && !info->launchMetadata && info->paneSessionId)
                            {
                                manager->UpdateAgentCompletion(
                                    control.ContentId(), *info->paneSessionId, info->sessionId, info->providerId, info->status, focused);
                            }
                        }
                        return false;
                    });
                }
                _RefreshTabUnreadActivity(*tab);
            }
        }
    }

    bool TerminalPage::_HasUnreadAgentActivity(const TermControl& control, bool* needsAttention)
    {
        if (needsAttention)
        {
            *needsAttention = false;
        }
        if (!control || control.TransferState() != Microsoft::Terminal::Control::ContentTransferState::Owned)
        {
            return false;
        }
        auto kind = winrt::get_self<ContentManager>(_manager)->UnreadAgentCompletion(control.ContentId());
        if constexpr (Feature_ProgramStatusProtocol::IsEnabled())
        {
            if (control.Connection())
            {
                const auto snapshot = _ReadProgramStatus(control);
                if (snapshot["revision"].isUInt64())
                {
                    if (snapshot.get("unseen_error", 0).asUInt() != 0)
                    {
                        kind = ContentManager::UnreadAgentCompletionKind::Attention;
                    }
                    else if (snapshot.get("unseen_done", 0).asUInt() != 0 &&
                             kind == ContentManager::UnreadAgentCompletionKind::None)
                    {
                        kind = ContentManager::UnreadAgentCompletionKind::Complete;
                    }
                }
            }
        }
        if (needsAttention)
        {
            *needsAttention = kind == ContentManager::UnreadAgentCompletionKind::Attention;
        }
        return kind != ContentManager::UnreadAgentCompletionKind::None;
    }

    void TerminalPage::_RefreshTabUnreadActivity(Tab& tab)
    {
        bool unread = false;
        bool needsAttention = false;
        if (const auto root = tab.GetRootPane())
        {
            root->WalkTree([&](const auto& pane) {
                bool paneNeedsAttention = false;
                if (const auto control = pane->GetTerminalControl(); _HasUnreadAgentActivity(control, &paneNeedsAttention))
                {
                    unread = true;
                    needsAttention = needsAttention || paneNeedsAttention;
                }
                return false;
            });
        }
        tab.SetUnreadAgentActivity(unread, needsAttention);
    }

    bool TerminalPage::_CanAcknowledgePaneActivity(const Tab& tab, const TermControl& control) const
    {
        return tab.Content() && tab.IsFocused() &&
               _selectedTabItem() == tab.TabViewItem() &&
               control && control.TransferState() == Microsoft::Terminal::Control::ContentTransferState::Owned &&
               tab.GetActiveTerminalControl() == control;
    }

    void TerminalPage::_ReadFocusedPaneAgentActivity(Tab& tab)
    {
        if (const auto control = tab.GetActiveTerminalControl();
            _GetTabIndex(tab) && _CanAcknowledgePaneActivity(tab, control))
        {
            if constexpr (Feature_ProgramStatusProtocol::IsEnabled())
            {
                if (control.Connection())
                {
                    const auto snapshot = _ReadProgramStatus(control);
                    if (snapshot["revision"].isUInt64())
                    {
                        control.AcknowledgeProgramStatus(snapshot["revision"].asUInt64());
                    }
                }
            }
            winrt::get_self<ContentManager>(_manager)->MarkAgentCompletionRead(control.ContentId());
        }
    }

    void TerminalPage::_AgentCompletionChanged(const winrt::guid& paneId)
    {
        for (const auto& runtimeTab : _RuntimeTabs())
        {
            if (const auto tab = _GetTabImpl(runtimeTab))
            {
                if (const auto root = tab->GetRootPane())
                {
                    if (const auto pane = root->FindPaneBySessionId(paneId))
                    {
                        _RefreshTabUnreadActivity(*tab);
                        if (const auto control = pane->GetTerminalControl())
                        {
                            _UpdateRichTabFirstPartyFields(control);
                        }
                        _RefreshRichTabForTab(*tab, false, false);
                        _RefreshTabStripPaneItems(tab);
                        break;
                    }
                }
            }
        }
        if (_tabStrip)
        {
            winrt::get_self<implementation::TabStrip>(_tabStrip)->RefreshHistoryAgentCompletions();
        }
    }

    bool TerminalPage::_HistoryItemHasUnreadCompletion(const TerminalApp::TabStripHistoryItem& item) const
    {
        const auto paneId = _TryParsePaneSessionId(winrt::to_string(item.PaneSessionId()));
        return item.IsLive() && (item.Status() == L"Idle" || item.Status() == L"Attention") && paneId &&
               winrt::get_self<ContentManager>(_manager)->HasUnreadAgentCompletion(
                   *paneId, winrt::to_string(item.SessionId()), winrt::to_string(item.AgentId()));
    }

    std::string_view TerminalPage::_AgentStatusForPresentation(const _RichTabAgentInfo& info) const
    {
        if (info.status == "Idle" && info.paneSessionId &&
            winrt::get_self<ContentManager>(_manager)->HasUnreadAgentCompletion(
                *info.paneSessionId, info.sessionId, info.providerId))
        {
            return "Complete";
        }
        return info.status;
    }

    std::unordered_map<std::string, std::string> TerminalPage::_BuildRichTabFirstPartyFields(const TermControl& control)
    {
        std::unordered_map<std::string, std::string> firstPartyFields;
        if (const auto agentInfo = _RichTabAgentInfoForControl(control);
            agentInfo && agentInfo->status != "Historical" && agentInfo->status != "Ended")
        {
            const auto status = _AgentStatusForPresentation(*agentInfo);
            firstPartyFields.emplace("agentStatus", winrt::to_string(_SidebarHistoryStatusText(status)));
            firstPartyFields.emplace("agentStatusId", status);
        }
        firstPartyFields.emplace("branchLabel", winrt::to_string(RS_(L"VerticalTabsMetadataBranch/Text")));
        firstPartyFields.emplace("changesLabel", winrt::to_string(RS_(L"VerticalTabsMetadataChanges/Text")));
        return firstPartyFields;
    }

    void TerminalPage::_UpdateRichTabFirstPartyFields(const TermControl& control)
    {
        const auto key = reinterpret_cast<uintptr_t>(winrt::get_abi(control));
        ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::AttachmentId attachment{ 0 };
        {
            std::lock_guard lock{ _richTabAttachmentsMutex };
            if (const auto found = _richTabAttachments.find(key); found != _richTabAttachments.end())
            {
                attachment = found->second.id;
            }
        }
        if (attachment == 0)
        {
            return;
        }
        if (!_agentSnapshotLoaded &&
            !_agentSnapshotRefreshInFlight &&
            !_agentSnapshotAutoRefreshBlocked)
        {
            _RequestAgentSnapshotRefresh();
        }

        ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::Instance().UpdateFirstPartyFields(
            attachment,
            _BuildRichTabFirstPartyFields(control));
        if (_RichTabCwdDependentFieldsVisible())
        {
            const auto [active, cwd] = _RichTabAgentCwdForControl(control);
            ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::Instance().UpdateAgentWorkingDirectory(
                attachment, active, cwd);
        }
    }

    void TerminalPage::_RefreshRichTabForTab(Tab& tab, const bool activate, const bool refreshPaneItems)
    {
        _UpdateProgramStatusForTab(tab);
        if constexpr (!Feature_RichTabProviders::IsEnabled())
        {
            tab.SetRichTabPresentation(std::nullopt);
            return;
        }

        // The auxiliary assistant is not a sidebar pane; its focus must not replace terminal metadata.
        const auto activePane = tab.GetActivePane();
        const auto pane = activePane && activePane->IsAgentPane() ?
                              _SourceTerminalPaneForTab(tab.get_strong()) :
                              activePane;
        const auto control = pane ? pane->GetTerminalControl() : nullptr;
        if (!control)
        {
            tab.SetRichTabPresentation(std::nullopt);
            return;
        }

        _AttachOrUpdateRichTabControl(control);
        _UpdateRichTabFirstPartyFields(control);
        const auto key = reinterpret_cast<uintptr_t>(winrt::get_abi(control));
        ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::AttachmentId attachment{ 0 };
        {
            std::lock_guard lock{ _richTabAttachmentsMutex };
            if (const auto found = _richTabAttachments.find(key); found != _richTabAttachments.end())
            {
                attachment = found->second.id;
            }
        }
        const auto sessionId = _FindSessionIdForControl(control);
        if (const auto presentation = _richTabPresentations.find(sessionId);
            presentation != _richTabPresentations.end())
        {
            tab.SetRichTabPresentation(presentation->second.presentation);
        }
        else
        {
            tab.SetRichTabPresentation(std::nullopt);
        }

        if (refreshPaneItems)
        {
            if (const auto projectedTab = _GetTabByTabViewItem(tab.TabViewItem());
                projectedTab)
            {
                _RefreshTabStripPaneItems(_GetTabImpl(projectedTab));
            }
        }

        if (activate)
        {
            if (attachment != 0)
            {
                ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::Instance().Activate(attachment);
            }
        }
    }

    void TerminalPage::_ScheduleProgramBadgeRetry()
    {
        if (_agentSnapshotRefreshInFlight || _programBadgeRetryScheduled)
        {
            return;
        }
        const auto receiver = SharedWta::Instance().MasterGeneration();
        const auto manager = winrt::get_self<ContentManager>(_manager);
        std::erase_if(_programBadgeRetries, [&](const auto& retry) {
            return retry.attempts >= 3 || _programBadgeDispositionReceiver != receiver || retry.receiver != receiver ||
                   !manager->HasPendingProgramBadgeCandidate(retry.contentId, receiver, retry.epoch, retry.revision);
        });
        if (!_programBadgeRetries.empty())
        {
            _programBadgeRetryScheduled = true;
            _RetryProgramBadgeDisposition();
        }
    }

    safe_void_coroutine TerminalPage::_RetryProgramBadgeDisposition()
    {
        const auto weakThis = get_weak();
        const auto dispatcher = Dispatcher();
        co_await winrt::resume_after(1s);
        co_await winrt::resume_foreground(dispatcher);
        if (const auto page = weakThis.get())
        {
            page->_programBadgeRetryScheduled = false;
            if (page->_agentSnapshotRefreshInFlight)
            {
                co_return; // Completion schedules the next attempt.
            }
            const auto receiver = SharedWta::Instance().MasterGeneration();
            const auto manager = winrt::get_self<ContentManager>(page->_manager);
            bool requested = false;
            for (auto& retry : page->_programBadgeRetries)
            {
                if (retry.attempts < 3 && page->_programBadgeDispositionReceiver == receiver &&
                    retry.receiver == receiver &&
                    manager->HasPendingProgramBadgeCandidate(retry.contentId, receiver, retry.epoch, retry.revision))
                {
                    ++retry.attempts;
                    page->_RaiseProtocolEvent("recover_program_badge", retry.probe);
                    requested = true;
                }
            }
            if (requested)
            {
                page->_RequestAgentSnapshotRefresh();
            }
            page->_ScheduleProgramBadgeRetry();
        }
    }

    void TerminalPage::_RequestAgentSnapshotRefresh()
    {
        if constexpr (!Feature_RichTabProviders::IsEnabled())
        {
            if (!_historyRefreshInFlight)
            {
                return;
            }
        }
        if (_agentSnapshotRefreshInFlight)
        {
            _agentSnapshotRefreshPending = true;
            return;
        }

        if (!_EnsureSharedWtaService())
        {
            if (_historyRefreshInFlight)
            {
                _SidebarHistorySnapshot history;
                history.state = _SidebarHistorySnapshot::State::MasterUnavailable;
                _CompleteSidebarHistoryRefresh(_historyRequestGeneration, std::move(history));
            }
            return;
        }
        _agentSnapshotRefreshInFlight = true;
        _agentSnapshotRefreshPending = false;
        _LoadAgentSnapshot(++_agentSnapshotRequestGeneration);
    }

    std::vector<TerminalPage::_RichTabAgentInfo> TerminalPage::_ParsePaneAgentStatuses(const Json::Value& response)
    {
        std::vector<_RichTabAgentInfo> rows;
        if (!response.isObject())
        {
            LOG_HR_MSG(E_INVALIDARG, "WTA sessions status snapshot is not an object");
            return rows;
        }
        if (!response["pane_statuses"].isArray())
        {
            LOG_HR_MSG(E_INVALIDARG, "WTA agent snapshot has an invalid pane status collection");
            return rows;
        }
        for (const auto& row : response["pane_statuses"])
        {
            if (!row.isObject())
            {
                LOG_HR_MSG(E_INVALIDARG, "WTA pane status snapshot has a non-object row");
                continue;
            }
            const auto native = !row["mode_epoch"].isNull();
            if (!row["status"].isString() ||
                (!row["input_required"].isNull() && !row["input_required"].isBool()) ||
                (!row["canonical_error"].isNull() && !row["canonical_error"].isBool()) ||
                (!row["canonical_working"].isNull() && !row["canonical_working"].isBool()) ||
                (!row["osc_authority"].isNull() &&
                 (!row["osc_authority"].isObject() || !row["osc_authority"]["mode_epoch"].isUInt64() ||
                  !row["osc_authority"]["since_revision"].isUInt64())) ||
                (!row["input_message"].isNull() && !row["input_message"].isString()) ||
                (!row["provider_id"].isNull() && !row["provider_id"].isString()) ||
                (!row["agent_session_id"].isNull() && !row["agent_session_id"].isString()) ||
                !row["pane_id"].isString() ||
                (native && (!row["mode_epoch"].isUInt64() || !row["window_id"].isUInt64() ||
                            !row["tab_id"].isString() || !row["provider_id"].isString())))
            {
                LOG_HR_MSG(E_INVALIDARG, "WTA pane status snapshot has an invalid row");
                continue;
            }
            auto provider = row.get("provider_id", "").asString();
            if (provider.empty() && row["cli_source"].isString())
            {
                provider = row["cli_source"].asString();
                std::ranges::transform(provider, provider.begin(), [](const unsigned char ch) {
                    return static_cast<char>(std::tolower(ch));
                });
            }
            const auto paneId = _TryParsePaneSessionId(row["pane_id"].asString());
            if (!paneId || (native && provider.empty()))
            {
                LOG_HR_MSG(E_INVALIDARG, "WTA pane status snapshot has an incomplete pane identity");
                continue;
            }
            if (native && (row["mode_epoch"].asUInt64() == 0 ||
                           (row["status"] != "Idle" && row["status"] != "Working" && row["status"] != "Attention" && row["status"] != "Error") ||
                           (!row["location"].isNull() && row["location"] != "Host" &&
                            (!row["location"].isObject() || !row["location"]["Wsl"].isObject() ||
                             !row["location"]["Wsl"]["distro"].isString() || row["location"]["Wsl"]["distro"].asString().empty()))))
            {
                LOG_HR_MSG(E_INVALIDARG, "WTA native pane status has an invalid status or source");
                continue;
            }
            _RichTabAgentInfo info{ row.get("agent_session_id", "").asString(), row["status"].asString(), provider, row["last_activity_at_ms"].isUInt64() ? std::optional<uint64_t>{ row["last_activity_at_ms"].asUInt64() } : std::nullopt, paneId };
            info.inputRequired = row.get("input_required", false).asBool();
            info.canonicalError = row.get("canonical_error", false).asBool();
            info.canonicalWorking = row.get("canonical_working", false).asBool();
            if (const auto& authority = row["osc_authority"]; authority.isObject())
            {
                info.oscAuthorityModeEpoch = authority["mode_epoch"].asUInt64();
                info.oscAuthoritySinceRevision = authority["since_revision"].asUInt64();
            }
            info.inputMessage = row["input_message"].isString() ? row["input_message"].asString() : std::string{};
            if (row["cwd"].isString() && !row["cwd"].asString().empty())
            {
                info.cwd = row["cwd"].asString();
            }
            if (native)
            {
                info.modeEpoch = row["mode_epoch"].asUInt64();
                info.windowId = row["window_id"].asUInt64();
                info.tabId = row["tab_id"].asString();
                info.location = row["location"];
                const auto& key = row["inferred_history_key"];
                if (!key.isNull())
                {
                    if (info.sessionId.empty() && key.isObject() &&
                        key["session_id"].isString() && !key["session_id"].asString().empty() &&
                        key["provider_id"].isString() && key["provider_id"].asString() == provider &&
                        !info.location.isNull() && key["location"] == info.location &&
                        (key["session_universe"].isNull() || key["session_universe"].isString()))
                    {
                        info.inferredHistoryKey = key;
                    }
                    else
                    {
                        LOG_HR_MSG(E_INVALIDARG, "WTA pane status has an invalid advisory history identity");
                    }
                }
            }
            rows.push_back(std::move(info));
        }
        return rows;
    }

    void TerminalPage::_InvalidateRichTabAgentCwdCache()
    {
        _richTabAgentCwdAvailable = false;
        for (auto& [sessionId, info] : _richTabAgentStatusBySessionId)
        {
            info.cwd.reset();
        }
        for (auto& [paneId, info] : _richTabAgentStatusByPaneId)
        {
            info.cwd.reset();
        }
    }

    safe_void_coroutine TerminalPage::_LoadAgentSnapshot(const uint64_t generation)
    {
        const auto weakThis = get_weak();
        const auto dispatcher = Dispatcher();
        const auto lastReceivedByPane = _richTabAgentStatusByPaneId;
        const auto arguments = _BuildSessionsListArguments(SharedWta::Instance().MasterPipeName());
        const _AgentSnapshotRequest request{
            generation,
            SharedWta::Instance().MasterGeneration(),
            _historyRefreshInFlight ? std::optional<uint64_t>{ _historyRequestGeneration } : std::nullopt,
            _historyRefreshCancellation
        };

        co_await winrt::resume_background();

        namespace Wta = ::Microsoft::Terminal::WtaProcess;
        const auto result = Wta::RunWtaCapture(
            Wta::ResolveWtaExePath(),
            arguments,
            15'000,
            nullptr,
            false);

        _RichTabAgentStatusSnapshot snapshot;
        std::vector<_RichTabAgentInfo> rows;
        Json::Value response;
        bool parsed = result.completed && result.exitCode == 0;
        if (parsed)
        {
            Json::CharReaderBuilder builder;
            std::istringstream json{ result.output };
            std::string errors;
            parsed = Json::parseFromStream(builder, json, &response, &errors) &&
                     response.isObject() && response["sessions"].isArray() && response["pane_statuses"].isArray();
            if (parsed)
            {
                rows = _ParsePaneAgentStatuses(response);
            }
        }

        if (parsed)
        {
            snapshot = _BuildAgentStatusSnapshot(rows, lastReceivedByPane);
        }
        co_await wil::resume_foreground(dispatcher);
        if (const auto page = weakThis.get();
            page && page->_CompleteAgentSnapshot(request, result, response, std::move(snapshot), parsed))
        {
            page->_RequestAgentSnapshotRefresh();
        }
    }

    bool TerminalPage::_CompleteAgentSnapshot(const _AgentSnapshotRequest& request,
                                              const ::Microsoft::Terminal::WtaProcess::CaptureResult& result,
                                              const Json::Value& response,
                                              _RichTabAgentStatusSnapshot snapshot,
                                              const bool parsed)
    {
        const auto page = this;
        const auto generation = request.generation;
        const auto receiverGeneration = request.receiverGeneration;
        const auto currentReceiverGeneration = SharedWta::Instance().MasterGeneration();
        const auto receiverMatches = parsed && receiverGeneration == currentReceiverGeneration &&
            (receiverGeneration == 0 ||
             (response["native_observation_receiver_generation"].isUInt64() &&
              response["native_observation_receiver_generation"].asUInt64() == receiverGeneration));
        if (generation == page->_agentSnapshotRequestGeneration &&
            receiverGeneration == currentReceiverGeneration && (receiverMatches || !parsed))
        {
            if (receiverMatches)
            {
                const auto& dispositions = response["program_badge_dispositions"];
                page->_programBadgeDispositionReceiver = dispositions.isArray() ?
                    std::optional<uint64_t>{ receiverGeneration } : std::nullopt;
                auto* const manager = winrt::get_self<ContentManager>(page->_manager);
                for (const auto& runtimeTab : page->_RuntimeTabs())
                {
                    if (const auto tab = page->_GetTabImpl(runtimeTab); tab && tab->GetRootPane())
                    {
                        tab->GetRootPane()->WalkTree([&](const auto& pane) {
                            if (const auto control = pane->GetTerminalControl())
                            {
                                const auto paneId = _TryParsePaneSessionId(page->_FindSessionIdForControl(control));
                                if (paneId && dispositions.isArray())
                                {
                                    for (const auto& report : dispositions)
                                    {
                                        if (!report.isObject() || !report["pane_id"].isString() ||
                                            _TryParsePaneSessionId(report["pane_id"].asString()) != paneId ||
                                            !report["mode_epoch"].isUInt64() || !report["window_id"].isUInt64() ||
                                            !report["revision"].isUInt64() || !report["approved"].isBool() || !report["active"].isBool() ||
                                            !report["provider_id"].isString() || !report["tab_id"].isString() ||
                                            !report["agent_session_id"].isString() ||
                                            (receiverGeneration != 0 && (!report["receiver_generation"].isUInt64() ||
                                                                        report["receiver_generation"].asUInt64() != receiverGeneration)))
                                        {
                                            continue;
                                        }
                                        if (const auto identity = manager->NativeAgentObservationForContent(control.ContentId());
                                            identity && report["location"] == _NativeAgentObservationLocation(identity->location) &&
                                            report["provider_id"].asString() == winrt::to_string(identity->providerId) &&
                                            report["agent_session_id"].asString() == identity->agentSessionId &&
                                            report["mode_epoch"].asUInt64() == identity->modeEpoch &&
                                            report["window_id"].asUInt64() == identity->windowId &&
                                            report["tab_id"].asString() == identity->tabId &&
                                            identity->receiverGeneration == receiverGeneration)
                                        {
                                            manager->ResolveProgramBadgeCandidate(control.ContentId(), *identity, report["revision"].asUInt64(), report["approved"].asBool(), report["active"].asBool());
                                        }
                                    }
                                }
                                page->_PreserveNativeAgentIdentity(control);
                            }
                            return false;
                        });
                    }
                }
                for (const auto& [paneId, report] : snapshot.byPane)
                {
                    const auto binding = page->_paneAgentSessions.find(paneId);
                    const auto previous = page->_richTabAgentStatusByPaneId.find(paneId);
                    if (!report.modeEpoch && !report.sessionId.empty() && report.status == "Attention" &&
                        (previous == page->_richTabAgentStatusByPaneId.end() ||
                         previous->second.sessionId != report.sessionId ||
                         previous->second.status != "Attention"))
                    {
                        page->_RaiseAgentAttentionBell(paneId);
                    }
                    if (binding != page->_paneAgentSessions.end() &&
                        winrt::to_string(binding->second.sessionId) == report.sessionId &&
                        (previous == page->_richTabAgentStatusByPaneId.end() ||
                         previous->second.sessionId != report.sessionId ||
                         previous->second.status != report.status))
                    {
                        _agentPaneLog("agent_status_projection: source=snapshot session=" + report.sessionId +
                                      " pane=" + winrt::to_string(::Microsoft::Console::Utils::GuidToPlainString(paneId)) +
                                      " status=" + report.status +
                                      " receiver=" + std::to_string(receiverGeneration));
                    }
                }
                page->_richTabAgentStatusBySessionId = std::move(snapshot.bySession);
                page->_richTabAgentStatusByPaneId = std::move(snapshot.byPane);
                page->_nativeAgentStatusSnapshotReceiverGeneration = receiverGeneration;
                page->_agentSnapshotLoaded = true;
                page->_richTabAgentCwdAvailable = true;
                page->_UpdateAgentCompletions();
                if (_NativeAgentReceiverSnapshotReady(response, receiverGeneration, currentReceiverGeneration))
                {
                    page->_ReplayNativeAgentObservationsForReceiver(receiverGeneration);
                }
            }
            else
            {
                page->_InvalidateRichTabAgentCwdCache();
            }
            page->_agentSnapshotAutoRefreshBlocked = !parsed;
            if (receiverMatches || page->_RichTabCwdDependentFieldsVisible())
            {
                for (const auto& runtimeTab : page->_RuntimeTabs())
                {
                    if (const auto tab = page->_GetTabImpl(runtimeTab))
                    {
                        if (receiverMatches)
                        {
                            page->_UpdateTabIcon(*tab);
                        }
                        if (const auto rootPane = tab->GetRootPane())
                        {
                            rootPane->WalkTree([&](const auto& pane) {
                                if (const auto control = pane->GetTerminalControl())
                                {
                                    page->_PreserveNativeAgentIdentity(control);
                                    page->_AttachOrUpdateRichTabControl(control);
                                    page->_UpdateRichTabFirstPartyFields(control);
                                }
                                return false;
                            });
                        }
                        page->_RefreshRichTabForTab(*tab, false, false);
                        page->_RefreshTabStripPaneItems(tab);
                    }
                }
                if (receiverMatches)
                {
                    page->_ApplyTabListProjection();
                }
            }
        }

        auto projectedHistoryGeneration = request.historyGeneration;
        auto projectedHistoryCancellation = request.historyCancellation;
        if (!projectedHistoryGeneration && page->_historyRefreshInFlight)
        {
            projectedHistoryGeneration = page->_historyRequestGeneration;
            projectedHistoryCancellation = page->_historyRefreshCancellation;
        }
        const auto historyCancelled = projectedHistoryCancellation &&
                                      projectedHistoryCancellation->load(std::memory_order_relaxed);
        const auto receiverChanged = receiverGeneration != currentReceiverGeneration;
        if (projectedHistoryGeneration &&
            (generation == page->_agentSnapshotRequestGeneration || historyCancelled || receiverChanged))
        {
            _SidebarHistorySnapshot history;
            if (historyCancelled || receiverChanged)
            {
                history.state = _SidebarHistorySnapshot::State::Cancelled;
            }
            else if (result.timedOut)
            {
                history.state = _SidebarHistorySnapshot::State::Timeout;
            }
            else if (result.completed && result.exitCode == 0)
            {
                history = _ParseSidebarHistorySnapshot(result.output, page->_WindowProperties.WindowId());
            }
            else
            {
                if (result.completed)
                {
                    history = _ParseSidebarHistoryFailure(result.output);
                }
                _agentPaneLog(
                    "agent snapshot unavailable completed=" + std::to_string(result.completed) +
                    " exit=" + std::to_string(result.exitCode));
            }
            page->_CompleteSidebarHistoryRefresh(*projectedHistoryGeneration, std::move(history));
            if (receiverChanged && page->_AreRecentAgentSessionsVisible())
            {
                page->_RequestSidebarHistoryRefresh(false);
            }
        }

        page->_agentSnapshotRefreshInFlight = false;
        page->_ScheduleProgramBadgeRetry();
        return page->_agentSnapshotRefreshPending || page->_historyRefreshInFlight || receiverChanged;
    }

    void TerminalPage::_ApplyRichTabUpdate(
        const uintptr_t controlKey,
        const uint64_t reservation,
        const ::Microsoft::Terminal::RichTab::Provider::BrokerUpdate& update)
    {
        auto& broker = ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::Instance();
        ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::AttachmentId attachmentId{ 0 };
        bool matchesAttachment = false;
        {
            std::lock_guard lock{ _richTabAttachmentsMutex };
            const auto attachment = _richTabAttachments.find(controlKey);
            if (attachment != _richTabAttachments.end())
            {
                attachmentId = attachment->second.id;
                matchesAttachment = attachment->second.reservation == reservation &&
                                    attachment->second.sessionId == update.sessionId;
            }
        }
        if (!matchesAttachment)
        {
            broker.TraceCwd(update.sessionId, attachmentId, ::Microsoft::Terminal::RichTab::Provider::CwdDiagnosticStage::UiResult, ::Microsoft::Terminal::RichTab::Provider::CwdDiagnosticOutcome::Unmatched, std::nullopt, update.updateSequence, update.diagnosticCwdToken, update.contextRevision);
            return;
        }

        auto& state = _richTabPresentations[update.sessionId];
        if (state.sessionIncarnation > update.sessionIncarnation ||
            (state.sessionIncarnation == update.sessionIncarnation &&
             state.updateSequence >= update.updateSequence))
        {
            broker.TraceCwd(update.sessionId, attachmentId, ::Microsoft::Terminal::RichTab::Provider::CwdDiagnosticStage::UiResult, ::Microsoft::Terminal::RichTab::Provider::CwdDiagnosticOutcome::Stale, std::nullopt, update.updateSequence, update.diagnosticCwdToken, update.contextRevision);
            return;
        }
        state = RichTabPresentationState{
            update.sessionIncarnation,
            update.updateSequence,
            update.presentation,
        };

        const auto target = winrt::guid{ winrt::to_hstring(update.sessionId) };
        bool presented = false;
        for (const auto& projectedTab : _tabs)
        {
            if (const auto tab = _GetTabImpl(projectedTab))
            {
                const auto rootPane = tab->GetRootPane();
                if (!rootPane || !rootPane->FindPaneBySessionId(target))
                {
                    continue;
                }
                const auto activePane = tab->GetActivePane();
                const auto presentedPane = activePane && activePane->IsAgentPane() ?
                                               _SourceTerminalPaneForTab(tab) :
                                               activePane;
                if (presentedPane && presentedPane->GetSessionId() == target)
                {
                    tab->SetRichTabPresentation(update.presentation);
                    presented = true;
                }
                _ApplyTabListProjection(*tab);
                if (!presented && _isVerticalLayout && _tabStrip && !_DeferSidebarUpdates() &&
                    !_rearranging && !_mutatingTabCollections)
                {
                    const auto display = winrt::get_self<implementation::TabStrip>(_tabStrip)->DisplayItemForTab(tab->TabViewItem());
                    if (display && _IsTabVisibleInProjection(tab, display) &&
                        display.ChildrenVisibility() == Visibility::Visible)
                    {
                        const auto expected = update.presentation ? winrt::hstring{ update.presentation->text } : winrt::hstring{};
                        for (const auto& pane : tab->GetVisiblePaneSnapshot())
                        {
                            if (pane.SessionId != target || !_IsPaneRowProjectionEligible(pane))
                            {
                                continue;
                            }
                            for (const auto& item : display.PaneItems())
                            {
                                if (item.ContentId() == pane.ContentId && item.MetadataText() == expected)
                                {
                                    presented = true;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        broker.TraceCwd(update.sessionId, attachmentId, ::Microsoft::Terminal::RichTab::Provider::CwdDiagnosticStage::UiResult, presented ? ::Microsoft::Terminal::RichTab::Provider::CwdDiagnosticOutcome::Applied : ::Microsoft::Terminal::RichTab::Provider::CwdDiagnosticOutcome::Unmatched, std::nullopt, update.updateSequence, update.diagnosticCwdToken, update.contextRevision);
    }

    static std::optional<winrt::guid> _TryParsePaneSessionId(const std::string_view value) noexcept
    {
        try
        {
            const auto text = winrt::to_hstring(value);
            return value.starts_with('{') ? ::Microsoft::Console::Utils::GuidFromString(text.c_str()) : ::Microsoft::Console::Utils::GuidFromPlainString(text.c_str());
        }
        catch (...)
        {
            return std::nullopt;
        }
    }

    // Thin wrappers so call sites read naturally; the logic is shared with
    // the persistence path in `AgentPaneRestore`.
    static winrt::hstring _BuildAgentResumeCommandline(const std::string_view cliSource, const std::string_view agentSessionId)
    {
        return winrt::hstring{ ::Microsoft::Terminal::AgentPaneRestore::BuildResumeCommandline(
            winrt::to_hstring(cliSource),
            winrt::to_hstring(agentSessionId)) };
    }

    // Walk every tab's pane tree and return the StableId of the tab that
    // owns the given control. Used to tag protocol events with both pane
    // GUID and tab id so wta can route per-tab regardless of which tab is
    // currently active.
    std::string TerminalPage::_FindTabIdForControl(const TermControl& control)
    {
        if (!control)
        {
            return {};
        }
        for (const auto& tab : _RuntimeTabs())
        {
            const auto tabImpl = _GetTabImpl(tab);
            if (!tabImpl)
            {
                continue;
            }
            const auto rootPane = tabImpl->GetRootPane();
            if (!rootPane)
            {
                continue;
            }
            const auto match = rootPane->WalkTree([&](const auto& p) -> std::shared_ptr<Pane> {
                const auto ctl = p->GetTerminalControl();
                return (ctl && ctl == control) ? p : nullptr;
            });
            if (match)
            {
                return winrt::to_string(tabImpl->StableId());
            }
        }
        return {};
    }

    std::string TerminalPage::_FindTabIdForSessionId(const std::string_view sessionId)
    {
        for (const auto& tab : _RuntimeTabs())
        {
            const auto tabImpl = _GetTabImpl(tab);
            if (!tabImpl)
            {
                continue;
            }
            const auto rootPane = tabImpl->GetRootPane();
            if (!rootPane)
            {
                continue;
            }
            const auto match = rootPane->WalkTree([&](const auto& p) -> std::shared_ptr<Pane> {
                const auto control = p->GetTerminalControl();
                return (control && _FindSessionIdForControl(control) == sessionId) ? p : nullptr;
            });
            if (match)
            {
                return winrt::to_string(tabImpl->StableId());
            }
        }
        return {};
    }

    void TerminalPage::_OnTerminalBackgroundBrushChanged(const TermControl& control)
    {
        bool hiddenAgent = false;
        for (const auto& tab : _tabs)
        {
            if (const auto tabImpl = _GetTabImpl(tab))
            {
                if (const auto pane = tabImpl->FindAgentPane(); pane && pane->IsHidden())
                {
                    if (const auto agentControl = pane->GetTerminalControl();
                        agentControl && agentControl == control)
                    {
                        hiddenAgent = true;
                        break;
                    }
                }
            }
        }

        // Keep the upstream synchronous path for normal and visible controls.
        if (!hiddenAgent)
        {
            _updateThemeColors();
            return;
        }

        if (_hiddenAgentThemeRefreshQueued || _windowPanesShutdown || _windowCloseAccepted)
        {
            return;
        }

        _hiddenAgentThemeRefreshQueued = true;
        try
        {
            Dispatcher().RunAsync(CoreDispatcherPriority::Normal, [weakThis = get_weak()]() {
                if (const auto page = weakThis.get())
                {
                    page->_hiddenAgentThemeRefreshQueued = false;
                    if (!page->_windowPanesShutdown && !page->_windowCloseAccepted)
                    {
                        try
                        {
                            page->_updateThemeColors();
                        }
                        CATCH_LOG()
                    }
                }
            });
        }
        catch (...)
        {
            _hiddenAgentThemeRefreshQueued = false;
            LOG_CAUGHT_EXCEPTION();
            if (!_windowPanesShutdown && !_windowCloseAccepted)
            {
                _updateThemeColors();
            }
        }
    }

    void TerminalPage::_RegisterTerminalEvents(TermControl term)
    {
        const auto publication = _receivingContentTransfer ? _receivingContentTransfer->publication : nullptr;
        term.RaiseNotice({ this, &TerminalPage::_ControlNoticeRaisedHandler });

        term.WriteToClipboard({ get_weak(), &TerminalPage::_copyToClipboard });
        term.PasteFromClipboard({ this, &TerminalPage::_PasteFromClipboardHandler });
        term.AgentContextMenuAction([weakThis = get_weak(), weakTerm = winrt::weak_ref{ term }, publication](auto&&, const hstring& payload) {
            const auto page = weakThis.get();
            const auto control = weakTerm.get();
            if (!page || !control || (publication && !publication->load(std::memory_order_acquire)))
            {
                return;
            }
            const auto tab = page->_GetFocusedTabImpl();
            const auto pane = tab ? tab->FindAgentPane() : nullptr;
            if (!pane || pane->IsHidden() || pane->GetTerminalControl() != control)
            {
                _agentPaneLog("Agent context menu: action owner is no longer active");
                return;
            }
            Json::Value params;
            Json::CharReaderBuilder reader;
            std::istringstream stream{ winrt::to_string(payload) };
            std::string errors;
            if (!Json::parseFromStream(reader, stream, &params, &errors) ||
                !params.isObject() || !params["sequence"].isUInt64())
            {
                _agentPaneLog("Agent context menu: invalid control action");
                return;
            }
            // Preserve integer sequences across the WinRT JSON number boundary.
            params["sequence"] = params["sequence"].asUInt64();
            params["window_id"] = std::to_string(page->_WindowProperties.WindowId());
            params["tab_id"] = winrt::to_string(tab->StableId());
            params["pane_id"] = winrt::to_string(::Microsoft::Console::Utils::GuidToString(pane->GetSessionId()));
            page->_RaiseProtocolEvent("agent_context_menu_action", params);
        });

        term.OpenHyperlink({ this, &TerminalPage::_OpenHyperlinkHandler });

        // Add an event handler for when the terminal or tab wants to set a
        // progress indicator on the taskbar
        term.SetTaskbarProgress({ get_weak(), &TerminalPage::_SetTaskbarProgressHandler });

        term.ConnectionStateChanged({ get_weak(), &TerminalPage::_ConnectionStateChangedHandler });

        term.PropertyChanged([weakThis = get_weak()](auto& sender, auto& e) {
            if (auto page{ weakThis.get() })
            {
                if (e.PropertyName() == L"BackgroundBrush")
                {
                    page->_OnTerminalBackgroundBrushChanged(sender.template as<TermControl>());
                }
            }
        });

        term.ShowWindowChanged({ get_weak(), &TerminalPage::_ShowWindowChangedHandler });
        term.SearchMissingCommand({ get_weak(), &TerminalPage::_SearchMissingCommandHandler });
        term.WindowSizeChanged({ get_weak(), &TerminalPage::_WindowSizeChanged });

        // Forward VT sequences and connection state changes to protocol clients.
        // This is unconditional — if no pipe client is listening, the event raise is a noop.
        //
        // Capture each signal's connection identity before dispatch. Restart
        // replaces the connection while retaining this control.
        //
        // VtSequenceReceived fires on the connection reader thread (background).
        // The dispatched continuation calls `_FindTabIdForSessionId`, which walks
        // `_tabs` and has UI thread affinity, so the event raise has to run on
        // the UI thread. `_FindSessionIdForControl` itself is thread-safe
        // (only reads `Connection().SessionId()`). The tab lookup and protocol
        // event raise remain on the UI thread.
        {
            winrt::weak_ref<TermControl> weakTerm{ term };
            const auto contentId = term.ContentId();

            if constexpr (Feature_ProgramStatusProtocol::IsEnabled())
            {
                term.ProgramStatusChanged([weakThis = get_weak(), weakTerm, publication](auto&&, auto&&) {
                    const auto page = weakThis.get();
                    const auto control = weakTerm.get();
                    if (!page || !control || (publication && !publication->load(std::memory_order_acquire)))
                    {
                        return;
                    }
                    const auto sessionId = page->_FindSessionIdForControl(control);
                    page->Dispatcher().RunAsync(
                        winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
                        [weakThis, weakTerm, publication, sessionId]() {
                            const auto page = weakThis.get();
                            const auto control = weakTerm.get();
                            if (!page || !control || sessionId.empty() ||
                                (publication && !publication->load(std::memory_order_acquire)) ||
                                page->_FindSessionIdForControl(control) != sessionId)
                            {
                                return;
                            }
                            const auto tabId = page->_FindTabIdForControl(control);
                            winrt::com_ptr<Tab> ownerTab;
                            for (const auto& projected : page->_tabs)
                            {
                                const auto tab = page->_GetTabImpl(projected);
                                if (tab && winrt::to_string(tab->StableId()) == tabId)
                                {
                                    ownerTab = tab;
                                    break;
                                }
                            }
                            if (ownerTab && page->_CanAcknowledgePaneActivity(*ownerTab, control))
                            {
                                const auto snapshot = _ReadProgramStatus(control);
                                if (snapshot["revision"].isUInt64() &&
                                    (snapshot.get("unseen_done", 0).asUInt() != 0 ||
                                     snapshot.get("unseen_error", 0).asUInt() != 0))
                                {
                                    control.AcknowledgeProgramStatus(snapshot["revision"].asUInt64());
                                }
                            }
                            page->_PublishNativeAgentObservation(control, "program_status");
                            if (ownerTab)
                            {
                                page->_UpdateProgramStatusForTab(*ownerTab);
                                page->_UpdateAgentCompletions();
                                page->_ApplyTabListProjection(*ownerTab);
                            }
                            auto snapshot = _ReadProgramStatus(control);
                            if (snapshot.isObject())
                            {
                                snapshot.removeMember("records");
                                snapshot.removeMember("results");
                                snapshot.removeMember("report_revision");
                                snapshot["pane_id"] = sessionId;
                                snapshot["tab_id"] = tabId;
                                page->_RaiseProtocolEvent("program_status_changed", snapshot);
                            }
                        });
                });
            }

            const auto observe = [weakThis = get_weak(), weakTerm, contentId, publication, manager = _manager](const bool attention, const uint64_t progressState = 0, const bool replacesPercent = false) {
                if (const auto page = weakThis.get())
                {
                    const auto nativeManager = winrt::get_self<ContentManager>(manager);
                    const auto ownerGeneration = attention ? 0 : nativeManager->NativeAgentOwnerGenerationForContent(contentId);
                    auto identity = attention ? nativeManager->NativeAgentObservationForContent(contentId) : std::nullopt;
                    uint64_t progressReceipt = 0;
                    const auto control = weakTerm.get();
                    if (!control)
                    {
                        return;
                    }
                    const auto paneIdStr = page->_FindSessionIdForControl(control);
                    if (paneIdStr.empty())
                    {
                        return;
                    }
                    if (!attention)
                    {
                        if (const auto paneId = _TryParsePaneSessionId(paneIdStr))
                        {
                            identity = nativeManager->RecordNativeAgentProgress(contentId, *paneId, progressState, ownerGeneration, &progressReceipt, replacesPercent);
                        }
                    }
                    if (!identity)
                    {
                        return;
                    }
                    page->Dispatcher().RunAsync(
                        winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
                        [weakThis, weakTerm, paneIdStr, contentId, publication, attention, progressState, progressReceipt, observationEpoch = identity->modeEpoch, manager]() {
                            if (publication && !publication->load(std::memory_order_acquire))
                            {
                                return;
                            }
                            if (const auto page = weakThis.get())
                            {
                                page->_SyncNativeAgentStatusMode();
                                if (const auto control = weakTerm.get();
                                    control && page->_FindSessionIdForControl(control) == paneIdStr)
                                {
                                    page->_PublishNativeAgentObservation(control, "reset");
                                }
                                const auto nativeManager = winrt::get_self<ContentManager>(manager);
                                const auto identity = nativeManager->NativeAgentObservationForContent(contentId);
                                if (!identity || identity->modeEpoch != observationEpoch ||
                                    (!attention && !nativeManager->ClaimNativeAgentProgressReceipt(contentId, progressReceipt)))
                                {
                                    return;
                                }
                                if (const auto control = weakTerm.get();
                                    control && page->_FindSessionIdForControl(control) == paneIdStr)
                                {
                                    page->_PublishNativeAgentSignal(control, attention, progressState);
                                    if (!attention)
                                    {
                                        if (const auto tab = page->_FindTabByStableId(winrt::to_hstring(identity->tabId)))
                                        {
                                            page->_UpdateProgramStatusForTab(*tab);
                                            page->_RefreshTabStripPaneItems(tab);
                                        }
                                    }
                                }
                            }
                        });
                }
            };
            std::shared_ptr<winrt::Microsoft::Terminal::Control::ControlCore::WarningBell_revoker> parsedBell;
            if (const auto content = winrt::get_self<ContentManager>(_manager)->TryLookupCore(term.ContentId()))
            {
                parsedBell = std::make_shared<winrt::Microsoft::Terminal::Control::ControlCore::WarningBell_revoker>(
                    content.Core().WarningBell(winrt::auto_revoke, [observe](auto&&, auto&&) { observe(true); }));
            }
            else
            {
                LOG_HR_MSG(E_UNEXPECTED, "Native observation source has no terminal core");
            }
            // The control's observation handler owns the raw subscription across stashing,
            // and revokes it when this control is retired rather than retaining it on the core.
            term.SetTaskbarProgress([observe, parsedBell](auto&&, const winrt::Windows::Foundation::IInspectable& args) {
                if (!args)
                {
                    return; // Program Status redraw, not parsed legacy progress.
                }
                const auto value = args.try_as<winrt::Windows::Foundation::IPropertyValue>();
                if (!value || value.Type() != winrt::Windows::Foundation::PropertyType::UInt64Array)
                {
                    LOG_HR_MSG(E_INVALIDARG, "Parsed taskbar observation has no state value");
                    return;
                }
                winrt::com_array<uint64_t> update;
                value.GetUInt64Array(update);
                if (update.size() == 2)
                {
                    observe(false, update[0], update[1] != 0);
                }
            });

            term.VtSequenceReceived(
                [weakThis = get_weak(), weakTerm, publication](auto&&, const winrt::hstring& seq) {
                    if (publication && !publication->load(std::memory_order_acquire))
                    {
                        return;
                    }
                    auto strongThis = weakThis.get();
                    const auto control = weakTerm.get();
                    if (!strongThis || !control)
                        return;
                    const auto paneIdStr = strongThis->_FindSessionIdForControl(control);
                    if (paneIdStr.empty())
                        return;
                    constexpr std::wstring_view shellPrompt = L"osc:133;A";
                    const std::wstring_view sequence{ seq.c_str(), seq.size() };
                    const auto promptProgressReceipt = sequence == shellPrompt || sequence.starts_with(L"osc:133;A;") ?
                        winrt::get_self<ContentManager>(strongThis->_manager)->NativeAgentProgressReceipt(control.ContentId()) :
                        0;

                    // Dispatch to UI thread for the `_FindTabIdForSessionId` walk
                    // of `_tabs` and the protocol event raise. Fire-and-forget —
                    // don't block the connection reader thread.
                    strongThis->Dispatcher().RunAsync(
                        winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
                        [weakThis, weakTerm, paneIdStr, seq, publication, promptProgressReceipt]() {
                            if (publication && !publication->load(std::memory_order_acquire))
                            {
                                return;
                            }
                            auto page = weakThis.get();
                            if (!page)
                                return;
                            const auto control = weakTerm.get();
                            if (!control || page->_FindSessionIdForControl(control) != paneIdStr)
                            {
                                return;
                            }

                            // GPO-blocked gate: when administrator policy
                            // explicitly disables auto-fix, the feature
                            // is off across the board — no Pending, no
                            // Detected pill, no background analysis.
                            // `IsAutoFixPolicyLocked()` returns true only
                            // for the Blocked policy state; Forced-on
                            // states the user can change fall through.
                            const auto autoFixPolicyLocked = page->_settings.GlobalSettings().IsAutoFixPolicyLocked();

                            // Early filter: WTA only acts on osc:133;*
                            // and AgentEvent payloads. Every other VT
                            // sequence (cursor moves, OSC 0/1 titles,
                            // color resets, …) gets classified as
                            // Informational and dropped on the other
                            // side, so skip the pane/tab lookup, JSON
                            // encode, and IPC for those entirely. This
                            // matters because VtSequenceReceived can
                            // fire hundreds of times a second on a
                            // busy terminal.
                            //
                            // (The `autoFixEnabled` user setting only
                            // controls whether WTA *automatically*
                            // invokes the LLM; the Detected pill needs
                            // these events too. Toggle changes
                            // hot-reload into WTA via
                            // `autofix_enabled_changed`, so no
                            // user-pref gate is needed here.)
                            auto seqStr = winrt::to_string(seq);
                            static constexpr std::string_view agentPrefix = "AgentEvent;";
                            static constexpr std::string_view osc133Prefix = "osc:133;";
                            const bool isAgentEvent = seqStr.starts_with(agentPrefix);
                            const bool isOsc133 = seqStr.starts_with(osc133Prefix);
                            const auto osc133Payload = isOsc133 ? std::string_view{ seqStr }.substr(osc133Prefix.size()) : std::string_view{};
                            const bool isShellPrompt = osc133Payload.substr(0, osc133Payload.find(';')) == "A";
                            const bool isRichTabContextEvent =
                                seqStr.starts_with("osc:7;") ||
                                seqStr.starts_with("osc:9;9;") ||
                                seqStr.starts_with("osc:9001;ShellType;");
                            static constexpr std::string_view resumeCommandPrefix = "osc:9001;Resume;";
                            const bool isResumeCommandEvent = seqStr.starts_with(resumeCommandPrefix);
                            if (!isAgentEvent && !isOsc133 && !isRichTabContextEvent && !isResumeCommandEvent)
                            {
                                return;
                            }

                            Json::Value promptContext;
                            if (isOsc133 || isRichTabContextEvent)
                            {
                                if (const auto richTabControl = weakTerm.get())
                                {
                                    if (isShellPrompt)
                                    {
                                        page->_PublishNativeAgentObservation(richTabControl, "foreground_retired", false, std::nullopt, false, &promptContext, promptProgressReceipt);
                                        page->_ReconcileShellPromptAgentExit(richTabControl);
                                    }
                                    const bool isConEmuCwd = seqStr.starts_with("osc:9;9;");
                                    const bool isUriCwd = seqStr.starts_with("osc:7;");
                                    const bool isCwdOsc = isConEmuCwd || isUriCwd;
                                    auto* const cwdBroker = isCwdOsc && Feature_RichTabProviders::IsEnabled() ?
                                                                &::Microsoft::Terminal::RichTab::Provider::ProviderBroker::Instance() :
                                                                nullptr;
                                    const bool traceCwd = cwdBroker && cwdBroker->DiagnosticsEnabled();
                                    std::optional<std::filesystem::path> reportedCwd;
                                    auto oscOutcome = ::Microsoft::Terminal::RichTab::Provider::CwdDiagnosticOutcome::Unmatched;
                                    ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::AttachmentId attachment{ 0 };
                                    if (traceCwd)
                                    {
                                        try
                                        {
                                            const auto prefixLength = isUriCwd ? std::wstring_view{ L"osc:7;" }.size() : std::wstring_view{ L"osc:9;9;" }.size();
                                            auto raw = std::wstring_view{ seq.c_str(), seq.size() }.substr(prefixLength);
                                            if (isConEmuCwd && raw.size() >= 3 && raw.front() == L'"' && raw.back() == L'"')
                                            {
                                                raw = raw.substr(1, raw.size() - 2);
                                            }
                                            if (raw.size() <= 32768)
                                            {
                                                std::wstring decoded;
                                                if (isUriCwd)
                                                {
                                                    decoded.assign(raw);
                                                    auto length = static_cast<DWORD>(decoded.size());
                                                    if (SUCCEEDED(PathCreateFromUrlW(decoded.data(), decoded.data(), &length, 0)))
                                                    {
                                                        decoded.resize(length);
                                                        if (til::is_legal_path(decoded))
                                                        {
                                                            reportedCwd = std::filesystem::path{ decoded };
                                                        }
                                                    }
                                                }
                                                else
                                                {
                                                    reportedCwd = std::filesystem::path{ raw };
                                                }
                                                if (reportedCwd)
                                                {
                                                    const auto coreCwd = richTabControl.WorkingDirectory();
                                                    if (reportedCwd->native() == std::wstring_view{ coreCwd.c_str(), coreCwd.size() })
                                                    {
                                                        oscOutcome = ::Microsoft::Terminal::RichTab::Provider::CwdDiagnosticOutcome::Matched;
                                                    }
                                                }
                                            }
                                            const auto key = reinterpret_cast<uintptr_t>(winrt::get_abi(richTabControl));
                                            {
                                                std::lock_guard lock{ page->_richTabAttachmentsMutex };
                                                if (const auto found = page->_richTabAttachments.find(key);
                                                    found != page->_richTabAttachments.end())
                                                {
                                                    attachment = found->second.id;
                                                }
                                            }
                                            if (attachment != 0)
                                            {
                                                cwdBroker->TraceCwd(
                                                    page->_FindSessionIdForControl(richTabControl),
                                                    attachment,
                                                    ::Microsoft::Terminal::RichTab::Provider::CwdDiagnosticStage::OscReceived,
                                                    oscOutcome,
                                                    reportedCwd);
                                            }
                                        }
                                        catch (...)
                                        {
                                        }
                                    }
                                    page->_AttachOrUpdateRichTabControl(richTabControl);
                                    if (traceCwd)
                                    {
                                        if (attachment == 0)
                                        {
                                            const auto key = reinterpret_cast<uintptr_t>(winrt::get_abi(richTabControl));
                                            {
                                                std::lock_guard lock{ page->_richTabAttachmentsMutex };
                                                if (const auto found = page->_richTabAttachments.find(key);
                                                    found != page->_richTabAttachments.end())
                                                {
                                                    attachment = found->second.id;
                                                }
                                            }
                                            if (attachment != 0)
                                            {
                                                cwdBroker->TraceCwd(
                                                    page->_FindSessionIdForControl(richTabControl),
                                                    attachment,
                                                    ::Microsoft::Terminal::RichTab::Provider::CwdDiagnosticStage::OscReceived,
                                                    oscOutcome,
                                                    reportedCwd);
                                            }
                                        }
                                        if (attachment != 0)
                                        {
                                            cwdBroker->TraceCwd(
                                                page->_FindSessionIdForControl(richTabControl),
                                                attachment,
                                                ::Microsoft::Terminal::RichTab::Provider::CwdDiagnosticStage::ContextObserved,
                                                ::Microsoft::Terminal::RichTab::Provider::CwdDiagnosticOutcome::Observed);
                                        }
                                    }
                                    if (seqStr.starts_with("osc:133;D"))
                                    {
                                        page->_NotifyRichTabControl(
                                            richTabControl,
                                            ::Microsoft::Terminal::RichTab::Provider::ActivationEvent::CommandFinished);
                                    }
                                }
                            }
                            if (isRichTabContextEvent)
                            {
                                return;
                            }

                            const auto tabIdStr = page->_FindTabIdForSessionId(paneIdStr);

                            if (isResumeCommandEvent)
                            {
                                const auto payload = std::string_view{ seqStr }.substr(resumeCommandPrefix.size());
                                if (const auto separator = payload.find(';');
                                    separator != std::string_view::npos)
                                {
                                    if (const auto control = weakTerm.get())
                                    {
                                        page->_TryPublishInteractiveResumeBinding(
                                            control,
                                            paneIdStr,
                                            tabIdStr,
                                            winrt::to_hstring(payload.substr(0, separator)),
                                            winrt::to_hstring(payload.substr(separator + 1)));
                                    }
                                }
                                return;
                            }
                            if (isOsc133 && seqStr.starts_with("osc:133;D"))
                            {
                                page->_CompleteInteractiveResumeBinding(paneIdStr, tabIdStr);
                            }

                            if (isAgentEvent)
                            {
                                auto jsonPayload = seqStr.substr(agentPrefix.size());
                                Json::Value agentParams;
                                Json::CharReaderBuilder rb;
                                std::string errs;
                                std::istringstream ss(jsonPayload);
                                if (Json::parseFromStream(rb, ss, &agentParams, &errs) &&
                                    agentParams.isObject() &&
                                    agentParams.isMember("event") &&
                                    agentParams["event"].isString())
                                {
                                    agentParams["pane_id"] = paneIdStr;
                                    Json::Value bindingEvent;
                                    bindingEvent["params"] = agentParams;
                                    page->_manager.OnPaneAgentSessionChanged(winrt::to_hstring(Json::writeString(Json::StreamWriterBuilder{}, bindingEvent)));
                                    if (!tabIdStr.empty())
                                    {
                                        agentParams["tab_id"] = tabIdStr;
                                    }

                                    Json::Value evt;
                                    evt["type"] = "event";
                                    evt["method"] = "agent_event";
                                    evt["params"] = agentParams;

                                    Json::StreamWriterBuilder wb;
                                    wb["indentation"] = "";
                                    const auto eventJson = Json::writeString(wb, evt);

                                    // The in-band event is authoritative for
                                    // this pane. Apply it locally before
                                    // forwarding so an already-open Agent view
                                    // immediately projects the new child even
                                    // when no external protocol subscriber is
                                    // present to echo the binding back.
                                    page->OnPaneAgentSessionChanged(winrt::to_hstring(eventJson));

                                    if (autoFixPolicyLocked)
                                    {
                                        return;
                                    }

                                    page->_RaiseProtocolEvent("agent_event", agentParams);
                                }
                                return; // AgentEvent never falls through to vt_sequence
                            }

                            // isOsc133 path — forward as vt_sequence. A shell
                            // prompt after an agent exits does not clear the
                            // pane's last resumable agent-session binding.
                            if (autoFixPolicyLocked)
                            {
                                // Keep raw OSC and diagnostics blocked; only send the content-free failure count.
                                if (!tabIdStr.empty() &&
                                    ::TerminalApp::AgentPolicyTelemetry::ShouldRecordBlockedCommandFailure(
                                        page->_settings.GlobalSettings().EffectiveAutoErrorDetectionEnabled(),
                                        ::Microsoft::Terminal::Settings::Model::AgentPolicy::PolicyState::Blocked,
                                        seqStr))
                                {
                                    Json::Value params;
                                    params["pane_id"] = paneIdStr;
                                    params["tab_id"] = tabIdStr;
                                    params["autofix_policy_state"] = "disabled";
                                    params["autofix_enabled"] = false;
                                    page->_RaiseProtocolEvent("shell_command_failed", params);
                                }
                                return;
                            }

                            // Detection gate: when the user turned error
                            // detection off ("don't access my shell"), drop
                            // the OSC 133 command marks here — no Detected
                            // pill, no forwarding to WTA, no background
                            // analysis. (Scoped to OSC 133 so AgentEvents,
                            // a separate channel, keep flowing.) Unlike the
                            // auto-suggest pref — which still wants the
                            // Detected pill — detection off means we observe
                            // nothing.
                            if (!page->_settings.GlobalSettings().EffectiveAutoErrorDetectionEnabled())
                                return;

                            Json::Value params;
                            params["pane_id"] = paneIdStr;
                            if (!tabIdStr.empty())
                            {
                                params["tab_id"] = tabIdStr;
                            }
                            // Legacy prompt consumers need the mark, not optional payload.
                            params["sequence"] = isShellPrompt ? "osc:133;A" : seqStr;
                            if (!promptContext.isNull())
                            {
                                params["foreground_retirement"] = std::move(promptContext);
                            }
                            page->_RaiseProtocolEvent("vt_sequence", params);
                        });
                });

            term.ConnectionStateChanged(
                [weakThis = get_weak(), weakTerm, publication](const auto& /*sender*/, auto&&) {
                    if (publication && !publication->load(std::memory_order_acquire))
                    {
                        return;
                    }
                    auto strongThis = weakThis.get();
                    if (!strongThis)
                        return;

                    // NOTE: `sender` here is NOT the TermControl. TermControl
                    // bubble-forwards this event from its inner ControlCore via
                    // BUBBLED_FORWARDED_TYPED_EVENT, which passes the original
                    // sender through unchanged. So `sender` is the ControlCore
                    // and `try_as<TermControl>()` always returns null, which
                    // would leave stateStr permanently "unknown" and the switch
                    // dead code. Read state from the captured weakTerm instead.
                    auto control = weakTerm.get();
                    if (!control)
                        return;

                    std::string stateStr;
                    switch (control.ConnectionState())
                    {
                    case ConnectionState::Connected:
                        stateStr = "connected";
                        break;
                    case ConnectionState::Closed:
                        stateStr = "closed";
                        break;
                    case ConnectionState::Failed:
                        stateStr = "failed";
                        break;
                    default:
                        return;
                    }

                    std::optional<bool> processStarted;
                    if (stateStr == "failed")
                    {
                        if (const auto connection = control.Connection().try_as<ConptyConnection>())
                        {
                            processStarted = connection.ProcessStarted();
                        }
                    }

                    // Resolve the pane id SYNCHRONOUSLY here, while the
                    // control is still alive. If we deferred it into the
                    // dispatched lambda below, a `Closed` event raised as
                    // part of tab teardown would race with the
                    // TermControl/Connection destructors: by the time the
                    // UI thread runs the dispatched continuation,
                    // `weakTerm.get()` returns null and the event is
                    // dropped silently — leaving wta's session-list row
                    // stuck at Idle after the user closed the tab.
                    // `_FindSessionIdForControl` only reads
                    // `control.Connection().SessionId()`, no `_tabs`
                    // access, so it is safe off the UI thread.
                    const auto paneIdStr = strongThis->_FindSessionIdForControl(control);
                    if (paneIdStr.empty())
                        return;

                    // Dispatch only the actual event raise (and the
                    // `tab_id` lookup, which DOES touch `_tabs`) to the
                    // UI thread. The captured `paneIdStr` is a plain
                    // std::string and survives the term's destruction;
                    // `tab_id` falls back to empty when the term is
                    // already gone, but the event still fires with the
                    // pane_id so wta's PaneClosed prune can run.
                    strongThis->Dispatcher().RunAsync(
                        winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
                        [weakThis, weakTerm, paneIdStr, stateStr, processStarted, publication]() {
                            if (publication && !publication->load(std::memory_order_acquire))
                            {
                                return;
                            }
                            auto page = weakThis.get();
                            if (!page)
                                return;

                            // connection_state is pane-lifecycle plumbing that
                            // wta needs regardless of AutoFix being enabled —
                            // it drives session-list demotion (PaneClosed)
                            // when an agent CLI exits and the pane is closed.
                            // Volume is low (a handful of events per pane
                            // lifecycle), so always forward.
                            // `_FindTabIdForControl` walks `_tabs`, so it
                            // must run on the UI thread AND have a live
                            // term to compare panes against. If the term
                            // already died (close-time race), fall back
                            // to no tab_id — autofix routing may be
                            // imperfect for this one event, but the
                            // pane_id alone is sufficient for the
                            // session-list / PaneClosed prune path.
                            auto term2 = weakTerm.get();
                            if (term2)
                            {
                                if (stateStr == "connected")
                                {
                                    page->_AttachOrUpdateRichTabControl(term2);
                                }
                                else
                                {
                                    if (!winrt::get_self<ContentManager>(page->_manager)->UsesNativeAgentFallback(term2.ContentId()))
                                    {
                                        page->_DetachRichTabControl(term2);
                                    }
                                }
                            }
                            const auto tabIdStr = term2 ? page->_FindTabIdForControl(term2) : std::string{};
                            if (stateStr == "closed" || stateStr == "failed")
                            {
                                page->_TryRaiseTerminalEndStateEvent(paneIdStr, stateStr, tabIdStr, processStarted);
                            }
                            else
                            {
                                page->_RaiseConnectionStateEvent(paneIdStr, stateStr, tabIdStr);
                            }
                        });
                });
        }

        // Don't even register for the event if the feature is compiled off.
        if constexpr (Feature_ShellCompletions::IsEnabled())
        {
            term.CompletionsChanged({ get_weak(), &TerminalPage::_ControlCompletionsChangedHandler });
        }
        winrt::weak_ref<TermControl> weakTerm{ term };
        term.ContextMenu().Opening([weak = get_weak(), weakTerm](auto&& sender, auto&& /*args*/) {
            if (const auto& page{ weak.get() })
            {
                page->_PopulateContextMenu(weakTerm.get(), sender.try_as<MUX::Controls::CommandBarFlyout>(), false);
            }
        });
        term.SelectionContextMenu().Opening([weak = get_weak(), weakTerm](auto&& sender, auto&& /*args*/) {
            if (const auto& page{ weak.get() })
            {
                page->_PopulateContextMenu(weakTerm.get(), sender.try_as<MUX::Controls::CommandBarFlyout>(), true);
            }
        });
        if constexpr (Feature_QuickFix::IsEnabled())
        {
            term.QuickFixMenu().Opening([weak = get_weak(), weakTerm](auto&& sender, auto&& /*args*/) {
                if (const auto& page{ weak.get() })
                {
                    page->_PopulateQuickFixMenu(weakTerm.get(), sender.try_as<Controls::MenuFlyout>());
                }
            });
        }
    }

    // Method Description:
    // - Connects event handlers to the Tab for events that we want to
    //   handle. This includes:
    //    * the TitleChanged event, for changing the text of the tab
    //    * the Color{Selected,Cleared} events to change the color of a tab.
    // Arguments:
    // - hostingTab: The Tab that's hosting this TermControl instance
    void TerminalPage::_RegisterTabEvents(Tab& hostingTab)
    {
        auto weakTab{ hostingTab.get_weak() };
        auto weakThis{ get_weak() };
        hostingTab.TabStatus().PropertyChanged([weakTab, weakThis](auto&&, const WUX::Data::PropertyChangedEventArgs& args) {
            if (args.PropertyName() == L"IsKeepRunning")
            {
                const auto page = weakThis.get();
                const auto tab = weakTab.get();
                if (page && tab)
                {
                    winrt::get_self<implementation::ContentManager>(page->_manager)->UpdateKeepRunningTab(*tab);
                }
            }
        });
        if (hostingTab.KeepRunning())
        {
            winrt::get_self<implementation::ContentManager>(_manager)->UpdateKeepRunningTab(hostingTab);
        }
        // PropertyChanged is the generic mechanism by which the Tab
        // communicates changes to any of its observable properties, including
        // the Title
        hostingTab.PropertyChanged([weakTab, weakThis](auto&&, const WUX::Data::PropertyChangedEventArgs& args) {
            auto page{ weakThis.get() };
            auto tab{ weakTab.get() };
            if (page && tab)
            {
                const auto propertyName = args.PropertyName();
                if (propertyName == L"Title")
                {
                    page->_UpdateTitle(*tab);
                    page->_ApplyTabListProjection(*tab, false);
                }
                else if ((propertyName == L"Icon" || propertyName == L"ToolTip") && page->_isVerticalLayout &&
                         !page->_DeferSidebarUpdates())
                {
                    const auto strip = winrt::get_self<TabStrip>(page->_tabStrip);
                    if (const auto display = strip->DisplayItemForTab(tab->TabViewItem()))
                    {
                        strip->SetTabPresentation(display, tab->Title(), tab->Icon(), true);
                    }
                    if (propertyName == L"ToolTip")
                    {
                        page->_ApplyTabListProjection(*tab, false, false);
                    }
                }
                else if (propertyName == L"Content")
                {
                    if (*tab == page->_GetFocusedTab())
                    {
                        const auto children = page->_tabContent.Children();

                        children.Clear();
                        if (auto content = tab->Content())
                        {
                            page->_tabContent.Children().Append(std::move(content));
                            tab->Focus(FocusState::Programmatic);
                        }
                    }
                }
            }
        });

        // Add an event handler for when the terminal or tab wants to set a
        // progress indicator on the taskbar
        hostingTab.TaskbarProgressChanged({ get_weak(), &TerminalPage::_SetTaskbarProgressHandler });

        hostingTab.RestartTerminalRequested({ get_weak(), &TerminalPage::_restartPaneConnection });
    }

    // Method Description:
    // - Helper to manually exit "zoom" when certain actions take place.
    //   Anything that modifies the state of the pane tree should probably
    //   un-zoom the focused pane first, so that the user can see the full pane
    //   tree again. These actions include:
    //   * Splitting a new pane
    //   * Closing a pane
    //   * Moving focus between panes
    //   * Resizing a pane
    // Arguments:
    // - <none>
    // Return Value:
    // - <none>
    void TerminalPage::_UnZoomIfNeeded()
    {
        if (const auto activeTab{ _GetFocusedTabImpl() })
        {
            if (activeTab->IsZoomed())
            {
                // Remove the content from the tab first, so Pane::UnZoom can
                // re-attach the content to the tree w/in the pane
                _tabContent.Children().Clear();
                // In ExitZoom, we'll change the Tab's Content(), triggering the
                // content changed event, which will re-attach the tab's new content
                // root to the tree.
                activeTab->ExitZoom();
            }
        }
    }

    // Method Description:
    // - Attempt to move focus between panes, as to focus the child on
    //   the other side of the separator. See Pane::NavigateFocus for details.
    // - Moves the focus of the currently focused tab.
    // Arguments:
    // - direction: The direction to move the focus in.
    // Return Value:
    // - Whether changing the focus succeeded. This allows a keychord to propagate
    //   to the terminal when no other panes are present (GH#6219)
    bool TerminalPage::_MoveFocus(const FocusDirection& direction)
    {
        if (const auto tabImpl{ _GetFocusedTabImpl() })
        {
            return tabImpl->NavigateFocus(direction);
        }
        return false;
    }

    // Method Description:
    // - Attempt to swap the positions of the focused pane with another pane.
    //   See Pane::SwapPane for details.
    // Arguments:
    // - direction: The direction to move the focused pane in.
    // Return Value:
    // - true if panes were swapped.
    bool TerminalPage::_SwapPane(const FocusDirection& direction)
    {
        if (const auto tabImpl{ _GetFocusedTabImpl() })
        {
            _UnZoomIfNeeded();
            return tabImpl->SwapPane(direction);
        }
        return false;
    }

    TermControl TerminalPage::_GetActiveControl() const
    {
        if (const auto tabImpl{ _GetFocusedTabImpl() })
        {
            return tabImpl->GetActiveTerminalControl();
        }
        return nullptr;
    }

    winrt::TerminalApp::CommandPalette TerminalPage::LoadCommandPalette()
    {
        if (const auto p = CommandPaletteElement())
        {
            return p;
        }

        return _loadCommandPaletteSlowPath();
    }
    bool TerminalPage::_commandPaletteIs(WUX::Visibility visibility)
    {
        const auto p = CommandPaletteElement();
        return p && p.Visibility() == visibility;
    }

    winrt::TerminalApp::CommandPalette TerminalPage::_loadCommandPaletteSlowPath()
    {
        const auto p = FindName(L"CommandPaletteElement").as<winrt::TerminalApp::CommandPalette>();

        p.SetActionMap(_settings.ActionMap());

        // Keep an explicit sidebar focus destination when focus loss dismisses the palette.
        p.RegisterPropertyChangedCallback(UIElement::VisibilityProperty(), [this](auto&&, auto&&) {
            if (_commandPaletteIs(Visibility::Collapsed))
            {
                const auto palette = winrt::get_self<implementation::CommandPalette>(CommandPaletteElement());
                if (!palette->DismissedByFocusLoss() || !_SidebarFocusedControl())
                {
                    _FocusActiveControl(nullptr, nullptr);
                }
            }
        });
        p.DispatchCommandRequested({ this, &TerminalPage::_OnDispatchCommandRequested });
        p.CommandLineExecutionRequested({ this, &TerminalPage::_OnCommandLineExecutionRequested });
        p.SwitchToTabRequested({ this, &TerminalPage::_OnSwitchToTabRequested });
        p.PreviewAction({ this, &TerminalPage::_PreviewActionHandler });
        p.AgentForegroundPromptRequested({ this, &TerminalPage::_OnAgentForegroundPromptRequested });
        p.AgentBackgroundTaskRequested({ this, &TerminalPage::_OnAgentBackgroundTaskRequested });

        return p;
    }

    SuggestionsControl TerminalPage::LoadSuggestionsUI()
    {
        if (const auto p = SuggestionsElement())
        {
            return p;
        }

        return _loadSuggestionsElementSlowPath();
    }
    bool TerminalPage::_suggestionsControlIs(WUX::Visibility visibility)
    {
        const auto p = SuggestionsElement();
        return p && p.Visibility() == visibility;
    }

    SuggestionsControl TerminalPage::_loadSuggestionsElementSlowPath()
    {
        const auto p = FindName(L"SuggestionsElement").as<SuggestionsControl>();

        p.RegisterPropertyChangedCallback(UIElement::VisibilityProperty(), [this](auto&&, auto&&) {
            if (SuggestionsElement().Visibility() == Visibility::Collapsed)
            {
                _FocusActiveControl(nullptr, nullptr);
            }
        });
        p.DispatchCommandRequested({ this, &TerminalPage::_OnDispatchCommandRequested });
        p.PreviewAction({ this, &TerminalPage::_PreviewActionHandler });

        return p;
    }

    // Method Description:
    // - Warn the user that they are about to close all open windows, then
    //   signal that we want to close everything.
    safe_void_coroutine TerminalPage::RequestQuit()
    {
        const auto setting = _settings.GlobalSettings().ConfirmOnClose();
        if (setting != ConfirmOnClose::Never && !_displayingCloseDialog)
        {
            _displayingCloseDialog = true;

            const auto weak = get_weak();
            auto warningResult = co_await _ShowConfirmCloseDialog(ConfirmCloseDialogKind::CloseAll);
            const auto strong = weak.get();
            if (!strong)
            {
                co_return;
            }

            _displayingCloseDialog = false;

            if (warningResult != ContentDialogResult::Primary)
            {
                co_return;
            }
        }

        QuitRequested.raise(nullptr, nullptr);
    }

    std::vector<ActionAndArgs> TerminalPage::_BuildPersistedTabActions(Tab* tab, const bool elevated)
    {
        if (!elevated)
        {
            _RefreshAgentRestoreIdentity(tab);
        }
        auto actions = tab->BuildStartupActions(BuildStartupKind::Persist, !elevated);
        if (!elevated)
        {
            _StampAgentResumeCommandlines(actions);
        }
        return actions;
    }

    WindowLayout TerminalPage::GetWindowLayout()
    {
        // This method may be called for a window even if it hasn't had a tab yet or lost all of them.
        // We shouldn't persist such windows.
        const auto tabCount = _tabs.Size();
        if (_startupState != StartupState::Initialized || tabCount == 0)
        {
            return nullptr;
        }

        std::vector<ActionAndArgs> actions;
        uint32_t persistedTabCount = 0;
        std::optional<uint32_t> focusedTabIndex;
        const auto focusedTab = _GetFocusedTab();
        // Use the same elevation check as ApplicationState's choice of state file.
        const auto elevated = ::Microsoft::Console::Utils::IsRunningElevated();

        for (auto tab : _tabs)
        {
            auto t = winrt::get_self<implementation::Tab>(tab);
            auto tabActions = _BuildPersistedTabActions(t, elevated);
            if (tabActions.empty())
            {
                continue;
            }
            if (tab == focusedTab)
            {
                focusedTabIndex = persistedTabCount;
            }
            ++persistedTabCount;
            actions.insert(actions.end(), std::make_move_iterator(tabActions.begin()), std::make_move_iterator(tabActions.end()));
        }

        // Avoid persisting a window with zero tabs, because `BuildStartupActions` happened to return an empty vector.
        if (actions.empty())
        {
            return nullptr;
        }

        // if the focused tab was not the last tab, restore that
        if (focusedTabIndex && *focusedTabIndex != persistedTabCount - 1)
        {
            ActionAndArgs action;
            action.Action(ShortcutAction::SwitchToTab);
            SwitchToTabArgs switchToTabArgs{ *focusedTabIndex };
            action.Args(switchToTabArgs);

            actions.emplace_back(std::move(action));
        }

        // If the user set a custom name, save it
        if (const auto& windowName{ _WindowProperties.WindowName() }; !windowName.empty())
        {
            ActionAndArgs action;
            action.Action(ShortcutAction::RenameWindow);
            RenameWindowArgs args{ windowName };
            action.Args(args);

            actions.emplace_back(std::move(action));
        }

        WindowLayout layout;
        layout.TabLayout(winrt::single_threaded_vector<ActionAndArgs>(std::move(actions)));
        layout.SidebarCollapsed({ _isVerticalRailCollapsed });

        auto mode = LaunchMode::DefaultMode;
        WI_SetFlagIf(mode, LaunchMode::FullscreenMode, _isFullscreen);
        WI_SetFlagIf(mode, LaunchMode::FocusMode, _isInFocusMode);
        WI_SetFlagIf(mode, LaunchMode::MaximizedMode, _isMaximized);

        layout.LaunchMode({ mode });

        // The page includes the in-page tab row and bottom toolbar. Keep the
        // separate content size so older versions can still restore this layout.
        layout.InitialPageSize(winrt::Windows::Foundation::Size{ static_cast<float>(ActualWidth()), static_cast<float>(ActualHeight()) });
        layout.InitialSize(winrt::Windows::Foundation::Size{ static_cast<float>(_tabContent.ActualWidth()), static_cast<float>(_tabContent.ActualHeight()) });

        // We don't actually know our own position. So we have to ask the window
        // layer for that.
        const auto launchPosRequest{ winrt::make<LaunchPositionRequest>() };
        RequestLaunchPosition.raise(*this, launchPosRequest);
        layout.InitialPosition(launchPosRequest.Position());

        return layout;
    }

    WindowLayout TerminalPage::GetStartupRestoreLayout()
    {
        if (_windowCloseAccepted && _closingStartupRestoreLayout)
        {
            return _closingStartupRestoreLayout;
        }
        return _AppendKeptTabsToStartupLayout(GetWindowLayout());
    }

    WindowLayout TerminalPage::_AppendKeptTabsToStartupLayout(const WindowLayout& visibleLayout)
    {
        std::unordered_set<winrt::guid> savedTabs;
        for (const auto& tab : _tabs)
        {
            savedTabs.emplace(winrt::guid{ _GetTabImpl(tab)->StableId() });
        }

        std::vector<ActionAndArgs> extraActions;
        const auto available = _manager.KeptGroups();
        for (const auto& owner : _manager.KeptPages())
        {
            const auto page = winrt::get_self<TerminalPage>(owner);
            for (const auto& tab : _manager.KeptTabs(owner))
            {
                const auto impl = winrt::get_self<Tab>(tab);
                const winrt::guid id{ impl->StableId() };
                if (!available.HasKey(id) || !savedTabs.emplace(id).second)
                {
                    continue;
                }
                auto actions = page->_BuildPersistedTabActions(impl, ::Microsoft::Console::Utils::IsRunningElevated());
                extraActions.insert(extraActions.end(), std::make_move_iterator(actions.begin()), std::make_move_iterator(actions.end()));
            }
        }
        if (extraActions.empty())
        {
            return visibleLayout;
        }

        WindowLayout layout;
        layout.SidebarCollapsed({ _isVerticalRailCollapsed });
        std::vector<ActionAndArgs> actions;
        uint32_t visibleTabCount = 0;
        std::optional<uint32_t> focusedTabIndex;
        if (visibleLayout)
        {
            for (const auto& action : visibleLayout.TabLayout())
            {
                actions.emplace_back(action);
                if (action.Action() == ShortcutAction::NewTab || action.Action() == ShortcutAction::OpenSettings)
                {
                    focusedTabIndex = visibleTabCount++;
                }
                else if (action.Action() == ShortcutAction::SwitchToTab)
                {
                    focusedTabIndex = action.Args().as<SwitchToTabArgs>().TabIndex();
                }
            }
            layout.InitialPosition(visibleLayout.InitialPosition());
            layout.InitialSize(visibleLayout.InitialSize());
            layout.InitialPageSize(visibleLayout.InitialPageSize());
            layout.LaunchMode(visibleLayout.LaunchMode());
        }
        actions.insert(actions.end(), std::make_move_iterator(extraActions.begin()), std::make_move_iterator(extraActions.end()));
        if (focusedTabIndex)
        {
            actions.emplace_back(ShortcutAction::SwitchToTab, SwitchToTabArgs{ *focusedTabIndex });
        }
        layout.TabLayout(winrt::single_threaded_vector<ActionAndArgs>(std::move(actions)));
        return layout;
    }

    void TerminalPage::PersistState()
    {
        // There are two persistence mechanisms in play here:
        //   * PersistedWindowLayouts (vector) — consumed on next startup to
        //     re-open a matching set of windows. Cleared after restore.
        //   * PersistedWorkspaces (name-keyed map) — the full layout of a
        //     named window, claimed by name on demand via
        //     ApplicationState::TakeWorkspace.
        //
        // For named windows we save the full layout into the workspace map
        // and drop a lightweight `openWorkspace` stub into the generic vector,
        // so the generic restore path re-opens the named window which in
        // turn claims its own workspace. Unnamed windows don't have a stable
        // key, so their full layout is stored directly in the vector.
        ::Microsoft::Terminal::WindowPersistence::AppendLayout(
            ApplicationState::SharedInstance(), { GetWindowLayout(), _WindowProperties.WindowName() });
    }

    // Method Description:
    // - Determines whether a close-window action should show a confirmation
    //   dialog, based on the confirmOnClose setting and the current window state.
    // Arguments:
    // - <none>
    // Return Value:
    // - true, if a warning dialog should be shown before closing the window
    bool TerminalPage::_ShouldWarnOnClose() const
    {
        const auto setting = _settings.GlobalSettings().ConfirmOnClose();
        switch (setting)
        {
        case ConfirmOnClose::Always:
            return true;
        case ConfirmOnClose::Automatic:
        {
            if (_tabs.Size() == 0)
            {
                return false;
            }
            // Warn if there's more than one tab, or the one tab has more than one pane.
            return _HasMultipleTabs() || _GetTabImpl(_tabs.GetAt(0))->GetLeafPaneCount() > 1;
        }
        case ConfirmOnClose::Never:
        default:
            return false;
        }
    }

    // Method Description:
    // - Determines whether closing a specific tab should show a confirmation
    //   dialog, based on the confirmOnClose setting and the tab's state.
    // Arguments:
    // - tab: The tab being closed
    // Return Value:
    // - true, if a warning dialog should be shown before closing the tab
    bool TerminalPage::_ShouldWarnOnCloseTab(const winrt::com_ptr<Tab>& tab) const
    {
        const auto setting = _settings.GlobalSettings().ConfirmOnClose();
        switch (setting)
        {
        case ConfirmOnClose::Always:
            return true;
        case ConfirmOnClose::Automatic:
            // Warn if this tab has more than one pane.
            return tab->GetLeafPaneCount() > 1;
        case ConfirmOnClose::Never:
        default:
            return false;
        }
    }

    // Method Description:
    // - Close the terminal app. If the confirmOnClose setting indicates we should
    //   warn for the current window state, show a warning dialog.
    safe_void_coroutine TerminalPage::CloseWindow()
    {
        if (_windowCloseAccepted || _displayingCloseDialog)
        {
            co_return;
        }
        // FRE can leave this window empty while other tabs are already headless.
        if (_tabs.Size() != 0 && _ShouldWarnOnClose() &&
            !_displayingCloseDialog)
        {
            if (_newTabButton && _newTabButton.Flyout())
            {
                _newTabButton.Flyout().Hide();
            }
            _DismissTabContextMenus();
            _displayingCloseDialog = true;

            const auto weak = get_weak();
            auto warningResult = co_await _ShowConfirmCloseDialog(ConfirmCloseDialogKind::Window);
            // Hold a strong reference to `this` after the co_await; we may
            // be the last holder if the window was already being torn down.
            auto strong = weak.get();
            if (!strong)
            {
                co_return;
            }

            _displayingCloseDialog = false;

            if (warningResult != ContentDialogResult::Primary)
            {
                co_return;
            }
        }

        try
        {
            _SaveWorkspaceIfNeeded();
        }
        CATCH_LOG()
        const auto keepAlive = get_strong();
        WindowLayout closingLayout{ nullptr };
        try
        {
            if (_settings.GlobalSettings().ShouldUsePersistedLayout())
            {
                // Capture every tab before Keep running removes it from this window.
                closingLayout = GetWindowLayout();
                _closingStartupRestoreLayout = _AppendKeptTabsToStartupLayout(closingLayout);
                if (_settings.GlobalSettings().FirstWindowPreference() == FirstWindowPreference::PersistedLayoutAndContent)
                {
                    const std::filesystem::path directory{ std::wstring_view{ CascadiaSettings::SettingsDirectory() } };
                    ::Microsoft::Terminal::WindowPersistence::PersistBuffers(
                        Panes(), directory, IsRunningElevated());
                    ::Microsoft::Terminal::WindowPersistence::PersistBuffers(
                        _manager.KeptPanes(), directory, IsRunningElevated());
                }
            }
        }
        CATCH_LOG()
        const auto selectedTab = _GetFocusedTabImpl();
        const auto selectedTabId = selectedTab ? winrt::guid{ selectedTab->StableId() } : winrt::guid{};
        _windowCloseAccepted = true;
        auto rollback = wil::scope_exit([&]() noexcept {
            _windowCloseAccepted = false;
            _closingStartupRestoreLayout = nullptr;
        });
        const std::vector<winrt::TerminalApp::Tab> closingTabs{ _tabs.begin(), _tabs.end() };
        std::optional<KeptWindowGeometry> keptGeometry;
        if (std::ranges::any_of(closingTabs, [](const auto& tab) { return winrt::get_self<Tab>(tab)->KeepRunning(); }))
        {
            // Removing the first tab may change page layout. All tabs from this
            // close must retain the same pre-detach size and native origin.
            keptGeometry = winrt::get_self<ContentManager>(_manager)->CaptureKeptWindowGeometry(*this);
        }
        for (const auto& tab : closingTabs)
        {
            _KeepTabRunning(_GetTabImpl(tab), keptGeometry ? &*keptGeometry : nullptr);
        }
        winrt::get_self<ContentManager>(_manager)->MarkKeptGroupSelectedOnWindowClose(*this, selectedTabId);
        rollback.release();
        CloseWindowRequested.raise(*this, closingLayout);
    }

    void TerminalPage::ShutdownPanes()
    {
        if (std::exchange(_windowPanesShutdown, true))
        {
            return;
        }
        for (const auto& tab : _tabs)
        {
            try
            {
                if (const auto impl = _GetTabImpl(tab))
                {
                    _NotifyPanesClosing(impl->GetRootPane());
                    _NotifyAgentTabClosed(impl->StableId());
                }
            }
            CATCH_LOG()
            try
            {
                tab.Shutdown();
            }
            CATCH_LOG()
        }
    }

    std::vector<IPaneContent> TerminalPage::Panes() const
    {
        std::vector<IPaneContent> panes;

        for (const auto tab : _tabs)
        {
            const auto impl = _GetTabImpl(tab);
            if (!impl)
            {
                continue;
            }

            impl->GetRootPane()->WalkTree([&](auto&& pane) {
                if (auto content = pane->GetContent())
                {
                    panes.push_back(std::move(content));
                }
            });
        }

        return panes;
    }

    // Method Description:
    // - Move the viewport of the terminal of the currently focused tab up or
    //      down a number of lines.
    // Arguments:
    // - scrollDirection: ScrollUp will move the viewport up, ScrollDown will move the viewport down
    // - rowsToScroll: a number of lines to move the viewport. If not provided we will use a system default.
    void TerminalPage::_Scroll(ScrollDirection scrollDirection, const Windows::Foundation::IReference<uint32_t>& rowsToScroll)
    {
        if (const auto tabImpl{ _GetFocusedTabImpl() })
        {
            uint32_t realRowsToScroll;
            if (rowsToScroll == nullptr)
            {
                // The magic value of WHEEL_PAGESCROLL indicates that we need to scroll the entire page
                realRowsToScroll = _systemRowsToScroll == WHEEL_PAGESCROLL ?
                                       tabImpl->GetActiveTerminalControl().ViewHeight() :
                                       _systemRowsToScroll;
            }
            else
            {
                // use the custom value specified in the command
                realRowsToScroll = rowsToScroll.Value();
            }
            auto scrollDelta = _ComputeScrollDelta(scrollDirection, realRowsToScroll);
            tabImpl->Scroll(scrollDelta);
        }
    }

    static std::vector<ActionAndArgs> _buildPaneTransferActions(const std::shared_ptr<Pane>& pane)
    {
        auto state = pane->BuildStartupActions(0, 1, BuildStartupKind::Content);
        state.args.insert(state.args.begin(),
                          ActionAndArgs{ ShortcutAction::SplitPane,
                                         SplitPaneArgs{ SplitType::Manual, SplitDirection::Right, 0.5f,
                                                        state.firstPane->GetTerminalArgsForPane(BuildStartupKind::Content) } });
        return std::move(state.args);
    }

    // Method Description:
    // - Moves the currently active pane on the currently active tab to the
    //   specified tab. If the tab index is greater than the number of
    //   tabs, then a new tab will be created for the pane. Similarly, if a pane
    //   is the last remaining pane on a tab, that tab will be closed upon moving.
    // - No move will occur if the tabIdx is the same as the current tab, or if
    //   the specified tab is not a host of terminals (such as the settings tab).
    // - If the Window is specified, the pane will instead be detached and moved
    //   to the window with the given name/id.
    // - Agent panes belong to their owning tab and cannot be moved independently.
    // Return Value:
    // - true if the pane was moved locally or a cross-window request was sent.
    bool TerminalPage::_MovePane(MovePaneArgs args)
    {
        const auto keepAlive = get_strong();
        const auto tabIdx{ args.TabIndex() };
        const auto windowId{ args.Window() };

        auto focusedTab{ _GetFocusedTabImpl() };

        if (!focusedTab)
        {
            return false;
        }

        if (const auto pane = focusedTab->GetActivePane(); pane && pane->ContainsAgentPane())
        {
            return false;
        }

        // If there was a windowId in the action, try to move it to the
        // specified window instead of moving it in our tab row.
        if (!windowId.empty())
        {
            if (const auto tabImpl{ _GetFocusedTabImpl() })
            {
                if (const auto pane{ tabImpl->GetActivePane() })
                {
                    _MoveContent(_buildPaneTransferActions(pane), windowId, tabIdx, tabImpl, pane);
                    return true;
                }
            }
        }

        // If we are trying to move from the current tab to the current tab do nothing.
        if (_GetFocusedTabIndex() == tabIdx)
        {
            return false;
        }

        // Moving the pane from the current tab might close it, so get the next
        // tab before its index changes.
        if (tabIdx < _tabs.Size())
        {
            auto targetTab = _GetTabImpl(_tabs.GetAt(tabIdx));
            // if the selected tab is not a host of terminals (e.g. settings)
            // don't attempt to add a pane to it.
            if (!targetTab)
            {
                return false;
            }
            if (const auto activePane = targetTab->GetActivePane(); activePane && activePane->ContainsAgentPane())
            {
                const auto source = _SourceTerminalPaneForTab(targetTab, true);
                if (!source || !source->Id())
                {
                    return false;
                }
                if (targetTab->IsZoomed())
                {
                    targetTab->ExitZoom();
                }
                targetTab->PreparePaneFocus(*source->Id());
            }
            auto pane = focusedTab->DetachPane();
            targetTab->AttachPane(pane);
            _NotifyRestoredSessionBindings(targetTab);
            _SetFocusedTab(*targetTab);

            if (auto autoPeer = Automation::Peers::FrameworkElementAutomationPeer::FromElement(*this))
            {
                const auto tabTitle = targetTab->Title();
                autoPeer.RaiseNotificationEvent(Automation::Peers::AutomationNotificationKind::ActionCompleted,
                                                Automation::Peers::AutomationNotificationProcessing::ImportantMostRecent,
                                                RS_fmt(L"TerminalPage_PaneMovedAnnouncement_ExistingTab", tabTitle),
                                                L"TerminalPageMovePaneToExistingTab" /* unique name for this notification category */);
            }
        }
        else
        {
            auto pane = focusedTab->DetachPane();
            _CreateNewTabFromPane(pane);
            if (auto autoPeer = Automation::Peers::FrameworkElementAutomationPeer::FromElement(*this))
            {
                autoPeer.RaiseNotificationEvent(Automation::Peers::AutomationNotificationKind::ActionCompleted,
                                                Automation::Peers::AutomationNotificationProcessing::ImportantMostRecent,
                                                RS_(L"TerminalPage_PaneMovedAnnouncement_NewTab"),
                                                L"TerminalPageMovePaneToNewTab" /* unique name for this notification category */);
            }
        }

        return true;
    }

    // Detach a tree of panes from this terminal. Helper used for moving panes
    // and tabs to other windows.
    void TerminalPage::_DetachPaneFromWindow(std::shared_ptr<Pane> pane,
                                             const winrt::com_ptr<Tab>& sourceTab,
                                             const uint64_t firstPaneContentId)
    {
        _ReleaseRichTabAttachments(pane);
        pane->WalkTree([&](auto p) {
            if (const auto& control{ p->GetTerminalControl() })
            {
                const auto agentContent = p->GetContent().try_as<winrt::TerminalApp::AgentPaneContent>();
                if (agentContent)
                {
                    const auto impl = winrt::get_self<implementation::AgentPaneContent>(agentContent);
                    THROW_HR_IF(E_UNEXPECTED, !impl->HasLifetime());
                    AgentPaneDragStash::Entry entry;
                    entry.originalTabId = sourceTab->StableId();
                    entry.sourceProfileGuid = sourceTab->AgentSourceProfileGuid();
                    const auto contentId = control.ContentId();
                    entry.attachDisposition = contentId == firstPaneContentId ?
                                                  AgentPaneDragStash::AttachDisposition::FirstPaneOfNewTab :
                                                  AgentPaneDragStash::AttachDisposition::ExistingTabSplit;
                    entry.hidden = p->IsHidden();
                    entry.sessionsView = impl->IsSessionsView();
                    entry.panePosition = impl->GetAgentPanePosition();
                    entry.transferId = impl->TransferId();
                    _manager.Detach(control);
                    entry.lifetime = impl->TakeLifetime();
                    // A failed destination control setup may close the core
                    // before retirement can query its connection again.
                    entry.lifetime.CaptureHelperProcess();
                    const auto transferId = AgentPaneDragStash::Instance().Store(contentId, std::move(entry));
                    auto abortOnFailure = wil::scope_exit([&]() noexcept {
                        auto aborted = AgentPaneDragStash::Instance().Take(contentId, transferId);
                    });
                    AgentPaneDragStash::ExpireAfterTimeout(contentId, transferId);
                    abortOnFailure.release();
                    return;
                }
                _manager.Detach(control);
            }
        });
    }

    void TerminalPage::_DetachTabFromWindow(const winrt::com_ptr<Tab>& tab)
    {
        // Detach the root pane, which will act like the whole tab got detached.
        if (const auto rootPane = tab->GetRootPane())
        {
            const auto state = rootPane->BuildStartupActions(0, 1, BuildStartupKind::Content);
            const auto firstControl = state.firstPane ? state.firstPane->GetTerminalControl() : nullptr;
            _DetachPaneFromWindow(rootPane, tab, firstControl ? firstControl.ContentId() : 0);
        }
    }

    // Method Description:
    // - Serialize these actions to json, and raise them as a RequestMoveContent
    //   event. Our Window will raise that to the window manager / monarch, who
    //   will dispatch this blob of json back to the window that should handle
    //   this.
    // - `actions` will be emptied into a winrt IVector as a part of this method
    //   and should be expected to be empty after this call.
    void TerminalPage::_MoveContent(std::vector<Settings::Model::ActionAndArgs>&& actions,
                                    const winrt::hstring& windowName,
                                    const uint32_t tabIndex,
                                    const winrt::com_ptr<Tab>& sourceTab,
                                    const std::shared_ptr<Pane>& sourcePane,
                                    const std::optional<winrt::Windows::Foundation::Point>& dragPoint)
    {
        const auto keepAlive = get_strong();
        const auto winRtActions{ winrt::single_threaded_vector<ActionAndArgs>(std::move(actions)) };
        const auto str{ ActionAndArgs::Serialize(winRtActions) };
        const auto wholeTab = winRtActions.GetAt(0).Action() != ShortcutAction::SplitPane;
        const auto transferId = ContentTransfer::Register(
            [weakThis = get_weak(), weakTab = sourceTab->get_weak(), weakPane = std::weak_ptr<Pane>{ sourcePane }, str, wholeTab, windowName](TerminalPage& target, uint32_t index) {
                const auto source = weakThis.get();
                const auto tab = weakTab.get();
                const auto pane = weakPane.lock();
                if (!source || !tab || !pane || source.get() == &target || !source->_GetTabIndex(*tab))
                {
                    return false;
                }
                bool belongsToSource = false;
                tab->GetRootPane()->WalkTree([&](const auto& candidate) {
                    belongsToSource |= candidate == pane;
                });
                if (!belongsToSource)
                {
                    return false;
                }
                auto current = wholeTab ? tab->BuildStartupActions(BuildStartupKind::Content) :
                                         _buildPaneTransferActions(pane);
                if (ActionAndArgs::Serialize(winrt::single_threaded_vector<ActionAndArgs>(std::move(current))) != str)
                {
                    return false;
                }
                const auto tabTitle = tab->Title();
                if (!target._AttachTransferredContent(*source, tab, pane, ActionAndArgs::Deserialize(str), index))
                {
                    return false;
                }
                try
                {
                    if (auto autoPeer = Automation::Peers::FrameworkElementAutomationPeer::FromElement(target))
                    {
                        const auto newWindow = windowName == L"new";
                        winrt::hstring announcement;
                        winrt::hstring activityId;
                        if (wholeTab)
                        {
                            announcement = newWindow ? RS_fmt(L"TerminalPage_TabMovedAnnouncement_NewWindow", tabTitle) :
                                                       RS_fmt(L"TerminalPage_TabMovedAnnouncement_Default", tabTitle, windowName);
                            activityId = newWindow ? L"TerminalPageMoveTabToNewWindow" : L"TerminalPageMoveTabToExistingWindow";
                        }
                        else
                        {
                            announcement = newWindow ? RS_(L"TerminalPage_PaneMovedAnnouncement_NewWindow") :
                                                       winrt::hstring{ RS_fmt(L"TerminalPage_PaneMovedAnnouncement_ExistingWindow2", windowName) };
                            activityId = newWindow ? L"TerminalPageMovePaneToNewWindow" : L"TerminalPageMovePaneToExistingWindow";
                        }
                        autoPeer.RaiseNotificationEvent(Automation::Peers::AutomationNotificationKind::ActionCompleted,
                                                        Automation::Peers::AutomationNotificationProcessing::ImportantMostRecent,
                                                        announcement,
                                                        activityId);
                    }
                }
                CATCH_LOG()
                return true;
            });
        auto cancelOnFailure = wil::scope_exit([&]() noexcept { ContentTransfer::Expire(transferId); });
        const auto request = winrt::make_self<RequestMoveContentArgs>(windowName,
                                                                      str,
                                                                      tabIndex);
        request->TransferId(transferId);
        if (dragPoint.has_value())
        {
            request->WindowPosition(*dragPoint);
        }
        RequestMoveContent.raise(*this, *request);
        ContentTransfer::ExpireAfterTimeout(transferId);
        cancelOnFailure.release();
    }

    bool TerminalPage::_MoveTab(winrt::com_ptr<Tab> tab, MoveTabArgs args)
    {
        const auto keepAlive = get_strong();
        if (!tab)
        {
            return false;
        }

        // If there was a windowId in the action, try to move it to the
        // specified window instead of moving it in our tab row.
        const auto windowId{ args.Window() };
        if (!windowId.empty())
        {
            // if the windowId is the same as our name, do nothing
            if (windowId == WindowProperties().WindowName() ||
                windowId == winrt::to_hstring(WindowProperties().WindowId()))
            {
                return true;
            }

            if (tab)
            {
                auto startupActions = tab->BuildStartupActions(BuildStartupKind::Content);
                _MoveContent(std::move(startupActions), windowId, 0, tab, tab->GetRootPane());
                return true;
            }
        }

        const auto direction = args.Direction();
        if (direction != MoveTabDirection::None)
        {
            if (_rearranging || _mutatingTabCollections)
            {
                return false;
            }
            const auto criteria = _ReadTabListCriteria();
            const auto owners = _BuildTabListSnapshot();
            const ::TerminalApp::TabListViewModel list{ owners, criteria };
            if (!list.Policy().searchEffective)
            {
                const auto state = list.StateFor(tab.get());
                if (!state || !state->navigationOrdinal)
                {
                    return false;
                }
            }
            const auto target = list.MoveTarget(tab.get(), direction == MoveTabDirection::Forward ? ::TerminalApp::TabListViewModel::MoveDirection::Next : ::TerminalApp::TabListViewModel::MoveDirection::Previous);
            if (target)
            {
                const auto current = _GetTabIndex(*tab);
                if (!current || target->canonicalIndex >= _tabs.Size() ||
                    _GetTabImpl(_tabs.GetAt(target->canonicalIndex)).get() != target->identity)
                {
                    return false;
                }
                _TryMoveTab(*current, gsl::narrow_cast<int32_t>(target->canonicalIndex));
            }
        }

        return true;
    }

    // When the tab's active pane changes, we'll want to lookup a new icon
    // for it. The Title change will be propagated upwards through the tab's
    // PropertyChanged event handler.
    void TerminalPage::_activePaneChanged(winrt::TerminalApp::Tab sender,
                                          Windows::Foundation::IInspectable /*args*/)
    {
        if (const auto tab{ _GetTabImpl(sender) })
        {
            if (tab->IsFocused())
            {
                _ReadFocusedPaneAgentActivity(*tab);
            }
            const auto tabStrip = _isVerticalLayout && _tabStrip ?
                                      winrt::get_self<implementation::TabStrip>(_tabStrip) :
                                      nullptr;
            const auto display = tabStrip ? tabStrip->DisplayItemForTab(tab->TabViewItem()) : nullptr;
            // Possibly update the icon of the tab.
            _UpdateTabIcon(*tab);
            _RefreshTabStripPaneItems(tab, display);

            if (const auto selected = _GetFocusedTabImpl(); selected && selected.get() == tab.get())
            {
                _updateThemeColors();

                // Update the taskbar progress as well. We'll raise our own
                // SetTaskbarProgress event here, to get tell the hosting
                // application to re-query this value from us.
                SetTaskbarProgress.raise(*this, nullptr);

                auto profile = tab->GetFocusedProfile();
                _UpdateBackground(profile);
            }
            _RefreshRichTabForTab(*tab, true, false);
            if (tabStrip && !_DeferSidebarUpdates())
            {
                tabStrip->SyncTabPresentation(display);
            }
            _ApplyTabListProjection(*tab, false, false);
        }

        _UpdateSidebarHistoryCurrentSession();
        _adjustProcessPriorityThrottled->Run();
    }

    void TerminalPage::_RefreshTabStripPaneItems(
        const winrt::com_ptr<Tab>& tab,
        const TerminalApp::TabStripDisplayItem& projectedDisplay)
    {
        if (!_DeferSidebarUpdates())
        {
            _RefreshTabStripPaneItemsCore(tab, projectedDisplay);
        }
    }

    void TerminalPage::_RefreshTabStripPaneItemsCore(
        const winrt::com_ptr<Tab>& tab,
        const TerminalApp::TabStripDisplayItem& projectedDisplay)
    {
        if (!_tabStrip || !_isVerticalLayout || !tab)
        {
            return;
        }

        const auto tabStrip = winrt::get_self<implementation::TabStrip>(_tabStrip);
        const auto display = projectedDisplay ? projectedDisplay :
                                                tabStrip->DisplayItemForTab(tab->TabViewItem());
        if (!display)
        {
            return;
        }

        _RefreshTabUnreadActivity(*tab);
        const auto visiblePanes = tab->GetVisiblePaneSnapshot();
        const auto activeSourcePane = _SourceTerminalPaneForTab(tab);
        const auto activeSourceContentId = activeSourcePane && activeSourcePane->ContentId() ?
                                               activeSourcePane->ContentId() :
                                               std::nullopt;
        const auto appendAutomationSegment = [](std::wstring& value, const std::wstring_view segment) {
            if (segment.empty())
            {
                return;
            }

            if (!value.empty())
            {
                value.append(L", ");
            }
            value.append(segment);
        };
        const auto progressAutomationText = [&](const Tab::VisiblePaneSnapshot& pane, const bool showPercent) -> winrt::hstring {
            if (pane.ProgressState == 0)
            {
                return {};
            }

            winrt::hstring status;
            switch (pane.ProgressState)
            {
            case 1:
                status = RS_(L"PaneProgressStatusNormal");
                break;
            case 2:
                status = RS_(L"PaneProgressStatusError");
                break;
            case 3:
                status = RS_(L"PaneProgressStatusIndeterminate");
                break;
            case 4:
                status = RS_(L"PaneProgressStatusPaused");
                break;
            default:
                return {};
            }
            if (pane.ProgressState == 3 || !showPercent)
            {
                return status;
            }

            return winrt::hstring{ fmt::format(FMT_COMPILE(L"{}, {}"), status, _FormatLocalizedPercentValue(gsl::narrow<uint32_t>(pane.ProgressValue))) };
        };
        size_t groupPaneCount = 0;
        bool headerProgressProjectedToPaneRows = false;
        const auto headerProgressSource = tab->GetCombinedTaskbarStateWithContentId();
        const auto showHeaderProgress = headerProgressSource.ShowsHeaderProgress();
        const auto headerProgressContentId = headerProgressSource.ContentId;
        std::vector<TerminalApp::TabStripPaneItem> items;
        for (const auto& pane : visiblePanes)
        {
            const auto projectedPane = _IsPaneRowProjectionEligible(pane);

            if (!pane.IsAgentPane)
            {
                ++groupPaneCount;
            }
            if (!projectedPane)
            {
                continue;
            }
            const auto sourcePane = tab->GetRootPane()->FindPaneByContentId(pane.ContentId);
            const auto sourceControl = sourcePane ? sourcePane->GetTerminalControl() : nullptr;
            const auto icon = _AgentIconForControl(sourceControl, pane.Icon, sourcePane ? sourcePane->GetProfile() : nullptr);
            auto item = winrt::make<TabStripPaneItem>(
                tab->TabViewItem(),
                pane.ContentId,
                icon,
                pane.Title,
                pane.IsActive || activeSourceContentId == pane.ContentId);
            const auto itemImpl = winrt::get_self<TabStripPaneItem>(item);
            itemImpl->ProgramStatusDetails(pane.Title);
            bool unreadNeedsAttention = false;
            itemImpl->HasUnreadActivity(_HasUnreadAgentActivity(sourceControl, &unreadNeedsAttention));
            itemImpl->ProgressState(pane.ProgressState);
            itemImpl->IsProgressRingActive(::Microsoft::Terminal::ProgressPresentation::HasVisibleProgress(pane.ProgressState, pane.ProgressValue));
            itemImpl->IsProgressRingIndeterminate(pane.ProgressState == 3);
            itemImpl->ProgressValue(gsl::narrow<uint32_t>(pane.ProgressValue));
            bool useLegacyRing = true;
            bool showLegacyPercent = true;
            const auto unreadStatus = unreadNeedsAttention ? "Attention" : "Complete";
            bool metadataIncludesUnreadStatus = false;
            std::wstring automationName{ pane.Title.c_str(), pane.Title.size() };
            if (pane.SessionId != winrt::guid{})
            {
                const auto sessionId = _FormatRichTabSessionId(pane.SessionId);
                if (const auto presentation = _richTabPresentations.find(sessionId);
                    presentation != _richTabPresentations.end() && presentation->second.presentation)
                {
                    const auto& value = *presentation->second.presentation;
                    itemImpl->MetadataText(winrt::hstring{ value.text });
                    itemImpl->MetadataHighlightRanges(TabHeaderControl::BuildMetadataHighlightRanges(value));
                    itemImpl->MetadataEllipsisRanges(TabHeaderControl::BuildMetadataEllipsisRanges(value));
                    itemImpl->MetadataHighlightColor(TabHeaderControl::AgentStatusHighlightColor(value.agentStatus));
                    itemImpl->MetadataVisibility(value.text.empty() ? Visibility::Collapsed : Visibility::Visible);
                    if (!value.accessibilityText.empty())
                    {
                        appendAutomationSegment(automationName, value.accessibilityText);
                        metadataIncludesUnreadStatus = value.agentStatus == unreadStatus;
                    }
                }
                if constexpr (Feature_ProgramStatusProtocol::IsEnabled())
                {
                    if (const auto control = sourcePane ? sourcePane->GetTerminalControl() : nullptr)
                    {
                        const auto snapshot = _ReadProgramStatus(control);
                        auto status = _ProgramPaneStatus(snapshot, control);
                        showLegacyPercent = !winrt::get_self<ContentManager>(_manager)->SuppressesNativeAgentLegacyPercent(control.ContentId());
                        if (!showLegacyPercent)
                        {
                            itemImpl->ProgressValue(0);
                            itemImpl->IsProgressRingActive(::Microsoft::Terminal::ProgressPresentation::HasVisibleProgress(pane.ProgressState, 0));
                        }
                        if (status.observed || status.SuppressesLegacyBadge())
                        {
                            const auto canonicalOverlay = status.canonicalInput || status.canonicalAttention || status.connectionError || status.canonicalWorking;
                            useLegacyRing = !status.SuppressesLegacyBadge() && !status.nativeLeaseActive && !canonicalOverlay &&
                                            pane.ProgressState != 0;
                            const auto summary = ::Microsoft::Terminal::ProgramStatusPresentation::Reduce(std::span{ &status, 1 });
                            const auto label = _ProgramSummaryText(summary);
                            const auto current = _richTabPresentations.find(sessionId);
                            const auto metadata = ::Microsoft::Terminal::RichTab::Provider::ProviderBroker::OverlayAgentStatus(
                                current != _richTabPresentations.end() ? current->second.presentation : std::nullopt,
                                _tabStrip.RichTabAgentStatusVisible() ? std::wstring_view{ label } : std::wstring_view{},
                                ::Microsoft::Terminal::ProgramStatusPresentation::StatusId(summary.category));
                            itemImpl->MetadataText(metadata ? winrt::hstring{ metadata->text } : winrt::hstring{});
                            itemImpl->MetadataVisibility(metadata ? Visibility::Visible : Visibility::Collapsed);
                            itemImpl->MetadataHighlightRanges(metadata ? TabHeaderControl::BuildMetadataHighlightRanges(*metadata) : nullptr);
                            itemImpl->MetadataEllipsisRanges(metadata ? TabHeaderControl::BuildMetadataEllipsisRanges(*metadata) : nullptr);
                            itemImpl->MetadataHighlightColor(metadata ? TabHeaderControl::AgentStatusHighlightColor(metadata->agentStatus) : TerminalApp::TextHighlightColor::None);
                            metadataIncludesUnreadStatus = metadata && !metadata->accessibilityText.empty() && metadata->agentStatus == unreadStatus;
                            automationName = pane.Title;
                            if (metadata)
                            {
                                appendAutomationSegment(automationName, metadata->accessibilityText);
                            }
                            const auto details = _ProgramStatusDetails(snapshot, status, ProgramStatusDetailsSurface::PaneList);
                            if (!details.empty())
                            {
                                itemImpl->ProgramStatusDetails(winrt::hstring{ fmt::format(FMT_COMPILE(L"{}\n{}"), pane.Title, details) });
                            }
                            if (!useLegacyRing && summary.progress)
                            {
                                itemImpl->ProgressState(1);
                                itemImpl->ProgressValue(*summary.progress);
                                itemImpl->IsProgressRingActive(::Microsoft::Terminal::ProgressPresentation::HasVisibleProgress(1, *summary.progress));
                                itemImpl->IsProgressRingIndeterminate(false);
                            }
                            else if (!useLegacyRing && summary.workingPanes != 0)
                            {
                                itemImpl->ProgressState(3);
                                itemImpl->ProgressValue(0);
                                itemImpl->IsProgressRingActive(true);
                                itemImpl->IsProgressRingIndeterminate(true);
                            }
                            else if (!useLegacyRing)
                            {
                                itemImpl->ProgressState(0);
                                itemImpl->ProgressValue(0);
                                itemImpl->IsProgressRingActive(false);
                                itemImpl->IsProgressRingIndeterminate(false);
                            }
                        }
                    }
                }
            }
            if (itemImpl->HasUnreadActivity() && !metadataIncludesUnreadStatus)
            {
                appendAutomationSegment(automationName, _SidebarHistoryStatusText(unreadStatus));
            }
            if (const auto progressText = useLegacyRing ? progressAutomationText(pane, showLegacyPercent) : winrt::hstring{}; !progressText.empty())
            {
                appendAutomationSegment(automationName, std::wstring_view{ progressText.c_str(), progressText.size() });
            }
            // Only delegate the header to a projected row that actually shows the winning ring.
            headerProgressProjectedToPaneRows = headerProgressProjectedToPaneRows ||
                (showHeaderProgress && headerProgressContentId == pane.ContentId && itemImpl->IsProgressRingActive());
            itemImpl->AutomationName(winrt::hstring{ automationName });
            items.emplace_back(std::move(item));
        }
        bool unreadActivityProjectedToPaneRows = true;
        if (const auto root = tab->GetRootPane())
        {
            root->WalkTree([&](const auto& pane) {
                if (const auto control = pane->GetTerminalControl(); _HasUnreadAgentActivity(control))
                {
                    unreadActivityProjectedToPaneRows = unreadActivityProjectedToPaneRows &&
                                                        std::ranges::any_of(items, [&](const auto& item) { return item.ContentId() == control.ContentId(); });
                }
                return false;
            });
        }
        display.Presentation().UnreadActivityProjectedToPaneRows(unreadActivityProjectedToPaneRows);
        tabStrip->SetTabPresentation(display, tab->Title(), tab->Icon(), true);
        tabStrip->SetPaneItems(
            display,
            single_threaded_vector<TerminalApp::TabStripPaneItem>(std::move(items)),
            groupPaneCount > 1,
            headerProgressProjectedToPaneRows);
    }

    void TerminalPage::_ActivatePaneFromTabStrip(const TerminalApp::TabStripPaneEventArgs& args)
    {
        if (!args || _changingTabLayout)
        {
            return;
        }

        const auto projectedTab = _GetTabByTabViewItem(args.Tab());
        const auto tab = projectedTab ? _GetTabImpl(projectedTab) : nullptr;
        const auto pane = tab && tab->GetRootPane() ? tab->GetRootPane()->FindPaneByContentId(args.ContentId()) : nullptr;
        if (!tab || !pane || !pane->Id())
        {
            return;
        }

        const auto active = tab->GetActivePane();
        if (tab->IsZoomed() && (!active || active->ContentId() != pane->ContentId()))
        {
            tab->ExitZoom();
        }
        if (winrt::get_abi(_selectedTabItem()) != winrt::get_abi(args.Tab()))
        {
            tab->PreparePaneFocus(pane->Id().value());
            _selectedTabItem(args.Tab());
        }
        tab->FocusPane(pane->Id().value());
        if (const auto content = pane->GetContent())
        {
            content.Focus(WUX::FocusState::Programmatic);
        }
    }

    uint32_t TerminalPage::NumberOfTabs() const
    {
        return _tabs.Size();
    }

    // Method Description:
    // - Called when it is determined that an existing tab or pane should be
    //   attached to our window. content represents a blob of JSON describing
    //   some startup actions for rebuilding the specified panes. They will
    //   include `__content` properties with the GUID of the existing
    //   ControlInteractivity's we should use, rather than starting new ones.
    // - _MakePane is already enlightened to use the ContentId property to
    //   reattach instead of create new content, so this method simply needs to
    //   parse the JSON and pump it into our action handler. Almost the same as
    //   doing something like `wt -w 0 nt`.
    bool TerminalPage::AttachContent(IVector<Settings::Model::ActionAndArgs> args, uint32_t tabIndex, uint64_t transferId)
    {
        if (transferId)
        {
            try
            {
                _CheckpointContentTransfer(ContentTransferStage::BeforeClaim);
                const auto committed = ContentTransfer::Receive(transferId, *this, tabIndex);
                _agentPaneLog("content transfer " + std::string{ committed ? "committed" : "rejected" } + " id=" + std::to_string(transferId));
                return committed;
            }
            CATCH_LOG()
            ContentTransfer::Expire(transferId);
            _agentPaneLog("content transfer rejected after receiver exception id=" + std::to_string(transferId));
            return false;
        }
        if (args == nullptr ||
            args.Size() == 0)
        {
            return false;
        }

        const auto& firstAction = args.GetAt(0);
        const bool firstIsSplitPane{ firstAction.Action() == ShortcutAction::SplitPane };

        // `splitPane` allows the user to specify which tab to split. In that
        // case, split specifically the requested pane.
        //
        // If there's not enough tabs, then just turn this pane into a new tab.
        //
        // If the first action is `newTab`, the index is always going to be 0,
        // so don't do anything in that case.
        if (firstIsSplitPane && tabIndex < _tabs.Size())
        {
            _SelectTab(tabIndex);
        }

        for (const auto& action : args)
        {
            if (!_actionDispatch->DoAction(action))
            {
                return false;
            }
        }

        // After handling all the actions, then re-check the tabIndex. We might
        // have been called as a part of a tab drag/drop. In that case, the
        // tabIndex is actually relevant, and we need to move the tab we just
        // made into position.
        if (!firstIsSplitPane && tabIndex != -1)
        {
            // Move the currently active tab to the requested index Use the
            // currently focused tab index, because we don't know if the new tab
            // opened at the end of the list, or adjacent to the previously
            // active tab. This is affected by the user's "newTabPosition"
            // setting.
            if (const auto focusedTabIndex = _GetFocusedTabIndex())
            {
                const auto source = *focusedTabIndex;
                _TryMoveTab(source, tabIndex);
            }
            // else: This shouldn't really be possible, because the tab we _just_ opened should be active.
        }
        return true;
    }

    void TerminalPage::_CheckpointContentTransfer(ContentTransferStage stage, uint64_t contentId)
    {
        if (const auto hook = _contentTransferTestHook)
        {
            hook(stage, contentId, _receivingContentTransfer ? _receivingContentTransfer->actionIndex : 0);
        }
    }

    bool TerminalPage::_AttachTransferredContent(TerminalPage& source,
                                                 const winrt::com_ptr<Tab>& sourceTab,
                                                 const std::shared_ptr<Pane>& sourcePane,
                                                 IVector<ActionAndArgs> actions,
                                                 uint32_t tabIndex)
    {
        THROW_HR_IF(RPC_E_WRONG_THREAD, !Dispatcher().HasThreadAccess() || !source.Dispatcher().HasThreadAccess());
        THROW_HR_IF(E_ILLEGAL_METHOD_CALL, _receivingContentTransfer || !actions || actions.Size() == 0);
        const auto keepAlive = get_strong();
        const auto previouslyFocused = _GetFocusedTab();
        const auto sourceSnapshot = ActionAndArgs::Serialize(actions);
        const auto movingSettings = actions.GetAt(0).Action() == ShortcutAction::OpenSettings;
        if (movingSettings && _settingsTab)
        {
            if (!_SelectTab(*_GetTabIndex(_settingsTab)))
            {
                return false;
            }
            source._RemoveTab(*sourceTab, /*movingAway*/ true);
            return true;
        }
        const auto firstSplit = actions.GetAt(0).Args().try_as<SplitPaneArgs>();
        const auto targetTab = firstSplit && tabIndex < _tabs.Size() ? _GetTabImpl(_tabs.GetAt(tabIndex)) : nullptr;
        auto layoutActionCount = actions.Size();
        if (!firstSplit)
        {
            // Keep navigation used by splits in place, but restore the tab's
            // final focus and zoom only after its hidden panes are restored.
            if (layoutActionCount > 1 && actions.GetAt(layoutActionCount - 1).Action() == ShortcutAction::TogglePaneZoom)
            {
                --layoutActionCount;
            }
            if (layoutActionCount > 1 && actions.GetAt(layoutActionCount - 1).Action() == ShortcutAction::FocusPane)
            {
                --layoutActionCount;
            }
        }
        if (firstSplit)
        {
            actions.SetAt(0, ActionAndArgs{ ShortcutAction::NewTab, NewTabArgs{ firstSplit.ContentArgs() } });
        }
        THROW_HR_IF(E_INVALIDARG, !movingSettings && actions.GetAt(0).Action() != ShortcutAction::NewTab);
        const auto firstArgs = movingSettings ? NewTerminalArgs{ nullptr } :
                                               actions.GetAt(0).Args().as<NewTabArgs>().ContentArgs().as<NewTerminalArgs>();
        ReceivingContentTransfer transfer;
        transfer.sourceTab = sourceTab;
        transfer.restoringKeptTab = _manager.KeptGroupOwner(winrt::guid{ sourceTab->StableId() }) == source;
        const auto sourceStillOwned = [&]() {
            return source._GetTabIndex(*sourceTab).has_value() ||
                   (transfer.restoringKeptTab && _manager.KeptGroupOwner(winrt::guid{ sourceTab->StableId() }) == source);
        };
        transfer.firstContentId = firstArgs ? firstArgs.ContentId() : 0;
        std::vector<TermControl> sourceControls;
        std::vector<winrt::guid> sourcePaneIds;
        sourcePane->WalkTree([&](const auto& pane) {
            if (const auto control = pane->GetTerminalControl())
            {
                sourceControls.push_back(control);
                sourcePaneIds.push_back(pane->GetSessionId());
                if (const auto sessionId = source._FindSessionIdForControl(control); !sessionId.empty())
                {
                    transfer.sessionIds.emplace(sessionId);
                }
                if (const auto agent = pane->GetContent().template try_as<winrt::TerminalApp::AgentPaneContent>())
                {
                    THROW_HR_IF(E_ILLEGAL_METHOD_CALL, !winrt::get_self<implementation::AgentPaneContent>(agent)->HasLifetime());
                    transfer.sourceAgents.emplace(control.ContentId(), agent);
                }
            }
        });
        THROW_HR_IF(E_INVALIDARG, sourceControls.empty() && !movingSettings);
        if (targetTab)
        {
            THROW_HR_IF(E_ILLEGAL_METHOD_CALL, *targetTab == _settingsTab ||
                                                (!transfer.sourceAgents.empty() && targetTab->FindAgentPane()));
        }

        _receivingContentTransfer = &transfer;
        auto clearTransfer = wil::scope_exit([&]() noexcept {
            _receivingContentTransfer = nullptr;
            if (_pendingTabLayout)
            {
                try
                {
                    Dispatcher().RunAsync(CoreDispatcherPriority::Low, [weakThis{ get_weak() }]() {
                        if (const auto page = weakThis.get())
                        {
                            page->_ApplyPendingTabLayout();
                        }
                    });
                }
                CATCH_LOG();
            }
        });
        size_t suspended = 0;
        winrt::com_ptr<Tab> destinationTab;
        std::shared_ptr<Pane> incomingRoot;
        std::vector<Json::Value> routingEvents;
        const auto targetActive = targetTab ? targetTab->GetActivePane() : nullptr;
        const auto targetActiveId = targetActive ? targetActive->Id() : std::nullopt;
        const auto targetZoomedPane = targetTab ? targetTab->GetZoomedPane() : nullptr;
        try
        {
            for (const auto& control : sourceControls)
            {
                ++suspended;
                control.SuspendContentTransfer();
            }
            const auto dispatchAction = [&](uint32_t i) {
                // Never let a rejected first action redirect subsequent splits
                // or tab metadata into whichever unrelated tab has focus.
                THROW_HR_IF(E_ABORT, i && (!destinationTab || _GetFocusedTab() != *destinationTab));
                transfer.actionIndex = i;
                THROW_HR_IF(E_ABORT, !_actionDispatch->DoAction(actions.GetAt(i)));
                if (!i)
                {
                    THROW_HR_IF(E_ABORT, transfer.tabs.size() != 1);
                    destinationTab = transfer.tabs.front();
                    THROW_HR_IF(E_ABORT, _GetFocusedTab() != *destinationTab);
                }
                if (_restoringStartupKeptGroups)
                {
                    // Give each newly attached control real layout before the
                    // next split, without suspending the ownership transaction.
                    _tabContent.UpdateLayout();
                }
            };
            for (uint32_t i = 0; i < layoutActionCount; ++i)
            {
                dispatchAction(i);
            }
            THROW_HR_IF(E_ABORT, transfer.controls.size() != sourceControls.size() || transfer.agents.size() != transfer.sourceAgents.size() || !sourceStillOwned());
            // Hiding reparents the shell sibling, so it must precede zooming.
            // Nested splits must still finish before the agent leaf is hidden.
            for (const auto& [oldAgent, newAgent] : transfer.agents)
            {
                const auto impl = winrt::get_self<implementation::AgentPaneContent>(newAgent);
                impl->AwaitingTransferredTabContent(false);
                if (impl->TakeHiddenAfterTransfer())
                {
                    destinationTab->StashAgentPane();
                    THROW_HR_IF(E_ABORT, !destinationTab->FindAgentPane()->IsHidden());
                }
            }
            if (transfer.restoringKeptTab)
            {
                destinationTab->RestoreKeptTabState(*sourceTab);
            }
            for (uint32_t i = layoutActionCount; i < actions.Size(); ++i)
            {
                dispatchAction(i);
            }
            if (targetTab)
            {
                incomingRoot = destinationTab->TakeRootForTransfer();
                _RemoveTab(*destinationTab, /*movingAway*/ true);
                _SelectTab(*_GetTabIndex(*targetTab));
                THROW_HR_IF(E_ABORT, !_SplitPane(targetTab, firstSplit.SplitDirection(), firstSplit.SplitSize(), incomingRoot));
                destinationTab = targetTab;
            }
            else
            {
                if (!firstSplit && sourceTab->IsPinned())
                {
                    _SetTabPinned(destinationTab, true);
                }
                if (tabIndex != -1)
                {
                    _TryMoveTab(*_GetTabIndex(*destinationTab), tabIndex);
                }
            }
            for (const auto& control : sourceControls)
            {
                THROW_HR_IF(E_ABORT, control.TransferState() != Microsoft::Terminal::Control::ContentTransferState::Suspended);
            }
            for (const auto& control : transfer.controls)
            {
                THROW_HR_IF(E_ABORT, control.TransferState() != Microsoft::Terminal::Control::ContentTransferState::Prepared);
            }
            THROW_HR_IF(E_ABORT, !sourceStillOwned() || !_GetTabIndex(*destinationTab));
            auto currentSource = firstSplit ? _buildPaneTransferActions(sourcePane) :
                                              sourceTab->BuildStartupActions(BuildStartupKind::Content);
            THROW_HR_IF(E_ABORT, ActionAndArgs::Serialize(winrt::single_threaded_vector<ActionAndArgs>(std::move(currentSource))) != sourceSnapshot);
            for (size_t i = 0; i < transfer.agents.size(); ++i)
            {
                Json::Value params;
                params["old_tab_id"] = winrt::to_string(sourceTab->StableId());
                params["new_tab_id"] = winrt::to_string(destinationTab->StableId());
                params["window_id"] = std::to_string(_WindowProperties.WindowId());
                routingEvents.emplace_back(std::move(params));
            }
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
            // Every receiver control is borrowed until commit, including a
            // control whose pane or tab construction failed partway through.
            for (const auto& control : transfer.controls)
            {
                try
                {
                    control.Detach();
                    control.Close();
                }
                CATCH_LOG()
            }
            if (incomingRoot && targetTab)
            {
                try
                {
                    targetTab->DetachPane(incomingRoot);
                    if (targetActiveId)
                    {
                        targetTab->FocusPane(*targetActiveId);
                    }
                    if (targetZoomedPane && targetTab->GetZoomedPane() != targetZoomedPane)
                    {
                        // Navigation can zoom an agent even though EnterZoom
                        // deliberately rejects a direct user zoom on it.
                        targetTab->UpdateZoom(targetZoomedPane);
                    }
                }
                CATCH_LOG()
            }
            for (const auto& tab : transfer.tabs)
            {
                try
                {
                    _RemoveTab(*tab, /*movingAway*/ true);
                }
                CATCH_LOG()
            }
            for (size_t i = 0; i < suspended; ++i)
            {
                try
                {
                    if (sourceControls[i].ResumeContentTransfer())
                    {
                        sourceControls[i].WindowVisibilityChanged(!transfer.restoringKeptTab && source._visible);
                    }
                }
                CATCH_LOG()
            }
            if (const auto index = _GetTabIndex(previouslyFocused))
            {
                _SelectTab(*index);
            }
            try
            {
                if (sourceTab->IsFocused())
                {
                    source._ReadFocusedPaneAgentActivity(*sourceTab);
                }
                source._RefreshTabUnreadActivity(*sourceTab);
            }
            CATCH_LOG()
            _agentPaneLog("content transfer rolled back source_tab=" + winrt::to_string(sourceTab->StableId()) +
                          " action_index=" + std::to_string(transfer.actionIndex));
            return false;
        }

        // No action dispatch or suspension occurs across this ownership handoff.
        for (const auto& [oldAgent, newAgent] : transfer.agents)
        {
            const auto oldImpl = winrt::get_self<implementation::AgentPaneContent>(oldAgent);
            const auto newImpl = winrt::get_self<implementation::AgentPaneContent>(newAgent);
            newImpl->AdoptLifetime(oldImpl->TakeLifetime());
        }
        for (const auto& control : transfer.controls)
        {
            control.CommitContentTransfer();
        }
        for (const auto& control : sourceControls)
        {
            control.CommitContentDetach();
        }
        if (!firstSplit)
        {
            destinationTab->CopyKeepRunningState(*sourceTab);
            if (sourceTab->AgentPrewarmSuppressed())
            {
                destinationTab->SuppressAgentPrewarm();
            }
            else
            {
                destinationTab->AllowAgentPrewarm();
            }
        }
        if (&source != this)
        {
            const auto moveBindings = [&](auto& sourceBindings, auto& destinationBindings) {
                for (const auto& paneId : sourcePaneIds)
                {
                    if (const auto binding = sourceBindings.find(paneId); binding != sourceBindings.end())
                    {
                        destinationBindings.insert_or_assign(paneId, binding->second);
                        sourceBindings.erase(binding);
                    }
                }
            };
            moveBindings(source._paneAgentSessions, _paneAgentSessions);
            moveBindings(source._interactiveResumeSessions, _interactiveResumeSessions);
            moveBindings(source._pendingRestoredSessionBindings, _pendingRestoredSessionBindings);
            moveBindings(source._activeCliAgentPanes, _activeCliAgentPanes);
            for (const auto& paneId : sourcePaneIds)
            {
                if (source._explicitNativeAgentSessions.erase(paneId))
                {
                    _explicitNativeAgentSessions.insert(paneId);
                }
            }
            moveBindings(source._richTabEndedSessionByPaneId, _richTabEndedSessionByPaneId);
        }
        try
        {
            if (sourceTab->GetRootPane() == sourcePane)
            {
                source._RemoveTab(*sourceTab, /*movingAway*/ true);
            }
            else
            {
                const auto detached = sourceTab->DetachPane(sourcePane);
                THROW_HR_IF(E_UNEXPECTED, !detached);
                detached->Shutdown();
            }
        }
        CATCH_LOG()
        for (const auto& sessionId : transfer.sessionIds)
        {
            _panesWithEmittedTerminalEndState.erase(sessionId);
        }
        for (const auto& [oldAgent, newAgent] : transfer.agents)
        {
            const auto impl = winrt::get_self<implementation::AgentPaneContent>(newAgent);
            impl->SetTransferSourceTabId(sourceTab->StableId());
            destinationTab->SetAgentOverride(sourceTab->AgentIdOverride(),
                                             sourceTab->AgentModelOverride(),
                                             sourceTab->AgentCustomCommandOverride(),
                                             sourceTab->AgentSourceOverride(),
                                             sourceTab->AgentWslDistroOverride(),
                                             sourceTab->GetAgentOverrideOrigin());
            destinationTab->AgentPanePositionOverride(sourceTab->AgentPanePositionOverride());
            if (const auto profile = sourceTab->AgentSourceProfileGuid())
            {
                destinationTab->AgentSourceProfileGuid(*profile);
            }
            impl->TakePendingRenameFromTabId();
        }
        clearTransfer.reset();
        // Ownership is committed. Notification errors must not report a
        // rollback; the source alias remains available for helper rekey retry.
        for (const auto& params : routingEvents)
        {
            try
            {
                _RaiseProtocolEvent("tab_renamed", params);
            }
            CATCH_LOG()
        }
        transfer.publication->store(true, std::memory_order_release);
        // Replay the content-owned binding only after attachment commits, just
        // as kept-group restoration does. Its pane identity resolves locally;
        // the cached source window does not determine the destination owner.
        for (const auto& control : transfer.controls)
        {
            try
            {
                const auto binding = _manager.AgentSessionEvent(control.ContentId());
                if (!binding.empty())
                {
                    OnPaneAgentSessionChanged(binding);
                }
            }
            CATCH_LOG()
        }
        for (const auto& paneId : sourcePaneIds)
        {
            try
            {
                winrt::get_self<implementation::ContentManager>(_manager)->NotifyPaneWindowChanged(paneId, _WindowProperties.WindowId());
            }
            CATCH_LOG()
        }
        try
        {
            _NotifyAgentTabChanged(destinationTab->StableId());
        }
        CATCH_LOG()
        for (auto& initializeDeferred : transfer.afterCommit)
        {
            try
            {
                const auto dispatcher = winrt::Windows::System::DispatcherQueue::GetForCurrentThread();
                if (!dispatcher || !dispatcher.TryEnqueue(winrt::Windows::System::DispatcherQueuePriority::Low, std::move(initializeDeferred)))
                {
                    _agentPaneLog("committed transfer could not queue destination initialization");
                }
            }
            CATCH_LOG()
        }
        try
        {
            // Focus events during preparation cannot mark borrowed content read.
            if (destinationTab->IsFocused())
            {
                _ReadFocusedPaneAgentActivity(*destinationTab);
            }
            _RefreshTabUnreadActivity(*destinationTab);
        }
        CATCH_LOG()
        return true;
    }

    // Method Description:
    // - Split the focused pane of the given tab, either horizontally or vertically, and place the
    //   given pane accordingly
    // Arguments:
    // - tab: The tab that is going to be split.
    // - newPane: the pane to add to our tree of panes
    // - splitDirection: one value from the TerminalApp::SplitDirection enum, indicating how the
    //   new pane should be split from its parent.
    // - splitSize: the size of the split
    bool TerminalPage::_SplitPane(const winrt::com_ptr<Tab>& tab,
                                  const SplitDirection splitDirection,
                                  const float splitSize,
                                  std::shared_ptr<Pane> newPane,
                                  bool focusNewPane)
    {
        if (!newPane)
        {
            return false;
        }
        auto closeUnattached = wil::scope_exit([&]() noexcept {
            if (newPane)
            {
                _agentPaneLog("pane attach did not complete; discarding the uninstalled pane");
                try
                {
                    newPane->Shutdown();
                }
                CATCH_LOG()
            }
        });
        auto activeTab = tab;
        // Clever hack for a crash in startup, with multiple sub-commands. Say
        // you have the following commandline:
        //
        //   wtd nt -p "elevated cmd" ; sp -p "elevated cmd" ; sp -p "Command Prompt"
        //
        // Where "elevated cmd" is an elevated profile.
        //
        // In that scenario, we won't dump off the commandline immediately to an
        // elevated window, because it's got the final unelevated split in it.
        // However, when we get to that command, there won't be a tab yet. So
        // we'd crash right about here.
        //
        // Instead, let's just promote this first split to be a tab instead.
        // Crash avoided, and we don't need to worry about inserting a new-tab
        // command in at the start.
        if (!tab)
        {
            if (_tabs.Size() == 0)
            {
                _CreateNewTabFromPane(newPane);
                closeUnattached.release();
                return true;
            }
            else
            {
                activeTab = _GetFocusedTabImpl();
            }
        }

        // For now, prevent splitting the _settingsTab. We can always revisit this later.
        if (*activeTab == _settingsTab)
        {
            return false;
        }

        std::optional<uint32_t> previousFocus;
        auto restoreFocus = wil::scope_exit([&]() {
            if (previousFocus)
            {
                activeTab->FocusPane(*previousFocus);
            }
        });
        // Agent panels stay intact: a user split targets their source terminal.
        // Content transfers still use the existing fixed-panel completion path.
        if (const auto activePane = activeTab->GetActivePane())
        {
            if (activePane->ContainsAgentPane())
            {
                const auto content = activePane->GetContent().try_as<winrt::TerminalApp::AgentPaneContent>();
                const bool completingTransfer = content &&
                                                winrt::get_self<implementation::AgentPaneContent>(content)->AwaitingTransferredTabContent();
                if (!newPane || newPane->IsAgentPane())
                {
                    return false;
                }
                if (!completingTransfer)
                {
                    const auto source = _SourceTerminalPaneForTab(activeTab, true);
                    if (!source || !source->Id())
                    {
                        return false;
                    }
                    previousFocus = activePane->Id();
                    activeTab->FocusPane(*source->Id());
                }
            }
        }

        const auto contentWidth = static_cast<float>(_tabContent.ActualWidth());
        const auto contentHeight = static_cast<float>(_tabContent.ActualHeight());
        // A tab created moments ago in the same synchronous batch (a persisted
        // layout restore, a multi-pane tab dropped in from another window) has
        // not been measured yet. Falling back to the window's own size keeps the
        // split from being silently dropped for want of a layout pass.
        const winrt::Windows::Foundation::Size availableSpace{
            contentWidth > 0 ? contentWidth : static_cast<float>(ActualWidth()),
            contentHeight > 0 ? contentHeight : static_cast<float>(ActualHeight())
        };

        const auto realSplitType = activeTab->PreCalculateCanSplit(splitDirection, splitSize, availableSpace);
        if (!realSplitType)
        {
            _agentPaneLog(fmt::format("pane split rejected: available_width={} available_height={} split_size={} restoring_kept_tab={}",
                                      availableSpace.Width,
                                      availableSpace.Height,
                                      splitSize,
                                      _receivingContentTransfer && _receivingContentTransfer->restoringKeptTab));
            return false;
        }

        if (activeTab->IsZoomed())
        {
            if (activeTab == _GetFocusedTabImpl())
            {
                _tabContent.Children().Clear();
            }
            activeTab->ExitZoom();
        }
        if (_receivingContentTransfer)
        {
            const auto control = newPane->GetTerminalControl();
            _CheckpointContentTransfer(ContentTransferStage::BeforeSplitInsertion, control ? control.ContentId() : 0);
        }
        auto [original, newGuy] = activeTab->SplitPane(*realSplitType, splitSize, newPane);
        if (focusNewPane)
        {
            restoreFocus.release();
        }
        else if (previousFocus && original->Id())
        {
            // Splitting replaces the source leaf and selects the new pane.
            // Restore the original source before refocusing its assistant.
            activeTab->PreparePaneFocus(*original->Id());
        }
        closeUnattached.release();
        _NotifyRestoredSessionBindings(activeTab);
        if (const auto content = activeTab->FindAgentPaneContent())
        {
            activeTab->AllowAgentPrewarm();
            const auto impl = winrt::get_self<implementation::AgentPaneContent>(content);
            if (!_receivingContentTransfer)
            {
                impl->AwaitingTransferredTabContent(false);
                if (impl->TakeHiddenAfterTransfer())
                {
                    activeTab->StashAgentPane();
                    return true;
                }
            }
        }

        // After GH#6586, the control will no longer focus itself
        // automatically when it's finished being laid out. Manually focus
        // the control here instead.
        if (focusNewPane && _startupState == StartupState::Initialized)
        {
            if (const auto& content{ newGuy->GetContent() })
            {
                content.Focus(FocusState::Programmatic);
            }
        }
        return true;
    }

    // Method Description:
    // - Switches the split orientation of the currently focused pane.
    // Arguments:
    // - <none>
    // Return Value:
    // - <none>
    void TerminalPage::_ToggleSplitOrientation()
    {
        if (const auto tabImpl{ _GetFocusedTabImpl() })
        {
            _UnZoomIfNeeded();
            tabImpl->ToggleSplitOrientation();
        }
    }

    // Method Description:
    // - Attempt to move a separator between panes, as to resize each child on
    //   either size of the separator. See Pane::ResizePane for details.
    // - Moves a separator on the currently focused tab.
    // Arguments:
    // - direction: The direction to move the separator in.
    // Return Value:
    // - whether a pane was resized
    bool TerminalPage::_ResizePane(const ResizeDirection& direction)
    {
        if (const auto tabImpl{ _GetFocusedTabImpl() })
        {
            _UnZoomIfNeeded();
            return tabImpl->ResizePane(direction);
        }
        return false;
    }

    // Method Description:
    // - Move the viewport of the terminal of the currently focused tab up or
    //      down a page. The page length will be dependent on the terminal view height.
    // Arguments:
    // - scrollDirection: ScrollUp will move the viewport up, ScrollDown will move the viewport down
    void TerminalPage::_ScrollPage(ScrollDirection scrollDirection)
    {
        // Do nothing if for some reason, there's no terminal tab in focus. We don't want to crash.
        if (const auto tabImpl{ _GetFocusedTabImpl() })
        {
            if (const auto& control{ _GetActiveControl() })
            {
                const auto termHeight = control.ViewHeight();
                auto scrollDelta = _ComputeScrollDelta(scrollDirection, termHeight);
                tabImpl->Scroll(scrollDelta);
            }
        }
    }

    void TerminalPage::_ScrollToBufferEdge(ScrollDirection scrollDirection)
    {
        if (const auto tabImpl{ _GetFocusedTabImpl() })
        {
            auto scrollDelta = _ComputeScrollDelta(scrollDirection, INT_MAX);
            tabImpl->Scroll(scrollDelta);
        }
    }

    // Method Description:
    // - Gets the title of the currently focused terminal control. If there
    //   isn't a control selected for any reason, returns "Terminal"
    // Arguments:
    // - <none>
    // Return Value:
    // - the title of the focused control if there is one, else "Terminal"
    hstring TerminalPage::Title()
    {
        if (_settings.GlobalSettings().ShowTitleInTitlebar())
        {
            if (const auto tab{ _GetFocusedTab() })
            {
                return tab.Title();
            }
        }
        return { L"Terminal" };
    }

    // Method Description:
    // - Handles the special case of providing a text override for the UI shortcut due to VK_OEM issue.
    //      Looks at the flags from the KeyChord modifiers and provides a concatenated string value of all
    //      in the same order that XAML would put them as well.
    // Return Value:
    // - a string representation of the key modifiers for the shortcut
    //NOTE: This needs to be localized with https://github.com/microsoft/terminal/issues/794 if XAML framework issue not resolved before then
    static std::wstring _FormatOverrideShortcutText(VirtualKeyModifiers modifiers)
    {
        std::wstring buffer{ L"" };

        if (WI_IsFlagSet(modifiers, VirtualKeyModifiers::Control))
        {
            buffer += L"Ctrl+";
        }

        if (WI_IsFlagSet(modifiers, VirtualKeyModifiers::Shift))
        {
            buffer += L"Shift+";
        }

        if (WI_IsFlagSet(modifiers, VirtualKeyModifiers::Menu))
        {
            buffer += L"Alt+";
        }

        if (WI_IsFlagSet(modifiers, VirtualKeyModifiers::Windows))
        {
            buffer += L"Win+";
        }

        return buffer;
    }

    // Method Description:
    // - Takes a MenuFlyoutItem and a corresponding KeyChord value and creates the accelerator for UI display.
    //   Takes into account a special case for an error condition for a comma
    // Arguments:
    // - MenuFlyoutItem that will be displayed, and a KeyChord to map an accelerator
    void TerminalPage::_SetAcceleratorForMenuItem(WUX::Controls::MenuFlyoutItem& menuItem,
                                                  const KeyChord& keyChord)
    {
#ifdef DEP_MICROSOFT_UI_XAML_708_FIXED
        // work around https://github.com/microsoft/microsoft-ui-xaml/issues/708 in case of VK_OEM_COMMA
        if (keyChord.Vkey() != VK_OEM_COMMA)
        {
            // use the XAML shortcut to give us the automatic capabilities
            auto menuShortcut = Windows::UI::Xaml::Input::KeyboardAccelerator{};

            // TODO: Modify this when https://github.com/microsoft/terminal/issues/877 is resolved
            menuShortcut.Key(static_cast<Windows::System::VirtualKey>(keyChord.Vkey()));

            // add the modifiers to the shortcut
            menuShortcut.Modifiers(keyChord.Modifiers());

            // add to the menu
            menuItem.KeyboardAccelerators().Append(menuShortcut);
        }
        else // we've got a comma, so need to just use the alternate method
#endif
        {
            // extract the modifier and key to a nice format
            auto overrideString = _FormatOverrideShortcutText(keyChord.Modifiers());
            auto mappedCh = MapVirtualKeyW(keyChord.Vkey(), MAPVK_VK_TO_CHAR);
            if (mappedCh != 0)
            {
                menuItem.KeyboardAcceleratorTextOverride(overrideString + gsl::narrow_cast<wchar_t>(mappedCh));
            }
        }
    }

    // Method Description:
    // - Calculates the appropriate size to snap to in the given direction, for
    //   the given dimension. If the global setting `snapToGridOnResize` is set
    //   to `false`, this will just immediately return the provided dimension,
    //   effectively disabling snapping.
    // - See Pane::CalcSnappedDimension
    float TerminalPage::CalcSnappedDimension(const bool widthOrHeight, const float dimension) const
    {
        if (_IsFreRequired())
        {
            return static_cast<float>(ClampFreMinimumWindowDimension(widthOrHeight, dimension));
        }

        if (_settings && _settings.GlobalSettings().SnapToGridOnResize())
        {
            if (const auto tabImpl{ _GetFocusedTabImpl() })
            {
                return tabImpl->CalcSnappedDimension(widthOrHeight, dimension);
            }
        }
        return dimension;
    }

    // Function Description:
    // - This function is called when the `TermControl` requests that we send
    //   it the clipboard's content.
    // - Retrieves the data from the Windows Clipboard and converts it to text.
    // - Shows warnings if the clipboard is too big or contains multiple lines
    //   of text.
    // - Sends the text back to the TermControl through the event's
    //   `HandleClipboardData` member function.
    // - Does some of this in a background thread, as to not hang/crash the UI thread.
    // Arguments:
    // - eventArgs: the PasteFromClipboard event sent from the TermControl
    safe_void_coroutine TerminalPage::_PasteFromClipboardHandler(const IInspectable sender, const PasteFromClipboardEventArgs eventArgs)
    try
    {
        // The old Win32 clipboard API as used below is somewhere in the order of 300-1000x faster than
        // the WinRT one on average, depending on CPU load. Don't use the WinRT clipboard API if you can.
        const auto weakThis = get_weak();
        const auto dispatcher = Dispatcher();
        const auto globalSettings = _settings.GlobalSettings();
        const auto bracketedPaste = eventArgs.BracketedPasteEnabled();
        const auto sourceId = sender.try_as<ControlInteractivity>().Id();
        winrt::hstring agentPasteTabId;
        std::string agentPastePaneId;
        const auto agentPasteWindowId = std::to_string(_WindowProperties.WindowId());
        bool pasteTargetsAgentPane = false;

        if (const auto tab{ _GetFocusedTabImpl() })
        {
            if (const auto root{ tab->GetRootPane() })
            {
                const auto sourcePane = root->WalkTree([&](const std::shared_ptr<Pane>& pane) -> std::shared_ptr<Pane> {
                    if (const auto control{ pane->GetTerminalControl() })
                    {
                        if (control.ContentId() == sourceId)
                        {
                            return pane;
                        }
                    }
                    return nullptr;
                });
                if (sourcePane)
                {
                    pasteTargetsAgentPane = sourcePane->IsAgentPane();
                    if (pasteTargetsAgentPane)
                    {
                        agentPasteTabId = tab->StableId();
                        agentPastePaneId = winrt::to_string(::Microsoft::Console::Utils::GuidToString(sourcePane->GetSessionId()));
                    }
                }
            }
        }

        if (pasteTargetsAgentPane)
        {
            Json::Value params{ Json::objectValue };
            params["window_id"] = agentPasteWindowId;
            params["tab_id"] = winrt::to_string(agentPasteTabId);
            params["pane_id"] = agentPastePaneId;
            _agentPaneLog("agent pane text paste: forwarding structured paste request");
            _RaiseProtocolEvent("agent_paste_text", params);
            co_return;
        }

        // GetClipboardData might block for up to 30s for delay-rendered contents.
        co_await winrt::resume_background();

        winrt::hstring text;
        if (const auto clipboard = clipboard::open(nullptr))
        {
            text = clipboard::read();
        }

        if (!bracketedPaste && globalSettings.TrimPaste())
        {
            text = winrt::hstring{ Utils::TrimPaste(text) };
        }

        // LOAD BEARING: Send an empty bracketed paste even if the clipboard was empty.
        // Bracketed Paste provides an application a way to know whether the
        // user pasted, even if there was no applicable content on it. This
        // behavior is observed in GNOME Terminal, among others.
        if (!bracketedPaste && text.empty())
        {
            co_return;
        }

        bool warnMultiLine = false;
        switch (globalSettings.WarnAboutMultiLinePaste())
        {
        case WarnAboutMultiLinePaste::Automatic:
            // NOTE that this is unsafe, because a shell that doesn't support bracketed paste
            // will allow an attacker to enable the mode, not realize that, and then accept
            // the paste as if it was a series of legitimate commands. See GH#13014.
            warnMultiLine = !bracketedPaste;
            break;
        case WarnAboutMultiLinePaste::Always:
            warnMultiLine = true;
            break;
        default:
            warnMultiLine = false;
            break;
        }

        if (warnMultiLine)
        {
            const std::wstring_view view{ text };
            warnMultiLine = view.find_first_of(L"\r\n") != std::wstring_view::npos;
        }

        constexpr std::size_t minimumSizeForWarning = 1024 * 5; // 5 KiB
        const auto warnLargeText = text.size() > minimumSizeForWarning && globalSettings.WarnAboutLargePaste();

        if (warnMultiLine || warnLargeText)
        {
            co_await wil::resume_foreground(dispatcher);

            if (const auto strongThis = weakThis.get())
            {
                // We have to initialize the dialog here to be able to change the text of the text block within it
                std::ignore = FindName(L"MultiLinePasteDialog");

                // WinUI absolutely cannot deal with large amounts of text (at least O(n), possibly O(n^2),
                // so we limit the string length here and add an ellipsis if necessary.
                auto clipboardText = text;
                if (clipboardText.size() > 1024)
                {
                    const std::wstring_view view{ text };
                    // Make sure we don't cut in the middle of a surrogate pair
                    const auto len = til::utf16_iterate_prev(view, 512);
                    clipboardText = til::hstring_format(FMT_COMPILE(L"{}\n…"), view.substr(0, len));
                }

                ClipboardText().Text(std::move(clipboardText));

                // The vertical offset on the scrollbar does not reset automatically, so reset it manually
                ClipboardContentScrollViewer().ScrollToVerticalOffset(0);

                auto warningResult = ContentDialogResult::Primary;
                if (warnMultiLine)
                {
                    warningResult = co_await _ShowMultiLinePasteWarningDialog();
                }
                else if (warnLargeText)
                {
                    warningResult = co_await _ShowLargePasteWarningDialog();
                }

                // Clear the clipboard text so it doesn't lie around in memory
                ClipboardText().Text({});

                if (warningResult != ContentDialogResult::Primary)
                {
                    // user rejected the paste
                    co_return;
                }
            }

            co_await winrt::resume_background();
        }

        // This will end up calling ConptyConnection::WriteInput which calls WriteFile which may block for
        // an indefinite amount of time. Avoid freezes and deadlocks by running this on a background thread.
        assert(!dispatcher.HasThreadAccess());
        eventArgs.HandleClipboardData(text);

        // GH#18821: If broadcast input is active, paste the same text into all other
        // panes on the tab. We do this here (rather than re-reading the
        // clipboard per-pane) so that only one paste warning is shown.
        co_await wil::resume_foreground(dispatcher);
        if (const auto strongThis = weakThis.get())
        {
            if (const auto& tab{ strongThis->_GetFocusedTabImpl() })
            {
                if (tab->TabStatus().IsInputBroadcastActive())
                {
                    tab->GetRootPane()->WalkTree([&](auto&& pane) {
                        if (const auto control = pane->GetTerminalControl())
                        {
                            if (control.ContentId() != sourceId && !control.ReadOnly())
                            {
                                control.RawWriteString(text);
                            }
                        }
                    });
                }
            }
        }
    }
    CATCH_LOG();

    safe_void_coroutine TerminalPage::_OpenHyperlinkHandler(const IInspectable /*sender*/, const Microsoft::Terminal::Control::OpenHyperlinkEventArgs eventArgs)
    {
        try
        {
            auto uriString{ eventArgs.Uri() };
            auto parsed = winrt::Windows::Foundation::Uri(uriString);
            if (_IsUriSupported(parsed))
            {
                bool shouldLaunch{ _IsUriConsideredSomewhatSafe(parsed) };

                if (!shouldLaunch)
                {
                    if (auto presenter{ _dialogPresenter.get() })
                    {
                        // FindName needs to be called first to actually load the xaml object
                        auto unopenedUriDialog = FindName(L"UriErrorDialog").try_as<WUX::Controls::ContentDialog>();

                        // Insert the reason and the URI
                        unopenedUriDialog.SecondaryButtonText(RS_(L"UnsafeUrlConfirmAllowAction"));
                        CouldNotOpenUriReason().Text(RS_(L"UnsafeUrlConfirmText"));
                        UnopenedUri().Text(uriString);

                        // Show the dialog
                        auto result = co_await presenter.ShowDialog(unopenedUriDialog);
                        shouldLaunch = result == ContentDialogResult::Secondary;
                    }
                }

                if (shouldLaunch)
                {
                    ShellExecuteW(nullptr, L"open", uriString.c_str(), nullptr, nullptr, SW_SHOWNORMAL);
                }
            }
            else
            {
                _ShowCouldNotOpenDialog(RS_(L"UnsupportedSchemeText"), uriString);
            }
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
            _ShowCouldNotOpenDialog(RS_(L"InvalidUriText"), eventArgs.Uri());
        }
    }

    // Method Description:
    // - Opens up a dialog box explaining why we could not open a URI
    // Arguments:
    // - The reason (unsupported scheme, invalid uri, potentially more in the future)
    // - The uri
    void TerminalPage::_ShowCouldNotOpenDialog(winrt::hstring reason, winrt::hstring uri)
    {
        if (auto presenter{ _dialogPresenter.get() })
        {
            // FindName needs to be called first to actually load the xaml object
            auto unopenedUriDialog = FindName(L"UriErrorDialog").try_as<WUX::Controls::ContentDialog>();

            // Insert the reason and the URI
            unopenedUriDialog.SecondaryButtonText({});
            CouldNotOpenUriReason().Text(reason);
            UnopenedUri().Text(uri);

            // Show the dialog
            presenter.ShowDialog(unopenedUriDialog);
        }
    }

    // Method Description:
    // - Determines if the given URI is currently supported
    // Arguments:
    // - The parsed URI
    // Return value:
    // - True if we support it, false otherwise
    bool TerminalPage::_IsUriSupported(const winrt::Windows::Foundation::Uri& parsedUri)
    {
        if (parsedUri.SchemeName() == L"http" || parsedUri.SchemeName() == L"https")
        {
            return true;
        }
        if (parsedUri.SchemeName() == L"file")
        {
            const auto host = parsedUri.Host();
            // If no hostname was provided or if the hostname was "localhost", Host() will return an empty string
            // and we allow it
            if (host == L"")
            {
                return true;
            }

            // GH#10188: WSL paths are okay. We'll let those through.
            if (host == L"wsl$" || host == L"wsl.localhost")
            {
                return true;
            }

            // TODO: by the OSC 8 spec, if a hostname (other than localhost) is provided, we _should_ be
            // comparing that value against what is returned by GetComputerNameExW and making sure they match.
            // However, ShellExecute does not seem to be happy with file URIs of the form
            //          file://{hostname}/path/to/file.ext
            // and so while we could do the hostname matching, we do not know how to actually open the URI
            // if its given in that form. So for now we ignore all hostnames other than localhost
            return false;
        }

        // In this case, the app manually output a URI other than file:// or
        // http(s)://. We'll trust the user knows what they're doing when
        // clicking on those sorts of links.
        // See discussion in GH#7562 for more details.
        return true;
    }

    bool TerminalPage::_IsUriConsideredSomewhatSafe(const winrt::Windows::Foundation::Uri& parsedUri) const
    {
        const auto& schemeName = parsedUri.SchemeName();

        if (schemeName == L"http" || schemeName == L"https")
        {
            return true;
        }
        if (schemeName == L"file")
        {
            static const auto pathext{ wil::TryGetEnvironmentVariableW<std::wstring>(L"PATHEXT") };
            const auto filename = parsedUri.Path();
            for (const auto& e : til::split_iterator{ std::wstring_view{ pathext }, L';' })
            {
                if (til::ends_with_insensitive_ascii(filename, e))
                {
                    return false;
                }
            }

            return true;
        }
        if (const auto& safeSchemes = _settings.GlobalSettings().SafeUriSchemes())
        {
            for (const auto& scheme : safeSchemes)
            {
                if (til::equals_insensitive_ascii(schemeName, scheme))
                {
                    return true;
                }
            }
        }

        return false;
    }

    // Important! Don't take this eventArgs by reference, we need to extend the
    // lifetime of it to the other side of the co_await!
    safe_void_coroutine TerminalPage::_ControlNoticeRaisedHandler(const IInspectable /*sender*/,
                                                                  const Microsoft::Terminal::Control::NoticeEventArgs eventArgs)
    {
        auto weakThis = get_weak();
        co_await wil::resume_foreground(Dispatcher());
        if (auto page = weakThis.get())
        {
            auto message = eventArgs.Message();

            winrt::hstring title;

            switch (eventArgs.Level())
            {
            case NoticeLevel::Debug:
                title = RS_(L"NoticeDebug"); //\xebe8
                break;
            case NoticeLevel::Info:
                title = RS_(L"NoticeInfo"); // \xe946
                break;
            case NoticeLevel::Warning:
                title = RS_(L"NoticeWarning"); //\xe7ba
                break;
            case NoticeLevel::Error:
                title = RS_(L"NoticeError"); //\xe783
                break;
            }

            page->_ShowControlNoticeDialog(title, message);
        }
    }

    void TerminalPage::_ShowControlNoticeDialog(const winrt::hstring& title, const winrt::hstring& message)
    {
        if (auto presenter{ _dialogPresenter.get() })
        {
            // FindName needs to be called first to actually load the xaml object
            auto controlNoticeDialog = FindName(L"ControlNoticeDialog").try_as<WUX::Controls::ContentDialog>();

            ControlNoticeDialog().Title(winrt::box_value(title));

            // Insert the message
            NoticeMessage().Text(message);

            // Show the dialog
            presenter.ShowDialog(controlNoticeDialog);
        }
    }

    // Method Description:
    // - Copy text from the focused terminal to the Windows Clipboard
    // Arguments:
    // - dismissSelection: if not enabled, copying text doesn't dismiss the selection
    // - singleLine: if enabled, copy contents as a single line of text
    // - withControlSequences: if enabled, the copied plain text contains color/style ANSI escape codes from the selection
    // - formats: dictate which formats need to be copied
    // Return Value:
    // - true iff we we able to copy text (if a selection was active)
    bool TerminalPage::_CopyText(const bool dismissSelection, const bool singleLine, const bool withControlSequences, const CopyFormat formats)
    {
        if (const auto& control{ _GetActiveControl() })
        {
            return control.CopySelectionToClipboard(dismissSelection, singleLine, withControlSequences, formats);
        }
        return false;
    }

    // Method Description:
    // - Send an event (which will be caught by AppHost) to set the progress indicator on the taskbar
    // Arguments:
    // - sender (not used)
    // - eventArgs: the arguments specifying how to set the progress indicator
    safe_void_coroutine TerminalPage::_SetTaskbarProgressHandler(const IInspectable /*sender*/, const IInspectable /*eventArgs*/)
    {
        const auto weak = get_weak();
        co_await wil::resume_foreground(Dispatcher());
        if (const auto strong = weak.get())
        {
            SetTaskbarProgress.raise(*this, nullptr);
        }
    }

    // Method Description:
    // - Send an event (which will be caught by AppHost) to change the show window state of the entire hosting window
    // Arguments:
    // - sender (not used)
    // - args: the arguments specifying how to set the display status to ShowWindow for our window handle
    void TerminalPage::_ShowWindowChangedHandler(const IInspectable /*sender*/, const Microsoft::Terminal::Control::ShowWindowArgs args)
    {
        ShowWindowChanged.raise(*this, args);
    }

    Windows::Foundation::IAsyncOperation<IVectorView<MatchResult>> TerminalPage::_FindPackageAsync(hstring query)
    {
        const PackageManager packageManager = WindowsPackageManagerFactory::CreatePackageManager();
        PackageCatalogReference catalogRef{
            packageManager.GetPredefinedPackageCatalog(PredefinedPackageCatalog::OpenWindowsCatalog)
        };
        catalogRef.PackageCatalogBackgroundUpdateInterval(std::chrono::hours(24));

        ConnectResult connectResult{ nullptr };
        for (int retries = 0;;)
        {
            connectResult = catalogRef.Connect();
            if (connectResult.Status() == ConnectResultStatus::Ok)
            {
                break;
            }

            if (++retries == 3)
            {
                co_return nullptr;
            }
        }

        PackageCatalog catalog = connectResult.PackageCatalog();
        PackageMatchFilter filter = WindowsPackageManagerFactory::CreatePackageMatchFilter();
        filter.Value(query);
        filter.Field(PackageMatchField::Command);
        filter.Option(PackageFieldMatchOption::Equals);

        FindPackagesOptions options = WindowsPackageManagerFactory::CreateFindPackagesOptions();
        options.Filters().Append(filter);
        options.ResultLimit(20);

        const auto result = co_await catalog.FindPackagesAsync(options);
        const IVectorView<MatchResult> pkgList = result.Matches();
        co_return pkgList;
    }

    Windows::Foundation::IAsyncAction TerminalPage::_SearchMissingCommandHandler(const IInspectable /*sender*/, const Microsoft::Terminal::Control::SearchMissingCommandEventArgs args)
    {
        if (!Feature_QuickFix::IsEnabled())
        {
            co_return;
        }

        const auto weak = get_weak();
        const auto dispatcher = Dispatcher();

        // All of the code until resume_foreground is static and
        // doesn't touch `this`, so we don't need weak/strong_ref.
        co_await winrt::resume_background();

        // no packages were found, nothing to suggest
        const auto pkgList = co_await _FindPackageAsync(args.MissingCommand());
        if (!pkgList || pkgList.Size() == 0)
        {
            co_return;
        }

        std::vector<hstring> suggestions;
        suggestions.reserve(pkgList.Size());
        for (const auto& pkg : pkgList)
        {
            // --id and --source ensure we don't collide with another package catalog
            suggestions.emplace_back(fmt::format(FMT_COMPILE(L"winget install --id {} -s winget"), pkg.CatalogPackage().Id()));
        }

        co_await wil::resume_foreground(dispatcher);
        const auto strong = weak.get();
        if (!strong)
        {
            co_return;
        }

        auto term = _GetActiveControl();
        if (!term)
        {
            co_return;
        }
        term.UpdateWinGetSuggestions(single_threaded_vector<hstring>(std::move(suggestions)));
        term.RefreshQuickFixMenu();
    }

    void TerminalPage::_WindowSizeChanged(const IInspectable sender, const Microsoft::Terminal::Control::WindowSizeChangedEventArgs args)
    {
        // Raise if:
        // - Not in quake mode
        // - Not in fullscreen
        // - Only one tab exists
        // - Only one pane exists
        // else:
        // - Reset conpty to its original size back
        if (!WindowProperties().IsQuakeWindow() && !Fullscreen() &&
            NumberOfTabs() == 1 && _GetFocusedTabImpl()->GetLeafPaneCount() == 1)
        {
            WindowSizeChanged.raise(*this, args);
        }
        else if (const auto& control{ sender.try_as<TermControl>() })
        {
            const auto& connection = control.Connection();

            if (const auto& conpty{ connection.try_as<TerminalConnection::ConptyConnection>() })
            {
                conpty.ResetSize();
            }
        }
    }

    void TerminalPage::_copyToClipboard(const IInspectable, const WriteToClipboardEventArgs args) const
    {
        if (const auto clipboard = clipboard::open(_hostingHwnd.value_or(nullptr)))
        {
            const auto plain = args.Plain();
            const auto html = args.Html();
            const auto rtf = args.Rtf();

            clipboard::write(
                { plain.data(), plain.size() },
                { reinterpret_cast<const char*>(html.data()), html.size() },
                { reinterpret_cast<const char*>(rtf.data()), rtf.size() });
        }
    }

    // Method Description:
    // - Paste text from the Windows Clipboard to the focused terminal
    void TerminalPage::_PasteText()
    {
        if (const auto& control{ _GetActiveControl() })
        {
            control.PasteTextFromClipboard();
        }
    }

    // Function Description:
    // - Called when the settings button is clicked. ShellExecutes the settings
    //   file, as to open it in the default editor for .json files. Does this in
    //   a background thread, as to not hang/crash the UI thread.
    safe_void_coroutine TerminalPage::_LaunchSettings(const SettingsTarget target)
    {
        if (target == SettingsTarget::SettingsUI)
        {
            OpenSettingsUI();
        }
        else
        {
            // This will switch the execution of the function to a background (not
            // UI) thread. This is IMPORTANT, because the Windows.Storage API's
            // (used for retrieving the path to the file) will crash on the UI
            // thread, because the main thread is a STA.
            //
            // NOTE: All remaining code of this function doesn't touch `this`, so we don't need weak/strong_ref.
            // NOTE NOTE: Don't touch `this` when you make changes here.
            co_await winrt::resume_background();

            auto openFile = [](const auto& filePath) {
                HINSTANCE res = ShellExecute(nullptr, nullptr, filePath.c_str(), nullptr, nullptr, SW_SHOW);
                if (static_cast<int>(reinterpret_cast<uintptr_t>(res)) <= 32)
                {
                    ShellExecute(nullptr, nullptr, L"notepad", filePath.c_str(), nullptr, SW_SHOW);
                }
            };

            auto openFolder = [](const auto& filePath) {
                HINSTANCE res = ShellExecute(nullptr, nullptr, filePath.c_str(), nullptr, nullptr, SW_SHOW);
                if (static_cast<int>(reinterpret_cast<uintptr_t>(res)) <= 32)
                {
                    ShellExecute(nullptr, nullptr, L"open", filePath.c_str(), nullptr, SW_SHOW);
                }
            };

            switch (target)
            {
            case SettingsTarget::DefaultsFile:
                openFile(CascadiaSettings::DefaultSettingsPath());
                break;
            case SettingsTarget::SettingsFile:
                openFile(CascadiaSettings::SettingsPath());
                break;
            case SettingsTarget::Directory:
                openFolder(CascadiaSettings::SettingsDirectory());
                break;
            case SettingsTarget::AllFiles:
                openFile(CascadiaSettings::DefaultSettingsPath());
                openFile(CascadiaSettings::SettingsPath());
                break;
            }
        }
    }

    // Method Description:
    // - Responds to the TabView control's Tab Closing event by removing
    //      the indicated tab from the set and focusing another one.
    //      The event is cancelled so App maintains control over the
    //      items in the tabview.
    // Arguments:
    // - sender: the control that originated this event
    // - eventArgs: the event's constituent arguments
    void TerminalPage::_OnTabCloseRequested(const IInspectable& sender, const MUX::Controls::TabViewTabCloseRequestedEventArgs& eventArgs)
    {
        if (_changingTabLayout || !_IsActiveTabControl(sender))
        {
            return;
        }
        _HandleTabCloseRequestedCore(eventArgs.Tab());
    }

    // Spec A §4.2: TabStrip's TabCloseRequested uses custom args (TabStripCloseRequestedEventArgs).
    // Both wrappers unpack the TabViewItem and dispatch to the shared core.
    void TerminalPage::_OnTabStripCloseRequested(const IInspectable& sender, const TerminalApp::TabStripCloseRequestedEventArgs& eventArgs)
    {
        if (_changingTabLayout || !_IsActiveTabControl(sender))
        {
            return;
        }
        _HandleTabCloseRequestedCore(eventArgs.Tab());
    }

    void TerminalPage::_HandleTabCloseRequestedCore(const MUX::Controls::TabViewItem& tabViewItem)
    {
        if (auto tab{ _GetTabByTabViewItem(tabViewItem) })
        {
            _HandleCloseTabRequested(tab);
        }
    }

    TermControl TerminalPage::_CreateNewControlAndContent(const Settings::TerminalSettingsCreateResult& settings, const ITerminalConnection& connection, const winrt::hstring& nativeAgentProviderId)
    {
        // Do any initialization that needs to apply to _every_ TermControl we
        // create here.
        const auto content = winrt::get_self<ContentManager>(_manager)->CreateAgentCliCore(
            *settings.DefaultSettings(), settings.UnfocusedSettings().try_as<IControlAppearance>(), connection, nativeAgentProviderId,
            !nativeAgentProviderId.empty() && settings.DefaultSettings()->UsesManagedAgentCommand() ? "Host" : "");
        const TermControl control{ content };
        return _SetupControl(control);
    }

    TermControl TerminalPage::_AttachControlToContent(const uint64_t& contentId, const NewTerminalArgs& /*newTerminalArgs*/)
    {
        // Kept content can only be borrowed by the group restore transaction.
        THROW_HR_IF(E_ILLEGAL_METHOD_CALL, _manager.IsKeptContent(contentId) && (!_receivingContentTransfer || !_receivingContentTransfer->restoringKeptTab));
        if (const auto& content{ _manager.TryLookupCore(contentId) })
        {
            const auto rawControl = _receivingContentTransfer ?
                                        TermControl::PrepareControlByAttachingContent(content) :
                                        TermControl::NewControlByAttachingContent(content);

            auto closeOnSetupFailure = wil::scope_exit([&]() noexcept {
                try
                {
                    rawControl.Close();
                }
                CATCH_LOG();
            });
            if (_receivingContentTransfer)
            {
                _receivingContentTransfer->controls.push_back(rawControl);
                _CheckpointContentTransfer(ContentTransferStage::ControlAttached, contentId);
            }

            // We have to pass in our current keybindings, because that's an
            // object that belongs to this TerminalPage, on this thread. If we
            // don't, then when we move the content to another thread, and it
            // tries to handle a key, it'll callback on the original page's
            // stack, inevitably resulting in a wrong_thread.
            const auto control = _SetupControl(rawControl);
            closeOnSetupFailure.release();
            return control;
        }
        return nullptr;
    }

    TermControl TerminalPage::_SetupControl(const TermControl& term)
    {
        // GH#12515: ConPTY assumes it's hidden at the start. If we're not, let it know now.
        if (_visible)
        {
            term.WindowVisibilityChanged(_visible);
        }

        // Even in the case of re-attaching content from another window, this
        // will correctly update the control's owning HWND
        if (_hostingHwnd.has_value())
        {
            term.OwningHwnd(reinterpret_cast<uint64_t>(*_hostingHwnd));
        }

        term.KeyBindings(*_bindings);

        // `_SetupControl` runs exactly once for each freshly created
        // `TermControl`, including the ContentId reattach path that creates a
        // new control around an existing content/core. If an earlier control
        // lifetime on this page already emitted `closed`/`failed` for the same
        // SessionId, drop that stale tombstone now so the new control can emit
        // its own terminal end event exactly once.
        if (const auto paneIdStr = _FindSessionIdForControl(term); !_receivingContentTransfer && !paneIdStr.empty())
        {
            _panesWithEmittedTerminalEndState.erase(paneIdStr);
        }

        _RegisterTerminalEvents(term);
        if (_receivingContentTransfer)
        {
            const auto weakThis = get_weak();
            const winrt::weak_ref<TermControl> weakTerm{ term };
            _receivingContentTransfer->afterCommit.emplace_back([weakThis, weakTerm]() {
                if (const auto page = weakThis.get())
                {
                    if (const auto control = weakTerm.get())
                    {
                        page->_AttachOrUpdateRichTabControl(control);
                    }
                }
            });
        }
        else
        {
            _AttachOrUpdateRichTabControl(term);
        }
        return term;
    }

    // Method Description:
    // - Creates a pane and returns a shared_ptr to it
    // - The caller should handle where the pane goes after creation,
    //   either to split an already existing pane or to create a new tab with it
    // Arguments:
    // - newTerminalArgs: an object that may contain a blob of parameters to
    //   control which profile is created and with possible other
    //   configurations. See CascadiaSettings::BuildSettings for more details.
    // - sourceTab: an optional tab reference that indicates that the created
    //   pane should be a duplicate of the tab's focused pane
    // - existingConnection: optionally receives a connection from the outside
    //   world instead of attempting to create one
    // Return Value:
    // - If the newTerminalArgs required us to open the pane as a new elevated
    //   connection, then we'll return nullptr. Otherwise, we'll return a new
    //   Pane for this connection.
    std::shared_ptr<Pane> TerminalPage::_MakeTerminalPane(const NewTerminalArgs& contentArgs,
                                                          const winrt::TerminalApp::Tab& sourceTab,
                                                          TerminalConnection::ITerminalConnection existingConnection)
    {
        // Elevation and resume enrichment must not mutate reusable action arguments.
        const NewTerminalArgs newTerminalArgs{ contentArgs ? contentArgs.Copy().as<NewTerminalArgs>() : nullptr };

        // First things first - Check for making a pane from content ID.
        if (newTerminalArgs &&
            newTerminalArgs.ContentId() != 0)
        {
            // Don't need to worry about duplicating or anything - we'll
            // serialize the actual profile's GUID along with the content guid.
            const uint64_t contentId = newTerminalArgs.ContentId();
            const auto transferId = newTerminalArgs.AgentPaneTransferId();
            const auto isAgentTransfer = ::Microsoft::Terminal::AgentPaneRestore::IsPaneType(newTerminalArgs.Type());
            auto transfer = !_receivingContentTransfer && isAgentTransfer && transferId ?
                                AgentPaneDragStash::Instance().Take(contentId, transferId) :
                                std::nullopt;
            winrt::TerminalApp::AgentPaneContent sourceAgent{ nullptr };
            if (_receivingContentTransfer && isAgentTransfer)
            {
                const auto it = _receivingContentTransfer->sourceAgents.find(contentId);
                THROW_HR_IF(E_INVALIDARG, it == _receivingContentTransfer->sourceAgents.end());
                sourceAgent = it->second;
                const auto sourceImpl = winrt::get_self<implementation::AgentPaneContent>(sourceAgent);
                const auto& sourceTab = _receivingContentTransfer->sourceTab;
                transfer.emplace();
                transfer->originalTabId = sourceTab->StableId();
                transfer->sourceProfileGuid = sourceTab->AgentSourceProfileGuid();
                transfer->attachDisposition = contentId == _receivingContentTransfer->firstContentId ?
                                                  AgentPaneDragStash::AttachDisposition::FirstPaneOfNewTab :
                                                  AgentPaneDragStash::AttachDisposition::ExistingTabSplit;
                transfer->hidden = sourceTab->FindAgentPane()->IsHidden();
                transfer->sessionsView = sourceImpl->IsSessionsView();
                transfer->panePosition = sourceImpl->GetAgentPanePosition();
                transfer->transferId = sourceImpl->TransferId();
            }
            if (isAgentTransfer && !transfer)
            {
                _agentPaneLog("agent pane transfer is expired or already claimed content=" + std::to_string(contentId));
                throw winrt::hresult_error{ E_ILLEGAL_METHOD_CALL, L"The agent pane transfer is no longer available." };
            }
            const auto& profile = _settings.GetProfileForArgs(newTerminalArgs);
            const auto control = _AttachControlToContent(contentId, newTerminalArgs);
            if (!control)
            {
                if (transfer || _receivingContentTransfer)
                {
                    _agentPaneLog("agent pane transfer content is unavailable content=" + std::to_string(contentId));
                    throw winrt::hresult_error{ E_INVALIDARG, L"The moved agent pane is no longer available." };
                }
                newTerminalArgs.ContentId(0);
                return _MakeTerminalPane(newTerminalArgs, sourceTab, existingConnection);
            }
            std::shared_ptr<Pane> createdPane;
            auto closeOnFailure = wil::scope_exit([&]() noexcept {
                if (transfer)
                {
                    transfer->lifetime.Close();
                }
                try
                {
                    if (createdPane)
                    {
                        createdPane->Shutdown();
                    }
                    else
                    {
                        control.Close();
                    }
                }
                CATCH_LOG()
            });
            auto paneContent{ winrt::make<TerminalPaneContent>(profile, _terminalSettingsCache, control, _manager) };
            auto resultPane = std::make_shared<Pane>(paneContent);
            createdPane = resultPane;

            if (transfer)
            {
                const winrt::hstring oldTabId{ transfer->originalTabId };
                const auto sourceProfileGuid = transfer->sourceProfileGuid;
                const bool firstPaneOfNewTab = transfer->attachDisposition == AgentPaneDragStash::AttachDisposition::FirstPaneOfNewTab;
                winrt::com_ptr<Tab> focusedTab;

                auto wrapped = _WrapInAgentPaneContent(resultPane);
                createdPane = wrapped;
                const auto agentContent = wrapped->GetContent().try_as<winrt::TerminalApp::AgentPaneContent>();
                THROW_HR_IF(E_UNEXPECTED, !agentContent);
                const auto impl = winrt::get_self<implementation::AgentPaneContent>(agentContent);
                if (_receivingContentTransfer)
                {
                    impl->CopyRestoreStateFrom(*winrt::get_self<implementation::AgentPaneContent>(sourceAgent));
                    if (_receivingContentTransfer->restoringKeptTab)
                    {
                        impl->CopyLiveStateFrom(*winrt::get_self<implementation::AgentPaneContent>(sourceAgent));
                    }
                    _receivingContentTransfer->agents.emplace_back(sourceAgent, agentContent);
                }
                else
                {
                    impl->AdoptLifetime(std::move(transfer->lifetime));
                }
                impl->RestoreHiddenAfterTransfer(transfer->hidden);
                impl->AwaitingTransferredTabContent(_receivingContentTransfer || firstPaneOfNewTab);
                wrapped->IsAgentPane(true);
                agentContent.SetSessionsView(transfer->sessionsView);
                agentContent.SetAgentPanePosition(winrt::hstring{ transfer->panePosition });

                // A deferred pre-warm can race the serialized SplitPane action.
                // Retire only that destination-local helper before installing
                // the live helper carried by the ContentId. When this content
                // becomes the first pane of a brand-new tab, there is no
                // destination tab yet, so `_GetFocusedTabImpl()` still refers
                // to an unrelated tab and must not be used here.
                if (!firstPaneOfNewTab)
                {
                    focusedTab = _GetFocusedTabImpl();
                    if (!_receivingContentTransfer && focusedTab && focusedTab->FindAgentPane())
                    {
                        _NotifyAgentTabReset(focusedTab->StableId());
                        _TeardownAgentPane(focusedTab);
                    }
                }

                _WireAgentPaneEvents(agentContent, winrt::com_ptr<Tab>{ nullptr });
                if (!_receivingContentTransfer)
                {
                    impl->SetTransferSourceTabId(oldTabId);
                }
                if (focusedTab)
                {
                    if (sourceProfileGuid)
                    {
                        focusedTab->AgentSourceProfileGuid(*sourceProfileGuid);
                    }

                    const auto newTabId = focusedTab->StableId();
                    if (!_receivingContentTransfer && !oldTabId.empty() && !newTabId.empty() && oldTabId != newTabId)
                    {
                        Json::Value params;
                        params["old_tab_id"] = winrt::to_string(oldTabId);
                        params["new_tab_id"] = winrt::to_string(newTabId);
                        params["window_id"] = std::to_string(_WindowProperties.WindowId());
                        _RaiseProtocolEvent("tab_renamed", params);
                    }
                }
                else
                {
                    if (!_receivingContentTransfer)
                    {
                        impl->SetPendingRenameFromTabId(oldTabId);
                    }
                    impl->SetPendingAgentSourceProfileGuid(sourceProfileGuid);
                }

                closeOnFailure.release();
                _agentPaneLog(_receivingContentTransfer ? "_MakeTerminalPane: prepared transferred agent pane" :
                                                         "_MakeTerminalPane: adopted transferred agent pane");
                return wrapped;
            }

            closeOnFailure.release();
            return resultPane;
        }

        Settings::TerminalSettingsCreateResult controlSettings{ nullptr };
        Profile profile{ nullptr };

        if (const auto& tabImpl{ _GetTabImpl(sourceTab) })
        {
            profile = newTerminalArgs ? _SourceTerminalProfileForTab(tabImpl) : tabImpl->GetFocusedProfile();
            if (profile)
            {
                // TODO GH#5047 If we cache the NewTerminalArgs, we no longer need to do this.
                profile = GetClosestProfileForDuplicationOfProfile(profile);
                controlSettings = Settings::TerminalSettings::CreateWithProfile(_settings, profile);
                if (newTerminalArgs && newTerminalArgs.Elevate())
                {
                    NewTerminalArgs duplicateSettingsArgs;
                    duplicateSettingsArgs.Profile(Utils::GuidToString(profile.Guid()));
                    duplicateSettingsArgs.Elevate(newTerminalArgs.Elevate());
                    controlSettings = Settings::TerminalSettings::CreateWithNewTerminalArgs(_settings, duplicateSettingsArgs);
                }
                const auto workingDirectory = newTerminalArgs ? newTerminalArgs.StartingDirectory() :
                                                                tabImpl->GetActiveTerminalControl().WorkingDirectory();
                if (!workingDirectory.empty() && (newTerminalArgs || Utils::IsValidDirectory(workingDirectory.c_str())))
                {
                    controlSettings.DefaultSettings()->StartingDirectory(workingDirectory);
                }
            }
        }
        if (!profile)
        {
            profile = _settings.GetProfileForArgs(newTerminalArgs);
            controlSettings = Settings::TerminalSettings::CreateWithNewTerminalArgs(_settings, newTerminalArgs);
        }

        const auto restoredAgent = !controlSettings.DefaultSettings()->NativeAgentSessionId().empty() ?
                                       ::Microsoft::Terminal::AgentPaneRestore::ResumeTarget{ std::wstring{ profile.AgentProfileId() }, std::wstring{ controlSettings.DefaultSettings()->NativeAgentSessionId() } } :
                                   newTerminalArgs ?
                                       ::Microsoft::Terminal::AgentPaneRestore::ParseResumeCommandline(newTerminalArgs.Commandline()) :
                                       ::Microsoft::Terminal::AgentPaneRestore::ResumeTarget{};
        if (newTerminalArgs && newTerminalArgs.NativeAgentProviderId().empty() && !restoredAgent.agent.empty())
        {
            newTerminalArgs.NativeAgentProviderId(winrt::hstring{ restoredAgent.agent });
        }

        // Try to handle auto-elevation
        if (_maybeElevate(newTerminalArgs, controlSettings, profile))
        {
            return nullptr;
        }

        const auto sessionId = controlSettings.DefaultSettings()->SessionId();
        const auto hasSessionId = sessionId != winrt::guid{};

        TerminalConnection::ITerminalConnection connection{ nullptr };
        if (existingConnection)
        {
            connection = existingConnection;
            connection.Resize(controlSettings.DefaultSettings()->InitialRows(), controlSettings.DefaultSettings()->InitialCols());
        }
        else
        {
            if (hasSessionId && !restoredAgent.agent.empty())
            {
                // A saved resume creates a new shell lifetime, not a reattachment.
                // Keep its conversation identity without reusing a failed pane's fence.
                const auto connectionArgs = newTerminalArgs.Copy().as<NewTerminalArgs>();
                connectionArgs.SessionId(winrt::guid{});
                controlSettings = Settings::TerminalSettings::CreateWithNewTerminalArgs(_settings, connectionArgs);
            }
            connection = _CreateConnectionFromSettings(profile, *controlSettings.DefaultSettings(), hasSessionId);
        }

        TerminalConnection::ITerminalConnection debugConnection{ nullptr };
        if (_settings.GlobalSettings().DebugFeaturesEnabled())
        {
            const auto window = CoreWindow::GetForCurrentThread();
            const auto rAltState = window.GetKeyState(VirtualKey::RightMenu);
            const auto lAltState = window.GetKeyState(VirtualKey::LeftMenu);
            const auto bothAltsPressed = WI_IsFlagSet(lAltState, CoreVirtualKeyStates::Down) &&
                                         WI_IsFlagSet(rAltState, CoreVirtualKeyStates::Down);
            if (bothAltsPressed)
            {
                std::tie(connection, debugConnection) = OpenDebugTapConnection(connection);
            }
        }

        const auto profileAgentId = profile.AgentProfileId();
        const auto profileProvider = ::Microsoft::Terminal::Settings::Model::AgentRegistry::CanonicalNativeAgentProviderId(
            std::wstring_view{ profileAgentId });
        const auto nativeAgentProvider = newTerminalArgs && !newTerminalArgs.NativeAgentProviderId().empty() ?
                                             newTerminalArgs.NativeAgentProviderId() :
                                             winrt::hstring{ profileProvider };
        const auto control = _CreateNewControlAndContent(controlSettings, connection, nativeAgentProvider);

        // Two kinds of pane replay their own history and must not also be
        // seeded from the saved buffer: one running an agent resume command,
        // and the agent pane itself, whose helper redraws its whole UI.
        const auto replaysItsOwnHistory =
            newTerminalArgs &&
            (::Microsoft::Terminal::AgentPaneRestore::IsPaneType(newTerminalArgs.Type()) ||
             !controlSettings.DefaultSettings()->NativeAgentSessionId().empty() ||
             ::Microsoft::Terminal::AgentPaneRestore::IsResumeCommandline(newTerminalArgs.Commandline()));

        if (hasSessionId && !replaysItsOwnHistory)
        {
            using namespace std::string_view_literals;

            const auto settingsDir = CascadiaSettings::SettingsDirectory();
            const auto admin = IsRunningElevated();
            const auto filenamePrefix = admin ? L"elevated_"sv : L"buffer_"sv;
            const auto path = fmt::format(FMT_COMPILE(L"{}\\{}{}.txt"), settingsDir, filenamePrefix, sessionId);
            control.RestoreFromPath(path);
        }

        auto paneContent{ winrt::make<TerminalPaneContent>(profile, _terminalSettingsCache, control, _manager) };

        auto resultPane = std::make_shared<Pane>(paneContent);

        if (debugConnection) // this will only be set if global debugging is on and tap is active
        {
            auto newControl = _CreateNewControlAndContent(controlSettings, debugConnection);
            // Split (auto) with the debug tap.
            auto debugContent{ winrt::make<TerminalPaneContent>(profile, _terminalSettingsCache, newControl, _manager) };
            auto debugPane = std::make_shared<Pane>(debugContent);

            // Since we're doing this split directly on the pane (instead of going through Tab,
            // we need to handle the panes 'active' states

            // Set the pane we're splitting to active (otherwise Split will not do anything)
            resultPane->SetActive();
            auto [original, _] = resultPane->Split(SplitDirection::Automatic, 0.5f, debugPane);

            // Set the non-debug pane as active
            resultPane->ClearActive();
            original->SetActive();
        }

        // The master may not be listening yet. Retain the binding for independent
        // master registration and the owning helper's later subscription replay.
        if (newTerminalArgs && (hasSessionId || !controlSettings.DefaultSettings()->NativeAgentSessionId().empty() || !_settings.GlobalSettings().EffectiveAgentSessionManagementEnabled()))
        {
            const auto& target = restoredAgent;
            if (!target.agent.empty())
            {
                _explicitNativeAgentSessions.insert(connection.SessionId());
                _paneAgentSessions.insert_or_assign(
                    connection.SessionId(),
                    _PaneAgentSession{
                        winrt::hstring{ target.sessionId },
                        winrt::hstring{ target.agent },
                        controlSettings.DefaultSettings()->Commandline(),
                        winrt::hstring{ target.backend },
                        winrt::hstring{ target.cwd } });
                _pendingRestoredSessionBindings.insert_or_assign(
                    connection.SessionId(),
                    _PendingRestoredSessionBinding{
                        winrt::hstring{ target.sessionId },
                        winrt::hstring{ target.agent },
                        target.cwd.empty() ? controlSettings.DefaultSettings()->StartingDirectory() : winrt::hstring{ target.cwd },
                        winrt::hstring{ target.backend } });
            }
        }

        return resultPane;
    }

    // NOTE: callers of _MakePane should be able to accept nullptr as a return
    // value gracefully.
    std::shared_ptr<Pane> TerminalPage::_MakePane(const INewContentArgs& contentArgs,
                                                  const winrt::TerminalApp::Tab& sourceTab,
                                                  TerminalConnection::ITerminalConnection existingConnection)

    {
        const auto& newTerminalArgs{ contentArgs.try_as<NewTerminalArgs>() };
        if (contentArgs == nullptr || newTerminalArgs != nullptr || contentArgs.Type().empty())
        {
            // Terminals are of course special, and have to deal with debug taps, duplicating the tab, etc.
            return _MakeTerminalPane(newTerminalArgs, sourceTab, existingConnection);
        }

        IPaneContent content{ nullptr };

        const auto& paneType{ contentArgs.Type() };
        if (paneType == L"scratchpad")
        {
            const auto& scratchPane{ winrt::make_self<ScratchpadContent>() };

            // This is maybe a little wacky - add our key event handler to the pane
            // we made. So that we can get actions for keys that the content didn't
            // handle.
            scratchPane->GetRoot().KeyDown({ get_weak(), &TerminalPage::_KeyDownHandler });

            content = *scratchPane;
        }
        else if (paneType == L"settings")
        {
            content = _makeSettingsContent();
        }
        else if (paneType == L"snippets")
        {
            // Prevent the user from opening a bunch of snippets panes.
            //
            // Look at the focused tab, and if it already has one, then just focus it.
            if (const auto& focusedTab{ _GetFocusedTabImpl() })
            {
                const auto rootPane{ focusedTab->GetRootPane() };
                const bool found = rootPane == nullptr ? false : rootPane->WalkTree([](const auto& p) -> bool {
                    if (const auto& snippets{ p->GetContent().try_as<SnippetsPaneContent>() })
                    {
                        snippets->Focus(FocusState::Programmatic);
                        return true;
                    }
                    return false;
                });
                // Bail out if we already found one.
                if (found)
                {
                    return nullptr;
                }
            }

            const auto& tasksContent{ winrt::make_self<SnippetsPaneContent>() };
            tasksContent->UpdateSettings(_settings);
            tasksContent->GetRoot().KeyDown({ this, &TerminalPage::_KeyDownHandler });
            tasksContent->DispatchCommandRequested({ this, &TerminalPage::_OnDispatchCommandRequested });
            if (const auto& termControl{ _GetActiveControl() })
            {
                tasksContent->SetLastActiveControl(termControl);
            }

            content = *tasksContent;
        }
        else if (paneType == L"x-markdown")
        {
            if (Feature_MarkdownPane::IsEnabled())
            {
                const auto& markdownContent{ winrt::make_self<MarkdownPaneContent>(L"") };
                markdownContent->UpdateSettings(_settings);
                markdownContent->GetRoot().KeyDown({ this, &TerminalPage::_KeyDownHandler });

                // This one doesn't use DispatchCommand, because we don't create
                // Command's freely at runtime like we do with just plain old actions.
                markdownContent->DispatchActionRequested([weak = get_weak()](const auto& sender, const auto& actionAndArgs) {
                    if (const auto& page{ weak.get() })
                    {
                        page->_actionDispatch->DoAction(sender, actionAndArgs);
                    }
                });
                if (const auto& termControl{ _GetActiveControl() })
                {
                    markdownContent->SetLastActiveControl(termControl);
                }

                content = *markdownContent;
            }
        }

        assert(content);

        return std::make_shared<Pane>(content);
    }

    void TerminalPage::_restartPaneConnection(
        const TerminalApp::TerminalPaneContent& paneContent,
        const winrt::Windows::Foundation::IInspectable&)
    {
        // Note: callers are likely passing in `nullptr` as the args here, as
        // the TermControl.RestartTerminalRequested event doesn't actually pass
        // any args upwards itself. If we ever change this, make sure you check
        // for nulls
        if (const auto& connection{ _duplicateConnectionForRestart(paneContent) })
        {
            _RestartPaneWithConnection(paneContent, connection);
        }
    }

    void TerminalPage::_RestartPaneWithConnection(
        const TerminalApp::TerminalPaneContent& paneContent,
        const TerminalConnection::ITerminalConnection& connection)
    {
        const auto& termControl = paneContent.GetTermControl();
        _SyncNativeAgentStatusMode();
        const auto manager = winrt::get_self<ContentManager>(_manager);
        const auto nativeFallback = manager->UsesNativeAgentFallback(termControl.ContentId());
        std::optional<_PaneAgentSession> resumeBinding;
        std::string resumeLocation;
        const auto oldPaneId = _FindSessionIdForControl(termControl);
        const auto managedAgentLaunch = winrt::get_self<Settings::TerminalSettings>(termControl.Settings())->UsesManagedAgentCommand();
        auto freshManagedLaunch = managedAgentLaunch &&
                                  winrt::get_self<TerminalPaneContent>(paneContent)->NativeAgentSessionId().empty();
        if (const auto profile = paneContent.GetProfile(); freshManagedLaunch && profile)
        {
            try
            {
                freshManagedLaunch = std::ranges::none_of(
                    ::Microsoft::Terminal::AgentProfiles::ParseArguments(profile.AgentProfileArguments()), [](const auto& argument) {
                        const auto flag = std::wstring_view{ argument }.substr(0, argument.find(L'='));
                        return flag == L"--resume" || flag == L"--continue" || flag == L"--session" || flag == L"--conversation";
                    });
            }
            CATCH_LOG()
        }
        if (nativeFallback)
        {
            const auto oldConnection = termControl.Connection().try_as<TerminalConnection::ConptyConnection>();
            const auto newConnection = connection.try_as<TerminalConnection::ConptyConnection>();
            if (const auto paneId = _TryParsePaneSessionId(oldPaneId))
            {
                if (!freshManagedLaunch && oldConnection && newConnection && oldConnection.Commandline() == newConnection.Commandline())
                {
                    _PreserveNativeAgentIdentity(termControl);
                    const auto identity = manager->NativeAgentObservationForContent(termControl.ContentId());
                    if (const auto binding = _paneAgentSessions.find(*paneId);
                        binding != _paneAgentSessions.end() && _explicitNativeAgentSessions.contains(*paneId))
                    {
                        resumeBinding = binding->second;
                    }
                    else if (identity && !identity->qualifiedSessionId.empty() && !identity->qualifiedLocation.empty())
                    {
                        auto backend = ::Microsoft::Terminal::Settings::Model::AgentPaneBackend::Host(
                            std::wstring_view{ identity->providerId });
                        if (identity->qualifiedLocation.starts_with("wsl:"))
                        {
                            const auto distro = winrt::to_hstring(identity->qualifiedLocation.substr(4));
                            backend = ::Microsoft::Terminal::Settings::Model::AgentPaneBackend::Wsl(
                                std::wstring_view{ distro }, std::wstring_view{ identity->providerId });
                        }
                        resumeBinding = _PaneAgentSession{
                            winrt::to_hstring(identity->qualifiedSessionId), identity->providerId, oldConnection.Commandline(), winrt::hstring{ backend }, termControl.WorkingDirectory()
                        };
                    }
                    if (identity)
                    {
                        resumeLocation = identity->qualifiedLocation;
                    }
                }
                _PublishNativeAgentObservation(termControl, "removed");
                _TryRaiseTerminalEndStateEvent(oldPaneId, "closed", _FindTabIdForControl(termControl));
                _ForgetPaneAgentIdentity(*paneId);
            }
            _DetachRichTabControl(termControl);
        }
        else
        {
            _PublishNativeAgentObservation(termControl, "removed");
            if (const auto oldPaneSessionId = _TryParsePaneSessionId(oldPaneId);
                oldPaneSessionId && *oldPaneSessionId != connection.SessionId() &&
                (managedAgentLaunch || _paneAgentSessions.contains(*oldPaneSessionId) ||
                 _pendingRestoredSessionBindings.contains(connection.SessionId())))
            {
                // Replacement retires the old lifetime even if a failure was already reported.
                _RaiseConnectionStateEvent(oldPaneId, "closed", _FindTabIdForControl(termControl));
                _panesWithEmittedTerminalEndState.emplace(oldPaneId);
                _ForgetPaneAgentIdentity(*oldPaneSessionId);
            }
        }
        manager->RestartNativeAgentConnectionTracking(termControl.ContentId());
        // Reset the terminal's VT state before attaching the new connection.
        // The previous client may have left dirty modes (e.g., bracketed
        // paste, mouse tracking, alternate buffer, kitty keyboard) that
        // would corrupt input/output for the new shell process.
        termControl.HardResetWithoutErase();
        termControl.Connection(connection);
        if (nativeFallback)
        {
            if (resumeBinding && !manager->NativeAgentProviderId(termControl.ContentId()).empty())
            {
                if (!resumeLocation.empty())
                {
                    manager->RefineNativeAgentLaunchLocation(termControl.ContentId(), resumeBinding->agent, resumeLocation);
                }
                if (const auto paneId = _TryParsePaneSessionId(_FindSessionIdForControl(termControl)))
                {
                    _paneAgentSessions.insert_or_assign(*paneId, *resumeBinding);
                    _interactiveResumeSessions.insert_or_assign(*paneId, *resumeBinding);
                    _explicitNativeAgentSessions.insert(*paneId);
                    manager->SetExplicitNativeAgentProvider(termControl.ContentId(), resumeBinding->agent);
                }
            }
            _PublishNativeAgentObservation(termControl, "reset", false, std::nullopt, !_pendingRestoredSessionBindings.contains(connection.SessionId()));
            _AttachOrUpdateRichTabControl(termControl);
            _ApplyTabListProjection();
        }
        if (_pendingRestoredSessionBindings.contains(connection.SessionId()))
        {
            if (const auto tab = _FindTabByStableId(winrt::to_hstring(_FindTabIdForControl(termControl))))
            {
                _NotifyRestoredSessionBindings(tab);
            }
        }
        connection.Start();
    }

    // Method Description:
    // - Sets background image and applies its settings (stretch, opacity and alignment)
    // - Checks path validity
    // Arguments:
    // - newAppearance
    // Return Value:
    // - <none>
    void TerminalPage::_SetBackgroundImage(const winrt::Microsoft::Terminal::Settings::Model::IAppearanceConfig& newAppearance)
    {
        if (!_settings.GlobalSettings().UseBackgroundImageForWindow())
        {
            _tabContent.Background(nullptr);
            return;
        }

        const auto path = newAppearance.BackgroundImagePath().Resolved();
        if (path.empty())
        {
            _tabContent.Background(nullptr);
            return;
        }

        Windows::Foundation::Uri imageUri{ nullptr };
        try
        {
            imageUri = Windows::Foundation::Uri{ path };
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
            _tabContent.Background(nullptr);
            return;
        }
        // Check if the image brush is already pointing to the image
        // in the modified settings; if it isn't (or isn't there),
        // set a new image source for the brush

        auto brush = _tabContent.Background().try_as<Media::ImageBrush>();
        Media::Imaging::BitmapImage imageSource = brush == nullptr ? nullptr : brush.ImageSource().try_as<Media::Imaging::BitmapImage>();

        if (imageSource == nullptr ||
            imageSource.UriSource() == nullptr ||
            !imageSource.UriSource().Equals(imageUri))
        {
            Media::ImageBrush b{};
            // Note that BitmapImage handles the image load asynchronously,
            // which is especially important since the image
            // may well be both large and somewhere out on the
            // internet.
            Media::Imaging::BitmapImage image(imageUri);
            b.ImageSource(image);
            _tabContent.Background(b);
        }

        // Pull this into a separate block. If the image didn't change, but the
        // properties of the image did, we should still update them.
        if (const auto newBrush{ _tabContent.Background().try_as<Media::ImageBrush>() })
        {
            newBrush.Stretch(newAppearance.BackgroundImageStretchMode());
            newBrush.Opacity(newAppearance.BackgroundImageOpacity());
        }
    }

    // Method Description:
    // - Hook up keybindings, and refresh the UI of the terminal.
    //   This includes update the settings of all the tabs according
    //   to their profiles, update the title and icon of each tab, and
    //   finally create the tab flyout
    void TerminalPage::_RefreshUIForSettingsReload()
    {
        // Re-wire the keybindings to their handlers, as we'll have created a
        // new AppKeyBindings object.
        _HookupKeyBindings(_settings.ActionMap());

        // Refresh UI elements

        // Recreate the TerminalSettings cache here. We'll use that as we're
        // updating terminal panes, so that we don't have to build a _new_
        // TerminalSettings for every profile we update - we can just look them
        // up the previous ones we built.
        _terminalSettingsCache->Reset(_settings);

        for (const auto& tab : _tabs)
        {
            if (auto tabImpl{ _GetTabImpl(tab) })
            {
                // Let the tab know that there are new settings. It's up to each content to decide what to do with them.
                tabImpl->UpdateSettings(_settings);
                if (tabImpl->FindAgentPane())
                {
                    _RequestAgentStateForTab(tabImpl, std::nullopt, std::nullopt);
                }

                // Update the icon of the tab for the currently focused profile in that tab.
                // Only do this for TerminalTabs. Other types of tabs won't have multiple panes
                // and profiles so the Title and Icon will be set once and only once on init.
                _UpdateTabIcon(*tabImpl);

                // Force the TerminalTab to re-grab its currently active control's title.
                tabImpl->UpdateTitle();
            }

            auto tabImpl{ winrt::get_self<Tab>(tab) };
            tabImpl->SetActionMap(_settings.ActionMap());
        }

        _ApplyTabListProjection(nullptr, false);

        winrt::get_self<TabStrip>(_tabStrip)->RefreshHistoryIcons([this](const auto& item) {
            return _ResolveSidebarHistoryIconPath(item);
        });

        if (const auto focusedTab{ _GetFocusedTabImpl() })
        {
            if (const auto profile{ focusedTab->GetFocusedProfile() })
            {
                _SetBackgroundImage(profile.DefaultAppearance());
            }
        }

        // repopulate the new tab button's flyout with entries for each
        // profile, which might have changed
        _UpdateTabWidthMode();
        _CreateNewTabFlyout();

        // Reload the current value of alwaysOnTop from the settings file. This
        // will let the user hot-reload this setting, but any runtime changes to
        // the alwaysOnTop setting will be lost.
        _isAlwaysOnTop = _settings.GlobalSettings().AlwaysOnTop();
        AlwaysOnTopChanged.raise(*this, nullptr);

        _showTabsFullscreen = _settings.GlobalSettings().ShowTabsFullscreen();
        if (_isVerticalLayout)
        {
            _UpdateTabView();
        }

        // Settings AllowDependentAnimations will affect whether animations are
        // enabled application-wide, so we don't need to check it each time we
        // want to create an animation.
        WUX::Media::Animation::Timeline::AllowDependentAnimations(!_settings.GlobalSettings().DisableAnimations());

        _tabRow.ShowElevationShield(IsRunningElevated() && _settings.GlobalSettings().ShowAdminShield());

        // Apply the ShowWorkspacesButton theme setting.
        if (const auto theme = _settings.GlobalSettings().CurrentTheme())
        {
            _tabRow.ShowWorkspacesButton(theme.Window() ? theme.Window().ShowWorkspacesButton() : true);
        }

        Media::SolidColorBrush transparent{ Windows::UI::Colors::Transparent() };
        _tabView.Background(transparent);

        ////////////////////////////////////////////////////////////////////////
        // Begin Theme handling
        _updateThemeColors();
        _updateAllTabCloseButtons();

        // The user may have changed the "show title in titlebar" setting.
        TitleChanged.raise(*this, nullptr);

        // Reposition existing agent panes if the position setting changed.
        _RepositionAgentPanes();

        // Reconcile agent/model identity changes. Supported model changes stay
        // on the live ACP session, launch-time model changes rebind the same
        // helper, and only trusted command/backend boundaries recreate panes.
        auto requestId = std::exchange(_settingsReloadRequestId, {});
        if (!requestId.empty())
        {
            requestId.append(_AgentSettingsRequestIdentity(_CaptureAgentSettingsSnapshot()));
        }
        _ReconcileAgentSettings(std::move(requestId));

        // Re-project cached per-tab status after settings-only presentation
        // changes, including showTokenUsageAndCost.
        _UpdateBottomBarState();
    }

    void TerminalPage::_updateAllTabCloseButtons()
    {
        // Update the state of the CloseButtonOverlayMode property of
        // our TabView, to match the tab.showCloseButton property in the theme.
        //
        // Also update every tab's individual IsClosable to match the same property.
        const auto theme = _settings.GlobalSettings().CurrentTheme();
        const auto visibility = (theme && theme.Tab()) ?
                                    theme.Tab().ShowCloseButton() :
                                    Settings::Model::TabCloseButtonVisibility::Always;

        _tabItemMiddleClickHookEnabled = visibility == Settings::Model::TabCloseButtonVisibility::Never;

        for (const auto& tab : _tabs)
        {
            tab.CloseButtonVisibility(visibility);
            if (_isVerticalLayout)
            {
                winrt::get_self<implementation::TabStrip>(_tabStrip)->PrepareTabItem(tab.TabViewItem());
            }
        }

        switch (visibility)
        {
        case Settings::Model::TabCloseButtonVisibility::Never:
            _tabView.CloseButtonOverlayMode(MUX::Controls::TabViewCloseButtonOverlayMode::Auto);
            break;
        case Settings::Model::TabCloseButtonVisibility::Hover:
            _tabView.CloseButtonOverlayMode(MUX::Controls::TabViewCloseButtonOverlayMode::OnPointerOver);
            break;
        case Settings::Model::TabCloseButtonVisibility::ActiveOnly:
        default:
            _tabView.CloseButtonOverlayMode(MUX::Controls::TabViewCloseButtonOverlayMode::Always);
            break;
        }
    }

    // Method Description:
    // - Sets the initial actions to process on startup. We'll make a copy of
    //   this list, and process these actions when we're loaded.
    // - This function will have no effective result after Create() is called.
    // Arguments:
    // - actions: a list of Actions to process on startup.
    // Return Value:
    // - <none>
    void TerminalPage::SetStartupActions(std::vector<ActionAndArgs> actions)
    {
        _startupActions = std::move(actions);
        _startupSidebarCollapsed.reset();
    }

    void TerminalPage::SetStartupConnection(ITerminalConnection connection)
    {
        _startupConnection = std::move(connection);
    }

    winrt::TerminalApp::IDialogPresenter TerminalPage::DialogPresenter() const
    {
        return _dialogPresenter.get();
    }

    void TerminalPage::DialogPresenter(winrt::TerminalApp::IDialogPresenter dialogPresenter)
    {
        _dialogPresenter = dialogPresenter;
    }

    // Method Description:
    // - Get the combined taskbar state for the page. This is the combination of
    //   all the states of all the tabs, which are themselves a combination of
    //   all their panes. Taskbar states are given a priority based on the rules
    //   in:
    //   https://docs.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-itaskbarlist3-setprogressstate
    //   under "How the Taskbar Button Chooses the Progress Indicator for a Group"
    // Arguments:
    // - <none>
    // Return Value:
    // - A TaskbarState object representing the combined taskbar state and
    //   progress percentage of all our tabs.
    winrt::TerminalApp::TaskbarState TerminalPage::TaskbarState() const
    {
        auto state{ winrt::make<winrt::TerminalApp::implementation::TaskbarState>() };

        for (const auto& tab : _tabs)
        {
            if (auto tabImpl{ _GetTabImpl(tab) })
            {
                auto tabState{ tabImpl->GetCombinedTaskbarState() };
                // lowest priority wins
                if (tabState.Priority() < state.Priority())
                {
                    state = tabState;
                }
            }
        }

        return state;
    }

    // Method Description:
    // - This is the method that App will call when the titlebar
    //   has been clicked. It dismisses any open flyouts.
    // Arguments:
    // - <none>
    // Return Value:
    // - <none>
    void TerminalPage::TitlebarClicked()
    {
        if (_newTabButton && _newTabButton.Flyout())
        {
            _newTabButton.Flyout().Hide();
        }
        if (_tabStrip)
        {
            winrt::get_self<implementation::TabStrip>(_tabStrip)->DismissDisplayOptions();
        }
        _DismissTabContextMenus();
    }

    // Method Description:
    // - Notifies all attached console controls that the visibility of the
    //   hosting window has changed. The underlying PTYs may need to know this
    //   for the proper response to `::GetConsoleWindow()` from a Win32 console app.
    // Arguments:
    // - showOrHide: Show is true; hide is false.
    // Return Value:
    // - <none>
    void TerminalPage::WindowVisibilityChanged(const bool showOrHide)
    {
        _visible = showOrHide;
        for (const auto& tab : _tabs)
        {
            if (auto tabImpl{ _GetTabImpl(tab) })
            {
                // Manually enumerate the panes in each tab; this will let us recycle TerminalSettings
                // objects but only have to iterate one time.
                tabImpl->GetRootPane()->WalkTree([&](auto&& pane) {
                    if (auto control = pane->GetTerminalControl())
                    {
                        control.WindowVisibilityChanged(showOrHide);
                    }
                });
            }
        }
    }

    // Method Description:
    // - Called when the user tries to do a search using keybindings.
    //   This will tell the active terminal control of the passed tab
    //   to create a search box and enable find process.
    // Arguments:
    // - tab: the tab where the search box should be created
    // Return Value:
    // - <none>
    void TerminalPage::_Find(const Tab& tab)
    {
        if (const auto& control{ tab.GetActiveTerminalControl() })
        {
            control.CreateSearchBoxControl();
        }
    }

    // Method Description:
    // - Toggles borderless mode. Hides the tab row, and raises our
    //   FocusModeChanged event.
    // Arguments:
    // - <none>
    // Return Value:
    // - <none>
    void TerminalPage::ToggleFocusMode()
    {
        SetFocusMode(!_isInFocusMode);
    }

    void TerminalPage::SetFocusMode(const bool inFocusMode)
    {
        const auto newInFocusMode = inFocusMode;
        if (newInFocusMode != FocusMode())
        {
            _isInFocusMode = newInFocusMode;
            _UpdateTabView();
            FocusModeChanged.raise(*this, nullptr);
        }
    }

    // Method Description:
    // - Toggles fullscreen mode. Hides the tab row, and raises our
    //   FullscreenChanged event.
    // Arguments:
    // - <none>
    // Return Value:
    // - <none>
    void TerminalPage::ToggleFullscreen()
    {
        SetFullscreen(!_isFullscreen);
    }

    // Method Description:
    // - Toggles always on top mode. Raises our AlwaysOnTopChanged event.
    // Arguments:
    // - <none>
    // Return Value:
    // - <none>
    void TerminalPage::ToggleAlwaysOnTop()
    {
        _isAlwaysOnTop = !_isAlwaysOnTop;
        AlwaysOnTopChanged.raise(*this, nullptr);
    }

    // Method Description:
    // - Sets the tab split button color when a new tab color is selected
    // Arguments:
    // - color: The color of the newly selected tab, used to properly calculate
    //          the foreground color of the split button (to match the font
    //          color of the tab)
    // - accentColor: the actual color we are going to use to paint the tab row and
    //                split button, so that there is some contrast between the tab
    //                and the non-client are behind it
    // Return Value:
    // - <none>
    void TerminalPage::_SetNewTabButtonColor(const til::color color, const til::color accentColor)
    {
        constexpr auto lightnessThreshold = 0.6f;
        // TODO GH#3327: Look at what to do with the tab button when we have XAML theming
        const auto isBrightColor = ColorFix::GetLightness(color) >= lightnessThreshold;
        const auto isLightAccentColor = ColorFix::GetLightness(accentColor) >= lightnessThreshold;
        const auto hoverColorAdjustment = isLightAccentColor ? -0.05f : 0.05f;
        const auto pressedColorAdjustment = isLightAccentColor ? -0.1f : 0.1f;

        const auto foregroundColor = isBrightColor ? Colors::Black() : Colors::White();
        auto backgroundColor = accentColor;
        auto hoverColor = til::color{ ColorFix::AdjustLightness(accentColor, hoverColorAdjustment) };
        auto pressedColor = til::color{ ColorFix::AdjustLightness(accentColor, pressedColorAdjustment) };
        if (!winrt::Windows::UI::ViewManagement::AccessibilitySettings{}.HighContrast())
        {
            // Share the chrome background even when Acrylic is disabled or unfocused.
            backgroundColor = Colors::Transparent();
            hoverColor = isLightAccentColor ? Colors::Black() : Colors::White();
            pressedColor = hoverColor;
            hoverColor.a = 13;
            pressedColor.a = 26;
        }

        Media::SolidColorBrush backgroundBrush{ backgroundColor };
        Media::SolidColorBrush backgroundHoverBrush{ hoverColor };
        Media::SolidColorBrush backgroundPressedBrush{ pressedColor };
        Media::SolidColorBrush foregroundBrush{ foregroundColor };

        _newTabButton.Resources().Insert(winrt::box_value(L"SplitButtonBackground"), backgroundBrush);
        _newTabButton.Resources().Insert(winrt::box_value(L"SplitButtonBackgroundPointerOver"), backgroundHoverBrush);
        _newTabButton.Resources().Insert(winrt::box_value(L"SplitButtonBackgroundPressed"), backgroundPressedBrush);

        // Load bearing: The SplitButton uses SplitButtonForegroundSecondary for
        // the secondary button, but {TemplateBinding Foreground} for the
        // primary button.
        _newTabButton.Resources().Insert(winrt::box_value(L"SplitButtonForeground"), foregroundBrush);
        _newTabButton.Resources().Insert(winrt::box_value(L"SplitButtonForegroundPointerOver"), foregroundBrush);
        _newTabButton.Resources().Insert(winrt::box_value(L"SplitButtonForegroundPressed"), foregroundBrush);
        _newTabButton.Resources().Insert(winrt::box_value(L"SplitButtonForegroundSecondary"), foregroundBrush);
        _newTabButton.Resources().Insert(winrt::box_value(L"SplitButtonForegroundSecondaryPressed"), foregroundBrush);

        _newTabButton.Background(backgroundBrush);
        _newTabButton.Foreground(foregroundBrush);

        // WinUI 2 has no lightweight resource for the divider's height.
        _newTabButton.ApplyTemplate();
        const auto divider = _newTabButton.as<WUX::Controls::IControlProtected>().GetTemplateChild(L"DividerBackgroundGrid").try_as<FrameworkElement>();
        LOG_HR_IF_MSG(E_UNEXPECTED, !divider, "The new-tab SplitButton template is missing its divider.");
        if (divider)
        {
            divider.Height(16);
            divider.VerticalAlignment(VerticalAlignment::Center);
        }

        // This is just like what we do in Tab::_RefreshVisualState. We need
        // to manually toggle the visual state, so the setters in the visual
        // state group will re-apply, and set our currently selected colors in
        // the resources.
        VisualStateManager::GoToState(_newTabButton, L"FlyoutOpen", true);
        VisualStateManager::GoToState(_newTabButton, L"Normal", true);

        // A custom chrome background can differ from the inherited application theme.
        // High contrast ignores RequestedTheme, retaining system resources without clearing this override.
        const auto railToggle = winrt::get_self<TabRowControl>(_tabRow)->VerticalRailToggleButton();
        const til::color chromeColor{ ThemeColor::ColorFromBrush(TitlebarBrush()) };
        railToggle.RequestedTheme(ColorFix::GetLightness(chromeColor) >= lightnessThreshold ? ElementTheme::Light : ElementTheme::Dark);
    }

    // Method Description:
    // - Clears the tab split button color to a system color
    //   (or white if none is found) when the tab's color is cleared
    // - Clears the tab row color to a system color
    //   (or white if none is found) when the tab's color is cleared
    // Arguments:
    // - <none>
    // Return Value:
    // - <none>
    void TerminalPage::_ClearNewTabButtonColor()
    {
        // TODO GH#3327: Look at what to do with the tab button when we have XAML theming
        winrt::hstring keys[] = {
            L"SplitButtonBackground",
            L"SplitButtonBackgroundPointerOver",
            L"SplitButtonBackgroundPressed",
            L"SplitButtonForeground",
            L"SplitButtonForegroundSecondary",
            L"SplitButtonForegroundPointerOver",
            L"SplitButtonForegroundPressed",
            L"SplitButtonForegroundSecondaryPressed"
        };

        // simply clear any of the colors in the split button's dict
        for (auto keyString : keys)
        {
            auto key = winrt::box_value(keyString);
            if (_newTabButton.Resources().HasKey(key))
            {
                _newTabButton.Resources().Remove(key);
            }
        }

        const auto res = Application::Current().Resources();

        const auto defaultBackgroundKey = winrt::box_value(L"TabViewItemHeaderBackground");
        const auto defaultForegroundKey = winrt::box_value(L"SystemControlForegroundBaseHighBrush");
        winrt::Windows::UI::Xaml::Media::SolidColorBrush backgroundBrush;
        winrt::Windows::UI::Xaml::Media::SolidColorBrush foregroundBrush;

        // TODO: Related to GH#3917 - I think if the system is set to "Dark"
        // theme, but the app is set to light theme, then this lookup still
        // returns to us the dark theme brushes. There's gotta be a way to get
        // the right brushes...
        // See also GH#5741
        if (res.HasKey(defaultBackgroundKey))
        {
            auto obj = res.Lookup(defaultBackgroundKey);
            backgroundBrush = obj.try_as<winrt::Windows::UI::Xaml::Media::SolidColorBrush>();
        }
        else
        {
            backgroundBrush = winrt::Windows::UI::Xaml::Media::SolidColorBrush{ winrt::Windows::UI::Colors::Black() };
        }

        if (res.HasKey(defaultForegroundKey))
        {
            auto obj = res.Lookup(defaultForegroundKey);
            foregroundBrush = obj.try_as<winrt::Windows::UI::Xaml::Media::SolidColorBrush>();
        }
        else
        {
            foregroundBrush = winrt::Windows::UI::Xaml::Media::SolidColorBrush{ winrt::Windows::UI::Colors::White() };
        }

        _newTabButton.Background(backgroundBrush);
        _newTabButton.Foreground(foregroundBrush);
    }

    // Function Description:
    // - This is a helper method to get the commandline out of a
    //   ExecuteCommandline action, break it into subcommands, and attempt to
    //   parse it into actions. This is used by _HandleExecuteCommandline for
    //   processing commandlines in the current WT window.
    // Arguments:
    // - args: the ExecuteCommandlineArgs to synthesize a list of startup actions for.
    // Return Value:
    // - an empty list if we failed to parse; otherwise, a list of actions to execute.
    std::vector<ActionAndArgs> TerminalPage::ConvertExecuteCommandlineToActions(const ExecuteCommandlineArgs& args)
    {
        ::TerminalApp::AppCommandlineArgs appArgs;
        if (appArgs.ParseArgs(args) == 0)
        {
            return appArgs.GetStartupActions();
        }

        return {};
    }

    void TerminalPage::_FocusActiveControl(IInspectable /*sender*/,
                                           IInspectable /*eventArgs*/)
    {
        _FocusCurrentTab(false);
    }

    bool TerminalPage::FocusMode() const
    {
        return _isInFocusMode;
    }

    bool TerminalPage::Fullscreen() const
    {
        return _isFullscreen;
    }

    // Method Description:
    // - Returns true if we're currently in "Always on top" mode. When we're in
    //   always on top mode, the window should be on top of all other windows.
    //   If multiple windows are all "always on top", they'll maintain their own
    //   z-order, with all the windows on top of all other non-topmost windows.
    // Arguments:
    // - <none>
    // Return Value:
    // - true if we should be in "always on top" mode
    bool TerminalPage::AlwaysOnTop() const
    {
        return _isAlwaysOnTop;
    }

    // Method Description:
    // - Returns true if the tab row should be visible when we're in full screen
    //   state.
    // Arguments:
    // - <none>
    // Return Value:
    // - true if the tab row should be visible in full screen state
    bool TerminalPage::ShowTabsFullscreen() const
    {
        return _showTabsFullscreen;
    }

    // Method Description:
    // - Updates the visibility of the tab row when in fullscreen state.
    void TerminalPage::SetShowTabsFullscreen(bool newShowTabsFullscreen)
    {
        if (_showTabsFullscreen == newShowTabsFullscreen)
        {
            return;
        }

        _showTabsFullscreen = newShowTabsFullscreen;

        // if we're currently in fullscreen, update tab view to make
        // sure tabs are given the correct visibility
        if (_isFullscreen)
        {
            _UpdateTabView();
        }
    }

    void TerminalPage::SetFullscreen(bool newFullscreen)
    {
        if (_isFullscreen == newFullscreen)
        {
            return;
        }
        _isFullscreen = newFullscreen;
        _UpdateTabView();
        FullscreenChanged.raise(*this, nullptr);
    }

    // Method Description:
    // - Updates the page's state for isMaximized when the window changes externally.
    void TerminalPage::Maximized(bool newMaximized)
    {
        _isMaximized = newMaximized;
    }

    // Method Description:
    // - Asks the window to change its maximized state.
    void TerminalPage::RequestSetMaximized(bool newMaximized)
    {
        if (_isMaximized == newMaximized)
        {
            return;
        }
        _isMaximized = newMaximized;
        ChangeMaximizeRequested.raise(*this, nullptr);
    }

    bool TerminalPage::_CanShowAgentProfilesIntroduction()
    {
        return _visible && _activated && !_windowPanesShutdown &&
               !(CommandPaletteElement() && CommandPaletteElement().Visibility() == Visibility::Visible) &&
               !(SuggestionsElement() && SuggestionsElement().Visibility() == Visibility::Visible) &&
               !(FreOverlayElement() && FreOverlayElement().Visibility() == Visibility::Visible);
    }

    TerminalApp::IPaneContent TerminalPage::_makeSettingsContent()
    {
        if (auto app{ winrt::Windows::UI::Xaml::Application::Current().try_as<winrt::TerminalApp::App>() })
        {
            if (auto appPrivate{ winrt::get_self<implementation::App>(app) })
            {
                // Lazily load the Settings UI components so that we don't do it on startup.
                appPrivate->PrepareForSettingsUI();
            }
        }

        // Create the SUI pane content
        auto settingsContent{ winrt::make_self<SettingsPaneContent>(_settings) };
        auto sui = settingsContent->SettingsUI();
        sui.FlowDirection(_isRightToLeft ? FlowDirection::RightToLeft : FlowDirection::LeftToRight);
        _settingsMainPage = sui;

        sui.SetAgentProfilesIntroductionPresentationGate([weak = get_weak()]() {
            if (const auto page = weak.get())
            {
                return page->_CanShowAgentProfilesIntroduction();
            }
            return false;
        });

        sui.InitShellIntegrationRequested({ get_weak(), &TerminalPage::_OnSettingsInitShellIntegration });

        if (_hostingHwnd)
        {
            sui.SetHostingWindow(reinterpret_cast<uint64_t>(*_hostingHwnd));
        }

        // GH#8767 - let unhandled keys in the SUI try to run commands too.
        sui.KeyDown({ get_weak(), &TerminalPage::_KeyDownHandler });

        sui.OpenJson([weakThis{ get_weak() }](auto&& /*s*/, winrt::Microsoft::Terminal::Settings::Model::SettingsTarget e) {
            if (auto page{ weakThis.get() })
            {
                page->_LaunchSettings(e);
            }
        });

        sui.ShowDialogRequested([weakThis{ get_weak() }](auto&&, const ContentDialog& dialog) -> safe_void_coroutine {
            if (const auto page = weakThis.get())
            {
                if (const auto presenter = page->DialogPresenter())
                {
                    co_await presenter.ShowDialog(dialog);
                }
            }
        });

        sui.ShowLoadWarningsDialog([weakThis{ get_weak() }](auto&& /*s*/, const Windows::Foundation::Collections::IVectorView<winrt::Microsoft::Terminal::Settings::Model::SettingsLoadWarnings>& warnings) {
            if (auto page{ weakThis.get() })
            {
                page->ShowLoadWarningsDialog.raise(*page, warnings);
            }
        });

        return *settingsContent;
    }

    // Method Description:
    // - Creates a settings UI tab and focuses it. If there's already a settings UI tab open,
    //   just focus the existing one.
    // Arguments:
    // - <none>
    // Return Value:
    // - <none>
    void TerminalPage::OpenSettingsUI()
    {
        // If we're holding the settings tab's switch command, don't create a new one, switch to the existing one.
        if (!_settingsTab)
        {
            // Create the tab
            auto resultPane = std::make_shared<Pane>(_makeSettingsContent());
            _settingsTab = _CreateNewTabFromPane(resultPane);
        }
        else
        {
            if (_GetFocusedTab() == _settingsTab)
            {
                if (!_commandPaletteIs(Visibility::Visible))
                {
                    _FocusCurrentTab(false);
                }
            }
            else
            {
                FocusTab(_settingsTab);
            }
        }
    }

    // Method Description:
    // - Returns a com_ptr to the implementation type of the given tab if it's a Tab.
    //   If the tab is not a TerminalTab, returns nullptr.
    // Arguments:
    // - tab: the projected type of a Tab
    // Return Value:
    // - If the tab is a TerminalTab, a com_ptr to the implementation type.
    //   If the tab is not a TerminalTab, nullptr
    winrt::com_ptr<Tab> TerminalPage::_GetTabImpl(const TerminalApp::Tab& tab)
    {
        winrt::com_ptr<Tab> tabImpl;
        tabImpl.copy_from(winrt::get_self<Tab>(tab));
        return tabImpl;
    }

    // Method Description:
    // - Computes the delta for scrolling the tab's viewport.
    // Arguments:
    // - scrollDirection - direction (up / down) to scroll
    // - rowsToScroll - the number of rows to scroll
    // Return Value:
    // - delta - Signed delta, where a negative value means scrolling up.
    int TerminalPage::_ComputeScrollDelta(ScrollDirection scrollDirection, const uint32_t rowsToScroll)
    {
        return scrollDirection == ScrollUp ? -1 * rowsToScroll : rowsToScroll;
    }

    // Method Description:
    // - Reads system settings for scrolling (based on the step of the mouse scroll).
    // Upon failure fallbacks to default.
    // Return Value:
    // - The number of rows to scroll or a magic value of WHEEL_PAGESCROLL
    // indicating that we need to scroll an entire view height
    uint32_t TerminalPage::_ReadSystemRowsToScroll()
    {
        uint32_t systemRowsToScroll;
        if (!SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, &systemRowsToScroll, 0))
        {
            LOG_LAST_ERROR();

            // If SystemParametersInfoW fails, which it shouldn't, fall back to
            // Windows' default value.
            return DefaultRowsToScroll;
        }

        return systemRowsToScroll;
    }

    // Method Description:
    // - Displays a dialog stating the "Touch Keyboard and Handwriting Panel
    //   Service" is disabled.
    void TerminalPage::ShowKeyboardServiceWarning() const
    {
        if (!_IsMessageDismissed(InfoBarMessage::KeyboardServiceWarning))
        {
            if (const auto keyboardServiceWarningInfoBar = FindName(L"KeyboardServiceWarningInfoBar").try_as<MUX::Controls::InfoBar>())
            {
                keyboardServiceWarningInfoBar.IsOpen(true);
            }
        }
    }

    // Function Description:
    // - Helper function to get the OS-localized name for the "Touch Keyboard
    //   and Handwriting Panel Service". If we can't open up the service for any
    //   reason, then we'll just return the service's key, "TabletInputService".
    // Return Value:
    // - The OS-localized name for the TabletInputService
    winrt::hstring _getTabletServiceName()
    {
        wil::unique_schandle hManager{ OpenSCManagerW(nullptr, nullptr, 0) };

        if (LOG_LAST_ERROR_IF(!hManager.is_valid()))
        {
            return winrt::hstring{ TabletInputServiceKey };
        }

        DWORD cchBuffer = 0;
        const auto ok = GetServiceDisplayNameW(hManager.get(), TabletInputServiceKey.data(), nullptr, &cchBuffer);

        // Windows 11 doesn't have a TabletInputService.
        // (It was renamed to TextInputManagementService, because people kept thinking that a
        // service called "tablet-something" is system-irrelevant on PCs and can be disabled.)
        if (ok || GetLastError() != ERROR_INSUFFICIENT_BUFFER)
        {
            return winrt::hstring{ TabletInputServiceKey };
        }

        std::wstring buffer;
        cchBuffer += 1; // Add space for a null
        buffer.resize(cchBuffer);

        if (LOG_LAST_ERROR_IF(!GetServiceDisplayNameW(hManager.get(),
                                                      TabletInputServiceKey.data(),
                                                      buffer.data(),
                                                      &cchBuffer)))
        {
            return winrt::hstring{ TabletInputServiceKey };
        }
        return winrt::hstring{ buffer };
    }

    // Method Description:
    // - Return the fully-formed warning message for the
    //   "KeyboardServiceDisabled" InfoBar. This InfoBar is used to warn the user
    //   if the keyboard service is disabled, and uses the OS localization for
    //   the service's actual name. It's bound to the bar in XAML.
    // Return Value:
    // - The warning message, including the OS-localized service name.
    winrt::hstring TerminalPage::KeyboardServiceDisabledText()
    {
        const auto serviceName{ _getTabletServiceName() };
        const auto text{ RS_fmt(L"KeyboardServiceWarningText", serviceName) };
        return winrt::hstring{ text };
    }

    // Method Description:
    // - Update the RequestedTheme of the specified FrameworkElement and all its
    //   Parent elements. We need to do this so that we can actually theme all
    //   of the elements of the TeachingTip. See GH#9717
    // Arguments:
    // - element: The TeachingTip to set the theme on.
    // Return Value:
    // - <none>
    void TerminalPage::_UpdateTeachingTipTheme(winrt::Windows::UI::Xaml::FrameworkElement element)
    {
        auto theme{ _settings.GlobalSettings().CurrentTheme() };
        auto requestedTheme{ theme.RequestedTheme() };
        while (element)
        {
            element.RequestedTheme(requestedTheme);
            element = element.Parent().try_as<winrt::Windows::UI::Xaml::FrameworkElement>();
        }
    }

    // Method Description:
    // - Display the name and ID of this window in a TeachingTip. If the window
    //   has no name, the name will be presented as "<unnamed-window>".
    // - This can be invoked by either:
    //   * An identifyWindow action, that displays the info only for the current
    //     window
    //   * An identifyWindows action, that displays the info for all windows.
    // Arguments:
    // - <none>
    // Return Value:
    // - <none>
    void TerminalPage::IdentifyWindow()
    {
        // If we haven't ever loaded the TeachingTip, then do so now and
        // create the toast for it.
        if (_windowIdToast == nullptr)
        {
            if (auto tip{ FindName(L"WindowIdToast").try_as<MUX::Controls::TeachingTip>() })
            {
                _windowIdToast = std::make_shared<Toast>(tip);
                // IsLightDismissEnabled == true is bugged and poorly interacts with multi-windowing.
                // It causes the tip to be immediately dismissed when another tip is opened in another window.
                tip.IsLightDismissEnabled(false);
                // Make sure to use the weak ref when setting up this callback.
                tip.Closed({ get_weak(), &TerminalPage::_FocusActiveControl });
            }
        }
        _UpdateTeachingTipTheme(WindowIdToast().try_as<winrt::Windows::UI::Xaml::FrameworkElement>());

        if (_windowIdToast != nullptr)
        {
            _windowIdToast->Open();
        }
    }

    void TerminalPage::ShowTerminalWorkingDirectory()
    {
        // If we haven't ever loaded the TeachingTip, then do so now and
        // create the toast for it.
        if (_windowCwdToast == nullptr)
        {
            if (auto tip{ FindName(L"WindowCwdToast").try_as<MUX::Controls::TeachingTip>() })
            {
                _windowCwdToast = std::make_shared<Toast>(tip);
                // Make sure to use the weak ref when setting up this
                // callback.
                tip.Closed({ get_weak(), &TerminalPage::_FocusActiveControl });
            }
        }
        _UpdateTeachingTipTheme(WindowCwdToast().try_as<winrt::Windows::UI::Xaml::FrameworkElement>());

        if (_windowCwdToast != nullptr)
        {
            _windowCwdToast->Open();
        }
    }

    // Method Description:
    // - Called when the user hits the "Ok" button on the WindowRenamer TeachingTip.
    // - Will raise an event that will bubble up to the monarch, asking if this
    //   name is acceptable.
    //   - we'll eventually get called back in TerminalPage::WindowName(hstring).
    // Arguments:
    // - <unused>
    // Return Value:
    // - <none>
    void TerminalPage::_WindowRenamerActionClick(const IInspectable& /*sender*/,
                                                 const IInspectable& /*eventArgs*/)
    {
        auto newName = WindowRenamerTextBox().Text();
        _RequestWindowRename(newName);
    }

    void TerminalPage::_RequestWindowRename(const winrt::hstring& newName)
    {
        auto request = winrt::make<implementation::RenameWindowRequestedArgs>(newName);
        // The WindowRenamer is _not_ a Toast - we want it to stay open until
        // the user dismisses it.
        if (WindowRenamer())
        {
            WindowRenamer().IsOpen(false);
        }
        RenameWindowRequested.raise(*this, request);
        // We can't just use request.Successful here, because the handler might
        // (will) be handling this asynchronously, so when control returns to
        // us, this hasn't actually been handled yet. We'll get called back in
        // RenameFailed if this fails.
        //
        // Theoretically we could do a IAsyncOperation<RenameWindowResult> kind
        // of thing with co_return winrt::make<RenameWindowResult>(false).
    }

    // Method Description:
    // - Used to track if the user pressed enter with the renamer open. If we
    //   immediately focus it after hitting Enter on the command palette, then
    //   the Enter keydown will dismiss the command palette and open the
    //   renamer, and then the enter keyup will go to the renamer. So we need to
    //   make sure both a down and up go to the renamer.
    // Arguments:
    // - e: the KeyRoutedEventArgs describing the key that was released
    // Return Value:
    // - <none>
    void TerminalPage::_WindowRenamerKeyDown(const IInspectable& /*sender*/,
                                             const winrt::Windows::UI::Xaml::Input::KeyRoutedEventArgs& e)
    {
        const auto key = e.OriginalKey();
        if (key == Windows::System::VirtualKey::Enter)
        {
            _renamerPressedEnter = true;
        }
    }

    // Method Description:
    // - Manually handle Enter and Escape for committing and dismissing a window
    //   rename. This is highly similar to the TabHeaderControl's KeyUp handler.
    // Arguments:
    // - e: the KeyRoutedEventArgs describing the key that was released
    // Return Value:
    // - <none>
    void TerminalPage::_WindowRenamerKeyUp(const IInspectable& sender,
                                           const winrt::Windows::UI::Xaml::Input::KeyRoutedEventArgs& e)
    {
        const auto key = e.OriginalKey();
        if (key == Windows::System::VirtualKey::Enter && _renamerPressedEnter)
        {
            // User is done making changes, close the rename box
            _WindowRenamerActionClick(sender, nullptr);
        }
        else if (key == Windows::System::VirtualKey::Escape)
        {
            // User wants to discard the changes they made
            WindowRenamerTextBox().Text(_WindowProperties.WindowName());
            WindowRenamer().IsOpen(false);
            _renamerPressedEnter = false;
        }
    }

    // Method Description:
    // - This function stops people from duplicating the base profile, because
    //   it gets ~ ~ weird ~ ~ when they do. Remove when TODO GH#5047 is done.
    Profile TerminalPage::GetClosestProfileForDuplicationOfProfile(const Profile& profile) const noexcept
    {
        if (profile == _settings.ProfileDefaults())
        {
            return _settings.FindProfile(_settings.GlobalSettings().DefaultProfile());
        }
        return profile;
    }

    // Function Description:
    // - Helper to launch a new WT instance elevated. It'll do this by spawning
    //   a helper process, that will ask the shell to elevate the process for
    //   us. This might cause a UAC prompt. The elevation is performed on a
    //   background thread, as to not block the UI thread.
    // Arguments:
    // - newTerminalArgs: A NewTerminalArgs describing the terminal instance
    //   that should be spawned. The Profile should be filled in with the GUID
    //   of the profile we want to launch.
    // Return Value:
    // - <none>
    // Important: Don't take the param by reference, since we'll be doing work
    // on another thread.
    void TerminalPage::_OpenElevatedWT(NewTerminalArgs newTerminalArgs)
    {
        // BODGY
        //
        // We're going to construct the commandline we want, then toss it to a
        // helper process called `elevate-shim.exe` that happens to live next to
        // us. elevate-shim.exe will be the one to call ShellExecute with the
        // args that we want (to elevate the given profile).
        //
        // We can't be the one to call ShellExecute ourselves. ShellExecute
        // requires that the calling process stays alive until the child is
        // spawned. However, in the case of something like `wt -p
        // AlwaysElevateMe`, then the original WT will try to ShellExecute a new
        // wt.exe (elevated) and immediately exit, preventing ShellExecute from
        // successfully spawning the elevated WT.

        std::filesystem::path exePath = wil::GetModuleFileNameW<std::wstring>(nullptr);
        exePath.replace_filename(L"elevate-shim.exe");

        // Build the commandline to pass to wt for this set of NewTerminalArgs
        auto cmdline{
            fmt::format(FMT_COMPILE(L"new-tab {}"), newTerminalArgs.ToCommandline())
        };

        wil::unique_process_information pi;
        STARTUPINFOW si{};
        si.cb = sizeof(si);

        LOG_IF_WIN32_BOOL_FALSE(CreateProcessW(exePath.c_str(),
                                               cmdline.data(),
                                               nullptr,
                                               nullptr,
                                               FALSE,
                                               0,
                                               nullptr,
                                               nullptr,
                                               &si,
                                               &pi));

        // TODO: GH#8592 - It may be useful to pop a Toast here in the original
        // Terminal window informing the user that the tab was opened in a new
        // window.
    }

    // Method Description:
    // - If the requested settings want us to elevate this new terminal
    //   instance, and we're not currently elevated, then open the new terminal
    //   as an elevated instance (using _OpenElevatedWT). Does nothing if we're
    //   already elevated, or if the control settings don't want to be elevated.
    // Arguments:
    // - newTerminalArgs: The NewTerminalArgs for this terminal instance
    // - controlSettings: The constructed TerminalSettingsCreateResult for this Terminal instance
    // - profile: The Profile we're using to launch this Terminal instance
    // Return Value:
    // - true iff we tossed this request to an elevated window. Callers can use
    //   this result to early-return if needed.
    bool TerminalPage::_maybeElevate(const NewTerminalArgs& newTerminalArgs,
                                     const Settings::TerminalSettingsCreateResult& controlSettings,
                                     const Profile& profile)
    {
        // When duplicating a tab there aren't any newTerminalArgs.
        if (!newTerminalArgs)
        {
            return false;
        }

        if (newTerminalArgs.NativeAgentProviderId().empty())
        {
            newTerminalArgs.NativeAgentProviderId(winrt::hstring{
                ::Microsoft::Terminal::Settings::Model::AgentRegistry::CanonicalNativeAgentProviderId(
                    std::wstring_view{ profile.AgentProfileId() }) });
        }
        if (newTerminalArgs.NativeAgentProviderId().empty())
        {
            const auto resume = ::Microsoft::Terminal::AgentPaneRestore::ParseResumeCommandline(newTerminalArgs.Commandline());
            if (!resume.agent.empty())
            {
                newTerminalArgs.NativeAgentProviderId(winrt::hstring{ resume.agent });
            }
        }
        if (!newTerminalArgs.NativeAgentProviderId().empty())
        {
            namespace Registry = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
            namespace Policy = ::Microsoft::Terminal::Settings::Model::AgentPolicy;
            const auto provider = newTerminalArgs.NativeAgentProviderId();
            const auto id = Registry::CanonicalNativeAgentProviderId(std::wstring_view{ provider });
            THROW_HR_IF(E_INVALIDARG, id.empty());
            Policy::Reload();
            THROW_HR_IF(E_ACCESSDENIED, !Registry::IsNativeAgentProviderAllowed(id, *Policy::_GetSnapshot()));
            newTerminalArgs.NativeAgentProviderId(winrt::hstring{ id });
        }

        const auto defaultSettings = controlSettings.DefaultSettings();

        // If we don't even want to elevate we can return early.
        // If we're already elevated we can also return, because it doesn't get any more elevated than that.
        if (!defaultSettings->Elevate() || IsRunningElevated())
        {
            return false;
        }

        // Manually set the Profile of the NewTerminalArgs to the guid we've
        // resolved to. If there was a profile in the NewTerminalArgs, this
        // will be that profile's GUID. If there wasn't, then we'll use
        // whatever the default profile's GUID is.
        newTerminalArgs.Profile(::Microsoft::Console::Utils::GuidToString(profile.Guid()));
        newTerminalArgs.StartingDirectory(_evaluatePathForCwd(defaultSettings->StartingDirectory()));
        if (!newTerminalArgs.NativeAgentSessionId().empty())
        {
            newTerminalArgs.Commandline(winrt::hstring{ ::Microsoft::Terminal::AgentProfiles::ResumeCommand(profile, newTerminalArgs.NativeAgentSessionId(), true) });
            newTerminalArgs.NativeAgentSessionId(L"");
        }
        _OpenElevatedWT(newTerminalArgs);
        return true;
    }

    // Method Description:
    // - Handles the change of connection state.
    // If the connection state is failure show information bar suggesting to configure termination behavior
    // (unless user asked not to show this message again)
    // Arguments:
    // - sender: the ICoreState instance containing the connection state
    // Return Value:
    // - <none>
    safe_void_coroutine TerminalPage::_ConnectionStateChangedHandler(const IInspectable& sender, const IInspectable& /*args*/)
    {
        if (const auto coreState{ sender.try_as<winrt::Microsoft::Terminal::Control::ICoreState>() })
        {
            const auto newConnectionState = coreState.ConnectionState();
            const auto weak = get_weak();
            co_await wil::resume_foreground(Dispatcher());
            const auto strong = weak.get();
            if (!strong)
            {
                co_return;
            }

            _adjustProcessPriorityThrottled->Run();

            if (newConnectionState == ConnectionState::Failed && !_IsMessageDismissed(InfoBarMessage::CloseOnExitInfo))
            {
                if (const auto infoBar = FindName(L"CloseOnExitInfoBar").try_as<MUX::Controls::InfoBar>())
                {
                    infoBar.IsOpen(true);
                }
            }
        }
    }

    // Method Description:
    // - Persists the user's choice not to show information bar guiding to configure termination behavior.
    // Then hides this information buffer.
    // Arguments:
    // - <none>
    // Return Value:
    // - <none>
    void TerminalPage::_CloseOnExitInfoDismissHandler(const IInspectable& /*sender*/, const IInspectable& /*args*/) const
    {
        _DismissMessage(InfoBarMessage::CloseOnExitInfo);
        if (const auto infoBar = FindName(L"CloseOnExitInfoBar").try_as<MUX::Controls::InfoBar>())
        {
            infoBar.IsOpen(false);
        }
    }

    // Method Description:
    // - Persists the user's choice not to show information bar warning about "Touch keyboard and Handwriting Panel Service" disabled
    // Then hides this information buffer.
    // Arguments:
    // - <none>
    // Return Value:
    // - <none>
    void TerminalPage::_KeyboardServiceWarningInfoDismissHandler(const IInspectable& /*sender*/, const IInspectable& /*args*/) const
    {
        _DismissMessage(InfoBarMessage::KeyboardServiceWarning);
        if (const auto infoBar = FindName(L"KeyboardServiceWarningInfoBar").try_as<MUX::Controls::InfoBar>())
        {
            infoBar.IsOpen(false);
        }
    }

    // Method Description:
    // - Checks whether information bar message was dismissed earlier (in the application state)
    // Arguments:
    // - message: message to look for in the state
    // Return Value:
    // - true, if the message was dismissed
    bool TerminalPage::_IsMessageDismissed(const InfoBarMessage& message)
    {
        if (const auto dismissedMessages{ ApplicationState::SharedInstance().DismissedMessages() })
        {
            for (const auto& dismissedMessage : dismissedMessages)
            {
                if (dismissedMessage == message)
                {
                    return true;
                }
            }
        }
        return false;
    }

    // Method Description:
    // - Persists the user's choice to dismiss information bar message (in application state)
    // Arguments:
    // - message: message to dismiss
    // Return Value:
    // - <none>
    void TerminalPage::_DismissMessage(const InfoBarMessage& message)
    {
        const auto applicationState = ApplicationState::SharedInstance();
        std::vector<InfoBarMessage> messages;

        if (const auto values = applicationState.DismissedMessages())
        {
            messages.resize(values.Size());
            values.GetMany(0, messages);
        }

        if (std::none_of(messages.begin(), messages.end(), [&](const auto& m) { return m == message; }))
        {
            messages.emplace_back(message);
        }

        applicationState.DismissedMessages(std::move(messages));
    }

    void TerminalPage::_updateThemeColors()
    {
        _updateThemeColors(Windows::UI::ViewManagement::AccessibilitySettings{}.HighContrast());
    }

    void TerminalPage::_updateThemeColors(const bool highContrast)
    {
        if (_settings == nullptr)
        {
            return;
        }

        const auto theme = _settings.GlobalSettings().CurrentTheme();
        auto requestedTheme{ theme.RequestedTheme() };

        {
            _updatePaneResources(requestedTheme);

            for (const auto& tab : _tabs)
            {
                if (auto tabImpl{ _GetTabImpl(tab) })
                {
                    // The root pane will propagate the theme change to all its children.
                    if (const auto& rootPane{ tabImpl->GetRootPane() })
                    {
                        rootPane->UpdateResources(_paneResources);
                    }
                }
            }
        }

        const auto res = Application::Current().Resources();

        // High contrast must bypass explicit Light/Dark and custom tab-row backgrounds.
        const auto tabViewBackgroundKey = winrt::box_value(L"TabViewBackground");
        const auto backgroundSolidBrush = highContrast ?
                                              res.Lookup(box_value(L"SystemColorButtonFaceColorBrush")).as<Media::SolidColorBrush>() :
                                              ThemeLookup(res, requestedTheme, tabViewBackgroundKey).as<Media::SolidColorBrush>();

        til::color bgColor = backgroundSolidBrush.Color();

        Media::Brush terminalBrush{ nullptr };
        if (const auto tab{ _GetFocusedTabImpl() })
        {
            if (const auto& pane{ tab->GetActivePane() })
            {
                if (const auto& lastContent{ pane->GetLastFocusedContent() })
                {
                    terminalBrush = lastContent.BackgroundBrush();
                }
            }
        }

        // GH#19604: Get the theme's tabRow color to use as the acrylic tint.
        const auto tabRowBg{ theme.TabRow() ? (_activated ? theme.TabRow().Background() :
                                                            theme.TabRow().UnfocusedBackground()) :
                                              ThemeColor{ nullptr } };

        if (highContrast)
        {
            TitlebarBrush(backgroundSolidBrush);
        }
        else if (_settings.GlobalSettings().UseAcrylicInTabRow() && (_activated || _settings.GlobalSettings().EnableUnfocusedAcrylic()))
        {
            if (tabRowBg)
            {
                bgColor = ThemeColor::ColorFromBrush(tabRowBg.Evaluate(res, terminalBrush, true));
            }

            auto acrylicBrush = TitlebarBrush().try_as<Media::AcrylicBrush>();
            if (!acrylicBrush ||
                acrylicBrush.BackgroundSource() != Media::AcrylicBackgroundSource::Backdrop ||
                acrylicBrush.FallbackColor() != bgColor ||
                acrylicBrush.TintColor() != bgColor ||
                acrylicBrush.TintOpacity() != 0.5)
            {
                acrylicBrush = Media::AcrylicBrush();
                acrylicBrush.BackgroundSource(Media::AcrylicBackgroundSource::Backdrop);
                acrylicBrush.FallbackColor(bgColor);
                acrylicBrush.TintColor(bgColor);
                acrylicBrush.TintOpacity(0.5);
            }

            TitlebarBrush(acrylicBrush);
        }
        else if (tabRowBg)
        {
            const auto themeBrush{ tabRowBg.Evaluate(res, terminalBrush, true) };
            bgColor = ThemeColor::ColorFromBrush(themeBrush);
            // If the tab content returned nullptr for the terminalBrush, we
            // _don't_ want to use it as the tab row background. We want to just
            // use the default tab row background.
            TitlebarBrush(themeBrush ? themeBrush : backgroundSolidBrush);
        }
        else
        {
            // Nothing was set in the theme - fall back to our original `TabViewBackground` color.
            TitlebarBrush(backgroundSolidBrush);
        }

        _tabStrip.Background(TitlebarBrush());

        if (!_hasTitlebarHost)
        {
            _tabRow.Background(TitlebarBrush());
        }
        else
        {
            _tabRow.Background(Media::SolidColorBrush{ Windows::UI::Colors::Transparent() });
        }

        // Second: Update the colors of our individual TabViewItems. This
        // applies tab.background to the tabs via Tab::ThemeColor.
        //
        // Do this second, so that we already know the bgColor of the titlebar.
        {
            const auto tabBackground = theme.Tab() ? theme.Tab().Background() : nullptr;
            const auto tabUnfocusedBackground = theme.Tab() ? theme.Tab().UnfocusedBackground() : nullptr;
            for (const auto& tab : _tabs)
            {
                winrt::com_ptr<Tab> tabImpl;
                tabImpl.copy_from(winrt::get_self<Tab>(tab));
                tabImpl->ThemeColor(tabBackground, tabUnfocusedBackground, bgColor);
            }
        }
        // Update the new tab button to have better contrast with the new color.
        // In theory, it would be convenient to also change these for the
        // inactive tabs as well, but we're leaving that as a follow up.
        _SetNewTabButtonColor(bgColor, bgColor);

        // Third: the window frame. This is basically the same logic as the tab row background.
        // We'll set our `FrameBrush` property, for the window to later use.
        const auto windowTheme{ theme.Window() };
        if (auto windowFrame{ windowTheme ? (_activated ? windowTheme.Frame() :
                                                          windowTheme.UnfocusedFrame()) :
                                            ThemeColor{ nullptr } })
        {
            const auto themeBrush{ windowFrame.Evaluate(res, terminalBrush, true) };
            FrameBrush(themeBrush);
        }
        else
        {
            // Nothing was set in the theme - fall back to null. The window will
            // use that as an indication to use the default window frame.
            FrameBrush(nullptr);
        }

        // #348: Each agent-pane title bar follows that pane's own background
        // color (its coordinator profile), not the tab's effective color. The
        // window-level bottom bar remains fixed black.
        {
            constexpr auto lightnessThreshold = 0.6f;
            // Given a background color, produce an opaque background brush plus
            // a legible foreground brush (black/white by luminance — the same
            // way tabs choose their font color, see Tab::_ApplyTabColorOnUIThread).
            // Opacity is forced to 255 so the title bar is a solid fill.
            const auto brushesFor = [lightnessThreshold](const til::color c) {
                const til::color opaque{ c.r, c.g, c.b, 255 };
                const auto fg = ColorFix::GetLightness(opaque) >= lightnessThreshold ?
                                    winrt::Windows::UI::Colors::Black() :
                                    winrt::Windows::UI::Colors::White();
                return std::pair{ Media::SolidColorBrush{ static_cast<winrt::Windows::UI::Color>(opaque) },
                                  Media::SolidColorBrush{ fg } };
            };

            // Helper: resolve an agent pane's own background color (visible or
            // stashed — FindAgentPaneContent finds hidden panes too).
            const auto agentPaneColor = [](const winrt::TerminalApp::AgentPaneContent& agent) -> std::optional<til::color> {
                if (agent)
                {
                    if (const auto b = agent.BackgroundBrush())
                    {
                        const til::color color{ ThemeColor::ColorFromBrush(b) };
                        if (color.a != 0)
                        {
                            return color;
                        }
                    }
                }
                return std::nullopt;
            };

            // Cache so an agent pane created later (mid-session, before the
            // next theme refresh) can be themed at construction time. The tab
            // row is only a temporary fallback until its pane brush is ready.
            const auto [fallbackBackground, fallbackForeground] = brushesFor(bgColor);
            _agentBarBackgroundBrush = fallbackBackground;
            _agentBarForegroundBrush = fallbackForeground;

            // Each tab's agent-pane top bar follows ITS OWN pane's background
            // (so it is stable regardless of which pane is focused), falling
            // back to the tab-row color only if the pane has no brush yet.
            for (const auto& tab : _tabs)
            {
                if (const auto tabImpl{ _GetTabImpl(tab) })
                {
                    if (const auto agentContent = tabImpl->FindAgentPaneContent())
                    {
                        if (const auto agentImpl = winrt::get_self<implementation::AgentPaneContent>(agentContent))
                        {
                            const til::color agentColor = agentPaneColor(agentContent).value_or(bgColor);
                            const auto [agentBackground, agentForeground] = brushesFor(agentColor);
                            agentImpl->ApplyThemeColors(agentBackground, agentForeground);
                        }
                    }
                }
            }
        }
    }

    // Function Description:
    // - Attempts to load some XAML resources that Panes will need. This includes:
    //   * The Color they'll use for active Panes's borders - SystemAccentColor
    //   * The Brush they'll use for inactive Panes - TabViewBackground (to match the
    //     color of the titlebar)
    // Arguments:
    // - requestedTheme: this should be the currently active Theme for the app
    // Return Value:
    // - <none>
    void TerminalPage::_updatePaneResources(const winrt::Windows::UI::Xaml::ElementTheme& requestedTheme)
    {
        const auto res = Application::Current().Resources();
        const auto accentColorKey = winrt::box_value(L"SystemAccentColor");
        if (res.HasKey(accentColorKey))
        {
            const auto colorFromResources = ThemeLookup(res, requestedTheme, accentColorKey);
            // If SystemAccentColor is _not_ a Color for some reason, use
            // Transparent as the color, so we don't do this process again on
            // the next pane (by leaving s_focusedBorderBrush nullptr)
            auto actualColor = winrt::unbox_value_or<Color>(colorFromResources, Colors::Black());
            _paneResources.focusedBorderBrush = SolidColorBrush(actualColor);
        }
        else
        {
            // DON'T use Transparent here - if it's "Transparent", then it won't
            // be able to hittest for clicks, and then clicking on the border
            // will eat focus.
            _paneResources.focusedBorderBrush = SolidColorBrush{ Colors::Black() };
        }

        const auto unfocusedBorderBrushKey = winrt::box_value(L"UnfocusedBorderBrush");
        if (res.HasKey(unfocusedBorderBrushKey))
        {
            // MAKE SURE TO USE ThemeLookup, so that we get the correct resource for
            // the requestedTheme, not just the value from the resources (which
            // might not respect the settings' requested theme)
            auto obj = ThemeLookup(res, requestedTheme, unfocusedBorderBrushKey);
            _paneResources.unfocusedBorderBrush = obj.try_as<winrt::Windows::UI::Xaml::Media::SolidColorBrush>();
        }
        else
        {
            // DON'T use Transparent here - if it's "Transparent", then it won't
            // be able to hittest for clicks, and then clicking on the border
            // will eat focus.
            _paneResources.unfocusedBorderBrush = SolidColorBrush{ Colors::Black() };
        }

        const auto broadcastColorKey = winrt::box_value(L"BroadcastPaneBorderColor");
        if (res.HasKey(broadcastColorKey))
        {
            // MAKE SURE TO USE ThemeLookup
            auto obj = ThemeLookup(res, requestedTheme, broadcastColorKey);
            _paneResources.broadcastBorderBrush = obj.try_as<winrt::Windows::UI::Xaml::Media::SolidColorBrush>();
        }
        else
        {
            // DON'T use Transparent here - if it's "Transparent", then it won't
            // be able to hittest for clicks, and then clicking on the border
            // will eat focus.
            _paneResources.broadcastBorderBrush = SolidColorBrush{ Colors::Black() };
        }

        const auto agentColorKey = winrt::box_value(L"AgentPaneBorderColor");
        if (res.HasKey(agentColorKey))
        {
            auto obj = ThemeLookup(res, requestedTheme, agentColorKey);
            _paneResources.agentFocusedBorderBrush = obj.try_as<winrt::Windows::UI::Xaml::Media::SolidColorBrush>();
        }
        else
        {
            _paneResources.agentFocusedBorderBrush = SolidColorBrush{ Colors::Black() };
        }
    }

    void TerminalPage::_adjustProcessPriority() const
    {
        // Windowing is single-threaded, so this will not cause a race condition.
        static uint64_t s_lastUpdateHash{ 0 };
        static bool s_supported{ true };

        if (!s_supported || !_hostingHwnd.has_value())
        {
            return;
        }

        std::array<HANDLE, 32> processes;
        auto it = processes.begin();
        const auto end = processes.end();

        auto&& appendFromControl = [&](auto&& control) {
            if (it == end)
            {
                return;
            }
            if (control)
            {
                if (const auto conn{ control.Connection() })
                {
                    if (const auto pty{ conn.try_as<winrt::Microsoft::Terminal::TerminalConnection::ConptyConnection>() })
                    {
                        if (const uint64_t process{ pty.RootProcessHandle() }; process != 0)
                        {
                            *it++ = reinterpret_cast<HANDLE>(process);
                        }
                    }
                }
            }
        };

        auto&& appendFromTab = [&](auto&& tabImpl) {
            if (const auto pane{ tabImpl->GetRootPane() })
            {
                pane->WalkTree([&](auto&& child) {
                    if (const auto& control{ child->GetTerminalControl() })
                    {
                        appendFromControl(control);
                    }
                });
            }
        };

        if (!_activated)
        {
            // When a window is out of focus, we want to attach all of the processes
            // under it to the window so they all go into the background at the same time.
            for (auto&& tab : _tabs)
            {
                if (auto tabImpl{ _GetTabImpl(tab) })
                {
                    appendFromTab(tabImpl);
                }
            }
        }
        else
        {
            // When a window is in focus, propagate our foreground boost (if we have one)
            // to current all panes in the current tab.
            if (auto tabImpl{ _GetFocusedTabImpl() })
            {
                appendFromTab(tabImpl);
            }
        }

        const auto count{ gsl::narrow_cast<DWORD>(it - processes.begin()) };
        const auto hash = til::hash((void*)processes.data(), count * sizeof(HANDLE));

        if (hash == s_lastUpdateHash)
        {
            return;
        }

        s_lastUpdateHash = hash;
        const auto hr = TerminalTrySetWindowAssociatedProcesses(_hostingHwnd.value(), count, count ? processes.data() : nullptr);

        if (S_FALSE == hr)
        {
            // Don't bother trying again or logging. The wrapper tells us it's unsupported.
            s_supported = false;
            return;
        }

        TraceLoggingWrite(
            g_hTerminalAppProvider,
            "CalledNewQoSAPI",
            TraceLoggingValue(reinterpret_cast<uintptr_t>(_hostingHwnd.value()), "hwnd"),
            TraceLoggingValue(count),
            TraceLoggingHResult(hr));
#ifdef _DEBUG
        OutputDebugStringW(fmt::format(FMT_COMPILE(L"Submitted {} processes to TerminalTrySetWindowAssociatedProcesses; return=0x{:08x}\n"), count, hr).c_str());
#endif
    }

    void TerminalPage::WindowActivated(const bool activated)
    {
        // Stash if we're activated. Use that when we reload
        // the settings, change active panes, etc.
        _activated = activated;
        _updateThemeColors();

        _adjustProcessPriorityThrottled->Run();

        if (const auto& tab{ _GetFocusedTabImpl() })
        {
            if (const auto status = tab->TabStatus();
                status && status.IsInputBroadcastActive())
            {
                tab->GetRootPane()->WalkTree([activated](const auto& p) {
                    if (const auto& control{ p->GetTerminalControl() })
                    {
                        control.CursorVisibility(activated ?
                                                     Microsoft::Terminal::Control::CursorDisplayState::Shown :
                                                     Microsoft::Terminal::Control::CursorDisplayState::Default);
                    }
                });
            }
        }
    }

    safe_void_coroutine TerminalPage::_ControlCompletionsChangedHandler(const IInspectable sender,
                                                                        const CompletionsChangedEventArgs args)
    {
        // This won't even get hit if the velocity flag is disabled - we gate
        // registering for the event based off of
        // Feature_ShellCompletions::IsEnabled back in _RegisterTerminalEvents

        // User must explicitly opt-in on Preview builds
        if (!_settings.GlobalSettings().EnableShellCompletionMenu())
        {
            co_return;
        }

        // Parse the json string into a collection of actions
        try
        {
            auto commandsCollection = Command::ParsePowerShellMenuComplete(args.MenuJson(),
                                                                           args.ReplacementLength());

            auto weakThis{ get_weak() };
            Dispatcher().RunAsync(CoreDispatcherPriority::Normal, [weakThis, commandsCollection, sender]() {
                // On the UI thread...
                if (const auto& page{ weakThis.get() })
                {
                    // Open the Suggestions UI with the commands from the control
                    page->_OpenSuggestions(sender.try_as<TermControl>(), commandsCollection, SuggestionsMode::Menu, L"");
                }
            });
        }
        CATCH_LOG();
    }

    void TerminalPage::_OpenSuggestions(
        const TermControl& sender,
        IVector<Command> commandsCollection,
        winrt::TerminalApp::SuggestionsMode mode,
        winrt::hstring filterText)

    {
        // ON THE UI THREAD
        assert(Dispatcher().HasThreadAccess());

        if (commandsCollection == nullptr)
        {
            return;
        }
        if (commandsCollection.Size() == 0)
        {
            if (const auto p = SuggestionsElement())
            {
                p.Visibility(Visibility::Collapsed);
            }
            return;
        }

        const auto& control{ sender ? sender : _GetActiveControl() };
        if (!control)
        {
            return;
        }

        const auto& sxnUi{ LoadSuggestionsUI() };

        const auto characterSize{ control.CharacterDimensions() };
        // This is in control-relative space. We'll need to convert it to page-relative space.
        const auto cursorPos{ control.CursorPositionInDips() };
        const auto controlTransform = control.TransformToVisual(this->Root());
        const auto realCursorPos{ controlTransform.TransformPoint({ cursorPos.X, cursorPos.Y }) }; // == controlTransform + cursorPos
        const Windows::Foundation::Size windowDimensions{ gsl::narrow_cast<float>(ActualWidth()), gsl::narrow_cast<float>(ActualHeight()) };

        sxnUi.Open(mode,
                   commandsCollection,
                   filterText,
                   realCursorPos,
                   windowDimensions,
                   characterSize.Height);
    }

    void TerminalPage::_PopulateContextMenu(const TermControl& control,
                                            const MUX::Controls::CommandBarFlyout& menu,
                                            const bool withSelection)
    {
        // withSelection can be used to add actions that only appear if there's
        // selected text, like "search the web"

        if (!control || !menu)
        {
            return;
        }

        // Helper lambda for dispatching an ActionAndArgs onto the
        // ShortcutActionDispatch. Used below to wire up each menu entry to the
        // respective action.

        auto weak = get_weak();
        auto makeCallback = [weak](const ActionAndArgs& actionAndArgs) {
            return [weak, actionAndArgs](auto&&, auto&&) {
                if (auto page{ weak.get() })
                {
                    page->_actionDispatch->DoAction(actionAndArgs);
                }
            };
        };

        auto makeItem = [&makeCallback](const winrt::hstring& label,
                                        const winrt::hstring& icon,
                                        const auto& action,
                                        auto& targetMenu) {
            AppBarButton button{};

            if (!icon.empty())
            {
                auto iconElement = UI::IconPathConverter::IconWUX(icon);
                Automation::AutomationProperties::SetAccessibilityView(iconElement, Automation::Peers::AccessibilityView::Raw);
                button.Icon(iconElement);
            }

            button.Label(label);
            button.Click(makeCallback(action));
            targetMenu.SecondaryCommands().Append(button);
        };

        auto makeMenuItem = [](const winrt::hstring& label,
                               const winrt::hstring& icon,
                               const auto& subMenu,
                               auto& targetMenu) {
            AppBarButton button{};

            if (!icon.empty())
            {
                auto iconElement = UI::IconPathConverter::IconWUX(icon);
                Automation::AutomationProperties::SetAccessibilityView(iconElement, Automation::Peers::AccessibilityView::Raw);
                button.Icon(iconElement);
            }

            button.Label(label);
            button.Flyout(subMenu);
            targetMenu.SecondaryCommands().Append(button);
        };

        auto makeContextItem = [&makeCallback](const winrt::hstring& label,
                                               const winrt::hstring& icon,
                                               const winrt::hstring& tooltip,
                                               const auto& action,
                                               const auto& subMenu,
                                               auto& targetMenu) {
            AppBarButton button{};

            if (!icon.empty())
            {
                auto iconElement = UI::IconPathConverter::IconWUX(icon);
                Automation::AutomationProperties::SetAccessibilityView(iconElement, Automation::Peers::AccessibilityView::Raw);
                button.Icon(iconElement);
            }

            button.Label(label);
            button.Click(makeCallback(action));
            WUX::Controls::ToolTipService::SetToolTip(button, box_value(tooltip));
            button.ContextFlyout(subMenu);
            targetMenu.SecondaryCommands().Append(button);
        };

        const auto focusedProfile = _GetFocusedTabImpl()->GetFocusedProfile();
        auto separatorItem = AppBarSeparator{};
        auto activeProfiles = _settings.ActiveProfiles();
        auto activeProfileCount = gsl::narrow_cast<int>(activeProfiles.Size());
        MUX::Controls::CommandBarFlyout splitPaneMenu{};

        // Wire up each item to the action that should be performed. By actually
        // connecting these to actions, we ensure the implementation is
        // consistent. This also leaves room for customizing this menu with
        // actions in the future.

        makeItem(RS_(L"DuplicateTabText"), L"\xF5ED", ActionAndArgs{ ShortcutAction::DuplicateTab, nullptr }, menu);

        const auto splitPaneRightText = RS_(L"SplitPaneRightText");
        const auto splitPaneDownText = RS_(L"SplitPaneDownText");
        const auto splitPaneUpText = RS_(L"SplitPaneUpText");
        const auto splitPaneLeftText = RS_(L"SplitPaneLeftText");
        const auto splitPaneToolTipText = RS_(L"SplitPaneToolTipText");
        makeItem(RS_(L"SplitPaneText"), L"\xF246",
                 ActionAndArgs{ ShortcutAction::SplitPane, SplitPaneArgs{ SplitType::Profile } }, splitPaneMenu);

        // GetFocusedProfile can return null if no child of the focused tab
        // was the last control to be focused (e.g. transient focus states).
        // Skip the "duplicate current pane" entries when that happens —
        // calling .Name()/.Icon() on a null IProfile crashes with AV in
        // consume_*<IProfile>::Icon().
        if (focusedProfile)
        {
            const auto focusedProfileName = focusedProfile.Name();
            const auto focusedProfileIcon = focusedProfile.Icon().Resolved();
            const auto splitPaneDuplicateText = RS_(L"SplitPaneDuplicateText") + L" " + focusedProfileName; // SplitPaneDuplicateText

            MUX::Controls::CommandBarFlyout splitPaneContextMenu{};
            makeItem(splitPaneRightText, focusedProfileIcon, ActionAndArgs{ ShortcutAction::SplitPane, SplitPaneArgs{ SplitType::Duplicate, SplitDirection::Right, .5, nullptr } }, splitPaneContextMenu);
            makeItem(splitPaneDownText, focusedProfileIcon, ActionAndArgs{ ShortcutAction::SplitPane, SplitPaneArgs{ SplitType::Duplicate, SplitDirection::Down, .5, nullptr } }, splitPaneContextMenu);
            makeItem(splitPaneUpText, focusedProfileIcon, ActionAndArgs{ ShortcutAction::SplitPane, SplitPaneArgs{ SplitType::Duplicate, SplitDirection::Up, .5, nullptr } }, splitPaneContextMenu);
            makeItem(splitPaneLeftText, focusedProfileIcon, ActionAndArgs{ ShortcutAction::SplitPane, SplitPaneArgs{ SplitType::Duplicate, SplitDirection::Left, .5, nullptr } }, splitPaneContextMenu);

            makeContextItem(splitPaneDuplicateText, focusedProfileIcon, splitPaneToolTipText, ActionAndArgs{ ShortcutAction::SplitPane, SplitPaneArgs{ SplitType::Duplicate, SplitDirection::Automatic, .5, nullptr } }, splitPaneContextMenu, splitPaneMenu);

            // Separator between the "duplicate current" group and the per-profile list.
            splitPaneMenu.SecondaryCommands().Append(AppBarSeparator{});
        }

        for (auto profileIndex = 0; profileIndex < activeProfileCount; profileIndex++)
        {
            const auto profile = activeProfiles.GetAt(profileIndex);
            const auto profileName = profile.Name();
            const auto profileIcon = profile.Icon().Resolved();

            NewTerminalArgs args{};
            args.Profile(profileName);

            MUX::Controls::CommandBarFlyout splitPaneContextMenu{};
            makeItem(splitPaneRightText, profileIcon, ActionAndArgs{ ShortcutAction::SplitPane, SplitPaneArgs{ SplitType::Manual, SplitDirection::Right, .5, args } }, splitPaneContextMenu);
            makeItem(splitPaneDownText, profileIcon, ActionAndArgs{ ShortcutAction::SplitPane, SplitPaneArgs{ SplitType::Manual, SplitDirection::Down, .5, args } }, splitPaneContextMenu);
            makeItem(splitPaneUpText, profileIcon, ActionAndArgs{ ShortcutAction::SplitPane, SplitPaneArgs{ SplitType::Manual, SplitDirection::Up, .5, args } }, splitPaneContextMenu);
            makeItem(splitPaneLeftText, profileIcon, ActionAndArgs{ ShortcutAction::SplitPane, SplitPaneArgs{ SplitType::Manual, SplitDirection::Left, .5, args } }, splitPaneContextMenu);

            makeContextItem(profileName, profileIcon, splitPaneToolTipText, ActionAndArgs{ ShortcutAction::SplitPane, SplitPaneArgs{ SplitType::Manual, SplitDirection::Automatic, .5, args } }, splitPaneContextMenu, splitPaneMenu);
        }

        makeMenuItem(RS_(L"SplitPaneText"), L"\xF246", splitPaneMenu, menu);

        // Only add pane-specific commands if there are multiple panes.
        if (_GetFocusedTabImpl()->GetLeafPaneCount() > 1)
        {
            MUX::Controls::CommandBarFlyout swapPaneMenu{};
            const auto rootPane = _GetFocusedTabImpl()->GetRootPane();
            const auto mruPanes = _GetFocusedTabImpl()->GetMruPanes();
            auto activePane = _GetFocusedTabImpl()->GetActivePane();
            rootPane->WalkTree([&](auto p) {
                if (const auto& c{ p->GetTerminalControl() })
                {
                    if (c == control)
                    {
                        activePane = p;
                    }
                }
            });

            if (auto neighbor = rootPane->NavigateDirection(activePane, FocusDirection::Down, mruPanes))
            {
                makeItem(RS_(L"SwapPaneDownText"), neighbor->GetProfile().Icon().Resolved(), ActionAndArgs{ ShortcutAction::SwapPane, SwapPaneArgs{ FocusDirection::Down } }, swapPaneMenu);
            }

            if (auto neighbor = rootPane->NavigateDirection(activePane, FocusDirection::Right, mruPanes))
            {
                makeItem(RS_(L"SwapPaneRightText"), neighbor->GetProfile().Icon().Resolved(), ActionAndArgs{ ShortcutAction::SwapPane, SwapPaneArgs{ FocusDirection::Right } }, swapPaneMenu);
            }

            if (auto neighbor = rootPane->NavigateDirection(activePane, FocusDirection::Up, mruPanes))
            {
                makeItem(RS_(L"SwapPaneUpText"), neighbor->GetProfile().Icon().Resolved(), ActionAndArgs{ ShortcutAction::SwapPane, SwapPaneArgs{ FocusDirection::Up } }, swapPaneMenu);
            }

            if (auto neighbor = rootPane->NavigateDirection(activePane, FocusDirection::Left, mruPanes))
            {
                makeItem(RS_(L"SwapPaneLeftText"), neighbor->GetProfile().Icon().Resolved(), ActionAndArgs{ ShortcutAction::SwapPane, SwapPaneArgs{ FocusDirection::Left } }, swapPaneMenu);
            }

            makeMenuItem(RS_(L"SwapPaneText"), L"\xF1CB", swapPaneMenu, menu);

            makeItem(RS_(L"TogglePaneZoomText"), L"\xE8A3", ActionAndArgs{ ShortcutAction::TogglePaneZoom, nullptr }, menu);
            makeItem(RS_(L"CloseOtherPanesText"), L"\xE89F", ActionAndArgs{ ShortcutAction::CloseOtherPanes, nullptr }, menu);
            if constexpr (PaneDismissActionsEnabled)
            {
                makeItem(RS_(L"PaneClose"), L"\xE89F", ActionAndArgs{ ShortcutAction::ClosePane, nullptr }, menu);
            }
        }

        if (control.ConnectionState() >= ConnectionState::Closed)
        {
            makeItem(RS_(L"RestartConnectionText"), L"\xE72C", ActionAndArgs{ ShortcutAction::RestartConnection, nullptr }, menu);
        }

        if (withSelection)
        {
            makeItem(RS_(L"SearchWebText"), L"\xF6FA", ActionAndArgs{ ShortcutAction::SearchForText, nullptr }, menu);
        }

        makeItem(RS_(L"TabClose"), L"\xE711", ActionAndArgs{ ShortcutAction::CloseTab, CloseTabArgs{ _GetFocusedTabIndex().value() } }, menu);
    }

    void TerminalPage::_PopulateQuickFixMenu(const TermControl& control,
                                             const Controls::MenuFlyout& menu)
    {
        if (!control || !menu)
        {
            return;
        }

        // Helper lambda for dispatching a SendInput ActionAndArgs onto the
        // ShortcutActionDispatch. Used below to wire up each menu entry to the
        // respective action. Then clear the quick fix menu.
        auto weak = get_weak();
        auto makeCallback = [weak](const hstring& suggestion) {
            return [weak, suggestion](auto&&, auto&&) {
                if (auto page{ weak.get() })
                {
                    const auto actionAndArgs = ActionAndArgs{ ShortcutAction::SendInput, SendInputArgs{ hstring{ L"\u0003" } + suggestion } };
                    page->_actionDispatch->DoAction(actionAndArgs);
                    if (auto ctrl = page->_GetActiveControl())
                    {
                        ctrl.ClearQuickFix();
                    }

                    TraceLoggingWrite(
                        g_hTerminalAppProvider,
                        "QuickFixSuggestionUsed",
                        TraceLoggingDescription("Event emitted when a winget suggestion from is used"),
                        TraceLoggingValue("QuickFixMenu", "Source"),
                        TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                        TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));
                }
            };
        };

        // Wire up each item to the action that should be performed. By actually
        // connecting these to actions, we ensure the implementation is
        // consistent. This also leaves room for customizing this menu with
        // actions in the future.

        menu.Items().Clear();
        const auto quickFixes = control.CommandHistory().QuickFixes();
        for (const auto& qf : quickFixes)
        {
            MenuFlyoutItem item{};

            auto iconElement = UI::IconPathConverter::IconWUX(L"\ue74c");
            Automation::AutomationProperties::SetAccessibilityView(iconElement, Automation::Peers::AccessibilityView::Raw);
            item.Icon(iconElement);

            item.Text(qf);
            item.Click(makeCallback(qf));
            ToolTipService::SetToolTip(item, box_value(qf));
            menu.Items().Append(item);
        }
    }

    // Rebuild the workspace flyout contents. Called every time the flyout opens
    // so it reflects the current set of persisted workspaces.
    void TerminalPage::_PopulateWorkspaceFlyout()
    {
        if (!_workspaceFlyout)
        {
            return;
        }

        _workspaceFlyout.Items().Clear();

        // --- "Name / Rename this window" ---
        {
            MenuFlyoutItem item{};
            item.Text(_WindowProperties.WindowName().empty() ? RS_(L"NameThisWindowMenuItem") : RS_(L"RenameThisWindowMenuItem"));

            auto iconElement = UI::IconPathConverter::IconWUX(L"\uE8AC"); // Rename glyph
            Automation::AutomationProperties::SetAccessibilityView(iconElement, Automation::Peers::AccessibilityView::Raw);
            item.Icon(iconElement);

            item.Click([weakThis{ get_weak() }](auto&&, auto&&) {
                if (auto page{ weakThis.get() })
                {
                    page->_actionDispatch->DoAction(ActionAndArgs{ ShortcutAction::OpenWindowRenamer, nullptr });
                }
            });
            _workspaceFlyout.Items().Append(item);
        }

        // --- Gather open window info first so we can filter workspaces ---
        const auto windowListReq{ winrt::make<WindowListRequest>() };
        RequestWindowList.raise(*this, windowListReq);
        const auto windowEntries = windowListReq.Entries();

        std::set<winrt::hstring> openWindowNames;
        if (windowEntries)
        {
            for (const auto& entry : windowEntries)
            {
                const auto& name = entry.Name();
                if (!name.empty())
                {
                    openWindowNames.emplace(name);
                }
            }
        }

        // --- Saved workspaces section (only those not currently open) ---
        // Collect workspace names that aren't currently open so we can show
        // them both as top-level "open" items and inside the delete sub-menu.
        const auto workspaces = ApplicationState::SharedInstance().AllPersistedWorkspaces();
        if (workspaces && workspaces.Size() > 0)
        {
            bool addedSeparator = false;

            for (const auto& pair : workspaces)
            {
                const auto name = pair.Key();

                // Skip workspaces that correspond to a currently-open window.
                if (openWindowNames.contains(name))
                {
                    continue;
                }

                if (!addedSeparator)
                {
                    _workspaceFlyout.Items().Append(MenuFlyoutSeparator{});
                    addedSeparator = true;
                }

                MenuFlyoutItem item{};
                item.Text(name);

                auto iconElement = UI::IconPathConverter::IconWUX(L"\uE8F1"); // SwitchApps glyph
                Automation::AutomationProperties::SetAccessibilityView(iconElement, Automation::Peers::AccessibilityView::Raw);
                item.Icon(iconElement);

                item.Click([weakThis{ get_weak() }, name](auto&&, auto&&) {
                    if (auto page{ weakThis.get() })
                    {
                        page->_OpenWorkspaceWindow(name);
                    }
                });

                // Right-click to delete: attach a context flyout with a
                // "Delete workspace?" item that opens a confirmation dialog.
                {
                    WUX::Controls::MenuFlyout deleteFlyout{};
                    deleteFlyout.Placement(WUX::Controls::Primitives::FlyoutPlacementMode::BottomEdgeAlignedRight);

                    WUX::Controls::MenuFlyoutItem deleteItem{};
                    deleteItem.Text(RS_(L"DeleteWorkspaceMenuItem"));

                    auto trashIcon = UI::IconPathConverter::IconWUX(L"\xE74D"); // Delete  glyph

                    deleteItem.Click([weakThis{ get_weak() }, name](auto&&, auto&&) -> safe_void_coroutine {
                        auto page{ weakThis.get() };
                        if (!page)
                        {
                            co_return;
                        }

                        // Build and show a confirmation ContentDialog.
                        ContentDialog dialog{};
                        dialog.Title(winrt::box_value(winrt::hstring{ RS_fmt(L"ConfirmDeleteWorkspaceTitle", name) }));
                        dialog.Content(winrt::box_value(winrt::hstring{ RS_fmt(L"ConfirmDeleteWorkspaceBody", name) }));
                        dialog.PrimaryButtonText(RS_(L"ConfirmDeleteWorkspaceDelete"));
                        dialog.CloseButtonText(RS_(L"ConfirmDeleteWorkspaceCancel"));
                        dialog.DefaultButton(ContentDialogButton::Close);

                        if (auto presenter{ page->_dialogPresenter.get() })
                        {
                            const auto result = co_await presenter.ShowDialog(dialog);
                            // Re-check after co_await
                            page = weakThis.get();
                            if (!page)
                            {
                                co_return;
                            }
                            if (result == ContentDialogResult::Primary)
                            {
                                ApplicationState::SharedInstance().RemoveWorkspace(name);
                                page->_PopulateWorkspaceFlyout();
                            }
                        }
                    });

                    deleteFlyout.Items().Append(deleteItem);
                    WUX::Controls::Primitives::FlyoutBase::SetAttachedFlyout(item, deleteFlyout);
                    item.ContextRequested([item](auto&&, auto&&) {
                        WUX::Controls::Primitives::FlyoutBase::ShowAttachedFlyout(item);
                    });
                }

                _workspaceFlyout.Items().Append(item);
            }
        }

        // --- Open windows section ---
        if (windowEntries && windowEntries.Size() > 0)
        {
            _workspaceFlyout.Items().Append(MenuFlyoutSeparator{});

            const auto thisWindowId = _WindowProperties.WindowId();

            for (const auto& entry : windowEntries)
            {
                const auto id = entry.Id();
                const auto& name = entry.Name();

                winrt::hstring displayText;
                if (name.empty())
                {
                    displayText = winrt::hstring{ RS_fmt(L"WindowListUnnamedEntry", id) };
                }
                else
                {
                    displayText = winrt::hstring{ fmt::format(FMT_COMPILE(L"#{}: {}"), id, name) };
                }

                MenuFlyoutItem item{};
                item.Text(displayText);

                if (id == thisWindowId)
                {
                    auto iconElement = UI::IconPathConverter::IconWUX(L"\uE73E"); // CheckMark glyph
                    Automation::AutomationProperties::SetAccessibilityView(iconElement, Automation::Peers::AccessibilityView::Raw);
                    item.Icon(iconElement);
                    item.IsEnabled(false);
                }
                else
                {
                    auto iconElement = UI::IconPathConverter::IconWUX(L"\uE737"); // ChromeRestore glyph
                    Automation::AutomationProperties::SetAccessibilityView(iconElement, Automation::Peers::AccessibilityView::Raw);
                    item.Icon(iconElement);

                    item.Click([weakThis{ get_weak() }, id](auto&&, auto&&) {
                        if (auto page{ weakThis.get() })
                        {
                            page->SummonWindowByIdRequested.raise(*page, winrt::make<SummonWindowByIdRequestedArgs>(id));
                        }
                    });
                }

                _workspaceFlyout.Items().Append(item);
            }
        }
    }

    // Handler for our WindowProperties's PropertyChanged event. We'll use this
    // to pop the "Identify Window" toast when the user renames our window.
    void TerminalPage::_windowPropertyChanged(const IInspectable& /*sender*/, const WUX::Data::PropertyChangedEventArgs& args)
    {
        if (args.PropertyName() != L"WindowName")
        {
            return;
        }

        // Keep the workspace dropdown label in sync with the window name.
        // Use raw WindowName() so clearing the name hides the text.
        _tabRow.WorkspaceName(_WindowProperties.WindowName());

        // DON'T display the confirmation if this is the name we were
        // given on startup!
        if (_startupState == StartupState::Initialized)
        {
            IdentifyWindow();
        }
    }

    void TerminalPage::_onTabDragStarting(const winrt::Microsoft::UI::Xaml::Controls::TabView& sender,
                                          const winrt::Microsoft::UI::Xaml::Controls::TabViewTabDragStartingEventArgs& e)
    {
        if (_changingTabLayout || !_IsActiveTabControl(sender))
        {
            e.Cancel(true);
            return;
        }
        _OnTabDragStartingCore(e.Tab(), e.Data());
    }

    // Spec A §4.2: TabStrip's TabDragStarting uses custom args
    // (TabStripDragStartingEventArgs). Both wrappers unpack the TabViewItem +
    // DataPackage and dispatch to the shared core.
    void TerminalPage::_OnTabStripDragStarting(const winrt::Windows::Foundation::IInspectable& sender,
                                               const TerminalApp::TabStripDragStartingEventArgs& e)
    {
        if (_changingTabLayout ||
            !_IsActiveTabControl(sender) ||
            _IsCollapsedVerticalRail() ||
            _IsTabListPositionOperationBlocked())
        {
            e.Cancel(true);
            return;
        }
        _TabDragStarted(sender, nullptr);
        if (const auto tab = e.Tab())
        {
            _OnTabDragStartingCore(tab, e.Data());
        }
    }

    void TerminalPage::_OnTabDragStartingCore(const MUX::Controls::TabViewItem& eventTab,
                                              const winrt::Windows::ApplicationModel::DataTransfer::DataPackage& data)
    {
        // Get the tab impl from this event.
        const auto tabBase = _GetTabByTabViewItem(eventTab);
        if (!tabBase)
        {
            return;
        }
        winrt::com_ptr<Tab> tabImpl;
        tabImpl.copy_from(winrt::get_self<Tab>(tabBase));
        if (tabImpl)
        {
            // First: stash the tab we started dragging.
            // We're going to be asked for this.
            _stashed.draggedTab = tabImpl;

            // Stash the offset from where we started the drag to the
            // tab's origin. We'll use that offset in the future to help
            // position the dropped window.
            const auto xamlRoot = _isVerticalLayout ? _tabStrip.XamlRoot() : eventTab.XamlRoot();
            const auto rasterizationScale = xamlRoot ? xamlRoot.RasterizationScale() : 1.0;
            const auto inverseScale = 1.0f / static_cast<float>(rasterizationScale);
            POINT cursorPos;
            GetCursorPos(&cursorPos);
            ScreenToClient(*_hostingHwnd, &cursorPos);
            _stashed.dragOffset.X = cursorPos.x * inverseScale;
            _stashed.dragOffset.Y = cursorPos.y * inverseScale;

            // Into the DataPackage, let's stash our own window ID.
            const auto id{ _WindowProperties.WindowId() };

            // Get our PID
            const auto pid{ GetCurrentProcessId() };

            data.Properties().Insert(L"windowId", winrt::box_value(id));
            data.Properties().Insert(L"pid", winrt::box_value<uint32_t>(pid));
            data.RequestedOperation(DataPackageOperation::Move);

            // The next thing that will happen:
            //  * Another TerminalPage will get a TabStripDragOver, then get a
            //    TabStripDrop
            //    * This will be handled by the _other_ page asking the monarch
            //      to ask us to send our content to them.
            //  * We'll get a TabDroppedOutside to indicate that this tab was
            //    dropped _not_ on a TabView.
            //    * This will be handled by _onTabDroppedOutside, which will
            //      raise a MoveContent (to a new window) event.
        }
    }

    void TerminalPage::_onTabStripDragOver(const winrt::Windows::Foundation::IInspectable& sender,
                                           const winrt::Windows::UI::Xaml::DragEventArgs& e)
    {
        if (_changingTabLayout || !_IsActiveTabControl(sender))
        {
            e.AcceptedOperation(DataPackageOperation::None);
            return;
        }
        if (_IsCollapsedVerticalRail() || _IsTabListPositionOperationBlocked())
        {
            e.AcceptedOperation(DataPackageOperation::None);
            e.Handled(true);
            return;
        }

        // We must mark that we can accept the drag/drop. The system will never
        // call TabStripDrop on us if we don't indicate that we're willing.
        const auto& props{ e.DataView().Properties() };
        if (props.HasKey(L"windowId") &&
            props.HasKey(L"pid") &&
            (winrt::unbox_value_or<uint32_t>(props.TryLookup(L"pid"), 0u) == GetCurrentProcessId()))
        {
            e.AcceptedOperation(DataPackageOperation::Move);
        }

        // You may think to yourself, this is a great place to increase the
        // width of the TabView artificially, to make room for the new tab item.
        // However, we'll never get a message that the tab left the tab view
        // (without being dropped). So there's no good way to resize back down.
    }

    // Method Description:
    // - Called on the TARGET of a tab drag/drop. We'll unpack the DataPackage
    //   to find who the tab came from. We'll then ask the Monarch to ask the
    //   sender to move that tab to us.
    void TerminalPage::_onTabStripDrop(winrt::Windows::Foundation::IInspectable sender,
                                       winrt::Windows::UI::Xaml::DragEventArgs e)
    {
        if (_changingTabLayout ||
            !_IsActiveTabControl(sender) ||
            _IsCollapsedVerticalRail() ||
            _IsTabListPositionOperationBlocked())
        {
            e.AcceptedOperation(DataPackageOperation::None);
            e.Handled(true);
            return;
        }

        // Get the PID and make sure it is the same as ours.
        if (const auto& pidObj{ e.DataView().Properties().TryLookup(L"pid") })
        {
            const auto pid{ winrt::unbox_value_or<uint32_t>(pidObj, 0u) };
            if (pid != GetCurrentProcessId())
            {
                // The PID doesn't match ours. We can't handle this drop.
                return;
            }
        }
        else
        {
            // No PID? We can't handle this drop. Bail.
            return;
        }

        const auto& windowIdObj{ e.DataView().Properties().TryLookup(L"windowId") };
        if (windowIdObj == nullptr)
        {
            // No windowId? Bail.
            return;
        }
        const uint64_t src{ winrt::unbox_value<uint64_t>(windowIdObj) };

        // Figure out where in the tab strip we're dropping this tab. Add that
        // index to the request. This is largely taken from the WinUI sample
        // app.

        // First we need to get the position in the List to drop to.
        // Route the iteration + container lookup through the layout-aware
        // helpers so vertical strips (Spec A) compute drop indices correctly
        // on the Y axis. The container-cast is FrameworkElement so it works
        // for TabView (returns TabViewItem) and TabStrip (returns ListViewItem
        // wrapping the TabViewItem) alike.
        auto index = -1;
        const auto count = _tabItems().Size();
        for (uint32_t i = 0; i < count; ++i)
        {
            const auto container = _isVerticalLayout ? _tabStrip.ContainerFromIndex(i) : _tabView.ContainerFromIndex(i);
            if (const auto& element{ container.try_as<winrt::Windows::UI::Xaml::FrameworkElement>() })
            {
                const auto pos = e.GetPosition(element);
                const auto axisPos = _isVerticalLayout ? pos.Y : pos.X;
                const auto axisDim = _isVerticalLayout ? element.ActualHeight() : element.ActualWidth();
                // If the drag point is on the near half of the item, insert here.
                if (axisPos < axisDim / 2)
                {
                    index = i;
                    break;
                }
            }
        }

        // ListView handles same-window vertical reordering internally. The
        // TabStrip synchronizes the resulting descriptor index back to the
        // canonical tab collections when the drag completes.
        if (_isVerticalLayout && src == _WindowProperties.WindowId())
        {
            e.AcceptedOperation(DataPackageOperation::Move);
            e.Handled(true);
            return;
        }

        // `this` is safe to use
        const auto request = winrt::make_self<RequestReceiveContentArgs>(src, _WindowProperties.WindowId(), index);

        // This will go up to the monarch, who will then dispatch the request
        // back down to the source TerminalPage, who will then perform a
        // RequestMoveContent to move their tab to us.
        RequestReceiveContent.raise(*this, *request);
    }

    // Method Description:
    // - This is called on the drag/drop SOURCE TerminalPage, when the monarch has
    //   requested that we send our tab to another window. We'll need to
    //   serialize the tab, and send it to the monarch, who will then send it to
    //   the destination window.
    // - Fortunately, sending the tab is basically just a MoveTab action, so we
    //   can largely reuse that.
    void TerminalPage::SendContentToOther(winrt::TerminalApp::RequestReceiveContentArgs args)
    {
        if (_IsCollapsedVerticalRail() || _IsTabListPositionOperationBlocked())
        {
            return;
        }

        // validate that we're the source window of the tab in this request
        if (args.SourceWindow() != _WindowProperties.WindowId())
        {
            return;
        }
        if (!_stashed.draggedTab)
        {
            return;
        }

        _sendDraggedTabToWindow(winrt::to_hstring(args.TargetWindow()), args.TabIndex(), std::nullopt);
    }

    void TerminalPage::_onTabDroppedOutside(winrt::IInspectable sender,
                                            winrt::MUX::Controls::TabViewTabDroppedOutsideEventArgs /*e*/)
    {
        if (_changingTabLayout || !_IsActiveTabControl(sender))
        {
            return;
        }
        _OnTabDroppedOutsideCore();
    }

    // Spec A §4.2: TabStrip's TabDroppedOutside uses custom args
    // (TabStripDroppedOutsideEventArgs); the body doesn't use them either.
    void TerminalPage::_OnTabStripDroppedOutside(const winrt::Windows::Foundation::IInspectable& sender,
                                                 const TerminalApp::TabStripDroppedOutsideEventArgs& /*e*/)
    {
        if (_changingTabLayout ||
            !_IsActiveTabControl(sender) ||
            _IsCollapsedVerticalRail() ||
            _IsTabListPositionOperationBlocked())
        {
            return;
        }
        _OnTabDroppedOutsideCore();
    }

    void TerminalPage::_OnTabDroppedOutsideCore()
    {
        // Get the current pointer point from the CoreWindow
        const auto& pointerPoint{ CoreWindow::GetForCurrentThread().PointerPosition() };

        // This is called when a tab FROM OUR WINDOW was dropped outside the
        // tabview. We already know which tab was being dragged. We'll just
        // invoke a moveTab action with the target window being -1. That will
        // force the creation of a new window.

        if (!_stashed.draggedTab)
        {
            return;
        }

        // We need to convert the pointer point to a point that we can use
        // to position the new window. We'll use the drag offset from before
        // so that the tab in the new window is positioned so that it's
        // basically still directly under the cursor.

        // -1 is the magic number for "new window"
        // 0 as the tab index, because we don't care. It's making a new window. It'll be the only tab.
        const winrt::Windows::Foundation::Point adjusted = {
            pointerPoint.X - _stashed.dragOffset.X,
            pointerPoint.Y - _stashed.dragOffset.Y,
        };
        _sendDraggedTabToWindow(winrt::hstring{ L"-1" }, 0, adjusted);
    }

    void TerminalPage::_sendDraggedTabToWindow(const winrt::hstring& windowId,
                                               const uint32_t tabIndex,
                                               std::optional<winrt::Windows::Foundation::Point> dragPoint)
    {
        const auto keepAlive = get_strong();
        auto startupActions = _stashed.draggedTab->BuildStartupActions(BuildStartupKind::Content);
        const auto tab = _stashed.draggedTab;
        _MoveContent(std::move(startupActions), windowId, tabIndex, tab, tab->GetRootPane(), dragPoint);
    }

    /// <summary>
    /// Creates a sub flyout menu for profile items in the split button menu that when clicked will show a menu item for
    /// Run as Administrator
    /// </summary>
    /// <param name="profileIndex">The index for the profileMenuItem</param>
    /// <returns>MenuFlyout that will show when the context is request on a profileMenuItem</returns>
    WUX::Controls::MenuFlyout TerminalPage::_CreateRunAsAdminFlyout(int profileIndex)
    {
        // Create the MenuFlyout and set its placement
        WUX::Controls::MenuFlyout profileMenuItemFlyout{};
        profileMenuItemFlyout.Placement(WUX::Controls::Primitives::FlyoutPlacementMode::BottomEdgeAlignedRight);

        // Create the menu item and an icon to use in the menu
        WUX::Controls::MenuFlyoutItem runAsAdminItem{};
        WUX::Controls::FontIcon adminShieldIcon{};

        adminShieldIcon.Glyph(L"\xEA18");
        adminShieldIcon.FontFamily(Media::FontFamily{ L"Segoe Fluent Icons, Segoe MDL2 Assets" });

        runAsAdminItem.Icon(adminShieldIcon);
        runAsAdminItem.Text(RS_(L"RunAsAdminFlyout/Text"));

        // Click handler for the flyout item
        runAsAdminItem.Click([profileIndex, weakThis{ get_weak() }](auto&&, auto&&) {
            if (auto page{ weakThis.get() })
            {
                TraceLoggingWrite(
                    g_hTerminalAppProvider,
                    "NewTabMenuItemElevateSubmenuItemClicked",
                    TraceLoggingDescription("Event emitted when the elevate submenu item from the new tab menu is invoked"),
                    TraceLoggingValue(page->NumberOfTabs(), "TabCount", "The count of tabs currently opened in this window"),
                    TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                    TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));

                NewTerminalArgs args{ profileIndex };
                args.Elevate(true);
                page->_OpenNewTerminalViaDropdown(args);
            }
        });

        profileMenuItemFlyout.Items().Append(runAsAdminItem);

        return profileMenuItemFlyout;
    }
}
