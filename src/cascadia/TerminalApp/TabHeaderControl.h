// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include "winrt/Microsoft.UI.Xaml.Controls.h"

#include "TabHeaderControl.g.h"
#include "TabHeaderPresentation.g.h"
#include "../RichTabProvider/ProviderBroker.h"

namespace winrt::TerminalApp::implementation
{
    struct TabHeaderPresentation : TabHeaderPresentationT<TabHeaderPresentation>
    {
        void SetMetadata(const winrt::hstring& text,
                         const winrt::hstring& automationName,
                         winrt::TerminalApp::TextHighlightColor color,
                         const winrt::Windows::Foundation::Collections::IVector<winrt::TerminalApp::HighlightedRun>& ranges,
                         const winrt::Windows::Foundation::Collections::IVector<winrt::TerminalApp::TextEllipsisRange>& ellipsisRanges = nullptr);

        til::property_changed_event PropertyChanged;
        WINRT_OBSERVABLE_PROPERTY(winrt::hstring, Title, PropertyChanged.raise);
        WINRT_OBSERVABLE_PROPERTY(winrt::hstring, SearchText, PropertyChanged.raise);
        WINRT_OBSERVABLE_PROPERTY(double, RenamerMaxWidth, PropertyChanged.raise);
        WINRT_OBSERVABLE_PROPERTY(winrt::TerminalApp::TerminalTabStatus, TabStatus, PropertyChanged.raise);
        WINRT_OBSERVABLE_PROPERTY(winrt::Windows::Foundation::IInspectable, IconSource, PropertyChanged.raise);
        WINRT_OBSERVABLE_PROPERTY(winrt::hstring, MetadataText, PropertyChanged.raise);
        WINRT_OBSERVABLE_PROPERTY(winrt::hstring, MetadataAutomationName, PropertyChanged.raise);
        WINRT_OBSERVABLE_PROPERTY(winrt::hstring, AutomationName, PropertyChanged.raise);
        WINRT_OBSERVABLE_PROPERTY(winrt::TerminalApp::TextHighlightColor, MetadataHighlightColor, PropertyChanged.raise, winrt::TerminalApp::TextHighlightColor::None);
        WINRT_OBSERVABLE_PROPERTY(winrt::Windows::Foundation::Collections::IVector<winrt::TerminalApp::HighlightedRun>, MetadataHighlightRanges, PropertyChanged.raise, nullptr);
        WINRT_OBSERVABLE_PROPERTY(winrt::Windows::Foundation::Collections::IVector<winrt::TerminalApp::TextEllipsisRange>, MetadataEllipsisRanges, PropertyChanged.raise, nullptr);
        WINRT_OBSERVABLE_PROPERTY(bool, HasUnreadActivity, PropertyChanged.raise, false);
        WINRT_OBSERVABLE_PROPERTY(bool, UnreadActivityProjectedToPaneRows, PropertyChanged.raise, false);
        WINRT_OBSERVABLE_PROPERTY(winrt::hstring, HiddenPaneSummary, PropertyChanged.raise);
    };

    struct TabHeaderControl : TabHeaderControlT<TabHeaderControl>
    {
        TabHeaderControl();
        ~TabHeaderControl();
        bool SetPaneMap(const winrt::Windows::UI::Xaml::Controls::Canvas& map, bool replacesIdentity);
        void BeginRename();
        void CancelRename();
        void SetSidebarTextStyles(const winrt::Windows::UI::Xaml::Style& titleStyle,
                                  const winrt::Windows::UI::Xaml::Style& metadataStyle);
        void SetMetadataForeground(const winrt::Windows::UI::Xaml::Media::Brush& foreground, bool followTitle);

        void RenameBoxLostFocusHandler(const winrt::Windows::Foundation::IInspectable& sender,
                                       const winrt::Windows::UI::Xaml::RoutedEventArgs& e);

        bool InRename();
        bool IsTitleHighlighted();
        bool IsMetadataVisible() const noexcept;
        void IsMetadataVisible(bool value);
        bool ShowProgressRing() const noexcept;
        void ShowProgressRing(bool value);
        winrt::Windows::UI::Xaml::Visibility PaneRowsVisibility() const noexcept { return _paneRowsVisibility; }
        void PaneRowsVisibility(winrt::Windows::UI::Xaml::Visibility value);
        winrt::Windows::UI::Xaml::Controls::Grid ProgressRingPresenter() const noexcept { return _progressRingPresenter; }
        static winrt::TerminalApp::TextHighlightColor AgentStatusHighlightColor(std::string_view status) noexcept;
        static winrt::Windows::Foundation::Collections::IVector<winrt::TerminalApp::HighlightedRun> BuildMetadataHighlightRanges(const ::Microsoft::Terminal::RichTab::Provider::Presentation& presentation);
        static winrt::Windows::Foundation::Collections::IVector<winrt::TerminalApp::TextEllipsisRange> BuildMetadataEllipsisRanges(const ::Microsoft::Terminal::RichTab::Provider::Presentation& presentation);

        til::event<TerminalApp::TitleChangeRequestedArgs> TitleChangeRequested;
        til::typed_event<> RenameEnded;
        bool SidebarEventsAttached{ false };

        til::property_changed_event PropertyChanged;
        winrt::TerminalApp::TabHeaderPresentation Presentation() const noexcept { return _presentation; }
        void Presentation(const winrt::TerminalApp::TabHeaderPresentation& value);
        winrt::hstring Title() const { return _presentation.Title(); }
        void Title(const winrt::hstring& value) { _presentation.Title(value); }
        winrt::hstring SearchText() const { return _presentation.SearchText(); }
        void SearchText(const winrt::hstring& value) { _presentation.SearchText(value); }
        double RenamerMaxWidth() const { return _presentation.RenamerMaxWidth(); }
        void RenamerMaxWidth(double value) { _presentation.RenamerMaxWidth(value); }
        winrt::hstring MetadataText() const { return _presentation.MetadataText(); }
        void MetadataText(const winrt::hstring& value) { _presentation.MetadataText(value); }
        winrt::hstring MetadataAutomationName() const { return _presentation.MetadataAutomationName(); }
        void MetadataAutomationName(const winrt::hstring& value) { _presentation.MetadataAutomationName(value); }
        winrt::TerminalApp::TextHighlightColor MetadataHighlightColor() const { return _presentation.MetadataHighlightColor(); }
        void MetadataHighlightColor(winrt::TerminalApp::TextHighlightColor value) { _presentation.MetadataHighlightColor(value); }
        winrt::Windows::Foundation::Collections::IVector<winrt::TerminalApp::HighlightedRun> MetadataHighlightRanges() const { return _presentation.MetadataHighlightRanges(); }
        void MetadataHighlightRanges(const winrt::Windows::Foundation::Collections::IVector<winrt::TerminalApp::HighlightedRun>& value) { _presentation.MetadataHighlightRanges(value); }
        winrt::TerminalApp::TerminalTabStatus TabStatus() const { return _presentation.TabStatus(); }
        void TabStatus(const winrt::TerminalApp::TerminalTabStatus& value) { _presentation.TabStatus(value); }
        WINRT_OBSERVABLE_PROPERTY(bool, ShowPinnedIcon, PropertyChanged.raise, true);
        WINRT_OBSERVABLE_PROPERTY(winrt::Windows::UI::Xaml::UIElement, TrailingContent, PropertyChanged.raise, nullptr);

    public:
        winrt::Windows::UI::Xaml::UIElement LeadingContent() const noexcept { return _leadingContent; }
        void LeadingContent(const winrt::Windows::UI::Xaml::UIElement& value);
        winrt::Windows::UI::Xaml::Visibility TitleVisibility() const noexcept { return _isCompact ? winrt::Windows::UI::Xaml::Visibility::Collapsed : winrt::Windows::UI::Xaml::Visibility::Visible; }
        void TitleVisibility(winrt::Windows::UI::Xaml::Visibility value);

    private:
        winrt::Windows::UI::Xaml::UIElement _leadingContent{ nullptr };
        bool _isCompact{ false };
        bool _receivedKeyDown{ false };
        bool _renameCancelled{ false };
        bool _isMetadataVisible{ false };
        bool _showProgressRing{ true };
        bool _initialized{ false };
        winrt::Windows::UI::Xaml::Visibility _paneRowsVisibility{ winrt::Windows::UI::Xaml::Visibility::Collapsed };
        winrt::TerminalApp::TabHeaderPresentation _presentation{ nullptr };
        winrt::Windows::UI::Xaml::Data::INotifyPropertyChanged::PropertyChanged_revoker _presentationChanged;
        // This view remains owned here when its visual parent is the native slot.
        winrt::Windows::UI::Xaml::Controls::Grid _progressRingPresenter{ nullptr };
        winrt::Windows::UI::Xaml::Controls::Grid _ringLayer{ nullptr };
        winrt::Windows::UI::Xaml::Controls::FontIcon _nativeBell{ nullptr };
        winrt::Windows::UI::Xaml::Controls::Canvas _paneMap{ nullptr };
        bool _mapReplacesIdentity{ false };
        winrt::Windows::UI::Xaml::Controls::Grid _compactCompletionIndicator{ nullptr };
        winrt::TerminalApp::HighlightedTextControl _highlightedTitle{ nullptr };
        winrt::TerminalApp::HighlightedTextControl _metadataTextBlock{ nullptr };
        winrt::Windows::UI::Xaml::Style _sidebarTitleTextStyle{ nullptr };
        winrt::Windows::UI::Xaml::Style _sidebarMetadataTextStyle{ nullptr };
        winrt::Windows::UI::Xaml::Media::Brush _metadataForeground{ nullptr };
        bool _metadataFollowsTitle{ false };
        winrt::weak_ref<winrt::Windows::UI::Xaml::UIElement> _nativeHeaderPresenter;
        int64_t _nativeHeaderVisibilityToken{ 0 };

        void _CloseRenameBox(bool notify = true);
        void _UpdateMetadataVisibility();
        void _UpdateMetadataPresentation();
        void _UpdateMetadataForeground();
        void _UpdateTitleVisibility();
        void _UpdateSidebarLayout();
        void _UpdateUnreadActivityVisibility();
        void _AttachProgressToNativeIconSlot();
        void _ClearNativeHeaderObserver();
    };
}

namespace winrt::TerminalApp::factory_implementation
{
    BASIC_FACTORY(TabHeaderControl);
}
