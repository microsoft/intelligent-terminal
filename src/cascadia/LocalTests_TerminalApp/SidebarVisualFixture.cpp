// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"

#include <fstream>
#include <winrt/Windows.ApplicationModel.h>
#include <winrt/Windows.Data.Xml.Dom.h>
#include <winrt/Windows.Data.Json.h>
#include <winrt/Windows.Storage.h>
#include <winrt/Windows.UI.Xaml.Shapes.h>
#include "../TerminalApp/TabHeaderControl.h"
#include "../TerminalApp/TabStrip.h"
#include "../TerminalApp/TerminalTabStatus.h"
#include "../TerminalApp/Tab.h"
#include "../TerminalApp/TabRowControl.h"
#include "../TerminalApp/BasicPaneEvents.h"
#include "../TerminalApp/SelfUpdateNoticeState.h"
#include "../WinRTUtils/inc/Utils.h"
#include "../WinRTUtils/inc/ScopedResourceLoader.h"
#include <winrt/Windows.UI.Xaml.Automation.h>

using namespace winrt;
using namespace winrt::Windows::UI::Xaml;
using namespace winrt::Windows::UI::Xaml::Controls;
namespace MUX = winrt::Microsoft::UI::Xaml::Controls;
namespace Model = winrt::Microsoft::Terminal::Settings::Model;

namespace
{
    namespace DJ = winrt::Windows::Data::Json;

    hstring DiagnosticIdentity(const winrt::Windows::Foundation::IInspectable& value)
    {
        return value ? to_hstring(reinterpret_cast<uint64_t>(get_abi(value))) : L"null";
    }

    DJ::JsonObject DiagnosticBrush(const Media::Brush& brush)
    {
        DJ::JsonObject result;
        result.SetNamedValue(L"identity", DJ::JsonValue::CreateStringValue(DiagnosticIdentity(brush)));
        if (brush)
        {
            result.SetNamedValue(L"class", DJ::JsonValue::CreateStringValue(get_class_name(brush)));
            result.SetNamedValue(L"opacity", DJ::JsonValue::CreateNumberValue(brush.Opacity()));
            if (const auto solid = brush.try_as<Media::SolidColorBrush>())
            {
                const auto color = solid.Color();
                result.SetNamedValue(L"a", DJ::JsonValue::CreateNumberValue(color.A));
                result.SetNamedValue(L"r", DJ::JsonValue::CreateNumberValue(color.R));
                result.SetNamedValue(L"g", DJ::JsonValue::CreateNumberValue(color.G));
                result.SetNamedValue(L"b", DJ::JsonValue::CreateNumberValue(color.B));
            }
        }
        return result;
    }

    DJ::JsonObject DiagnosticElement(const winrt::Windows::Foundation::IInspectable& value)
    {
        DJ::JsonObject result;
        result.SetNamedValue(L"identity", DJ::JsonValue::CreateStringValue(DiagnosticIdentity(value)));
        if (!value)
        {
            return result;
        }
        result.SetNamedValue(L"class", DJ::JsonValue::CreateStringValue(get_class_name(value)));
        if (const auto element = value.try_as<FrameworkElement>())
        {
            result.SetNamedValue(L"name", DJ::JsonValue::CreateStringValue(element.Name()));
            result.SetNamedValue(L"requestedTheme", DJ::JsonValue::CreateNumberValue(static_cast<int>(element.RequestedTheme())));
            result.SetNamedValue(L"actualTheme", DJ::JsonValue::CreateNumberValue(static_cast<int>(element.ActualTheme())));
            result.SetNamedValue(L"width", DJ::JsonValue::CreateNumberValue(element.ActualWidth()));
            result.SetNamedValue(L"height", DJ::JsonValue::CreateNumberValue(element.ActualHeight()));
        }
        Media::Brush foreground{ nullptr };
        DependencyProperty foregroundProperty{ nullptr };
        if (const auto icon = value.try_as<IconElement>())
        {
            foreground = icon.Foreground();
            foregroundProperty = IconElement::ForegroundProperty();
            if (const auto bitmap = icon.try_as<BitmapIcon>())
            {
                result.SetNamedValue(L"monochrome", DJ::JsonValue::CreateBooleanValue(bitmap.ShowAsMonochrome()));
            }
        }
        else if (const auto control = value.try_as<Control>())
        {
            foreground = control.Foreground();
            foregroundProperty = Control::ForegroundProperty();
        }
        else if (const auto text = value.try_as<TextBlock>())
        {
            foreground = text.Foreground();
            foregroundProperty = TextBlock::ForegroundProperty();
        }
        else if (const auto presenter = value.try_as<ContentPresenter>())
        {
            foreground = presenter.Foreground();
            foregroundProperty = ContentPresenter::ForegroundProperty();
        }
        else if (const auto listPresenter = value.try_as<Primitives::ListViewItemPresenter>())
        {
            foreground = listPresenter.Foreground();
            result.SetNamedValue(L"foregroundDependencyProperty", DJ::JsonValue::CreateStringValue(L"not exposed by this presenter projection"));
        }
        result.SetNamedValue(L"foreground", DiagnosticBrush(foreground));
        if (foregroundProperty)
        {
            const auto element = value.as<FrameworkElement>();
            const auto expression = element.GetBindingExpression(foregroundProperty);
            result.SetNamedValue(L"bindingPresent", DJ::JsonValue::CreateBooleanValue(expression != nullptr));
            result.SetNamedValue(L"localForegroundUnset", DJ::JsonValue::CreateBooleanValue(element.ReadLocalValue(foregroundProperty) == DependencyProperty::UnsetValue()));
            if (expression)
            {
                result.SetNamedValue(L"bindingSourceIdentity", DJ::JsonValue::CreateStringValue(DiagnosticIdentity(expression.ParentBinding().Source())));
            }
        }
        return result;
    }

    void DiagnosticVisualChildren(const DependencyObject& root, DJ::JsonArray const& output, const uint32_t depth = 0)
    {
        if (!root || depth > 12)
        {
            return;
        }
        for (int32_t index = 0; index < Media::VisualTreeHelper::GetChildrenCount(root); ++index)
        {
            const auto child = Media::VisualTreeHelper::GetChild(root, index);
            const auto element = child.try_as<FrameworkElement>();
            const auto className = get_class_name(child);
            if ((element && element.Name() == L"TextView") ||
                std::wstring_view{ className }.find(L"Presenter") != std::wstring_view::npos)
            {
                output.Append(DiagnosticElement(child));
            }
            DiagnosticVisualChildren(child, output, depth + 1);
        }
    }

    DJ::JsonObject DiagnosticSnapshot(const Grid& root, const winrt::TerminalApp::TabStrip& strip, const uint64_t sequence)
    {
        DJ::JsonObject snapshot;
        snapshot.SetNamedValue(L"sequence", DJ::JsonValue::CreateNumberValue(static_cast<double>(sequence)));
        snapshot.SetNamedValue(L"utc100ns", DJ::JsonValue::CreateStringValue(to_hstring(winrt::clock::now().time_since_epoch().count())));
        snapshot.SetNamedValue(L"root", DiagnosticElement(root));
        snapshot.SetNamedValue(L"sidebar", DiagnosticElement(strip));
        snapshot.SetNamedValue(L"applicationRequestedTheme", DJ::JsonValue::CreateNumberValue(static_cast<int>(Application::Current().RequestedTheme())));
        DJ::JsonArray rows;
        const auto impl = get_self<winrt::TerminalApp::implementation::TabStrip>(strip);
        for (const auto& item : strip.HistoryItems())
        {
            const auto container = impl->ItemsList().ContainerFromItem(item).try_as<ListViewItem>();
            if (!container)
            {
                continue;
            }
            DJ::JsonObject row;
            row.SetNamedValue(L"itemId", DJ::JsonValue::CreateStringValue(item.SessionId()));
            row.SetNamedValue(L"itemIdentity", DJ::JsonValue::CreateStringValue(DiagnosticIdentity(item)));
            row.SetNamedValue(L"isCurrent", DJ::JsonValue::CreateBooleanValue(item.IsCurrent()));
            row.SetNamedValue(L"container", DiagnosticElement(container));
            const auto contentRoot = container.ContentTemplateRoot().try_as<FrameworkElement>();
            if (contentRoot)
            {
                const auto title = contentRoot.FindName(L"HistoryTitleText").try_as<Control>();
                const auto wrapper = contentRoot.FindName(L"HistoryProviderIcon").try_as<ContentControl>();
                row.SetNamedValue(L"contentRoot", DiagnosticElement(contentRoot));
                row.SetNamedValue(L"titleControl", DiagnosticElement(title));
                row.SetNamedValue(L"wrapper", DiagnosticElement(wrapper));
                if (wrapper)
                {
                    row.SetNamedValue(L"icon", DiagnosticElement(wrapper.Content()));
                }
                DJ::JsonArray descendants;
                DiagnosticVisualChildren(container, descendants);
                row.SetNamedValue(L"textViewsAndPresenters", descendants);
            }
            rows.Append(row);
        }
        snapshot.SetNamedValue(L"rows", rows);
        DJ::JsonObject resources;
        for (const auto key : { L"TreeViewItemForeground", L"TreeViewItemForegroundPointerOver", L"TreeViewItemForegroundSelected", L"ListViewItemForeground", L"ListViewItemForegroundPointerOver" })
        {
            try
            {
                resources.SetNamedValue(key, DiagnosticBrush(ThemeLookup(Application::Current().Resources(), root.ActualTheme(), box_value(hstring{ key })).try_as<Media::Brush>()));
            }
            catch (const hresult_error& error)
            {
                resources.SetNamedValue(key, DJ::JsonValue::CreateStringValue(to_hstring(error.code().value)));
            }
        }
        snapshot.SetNamedValue(L"themeResources", resources);
        return snapshot;
    }

    struct VisualFixturePaneContent :
        implements<VisualFixturePaneContent, winrt::TerminalApp::IPaneContent>,
        winrt::TerminalApp::implementation::BasicPaneEvents
    {
        explicit VisualFixturePaneContent(hstring title) :
            _title{ std::move(title) }
        {
        }

        FrameworkElement GetRoot() { return _root; }
        void UpdateSettings(const Model::CascadiaSettings&) {}
        winrt::Windows::Foundation::Size MinimumSize() { return { 1, 1 }; }
        hstring Title() { return _title; }
        uint64_t TaskbarState() { return 0; }
        uint64_t TaskbarProgress() { return 0; }
        bool ReadOnly() { return false; }
        hstring Icon() { return L""; }
        winrt::Windows::Foundation::IReference<winrt::Windows::UI::Color> TabColor() { return nullptr; }
        Media::Brush BackgroundBrush() { return _background; }
        Model::INewContentArgs GetNewTerminalArgs(winrt::TerminalApp::BuildStartupKind) { return Model::BaseContentArgs{ L"settings" }; }
        void Focus(FocusState) {}
        void Close() {}

    private:
        Grid _root;
        hstring _title;
        Media::SolidColorBrush _background{ winrt::Windows::UI::Colors::Black() };
    };
}

extern "C" HRESULT __stdcall InitializeSidebarVisualFixture(wchar_t* errorMessage, uint32_t errorCapacity) noexcept
{
    const wchar_t* stage = L"loading production resources";
    try
    {
        const auto resourcesPath = std::filesystem::path{
            winrt::Windows::ApplicationModel::Package::Current().InstalledLocation().Path().c_str()
        } / L"TerminalApp" / L"App.xaml";
        std::ifstream resourcesFile{ resourcesPath };
        if (!resourcesFile)
        {
            return HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND);
        }
        const std::string resourcesBytes{ std::istreambuf_iterator<char>{ resourcesFile }, {} };
        auto resourcesXml = std::string_view{ resourcesBytes };
        if (resourcesXml.starts_with("\xEF\xBB\xBF"))
        {
            resourcesXml.remove_prefix(3);
        }
        winrt::Windows::Data::Xml::Dom::XmlDocument document;
        stage = L"parsing production resources";
        document.LoadXml(to_hstring(resourcesXml));
        stage = L"selecting production resource dictionary";
        const auto dictionary = document.SelectSingleNode(
                                            L"/*[local-name()='Application']/*[local-name()='Application.Resources']/*[local-name()='ResourceDictionary']")
                                    .as<winrt::Windows::Data::Xml::Dom::XmlElement>();
        dictionary.SetAttribute(L"xmlns", L"http://schemas.microsoft.com/winfx/2006/xaml/presentation");
        dictionary.SetAttribute(L"xmlns:x", L"http://schemas.microsoft.com/winfx/2006/xaml");
        dictionary.SetAttribute(L"xmlns:primitives", L"using:Microsoft.UI.Xaml.Controls.Primitives");
        stage = L"instantiating production resource dictionary";
        const auto productionResources = Markup::XamlReader::Load(dictionary.GetXml()).as<ResourceDictionary>();
        const auto applicationResources = Application::Current().Resources();
        const auto mergedResources = productionResources.MergedDictionaries();
        std::vector<std::pair<ElementTheme, Media::SolidColorBrush>> productionBackgrounds;
        // ThemeLookup inspects immediate merged children, matching the production App.xaml shape.
        while (mergedResources.Size())
        {
            const auto child = mergedResources.GetAt(0);
            mergedResources.RemoveAt(0);
            if (!child.Source())
            {
                for (const auto& [key, value] : child.ThemeDictionaries())
                {
                    const auto name = unbox_value<hstring>(key);
                    const auto themeDictionary = value.as<ResourceDictionary>();
                    if ((name == L"Light" || name == L"Dark") && themeDictionary.HasKey(box_value(L"TabViewBackground")))
                    {
                        productionBackgrounds.emplace_back(
                            name == L"Light" ? ElementTheme::Light : ElementTheme::Dark,
                            themeDictionary.Lookup(box_value(L"TabViewBackground")).as<Media::SolidColorBrush>());
                    }
                }
            }
            applicationResources.MergedDictionaries().Append(child);
        }
        applicationResources.MergedDictionaries().Append(productionResources);
        stage = L"validating explicit production theme lookup";
        if (productionBackgrounds.size() != 2)
        {
            throw hresult_error{ E_UNEXPECTED, L"Production Light/Dark TabViewBackground resources were not found." };
        }
        for (const auto& [theme, expected] : productionBackgrounds)
        {
            const auto actual = ThemeLookup(applicationResources, theme, box_value(L"TabViewBackground")).as<Media::SolidColorBrush>();
            if (actual.Color() != expected.Color() || actual.Opacity() != expected.Opacity())
            {
                throw hresult_error{ E_UNEXPECTED, L"Explicit sidebar theme lookup does not match the production brush color/opacity." };
            }
        }

        stage = L"creating fixture root";
        const auto root = Markup::XamlReader::Load(
                              LR"(<Grid xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
                  Background="{ThemeResource ApplicationPageBackgroundThemeBrush}">
                <Grid.RowDefinitions>
                    <RowDefinition Height="Auto"/>
                    <RowDefinition Height="Auto"/>
                    <RowDefinition Height="*"/>
                </Grid.RowDefinitions>
            </Grid>)")
                              .as<Grid>();
        root.RequestedTheme(ElementTheme::Dark);
        Automation::AutomationProperties::SetAutomationId(root, L"SidebarVisualFixture");

        StackPanel toolbar;
        toolbar.Orientation(Orientation::Horizontal);
        toolbar.Spacing(16);
        toolbar.Margin({ 16, 8, 16, 8 });
        root.Children().Append(toolbar);

        stage = L"creating production TabStrip";
        const winrt::TerminalApp::TabStrip strip;
        Automation::AutomationProperties::SetAutomationId(strip, L"FixtureSidebar");
        Automation::AutomationProperties::SetItemStatus(strip, L"PaneRequest:None;activations=0;closes=0");
        strip.Width(272);
        strip.HorizontalAlignment(HorizontalAlignment::Left);
        const winrt::TerminalApp::TabRowControl chrome;
        const auto chromeImpl = get_self<winrt::TerminalApp::implementation::TabRowControl>(chrome);
        chromeImpl->IsVerticalLayout(true);
        chromeImpl->SetVerticalRailState(true, false, 272);
        strip.TopChromeContent(chromeImpl->VerticalTitleBarContent());
        Grid::SetRow(strip, 2);
        root.Children().Append(strip);

        // Controlled metadata for inspecting the real production notice. This
        // fixture never loads the updater, downloads, quits, or installs.
        const auto updateState = std::make_shared<::TerminalApp::SelfUpdateNoticeState>();
        Button offerUpdate;
        offerUpdate.Content(box_value(L"Offer update (fixture)"));
        Automation::AutomationProperties::SetAutomationId(offerUpdate, L"FixtureOfferUpdate");
        offerUpdate.Click([weakStrip = make_weak(strip), updateState](auto&&, auto&&) {
            if (updateState->BeginCheck())
            {
                updateState->CompleteCheck(true);
            }
            if (const auto sidebar = weakStrip.get(); sidebar &&
                updateState->Get() == ::TerminalApp::SelfUpdateNoticeState::State::Available)
            {
                const ScopedResourceLoader resources{ L"TerminalApp/Resources" };
                const auto notice = get_self<winrt::TerminalApp::implementation::TabStrip>(sidebar)->SelfUpdateNotice();
                notice.Title(resources.GetLocalizedString(L"SelfUpdateAvailable"));
                notice.Message(L"99.0.0.0");
                notice.Visibility(sidebar.IsRailCollapsed() ? Visibility::Collapsed : Visibility::Visible);
                notice.IsOpen(!sidebar.IsRailCollapsed());
            }
        });
        get_self<winrt::TerminalApp::implementation::TabStrip>(strip)->SelfUpdateNotice().CloseButtonClick(
            [updateState](auto&&, auto&&) { updateState->Dismiss(); });
        toolbar.Children().Append(offerUpdate);

        ComboBox themePreset;
        themePreset.Header(box_value(L"Application theme preset"));
        Automation::AutomationProperties::SetAutomationId(themePreset, L"FixtureThemePreset");
        for (const auto& [label, name] : {
                 std::pair{ L"Dark", L"dark" },
                 std::pair{ L"Dark (legacy)", L"legacyDark" },
                 std::pair{ L"Light", L"light" },
                 std::pair{ L"Light (legacy)", L"legacyLight" } })
        {
            ComboBoxItem item;
            item.Content(box_value(hstring{ label }));
            item.Tag(box_value(hstring{ name }));
            Automation::AutomationProperties::SetAutomationId(item, hstring{ L"FixturePreset-" } + name);
            themePreset.Items().Append(item);
        }
        themePreset.SelectedIndex(0);
        toolbar.Children().Append(themePreset);

        ToggleSwitch activePalette;
        activePalette.Header(box_value(L"Active window palette"));
        activePalette.IsOn(true);
        Automation::AutomationProperties::SetAutomationId(activePalette, L"FixtureActivePalette");
        toolbar.Children().Append(activePalette);

        ToggleSwitch rtl;
        rtl.Header(box_value(L"Right to left"));
        Automation::AutomationProperties::SetAutomationId(rtl, L"FixtureRightToLeft");
        rtl.Toggled([weakStrip = make_weak(strip)](const winrt::Windows::Foundation::IInspectable& sender, const RoutedEventArgs&) {
            if (const auto sidebar = weakStrip.get())
            {
                sidebar.FlowDirection(sender.as<ToggleSwitch>().IsOn() ? FlowDirection::RightToLeft : FlowDirection::LeftToRight);
            }
        });
        toolbar.Children().Append(rtl);

        Slider width;
        width.Header(box_value(L"Sidebar width"));
        width.Minimum(180);
        width.Maximum(400);
        width.Value(272);
        width.Width(180);
        Automation::AutomationProperties::SetAutomationId(width, L"FixtureSidebarWidth");
        width.ValueChanged([weakStrip = make_weak(strip), chrome](const winrt::Windows::Foundation::IInspectable&, const Primitives::RangeBaseValueChangedEventArgs& args) {
            if (const auto sidebar = weakStrip.get())
            {
                const auto effectiveWidth = sidebar.IsRailCollapsed() ? 40.0 : args.NewValue();
                sidebar.Width(effectiveWidth);
                get_self<winrt::TerminalApp::implementation::TabRowControl>(chrome)->SetVerticalRailState(
                    true, sidebar.IsRailCollapsed(), effectiveWidth);
            }
        });
        toolbar.Children().Append(width);
        std::vector<com_ptr<winrt::TerminalApp::implementation::Tab>> ownedTabs;
        const auto addTab = [&](const wchar_t* title, const wchar_t* metadata, const wchar_t* icon) {
            const auto content = make<VisualFixturePaneContent>(title);
            const auto owner = make_self<winrt::TerminalApp::implementation::Tab>(std::make_shared<Pane>(content));
            owner->SetVerticalTabLayout(true);
            const auto tab = owner->TabViewItem();
            const auto header = tab.Header().as<winrt::TerminalApp::TabHeaderControl>();
            header.Title(title);
            header.MetadataText(metadata);
            header.IsMetadataVisible(*metadata != L'\0');
            header.TabStatus(make<winrt::TerminalApp::implementation::TerminalTabStatus>());
            header.Presentation().AutomationName(title);
            tab.Header(header);
            strip.TabItems().Append(tab);
            strip.SetTabPresentation(tab, title, icon);
            owner->TabColorChanged([weakStrip = make_weak(strip), weakTab = make_weak(tab)]() {
                if (const auto sidebar = weakStrip.get())
                {
                    if (const auto item = weakTab.get())
                    {
                        get_self<winrt::TerminalApp::implementation::TabStrip>(sidebar)->RefreshTabColor(item);
                    }
                }
            });
            ownedTabs.emplace_back(owner);
            return tab;
        };
        stage = L"creating production tab headers";
        const auto shell = addTab(L"PowerShell", L"C:\\workspace\\sample", L"ms-appx:///taef.png");
        addTab(L"Settings", L"", L"");
        const auto group = addTab(L"GitHub Copilot", L"", L"ms-appx:///AgentIcons/copilot.svg");
        auto panes = single_threaded_vector<winrt::TerminalApp::TabStripPaneItem>();
        for (uint32_t index = 0; index < 2; ++index)
        {
            const auto pane = make<winrt::TerminalApp::implementation::TabStripPaneItem>(
                group, index + 1, L"ms-appx:///AgentIcons/copilot.svg", L"GitHub Copilot", index == 0);
            pane.MetadataText(L"Idle\nC:\\workspace\\sample");
            pane.MetadataVisibility(Visibility::Visible);
            panes.Append(pane);
        }
        stage = L"populating pane group";
        strip.SetPaneItems(group, panes, true);
        const auto stripImpl = get_self<winrt::TerminalApp::implementation::TabStrip>(strip);
        stripImpl->DisplayItemForTab(group).IsExpanded(true);
        strip.SelectedItem(shell);
        strip.HistoryActive(true);
        chromeImpl->RailCollapseRequested([weakStrip = make_weak(strip), weakChrome = make_weak(chrome), weakWidth = make_weak(width), ownedTabs, updateState](const auto&, const auto&) {
            if (const auto sidebar = weakStrip.get())
            {
                if (const auto row = weakChrome.get())
                {
                    if (const auto slider = weakWidth.get())
                    {
                        const auto collapsed = !sidebar.IsRailCollapsed();
                        const auto effectiveWidth = collapsed ? 40.0 : slider.Value();
                        for (const auto& owner : ownedTabs)
                        {
                            owner->SetTabPointerInteractionRestricted(collapsed);
                        }
                        sidebar.IsRailCollapsed(collapsed);
                        sidebar.Width(effectiveWidth);
                        get_self<winrt::TerminalApp::implementation::TabRowControl>(row)->SetVerticalRailState(true, collapsed, effectiveWidth);
                        const auto notice = get_self<winrt::TerminalApp::implementation::TabStrip>(sidebar)->SelfUpdateNotice();
                        const auto showUpdate = !collapsed &&
                                                updateState->Get() == ::TerminalApp::SelfUpdateNoticeState::State::Available;
                        notice.IsOpen(showUpdate);
                        notice.Visibility(showUpdate ? Visibility::Visible : Visibility::Collapsed);
                    }
                }
            }
        });

        stage = L"populating history";
        const auto history = make<winrt::TerminalApp::implementation::TabStripHistoryItem>();
        history.SessionId(L"sidebar-visual-fixture-history");
        history.Title(L"Review layout composition");
        history.Cwd(L"C:\\workspace\\sample");
        history.AgentId(L"copilot");
        history.ProviderDisplayName(L"GitHub Copilot");
        history.Status(L"Ended");
        history.IsHistorical(true);
        history.Subtitle(L"1h");
        get_self<winrt::TerminalApp::implementation::TabStripHistoryItem>(history)->SyncIcon(L"ms-appx:///AgentIcons/copilot.svg");
        stripImpl->CommitHistorySnapshot({ history }, true);

        ToggleSwitch historyCurrent;
        historyCurrent.Header(box_value(L"Current history row"));
        Automation::AutomationProperties::SetAutomationId(historyCurrent, L"FixtureHistoryCurrent");
        historyCurrent.Toggled([weakStrip = make_weak(strip), history, group](const winrt::Windows::Foundation::IInspectable& sender, const RoutedEventArgs&) {
            if (const auto sidebar = weakStrip.get())
            {
                get_self<winrt::TerminalApp::implementation::TabStrip>(sidebar)->SetCurrentHistoryItem(
                    sender.as<ToggleSwitch>().IsOn() ? history : nullptr, group);
            }
        });
        toolbar.Children().Append(historyCurrent);

        StackPanel diagnosticToolbar;
        diagnosticToolbar.Orientation(Orientation::Horizontal);
        diagnosticToolbar.Spacing(16);
        diagnosticToolbar.Margin({ 16, 0, 16, 8 });
        Grid::SetRow(diagnosticToolbar, 1);
        root.Children().Append(diagnosticToolbar);

        ToggleSwitch manyHistory;
        manyHistory.Header(box_value(L"40 synthetic history rows"));
        Automation::AutomationProperties::SetAutomationId(manyHistory, L"FixtureManyHistory");
        diagnosticToolbar.Children().Append(manyHistory);
        const auto generation = std::make_shared<uint32_t>(0);
        const auto populateHistory = [weakStrip = make_weak(strip), history, weakMany = make_weak(manyHistory), generation]() {
            const auto sidebar = weakStrip.get();
            const auto many = weakMany.get();
            if (!sidebar || !many)
            {
                return;
            }
            std::vector<winrt::TerminalApp::TabStripHistoryItem> items;
            const auto count = many.IsOn() ? 40u : 1u;
            for (uint32_t index = 0; index < count; ++index)
            {
                if (!many.IsOn())
                {
                    items.emplace_back(history);
                    break;
                }
                const auto item = make<winrt::TerminalApp::implementation::TabStripHistoryItem>();
                const auto id = hstring{ index < 10 ? L"0" : L"" } + to_hstring(index);
                item.SessionId(hstring{ L"diagnostic-history-" } + id);
                item.Title(hstring{ L"Diagnostic history " } + id);
                item.Cwd(hstring{ L"C:\\workspace\\synthetic-" } + id);
                item.AgentId(L"copilot");
                item.ProviderDisplayName(L"GitHub Copilot");
                item.Status(L"Ended");
                item.IsHistorical(true);
                item.Subtitle(to_hstring(*generation) + L"h");
                get_self<winrt::TerminalApp::implementation::TabStripHistoryItem>(item)->SyncIcon(L"ms-appx:///AgentIcons/copilot.svg");
                items.emplace_back(item);
            }
            get_self<winrt::TerminalApp::implementation::TabStrip>(sidebar)->CommitHistorySnapshot(items, true);
        };
        manyHistory.Toggled([populateHistory](const auto&, const RoutedEventArgs&) { populateHistory(); });
        Button refreshHistory;
        refreshHistory.Content(box_value(L"Refresh synthetic history"));
        Automation::AutomationProperties::SetAutomationId(refreshHistory, L"FixtureRefreshHistory");
        refreshHistory.Click([populateHistory, generation](const auto&, const RoutedEventArgs&) {
            ++*generation;
            populateHistory();
        });
        diagnosticToolbar.Children().Append(refreshHistory);

        Button diagnosticSnapshot;
        diagnosticSnapshot.Content(box_value(L"Read foreground snapshot"));
        Automation::AutomationProperties::SetAutomationId(diagnosticSnapshot, L"FixtureForegroundSnapshot");
        diagnosticToolbar.Children().Append(diagnosticSnapshot);
        const auto diagnosticSequence = std::make_shared<uint64_t>(0);
        const auto diagnosticPath = std::filesystem::path{
            winrt::Windows::Storage::ApplicationData::Current().LocalFolder().Path().c_str()
        } / L"sidebar-foreground-snapshots.jsonl";
        const auto readDiagnostic = [weakRoot = make_weak(root), weakStrip = make_weak(strip), weakButton = make_weak(diagnosticSnapshot), diagnosticSequence, diagnosticPath]() {
            const auto host = weakRoot.get();
            const auto sidebar = weakStrip.get();
            const auto button = weakButton.get();
            if (!host || !sidebar || !button)
            {
                return;
            }
            try
            {
                const auto snapshot = DiagnosticSnapshot(host, sidebar, ++*diagnosticSequence);
                const auto text = snapshot.Stringify();
                // Sampling only reads production state; only the synthetic diagnostic surface/log is updated.
                Automation::AutomationProperties::SetItemStatus(button, text);
                std::ofstream log{ diagnosticPath, std::ios::app | std::ios::binary };
                log << to_string(text) << '\n';
                THROW_HR_IF(E_FAIL, !log);
            }
            catch (const hresult_error& error)
            {
                Automation::AutomationProperties::SetItemStatus(button, L"diagnostic-error:" + to_hstring(error.code().value));
            }
        };
        diagnosticSnapshot.Click([readDiagnostic](const auto&, const RoutedEventArgs&) { readDiagnostic(); });
        DispatcherTimer diagnosticTimer;
        diagnosticTimer.Interval(std::chrono::milliseconds{ 500 });
        diagnosticTimer.Tick([readDiagnostic, diagnosticSequence](const winrt::Windows::Foundation::IInspectable& sender, const auto&) {
            if (*diagnosticSequence < 1200)
            {
                readDiagnostic();
            }
            else
            {
                sender.as<DispatcherTimer>().Stop();
            }
        });
        root.Loaded([diagnosticTimer](const auto&, const RoutedEventArgs&) { diagnosticTimer.Start(); });
        root.Unloaded([diagnosticTimer](const auto&, const RoutedEventArgs&) { diagnosticTimer.Stop(); });

        const auto paneEventCounts = std::make_shared<std::pair<uint64_t, uint64_t>>();
        const auto recordPaneEvent = [weakStrip = make_weak(strip), paneEventCounts](bool activation, uint32_t contentId) {
            if (const auto sidebar = weakStrip.get())
            {
                ++(activation ? paneEventCounts->first : paneEventCounts->second);
                Automation::AutomationProperties::SetItemStatus(
                    sidebar,
                    hstring{ activation ? L"PaneActivationRequested:" : L"PaneCloseRequested:" } + to_hstring(contentId) +
                        L";activations=" + to_hstring(paneEventCounts->first) + L";closes=" + to_hstring(paneEventCounts->second));
            }
        };
        strip.PaneActivationRequested([weakStrip = make_weak(strip), recordPaneEvent](const auto&, const winrt::TerminalApp::TabStripPaneEventArgs& args) {
            if (const auto sidebar = weakStrip.get())
            {
                recordPaneEvent(true, args.ContentId());
                const auto display = get_self<winrt::TerminalApp::implementation::TabStrip>(sidebar)->DisplayItemForTab(args.Tab());
                const auto panes = single_threaded_vector<winrt::TerminalApp::TabStripPaneItem>();
                for (const auto& pane : display.PaneItems())
                {
                    pane.IsActive(pane.ContentId() == args.ContentId());
                    panes.Append(pane);
                }
                sidebar.SelectedItem(args.Tab());
                sidebar.SetPaneItems(args.Tab(), panes, true);
            }
        });
        strip.PaneCloseRequested([recordPaneEvent](const auto&, const winrt::TerminalApp::TabStripPaneEventArgs& args) {
            recordPaneEvent(false, args.ContentId());
        });

        stage = L"loading built-in theme presets";
        const auto settings = Model::CascadiaSettings::LoadDefaults();
        const auto applyPreset = [weakRoot = make_weak(root), weakStrip = make_weak(strip), weakPreset = make_weak(themePreset), weakActive = make_weak(activePalette), weakCurrent = make_weak(historyCurrent), history, group, themes = settings.GlobalSettings().Themes(), ownedTabs]() {
            const auto host = weakRoot.get();
            const auto sidebar = weakStrip.get();
            const auto picker = weakPreset.get();
            const auto active = weakActive.get();
            if (!host || !sidebar || !picker || !active)
            {
                return;
            }
            const auto name = unbox_value<hstring>(picker.SelectedItem().as<ComboBoxItem>().Tag());
            const auto theme = themes.Lookup(name);
            host.RequestedTheme(theme.RequestedTheme());
            const auto resources = Application::Current().Resources();
            Media::Brush background = ThemeLookup(resources, theme.RequestedTheme(), box_value(L"TabViewBackground")).as<Media::Brush>();
            if (const auto row = theme.TabRow())
            {
                if (const auto color = active.IsOn() ? row.Background() : row.UnfocusedBackground())
                {
                    background = color.Evaluate(resources, nullptr, true);
                }
            }
            sidebar.Background(background);
            const til::color rowColor{ Model::ThemeColor::ColorFromBrush(background) };
            for (const auto& owner : ownedTabs)
            {
                owner->ThemeColor(theme.Tab() ? theme.Tab().Background() : nullptr,
                                  theme.Tab() ? theme.Tab().UnfocusedBackground() : nullptr,
                                  rowColor);
            }
            if (const auto current = weakCurrent.get())
            {
                get_self<winrt::TerminalApp::implementation::TabStrip>(sidebar)->SetCurrentHistoryItem(
                    current.IsOn() ? history : nullptr, group);
            }
        };
        themePreset.SelectionChanged([applyPreset](const auto&, const SelectionChangedEventArgs&) { applyPreset(); });
        activePalette.Toggled([applyPreset](const auto&, const RoutedEventArgs&) { applyPreset(); });
        root.Loaded([applyPreset](const winrt::Windows::Foundation::IInspectable& sender, const RoutedEventArgs&) {
            sender.as<FrameworkElement>().Dispatcher().RunAsync(
                winrt::Windows::UI::Core::CoreDispatcherPriority::Normal,
                [applyPreset]() { applyPreset(); });
        });

        strip.SearchChanged([weakStrip = make_weak(strip)](const auto&, const auto&) {
            if (const auto sidebar = weakStrip.get())
            {
                const auto query = sidebar.SearchQuery();
                for (const auto& item : sidebar.TabItems())
                {
                    const auto tab = item.as<MUX::TabViewItem>();
                    const auto title = tab.Header().as<winrt::TerminalApp::TabHeaderControl>().Title();
                    sidebar.SetTabItemVisibility(tab, query.empty() || std::wstring_view{ title }.find(query) != std::wstring_view::npos);
                }
            }
        });

        Window::Current().Content(root);
        stage = L"applying initial theme preset";
        applyPreset();
        return S_OK;
    }
    catch (const winrt::hresult_error& error)
    {
        _snwprintf_s(errorMessage, errorCapacity, _TRUNCATE, L"%s: %s", stage, error.message().c_str());
        return error.code();
    }
    CATCH_RETURN()
}
