// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once
#include "Pane.h"
#include "AutofixState.h"
#include "ColorPickupFlyout.h"
#include "../RichTabProvider/ProviderBroker.h"
#include "Tab.h"
#include "Tab.g.h"

// fwdecl unittest classes
namespace TerminalAppLocalTests
{
    class TabTests;
};

namespace winrt::TerminalApp::implementation
{
    struct Tab : TabT<Tab>
    {
    public:
        Tab(std::shared_ptr<Pane> rootPane, winrt::hstring stableId = {});

        // Called after construction to perform the necessary setup, which relies on weak_ptr
        void Initialize();

        winrt::Microsoft::Terminal::Control::TermControl GetActiveTerminalControl() const;
        winrt::Microsoft::Terminal::Settings::Model::Profile GetFocusedProfile() const noexcept;
        winrt::TerminalApp::IPaneContent GetActiveContent() const;

        void Focus(winrt::Windows::UI::Xaml::FocusState focusState);
        bool IsFocused() const noexcept { return _focused(); }

        void Scroll(const int delta);

        std::shared_ptr<Pane> DetachRoot();
        std::shared_ptr<Pane> TakeRootForTransfer();
        std::shared_ptr<Pane> DetachPane();
        std::shared_ptr<Pane> DetachPane(const std::shared_ptr<Pane>& pane);
        void AttachPane(std::shared_ptr<Pane> pane, std::shared_ptr<Pane> anchor = nullptr,
                        winrt::Microsoft::Terminal::Settings::Model::SplitDirection direction = winrt::Microsoft::Terminal::Settings::Model::SplitDirection::Automatic);
        bool SwapPanePositions(const std::shared_ptr<Pane>& source, const std::shared_ptr<Pane>& target);

        void AttachColorPicker(winrt::TerminalApp::ColorPickupFlyout& colorPicker, const winrt::Windows::UI::Xaml::FrameworkElement& anchor);

        std::pair<std::shared_ptr<Pane>, std::shared_ptr<Pane>> SplitPane(winrt::Microsoft::Terminal::Settings::Model::SplitDirection splitType,
                                                                          const float splitSize,
                                                                          std::shared_ptr<Pane> newPane);

        std::pair<std::shared_ptr<Pane>, std::shared_ptr<Pane>> SplitPaneAtRoot(winrt::Microsoft::Terminal::Settings::Model::SplitDirection splitType,
                                                                                std::shared_ptr<Pane> newPane,
                                                                                float splitSize = 0.5f,
                                                                                bool animate = true);

        void ToggleSplitOrientation();
        void UpdateIcon(const winrt::hstring& iconPath, const winrt::Microsoft::Terminal::Settings::Model::IconStyle iconStyle);
        void HideIcon(const bool hide);

        void ShowBellIndicator(const bool show);
        void RaiseBellIndicator();
        void ActivateBellIndicatorTimer();

        float CalcSnappedDimension(const bool widthOrHeight, const float dimension) const;
        std::optional<winrt::Microsoft::Terminal::Settings::Model::SplitDirection> PreCalculateCanSplit(winrt::Microsoft::Terminal::Settings::Model::SplitDirection splitType,
                                                                                                        const float splitSize,
                                                                                                        winrt::Windows::Foundation::Size availableSpace) const;

        bool ResizePane(const winrt::Microsoft::Terminal::Settings::Model::ResizeDirection& direction);
        bool NavigateFocus(const winrt::Microsoft::Terminal::Settings::Model::FocusDirection& direction);
        bool SwapPane(const winrt::Microsoft::Terminal::Settings::Model::FocusDirection& direction);
        bool FocusPane(const uint32_t id);
        void PreparePaneFocus(const uint32_t id);

        void UpdateSettings(const winrt::Microsoft::Terminal::Settings::Model::CascadiaSettings& settings);
        void UpdateTitle();
        void SetRichTabPresentation(const std::optional<::Microsoft::Terminal::RichTab::Provider::Presentation>& presentation);
        struct VerticalProgramHover
        {
            winrt::hstring summary;
            winrt::hstring paneTitle;
            winrt::hstring details;
            bool operator==(const VerticalProgramHover&) const = default;
        };
        void SetProgramStatusPresentation(const winrt::hstring& text, const winrt::hstring& details, std::vector<Pane::TaskbarStateWithContentId> states, std::string_view status = "Idle", bool visible = true, std::optional<VerticalProgramHover> hover = std::nullopt);
        void SetUnreadAgentActivity(bool unread, bool needsAttention = false);

        void Close();
        void Shutdown();
        void ClosePane();

        void SetTabText(winrt::hstring title);
        winrt::hstring GetTabText() const;
        winrt::hstring ToolTipTextForKeyChord(const winrt::hstring& keyChord);
        winrt::hstring ToolTipBody();
        winrt::Windows::UI::Xaml::Controls::TextBlock ToolTipContentForKeyChord(const winrt::hstring& keyChord);
        void RefreshToolTip();
        void ResetTabText();
        void ActivateTabRenamer();
        void CancelTabRename();
        void SetHeaderResolver(std::function<winrt::TerminalApp::TabHeaderControl(bool)> resolver) { _headerResolver = std::move(resolver); }

        std::optional<winrt::Windows::UI::Color> GetTabColor();
        void SetRuntimeTabColor(const winrt::Windows::UI::Color& color);
        void ResetRuntimeTabColor();

        void UpdateZoom(std::shared_ptr<Pane> newFocus);
        void ToggleZoom();
        bool IsZoomed();
        std::shared_ptr<Pane> GetZoomedPane() const { return _zoomedPane; }
        void EnterZoom();
        void ExitZoom();

        void TogglePaneVisibility();
        void HidePane();
        void ShowPane();
        bool HasHiddenPane() const;
        using PaneAction = ::Microsoft::Terminal::PanePresentation::Action;
        using PaneActivity = ::Microsoft::Terminal::PanePresentation::Activity;
        using PaneVisibility = ::Microsoft::Terminal::PanePresentation::Hidden;
        using VisibilityMap = std::unordered_map<uint64_t, PaneVisibility>;
        bool ApplyPaneVisibility(PaneAction action, uint32_t contentId = 0);
        bool IsChangingPaneVisibility() const noexcept { return _changingPaneVisibility || _reconcilingPaneTree; }
        void SetPaneUI(const winrt::Windows::UI::Xaml::DataTemplate& header,
                       std::function<PaneActivity(const winrt::Microsoft::Terminal::Control::TermControl&)> resolver);
        void UpdatePaneActivity(const std::shared_ptr<Pane>& pane, PaneActivity activity);
        VisibilityMap CapturePaneVisibility(const std::shared_ptr<Pane>& root) const;
        std::shared_ptr<Pane> FindOrdinaryPane(uint32_t contentId) const;
        bool OwnsPane(const std::shared_ptr<Pane>& pane) const;
        size_t OrdinaryPaneCount() const noexcept { return _ordinaryPanes.size(); }
        void RestorePaneVisibility(const VisibilityMap& visibility);
        bool IsVisibleTerminal(const winrt::Microsoft::Terminal::Control::TermControl& control) const;
        til::event<winrt::delegate<uint32_t>> PaneCloseRequested;
        til::event<winrt::delegate<uint32_t, winrt::Windows::UI::Xaml::Input::PointerRoutedEventArgs>> PaneTitlePressed;
        til::event<winrt::delegate<>> SelectedPaneCloseRequested;
        til::event<winrt::delegate<>> PaneRestoreFailed;

        std::vector<Microsoft::Terminal::Settings::Model::ActionAndArgs> BuildStartupActions(BuildStartupKind kind, bool persistAgentPanes = true) const;

        int GetLeafPaneCount() const noexcept;

        void TogglePaneReadOnly();
        void SetPaneReadOnly(const bool readOnlyState);
        void ToggleBroadcastInput();

        std::shared_ptr<Pane> GetActivePane() const;
        winrt::TerminalApp::TaskbarState GetCombinedTaskbarState() const;
        Pane::TaskbarStateWithContentId GetCombinedTaskbarStateWithContentId() const;

        std::shared_ptr<Pane> GetRootPane() const { return _rootPane; }
        std::vector<uint32_t> GetMruPanes() const { return _mruPanes; }
        struct VisiblePaneSnapshot
        {
            uint32_t ContentId{};
            winrt::guid SessionId{};
            winrt::hstring Title;
            winrt::hstring Icon;
            bool IsActive{};
            bool IsAgentPane{};
            uint64_t ProgressState{};
            uint64_t ProgressValue{};
            bool IsHidden{};
            std::weak_ptr<Pane> Source;
        };
        std::vector<VisiblePaneSnapshot> GetVisiblePaneSnapshot(bool includeHidden = false) const;
        std::vector<std::shared_ptr<Pane>> GetPaneCloseScope(uint32_t contentId) const;

        // Returns the AgentPaneContent (if any) hosted in this tab's pane
        // tree. The presence of an AgentPaneContent IS the truth — a tab has
        // an agent pane iff its pane tree contains an AgentPaneContent leaf.
        // No separate flag is tracked: tabs are independently agent-aware.
        winrt::TerminalApp::AgentPaneContent FindAgentPaneContent() const;
        // Returns the Pane node hosting the AgentPaneContent, or nullptr.
        std::shared_ptr<Pane> FindAgentPane() const;
        bool IsAgentTab() const;
        void SetTabListPositionOperationsRestricted(bool restricted, bool tabMoveRestricted)
        {
            _tabListPositionOperationsRestricted = restricted;
            _tabMoveRestricted = tabMoveRestricted;
            _EnableMenuItems();
            _UpdatePinMenuItem();
        }
        void SetTabPointerInteractionRestricted(bool restricted);
        void SetVisibleMoveTargets(std::optional<std::pair<bool, bool>> targets)
        {
            _visibleMoveTargets = targets;
            _EnableMenuItems();
        }

        // Hide the agent pane without detaching it from the tree. The pane
        // stays alive (so TermControl + conpty + wta-helper survive), but
        // its parent split is rewritten so the terminal sibling occupies the
        // full area. Reverse via `RestoreStashedAgentPane`.
        void StashAgentPane();
        // Re-attach a previously stashed agent pane (un-hide). Returns true
        // when a stashed pane was restored. `direction` accepted for API
        // symmetry but currently unused — the parent split keeps its
        // original orientation.
        bool RestoreStashedAgentPane(winrt::Microsoft::Terminal::Settings::Model::SplitDirection direction);
        bool HasStashedAgentPane() const;
        void SuppressAgentPrewarm() noexcept
        {
            _agentPrewarmSuppressed = true;
            _coldDiagnostic.reset();
        }
        auto& ColdDiagnostic() noexcept { return _coldDiagnostic; }
        // Dismissing the overlay never cancels analysis or disables the shortcut.
        bool AutofixHintDismissed() const noexcept { return _autofixHintDismissed; }
        void AutofixHintDismissed(bool value) noexcept { _autofixHintDismissed = value; }
        void AllowAgentPrewarm() noexcept { _agentPrewarmSuppressed = false; }
        bool AgentPrewarmSuppressed() const noexcept { return _agentPrewarmSuppressed; }

        // Runtime-only position selected by `/move`. A missing override means
        // this tab follows the global AgentPanePosition setting.
        void AgentPanePositionOverride(std::optional<winrt::hstring> value) { _agentPanePositionOverride = std::move(value); }
        const std::optional<winrt::hstring>& AgentPanePositionOverride() const noexcept { return _agentPanePositionOverride; }
        winrt::hstring EffectiveAgentPanePosition(const winrt::hstring& globalPosition) const
        {
            return _agentPanePositionOverride.value_or(globalPosition);
        }

        // Override which pane in this tab shows the blue "Agent" chip. Pass
        // a session GUID to pin the chip onto that pane (e.g. while a Send
        // recommendation is selected). Pass std::nullopt to revert to the
        // default behavior, where the chip follows the source-of-agent
        // flag on each pane.
        void SetAgentChipOverride(std::optional<winrt::guid> sessionId);

        enum class AgentOverrideOrigin
        {
            User,
            // Needed to load the saved session, not a user opt-out from Settings.
            Restore,
        };

        // Per-tab AI agent override (runtime-only; not persisted). When set,
        // this tab's agent pane runs the chosen agent/model instead of the
        // global `acpAgent`/`acpModel`. Empty agent id means "follow the
        // global default". Set by the agent-bar chip flyout; consumed by
        // TerminalPage when (re)building this tab's helper. See
        // doc/specs/Multi-window-agent-pane.md §9 (per-pane agent).
        const winrt::hstring& AgentIdOverride() const noexcept { return _agentIdOverride; }
        const winrt::hstring& AgentModelOverride() const noexcept { return _agentModelOverride; }
        const winrt::hstring& AgentCustomCommandOverride() const noexcept { return _agentCustomCommandOverride; }
        const winrt::hstring& AgentSourceOverride() const noexcept { return _agentSourceOverride; }
        const winrt::hstring& AgentWslDistroOverride() const noexcept { return _agentWslDistroOverride; }
        std::optional<winrt::guid> AgentSourceProfileGuid() const noexcept { return _agentSourceProfileGuid; }
        void AgentSourceProfileGuid(const winrt::guid& value) noexcept { _agentSourceProfileGuid = value; }
        bool HasAgentOverride() const noexcept { return !_agentIdOverride.empty(); }
        bool HasExplicitAgentOverride() const noexcept { return HasAgentOverride() && _agentOverrideOrigin == AgentOverrideOrigin::User; }
        bool HasRestoredAgentOverride() const noexcept { return HasAgentOverride() && _agentOverrideOrigin == AgentOverrideOrigin::Restore; }
        AgentOverrideOrigin GetAgentOverrideOrigin() const noexcept { return _agentOverrideOrigin; }
        const winrt::hstring& AgentCurrentId() const noexcept { return _agentCurrentId; }
        void AgentCurrentId(const winrt::hstring& value) { _agentCurrentId = value; }
        void SetAgentOverride(const winrt::hstring& agentId,
                              const winrt::hstring& model,
                              const winrt::hstring& customCommand,
                              const winrt::hstring& source = L"host",
                              const winrt::hstring& wslDistro = {},
                              const AgentOverrideOrigin origin = AgentOverrideOrigin::User)
        {
            _agentIdOverride = agentId;
            _agentModelOverride = model;
            _agentCustomCommandOverride = customCommand;
            _agentSourceOverride = source;
            _agentWslDistroOverride = wslDistro;
            _agentOverrideOrigin = origin;
        }
        void ClearAgentOverride() noexcept
        {
            _agentIdOverride = {};
            _agentModelOverride = {};
            _agentCustomCommandOverride = {};
            _agentSourceOverride = {};
            _agentWslDistroOverride = {};
            _agentOverrideOrigin = AgentOverrideOrigin::User;
        }

        // Stable per-tab identifier (GUID string). Survives tab reordering
        // and is unique across the window's lifetime, unlike the index in
        // _tabs which is reused when tabs close. Used as the tab_id for
        // wta's per-tab TabSession routing.
        const winrt::hstring& StableId() const noexcept { return _stableId; }
        bool CanKeepRunning() const;
        bool KeepRunning() const noexcept { return _keepRunning; }
        const winrt::hstring& KeepRunningTelemetryId() const noexcept { return _keepRunningTelemetryId; }
        void KeepRunning(bool enabled);
        void CopyKeepRunningState(const Tab& source);
        bool IsPinned() const noexcept { return _isPinned; }
        void IsPinned(bool pinned);
        void RestoreKeptTabState(const Tab& source);

        winrt::TerminalApp::TerminalTabStatus TabStatus()
        {
            return _tabStatus;
        }

        void SetDispatch(const winrt::TerminalApp::ShortcutActionDispatch& dispatch);

        void UpdateTabViewIndex(uint32_t idx, uint32_t numTabs, uint32_t pinnedCount);
        void SetActionMap(const Microsoft::Terminal::Settings::Model::IActionMapView& actionMap);
        void SetVerticalTabLayout(bool vertical);

        void ThemeColor(const winrt::Microsoft::Terminal::Settings::Model::ThemeColor& focused,
                        const winrt::Microsoft::Terminal::Settings::Model::ThemeColor& unfocused,
                        const til::color& tabRowColor);

        Microsoft::Terminal::Settings::Model::TabCloseButtonVisibility CloseButtonVisibility();
        void CloseButtonVisibility(Microsoft::Terminal::Settings::Model::TabCloseButtonVisibility visible);

        til::event<winrt::delegate<void()>> RequestFocusActiveControl;
        til::event<winrt::delegate<>> Focused;
        til::typed_event<TerminalApp::Tab, winrt::Microsoft::Terminal::Settings::Model::TabLayout> TabLayoutChangeRequested;
        til::event<winrt::delegate<>> KeepRunningEnabledByUser;
        til::event<winrt::delegate<bool>> PinRequested;

        til::event<winrt::Windows::Foundation::EventHandler<winrt::Windows::Foundation::IInspectable>> Closed;
        til::event<winrt::Windows::Foundation::EventHandler<winrt::Windows::Foundation::IInspectable>> CloseRequested;
        til::property_changed_event PropertyChanged;

        til::typed_event<TerminalApp::TerminalPaneContent> RestartTerminalRequested;

        til::typed_event<TerminalApp::Tab, IInspectable> ActivePaneChanged;
        til::event<winrt::delegate<>> PaneProjectionChanged;
        til::event<winrt::delegate<>> TabColorChanged;
        til::event<winrt::delegate<>> TabRaiseVisualBell;
        til::event<winrt::delegate<winrt::hstring /*title*/, winrt::hstring /*body*/, winrt::TerminalApp::IPaneContent /*content*/>> TabToastNotificationRequested;
        til::typed_event<IInspectable, IInspectable> TaskbarProgressChanged;

        // The TabViewIndex is the index this Tab object resides in TerminalPage's _tabs vector.
        WINRT_PROPERTY(uint32_t, TabViewIndex, 0);
        // The TabViewNumTabs is the number of Tab objects in TerminalPage's _tabs vector.
        WINRT_PROPERTY(uint32_t, TabViewNumTabs, 0);

        WINRT_OBSERVABLE_PROPERTY(winrt::hstring, Title, PropertyChanged.raise);
        WINRT_OBSERVABLE_PROPERTY(winrt::hstring, Icon, PropertyChanged.raise);
        WINRT_OBSERVABLE_PROPERTY(bool, ReadOnly, PropertyChanged.raise, false);
        WINRT_PROPERTY(winrt::Microsoft::UI::Xaml::Controls::TabViewItem, TabViewItem, nullptr);

        WINRT_OBSERVABLE_PROPERTY(winrt::Windows::UI::Xaml::FrameworkElement, Content, PropertyChanged.raise, nullptr);

    private:
        static constexpr double HeaderRenameBoxWidthDefault{ 165 };
        static constexpr double HeaderRenameBoxWidthTitleLength{ std::numeric_limits<double>::infinity() };

        struct ContextMenuItemState
        {
            winrt::Windows::UI::Xaml::Controls::MenuFlyoutItemBase item;
            bool contextualEnabled;
        };

        winrt::Windows::UI::Xaml::FocusState _focusState{ winrt::Windows::UI::Xaml::FocusState::Unfocused };
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _keepRunningMenuItem{};
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _pinMenuItem{};
        bool _isVerticalTabLayout{ false };
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _chooseColorMenuItem{};
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _duplicateTabMenuItem{};
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _splitTabMenuItem{};
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _moveToNewWindowMenuItem{};
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutSubItem _moveSubMenu{};
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _moveRightMenuItem{};
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _moveLeftMenuItem{};
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _exportTabMenuItem{};
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _findMenuItem{};
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _restartConnectionMenuItem{};
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _switchTabLayoutMenuItem{};
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _closeOtherTabsMenuItem{};
        bool _tabListPositionOperationsRestricted{ false };
        bool _tabMoveRestricted{ false };
        std::optional<std::pair<bool, bool>> _visibleMoveTargets;
        bool _tabPointerInteractionRestricted{ false };
        winrt::Windows::UI::Xaml::Controls::MenuFlyout _contextMenuFlyout{ nullptr };
        std::vector<ContextMenuItemState> _contextMenuItemStates;
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _closeTabsAfterMenuItem{};
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _closePaneMenuItem{};
        winrt::TerminalApp::ShortcutActionDispatch _dispatch;
        Microsoft::Terminal::Settings::Model::IActionMapView _actionMap{ nullptr };
        winrt::hstring _keyChord{};

        winrt::Microsoft::Terminal::Settings::Model::ThemeColor _themeColor{ nullptr };
        winrt::Microsoft::Terminal::Settings::Model::ThemeColor _unfocusedThemeColor{ nullptr };
        til::color _tabRowColor;

        Microsoft::Terminal::Settings::Model::TabCloseButtonVisibility _closeButtonVisibility{ Microsoft::Terminal::Settings::Model::TabCloseButtonVisibility::Always };
        winrt::Microsoft::Terminal::Settings::Model::TabLayout _switchTabLayoutTarget{ winrt::Microsoft::Terminal::Settings::Model::TabLayout::Vertical };
        std::optional<winrt::Microsoft::Terminal::Settings::Model::TabLayout> _pendingTabLayoutChange;

        std::shared_ptr<Pane> _rootPane{ nullptr };
        std::shared_ptr<Pane> _activePane{ nullptr };
        std::shared_ptr<Pane> _zoomedPane{ nullptr };
        std::vector<::Microsoft::Terminal::PanePresentation::Node> _paneLayout;
        std::unordered_map<uint32_t, std::weak_ptr<Pane>> _ordinaryPanes;
        std::vector<::Microsoft::Terminal::PanePresentation::Tile> _paneTiles;
        winrt::Windows::UI::Xaml::Controls::Canvas _paneMap{ nullptr };
        winrt::Windows::UI::Xaml::DataTemplate _paneHeaderTemplate{ nullptr };
        std::function<PaneActivity(const winrt::Microsoft::Terminal::Control::TermControl&)> _resolvePaneActivity;
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutItem _hideRunningItem{ nullptr };
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutSubItem _restorePanesItem{ nullptr };
        bool _changingPaneVisibility{};
        bool _geometryQueued{};
        bool _mapDirty{};
        bool _reconcilingPaneTree{};
        size_t _hiddenPaneCount{};
        void _RebuildPaneTree(bool geometryOnly = false);
        void _QueuePaneGeometryUpdate();
        void _UpdatePaneHeader(const std::shared_ptr<Pane>& pane, bool canHide);
        void _UpdatePaneHeaders();
        static winrt::hstring _PaneActivityText(PaneActivity state);
        static winrt::hstring _PaneTitle(const std::shared_ptr<Pane>& pane);
        void _DrawPaneMap(const winrt::Windows::UI::Xaml::Controls::Canvas& canvas, bool preview);
        winrt::Windows::UI::Xaml::XamlRoot::Changed_revoker _mapRootChanged;
        double _mapScale{ 1.0 };
        void _UpdatePaneMap();
        void _UpdatePanePreview(const winrt::Windows::UI::Xaml::Controls::ToolTip& tip);
        void _UpdatePaneMenu();
        void _ShowRestoreMenu();
        void _OnPaneStructureChanged();
        void _FocusAfterVisibilityChange(const std::shared_ptr<Pane>& pane, bool requestFocus);
        void _ReturnFocusFromPaneCommand();
        std::shared_ptr<Pane> _PreferredPane(bool includeHidden = false) const;
        std::vector<::Microsoft::Terminal::PanePresentation::Entry> _PaneEntries(bool refreshActivity) const;
        bool _CommitVisibility(std::span<const ::Microsoft::Terminal::PanePresentation::Entry> plan, uint32_t focus, bool checkSize);

        // When set, the "Agent" chip is forced onto the pane whose
        // connection SessionId matches this guid (e.g. while the user has
        // a Send-card selected in the agent pane). When unset, the chip
        // falls back to following each pane's IsSourceOfAgentPane() flag.
        std::optional<winrt::guid> _agentChipOverride{};

        std::optional<winrt::hstring> _agentPanePositionOverride{};

        // Per-tab agent override (runtime-only). Empty id = follow global.
        winrt::hstring _agentIdOverride{};
        winrt::hstring _agentModelOverride{};
        winrt::hstring _agentCustomCommandOverride{};
        winrt::hstring _agentSourceOverride{};
        winrt::hstring _agentWslDistroOverride{};
        AgentOverrideOrigin _agentOverrideOrigin{ AgentOverrideOrigin::User };
        winrt::hstring _agentCurrentId{};
        std::optional<winrt::guid> _agentSourceProfileGuid;

        winrt::Microsoft::Terminal::Settings::Model::IconStyle _lastIconStyle;
        winrt::hstring _lastIconPath{};
        winrt::Microsoft::UI::Xaml::Controls::IconSource _iconSource{ nullptr };
        winrt::Microsoft::UI::Xaml::Controls::IconSource _progressIconSource{ winrt::Microsoft::UI::Xaml::Controls::FontIconSource{} };
        std::optional<winrt::Windows::UI::Color> _runtimeTabColor{};
        winrt::TerminalApp::TabHeaderControl _headerControl{};
        std::function<winrt::TerminalApp::TabHeaderControl(bool)> _headerResolver;
        winrt::TerminalApp::TabHeaderControl _HeaderControl(bool realize = false);
        winrt::TerminalApp::TerminalTabStatus _tabStatus{};

        winrt::TerminalApp::ColorPickupFlyout _tabColorPickup{ nullptr };
        winrt::event_token _colorSelectedToken;
        winrt::event_token _colorClearedToken;
        winrt::event_token _pickerClosedToken;

        struct ContentEventTokens
        {
            winrt::TerminalApp::IPaneContent::BellRequested_revoker BellRequested;
            winrt::TerminalApp::IPaneContent::TitleChanged_revoker TitleChanged;
            winrt::TerminalApp::IPaneContent::TabColorChanged_revoker TabColorChanged;
            winrt::TerminalApp::IPaneContent::TaskbarProgressChanged_revoker TaskbarProgressChanged;
            winrt::TerminalApp::IPaneContent::ConnectionStateChanged_revoker ConnectionStateChanged;
            winrt::TerminalApp::IPaneContent::ReadOnlyChanged_revoker ReadOnlyChanged;
            winrt::TerminalApp::IPaneContent::FocusRequested_revoker FocusRequested;
            winrt::TerminalApp::IPaneContent::NotificationRequested_revoker NotificationRequested;

            // These events literally only apply if the content is a TermControl.
            winrt::Microsoft::Terminal::Control::TermControl::KeySent_revoker KeySent;
            winrt::Microsoft::Terminal::Control::TermControl::CharSent_revoker CharSent;
            winrt::Microsoft::Terminal::Control::TermControl::StringSent_revoker StringSent;

            winrt::TerminalApp::TerminalPaneContent::RestartTerminalRequested_revoker RestartTerminalRequested;
        };
        std::unordered_map<uint32_t, ContentEventTokens> _contentEvents;

        winrt::event_token _rootClosedToken{};

        std::vector<uint32_t> _mruPanes;
        uint32_t _nextPaneId{ 0 };

        bool _receivedKeyDown{ false };
        bool _iconHidden{ false };
        bool _changingActivePane{ false };
        bool _agentPrewarmSuppressed{ false };
        std::optional<::TerminalApp::Autofix::ColdDiagnostic> _coldDiagnostic;
        bool _autofixHintDismissed{ false };

        winrt::hstring _stableId{};
        bool _keepRunning{ false };
        winrt::hstring _keepRunningTelemetryId{};
        bool _isPinned{ false };
        uint32_t _pinnedTabCount{ 0 };

        winrt::hstring _runtimeTabText{};
        std::optional<::Microsoft::Terminal::RichTab::Provider::Presentation> _richTabPresentation;
        winrt::hstring _programStatusText;
        winrt::hstring _programStatusDetails;
        std::optional<VerticalProgramHover> _verticalProgramHover;
        std::string _programStatusId;
        bool _programStatusVisible{ true };
        std::vector<Pane::TaskbarStateWithContentId> _programTaskbarStates;
        winrt::hstring _richTabTooltipText{};
        winrt::hstring _richTabAccessibilityText{};
        bool _unreadAgentActivityNeedsAttention{ false };
        bool _inRename{ false };
        winrt::Windows::UI::Xaml::Controls::TextBox::LayoutUpdated_revoker _tabRenameBoxLayoutUpdatedRevoker;

        void _Setup();

        SafeDispatcherTimer _bellIndicatorTimer;
        bool _terminalBellActive{ false };
        void _BellIndicatorTimerTick(const Windows::Foundation::IInspectable& sender, const Windows::Foundation::IInspectable& e);

        void _UpdateHeaderControlMaxWidth();

        void _CreateContextMenu();
        bool _IsCollapsedContextMenuItemAllowed(const winrt::Windows::UI::Xaml::Controls::MenuFlyoutItemBase& item) const;
        void _SetContextMenuItemEnabled(const winrt::Windows::UI::Xaml::Controls::MenuFlyoutItemBase& item, bool enabled);
        void _ApplyContextMenuItemStates(const winrt::Windows::Foundation::Collections::IVector<winrt::Windows::UI::Xaml::Controls::MenuFlyoutItemBase>& items);
        void _UpdateKeepRunningMenuItem();
        void _UpdatePinMenuItem();
        winrt::hstring _CreateToolTipTitle();
        winrt::hstring _CreateToolTipPaneCount();

        void _DetachEventHandlersFromContent(const uint32_t paneId);
        void _AttachEventHandlersToContent(const uint32_t paneId, const winrt::TerminalApp::IPaneContent& content);
        void _AttachEventHandlersToPane(std::shared_ptr<Pane> pane);

        void _UpdateActivePane(std::shared_ptr<Pane> pane);
        void _UpdateMenuItemStates();
        void _UpdateAgentPaneIndicators();

        winrt::hstring _GetActiveTitle() const;

        void _RecalculateAndApplyReadOnly();

        void _UpdateProgressState();
        void _UpdateIconVisibility();

        void _UpdateConnectionClosedState();
        void _RestartActivePaneConnection();

        winrt::Windows::UI::Xaml::Media::Brush _BackgroundBrush();

        void _MakeTabViewItem();

        void _AppendMoveMenuItems(winrt::Windows::UI::Xaml::Controls::MenuFlyout flyout);
        winrt::Windows::UI::Xaml::Controls::MenuFlyoutSubItem _AppendCloseMenuItems(winrt::Windows::UI::Xaml::Controls::MenuFlyout flyout);
        void _EnableMenuItems();
        void _UpdateSwitchToTabKeyChord();
        void _UpdateToolTip(bool notifyPropertyChanged = true);
        void _UpdateRichTabPresentation();
        void _UpdateAutomationName();

        void _RecalculateAndApplyTabColor();
        void _ApplyTabColorOnUIThread(const winrt::Windows::UI::Color& color);
        void _ClearTabBackgroundColor();
        void _RefreshVisualState();

        bool _focused() const noexcept;
        void _updateIsClosable();

        void _addBroadcastHandlers(const winrt::Microsoft::Terminal::Control::TermControl& control, ContentEventTokens& events);

        void _chooseColorClicked(const winrt::Windows::Foundation::IInspectable& sender, const winrt::Windows::UI::Xaml::RoutedEventArgs& e);
        void _renameTabClicked(const winrt::Windows::Foundation::IInspectable& sender, const winrt::Windows::UI::Xaml::RoutedEventArgs& e);
        void _duplicateTabClicked(const winrt::Windows::Foundation::IInspectable& sender, const winrt::Windows::UI::Xaml::RoutedEventArgs& e);
        void _splitTabClicked(const winrt::Windows::Foundation::IInspectable& sender, const winrt::Windows::UI::Xaml::RoutedEventArgs& e);
        void _closePaneClicked(const winrt::Windows::Foundation::IInspectable& sender, const winrt::Windows::UI::Xaml::RoutedEventArgs& e);
        void _exportTextClicked(const winrt::Windows::Foundation::IInspectable& sender, const winrt::Windows::UI::Xaml::RoutedEventArgs& e);
        void _findClicked(const winrt::Windows::Foundation::IInspectable& sender, const winrt::Windows::UI::Xaml::RoutedEventArgs& e);

        void _bubbleRestartTerminalRequested(TerminalApp::TerminalPaneContent sender, const winrt::Windows::Foundation::IInspectable& args);

        friend class ::TerminalAppLocalTests::TabTests;
    };
}
