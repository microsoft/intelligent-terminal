// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"
#include "MainPage.h"
#include "MainPage.g.cpp"
#include "NavigateToPageArgs.g.cpp"
#include "Launch.h"
#include "Interaction.h"
#include "Compatibility.h"
#include "Rendering.h"
#include "RenderingViewModel.h"
#include "Extensions.h"
#include "Actions.h"
#include "ProfileViewModel.h"
#include "GlobalAppearance.h"
#include "GlobalAppearanceViewModel.h"
#include "ColorSchemes.h"
#include "EditColorScheme.h"
#include "AddProfile.h"
#include "InteractionViewModel.h"
#include "AIAgents.h"
#include "AIAgentsViewModel.h"
#include "LaunchViewModel.h"
#include "NewTabMenuViewModel.h"
#include "NewTabMenu.h"
#include "NavConstants.h"
#include "..\inc\AgentAvailability.h"
#include "..\inc\AgentHooksRestore.h"
#include "..\inc\AgentProfileUtils.h"
#include "..\inc\AgentRegistry.h"
#include "..\types\inc\utils.hpp"
#include <..\WinRTUtils\inc\Utils.h>

#include <dwmapi.h>
#include <fmt/compile.h>
#include <til/io.h>
#include <winrt/Windows.UI.Xaml.Shapes.h>

namespace winrt
{
    namespace MUX = Microsoft::UI::Xaml;
    namespace WUX = Windows::UI::Xaml;
}

using namespace winrt::Windows::Foundation;
using namespace winrt::Windows::UI::Xaml;
using namespace winrt::Microsoft::Terminal::Settings::Model;
using namespace winrt::Windows::UI::Core;
using namespace winrt::Windows::System;
using namespace winrt::Windows::UI::Xaml::Controls;
using namespace winrt::Windows::Foundation::Collections;

namespace winrt::Microsoft::Terminal::Settings::Editor::implementation
{
    struct SessionHooksRequest
    {
        std::atomic<bool> cancelled{ false };
        std::wstring name;
        wil::unique_handle event;
        wil::unique_handle registration;

        SessionHooksRequest()
        {
            GUID id{};
            if (SUCCEEDED(CoCreateGuid(&id)))
            {
                name = L"Local\\Microsoft.WindowsTerminal.SessionHooksRestore.";
                name.append(winrt::to_hstring(winrt::guid{ id }));
                event.reset(CreateEventW(nullptr, TRUE, FALSE, name.c_str()));
            }
        }
    };
}

namespace
{
    namespace HooksRestore = ::Microsoft::Terminal::AgentHooksRestore;
    namespace HookPolicy = ::Microsoft::Terminal::Settings::Model::AgentPolicy;
    using winrt::Microsoft::Terminal::Settings::Editor::implementation::SessionHooksRequest;
    std::mutex sessionHooksRequestMutex;
    std::shared_ptr<SessionHooksRequest> activeSessionHooksRequest;

    std::optional<bool> ReadStoredSessionsSetting() noexcept
    {
        try
        {
            return HooksRestore::ReadCommittedSessionsSetting(
                til::io::read_file_as_utf8_string_if_exists(std::filesystem::path{ CascadiaSettings::SettingsPath().c_str() }));
        }
        CATCH_LOG();
        return std::nullopt;
    }

    void CancelSessionHooksRequest()
    {
        if (activeSessionHooksRequest)
        {
            activeSessionHooksRequest->cancelled.store(true);
            if (activeSessionHooksRequest->event)
            {
                SetEvent(activeSessionHooksRequest->event.get());
            }
            activeSessionHooksRequest.reset();
        }
    }

    // Called with the Settings commit mutex held. Other windows can cancel a
    // request even if its initiating Settings page no longer exists.
    bool RegisterSessionHooksRequest(SessionHooksRequest* request)
    {
        const auto path = CascadiaSettings::SettingsPath();
        if (request && request->event)
        {
            return HooksRestore::PublishPendingRestore(path.c_str(), request->name, request->registration.put());
        }
        const auto cleared = HooksRestore::PublishPendingRestore(path.c_str(), {}, nullptr);
        return !request && cleared;
    }

    std::wstring DisplayHookProviders(const std::vector<std::string>& providers)
    {
        std::wstring names;
        for (const auto& provider : providers)
        {
            const auto id = winrt::to_hstring(provider);
            for (const auto& agent : ::Microsoft::Terminal::Settings::Model::AgentRegistry::BuiltinAcpAgents)
            {
                if (agent.id == std::wstring_view{ id })
                {
                    if (!names.empty())
                    {
                        names.append(L", ");
                    }
                    names.append(agent.displayName);
                    break;
                }
            }
        }
        return names;
    }
}

namespace winrt::Microsoft::Terminal::Settings::Editor::implementation
{
    static std::optional<Rect> _agentProfilesIntroductionVisibleBounds(const FrameworkElement& element, const FrameworkElement& root)
    {
        if (!element || !element.IsLoaded() || element.ActualWidth() <= 0 || element.ActualHeight() <= 0)
        {
            return std::nullopt;
        }
        const auto bounds = element.TransformToVisual(root).TransformBounds(Rect{ 0, 0, static_cast<float>(element.ActualWidth()), static_cast<float>(element.ActualHeight()) });
        const auto contains = [&](const Rect& viewport) {
            return bounds.X >= viewport.X && bounds.Y >= viewport.Y &&
                   bounds.X + bounds.Width <= viewport.X + viewport.Width &&
                   bounds.Y + bounds.Height <= viewport.Y + viewport.Height;
        };
        if (!contains(Rect{ 0, 0, static_cast<float>(root.ActualWidth()), static_cast<float>(root.ActualHeight()) }))
        {
            return std::nullopt;
        }
        double opacity = 1;
        for (auto ancestor = element.as<DependencyObject>(); ancestor; ancestor = Media::VisualTreeHelper::GetParent(ancestor))
        {
            if (const auto visual = ancestor.try_as<UIElement>())
            {
                opacity *= visual.Opacity();
                if (visual.Visibility() != Visibility::Visible || opacity <= 0)
                {
                    return std::nullopt;
                }
                if (const auto clip = visual.Clip(); clip && !contains(visual.TransformToVisual(root).TransformBounds(clip.Bounds())))
                {
                    return std::nullopt;
                }
            }
            if (const auto viewport = ancestor.try_as<ScrollViewer>();
                viewport && !contains(viewport.TransformToVisual(root).TransformBounds(Rect{ 0, 0, static_cast<float>(viewport.ActualWidth()), static_cast<float>(viewport.ActualHeight()) })))
            {
                return std::nullopt;
            }
        }
        return bounds;
    }

    // GH#19927 - Walk the visual tree of the given element to find any
    // Popups and set the theme on their Child element. In XAML Islands,
    // popup children render in the PopupRoot (separate from the content
    // tree), so they don't inherit our page's RequestedTheme
    static void _setThemeOnPopups(const winrt::Windows::UI::Xaml::DependencyObject& element,
                                  const winrt::Windows::UI::Xaml::ElementTheme theme)
    {
        const auto childCount = winrt::Windows::UI::Xaml::Media::VisualTreeHelper::GetChildrenCount(element);
        for (int32_t i = 0; i < childCount; i++)
        {
            const auto child = winrt::Windows::UI::Xaml::Media::VisualTreeHelper::GetChild(element, i);
            if (const auto popup = child.try_as<winrt::Windows::UI::Xaml::Controls::Primitives::Popup>())
            {
                if (const auto popupChild = popup.Child().try_as<winrt::Windows::UI::Xaml::FrameworkElement>())
                {
                    popupChild.RequestedTheme(theme);
                }
            }
            _setThemeOnPopups(child, theme);
        }
    }

    static WUX::Controls::FontIcon _fontIconForNavTag(const std::wstring_view navTag)
    {
        WUX::Controls::FontIcon icon{};
        icon.Glyph(NavTagIconMap[navTag]);
        icon.FontFamily(Media::FontFamily{ L"Segoe Fluent Icons, Segoe MDL2 Assets" });
        icon.FontSize(16);
        return icon;
    }

    static Editor::ProfileViewModel _viewModelForProfile(const Model::Profile& profile, const Model::CascadiaSettings& appSettings, const Windows::UI::Core::CoreDispatcher& dispatcher)
    {
        return winrt::make<implementation::ProfileViewModel>(profile, appSettings, dispatcher);
    }

    static ProfileSubPage ProfileSubPageFromBreadcrumb(BreadcrumbSubPage subPage)
    {
        switch (subPage)
        {
        case BreadcrumbSubPage::None:
            return ProfileSubPage::Base;
        case BreadcrumbSubPage::Profile_Appearance:
            return ProfileSubPage::Appearance;
        case BreadcrumbSubPage::Profile_Terminal:
            return ProfileSubPage::Terminal;
        case BreadcrumbSubPage::Profile_Advanced:
            return ProfileSubPage::Advanced;
        default:
            // This should never happen
            assert(false);
            return ProfileSubPage::Base;
        }
    }

    MainPage::MainPage(const CascadiaSettings& settings) :
        _settingsSource{ settings },
        _settingsClone{ settings.Copy() },
        _shellIntegrationSaveState{ settings.GlobalSettings().EffectiveAutoErrorDetectionEnabled() },
        _profileVMs{ single_threaded_observable_vector<Editor::ProfileViewModel>() }
    {
        InitializeComponent();
        _UpdateBackgroundForMica();

        _newTabMenuPageVM = winrt::make<NewTabMenuViewModel>(_settingsClone);
        _ntmViewModelChangedRevoker = _newTabMenuPageVM.PropertyChanged(winrt::auto_revoke, [this](auto&&, const PropertyChangedEventArgs& args) {
            const auto settingName{ args.PropertyName() };
            if (settingName == L"CurrentFolder")
            {
                if (const auto& currentFolder = _newTabMenuPageVM.CurrentFolder())
                {
                    _breadcrumbs.Append(winrt::make<Breadcrumb>(box_value(currentFolder), currentFolder.Name(), BreadcrumbSubPage::NewTabMenu_Folder));
                    SettingsMainPage_ScrollViewer().ScrollToVerticalOffset(0);
                }
                else
                {
                    // If we don't have a current folder, we're at the root of the NTM
                    _breadcrumbs.Clear();
                    _breadcrumbs.Append(winrt::make<Breadcrumb>(box_value(newTabMenuTag), RS_(L"Nav_NewTabMenu/Content"), BreadcrumbSubPage::None));
                }
                contentFrame().Navigate(xaml_typename<Editor::NewTabMenu>(), winrt::make<NavigateToPageArgs>(_newTabMenuPageVM, *this));
            }
        });

        _colorSchemesPageVM = winrt::make<ColorSchemesPageViewModel>(_settingsClone);
        _SetupColorSchemesEventHandling();

        _actionsVM = winrt::make<ActionsViewModel>(_settingsClone);
        _SetupActionsEventHandling();

        auto extensionsVMImpl = winrt::make_self<ExtensionsViewModel>(_settingsClone, _colorSchemesPageVM);
        extensionsVMImpl->NavigateToProfileRequested({ this, &MainPage::_NavigateToProfileHandler });
        extensionsVMImpl->NavigateToColorSchemeRequested({ this, &MainPage::_NavigateToColorSchemeHandler });
        _extensionsVM = *extensionsVMImpl;
        _extensionsViewModelChangedRevoker = _extensionsVM.PropertyChanged(winrt::auto_revoke, [=](auto&&, const PropertyChangedEventArgs& args) {
            const auto settingName{ args.PropertyName() };
            if (settingName == L"CurrentExtensionPackage")
            {
                if (const auto& currentExtensionPackage = _extensionsVM.CurrentExtensionPackage())
                {
                    _breadcrumbs.Append(winrt::make<Breadcrumb>(box_value(currentExtensionPackage), currentExtensionPackage.DisplayName(), BreadcrumbSubPage::Extensions_Extension));
                    SettingsMainPage_ScrollViewer().ScrollToVerticalOffset(0);
                }
                else
                {
                    // If we don't have a current extension package, we're at the root of the Extensions page
                    _breadcrumbs.Clear();
                    _breadcrumbs.Append(winrt::make<Breadcrumb>(box_value(extensionsTag), RS_(L"Nav_Extensions/Content"), BreadcrumbSubPage::None));
                }
                contentFrame().Navigate(xaml_typename<Editor::Extensions>(), winrt::make<NavigateToPageArgs>(_extensionsVM, *this));
            }
        });
        // Make sure to initialize the profiles _after_ we have initialized the color schemes page VM, because we pass
        // that VM into the appearance VMs within the profiles
        _InitializeProfilesList();
        _ProbeHostAgentAvailabilityAsync();

        // Apply icons and tooltips (GH#19688, long names may be truncated) to static nav items
        for (const auto& item : SettingsNav().MenuItems())
        {
            const auto navItem = item.try_as<MUX::Controls::NavigationViewItem>();
            if (!navItem)
            {
                continue;
            }

            const auto stringTag = navItem.Tag().try_as<hstring>();
            if (!stringTag)
            {
                continue;
            }

            if (!navItem.Icon())
            {
                navItem.Icon(_fontIconForNavTag(*stringTag));
            }
            if (const auto navItemContentString = navItem.Content().try_as<hstring>())
            {
                WUX::Controls::ToolTipService::SetToolTip(navItem, box_value(*navItemContentString));
            }
        }
        OpenJsonNavItem().Icon(_fontIconForNavTag(openJsonTag));
        WUX::Controls::ToolTipService::SetToolTip(OpenJsonNavItem(), box_value(RS_(L"Nav_OpenJSON/Content")));

        Automation::AutomationProperties::SetHelpText(SaveButton(), RS_(L"Settings_SaveSettingsButton/[using:Windows.UI.Xaml.Controls]ToolTipService/ToolTip"));
        Automation::AutomationProperties::SetHelpText(ResetButton(), RS_(L"Settings_ResetSettingsButton/[using:Windows.UI.Xaml.Controls]ToolTipService/ToolTip"));
        Automation::AutomationProperties::SetHelpText(OpenJsonNavItem(), RS_(L"Nav_OpenJSON/[using:Windows.UI.Xaml.Controls]ToolTipService/ToolTip"));

        _breadcrumbs = single_threaded_observable_vector<IInspectable>();
        _UpdateSearchIndex();

        _agentProfilesIntroductionTimer = DispatcherTimer{};
        _agentProfilesIntroductionTimer.Interval(std::chrono::milliseconds{ 500 });
        _agentProfilesIntroductionTimer.Tick([weak = get_weak()](auto&&, auto&&) {
            if (const auto page = weak.get())
            {
                page->_TryShowAgentProfilesIntroduction();
            }
        });
        SettingsNav().DisplayModeChanged([weak = get_weak(), previousMode = SettingsNav().DisplayMode()](const auto& nav, const auto& args) mutable {
            const auto mode = args.DisplayMode();
            const auto closesPane = mode == MUX::Controls::NavigationViewDisplayMode::Minimal ||
                                    (previousMode == MUX::Controls::NavigationViewDisplayMode::Expanded &&
                                     mode == MUX::Controls::NavigationViewDisplayMode::Compact);
            previousMode = mode;
            // This event precedes the responsive ClosePane; a manually closed pane stays closed.
            if (const auto page = weak.get();
                page && closesPane && nav.IsPaneOpen() && page->_agentProfilesIntroductionRevealRequested &&
                page->_agentProfilesIntroductionPhase != AgentProfilesIntroductionPhase::Confirmed &&
                !ApplicationState::SharedInstance().AgentProfilesIntroductionShown())
            {
                page->_ReleaseAgentProfilesIntroduction();
                page->_agentProfilesIntroductionRevealRequested = false;
                page->_agentProfilesIntroductionScrollRequested = false;
            }
        });
        Unloaded([weak = get_weak()](auto&&, auto&&) {
            if (const auto page = weak.get())
            {
                page->_agentProfilesIntroductionTimer.Stop();
                page->_ReleaseAgentProfilesIntroduction();
                page->_agentProfilesIntroductionRevealRequested = false;
                page->_agentProfilesIntroductionScrollRequested = false;
            }
        });
    }

    MainPage::~MainPage()
    {
        if (_agentProfilesIntroductionTimer)
        {
            _agentProfilesIntroductionTimer.Stop();
        }
        _ReleaseAgentProfilesIntroduction();
    }

    // Method Description:
    // - Update the Settings UI with a new CascadiaSettings to bind to
    // Arguments:
    // - settings - the new settings source
    // Return value:
    // - <none>
    void MainPage::UpdateSettings(const Model::CascadiaSettings& settings)
    {
        const auto globals = settings.GlobalSettings();
        if (!globals.EffectiveAgentSessionManagementEnabled())
        {
            std::scoped_lock lock{ sessionHooksRequestMutex };
            if (globals.IsAgentSessionHooksPolicyLocked() || ReadStoredSessionsSetting() == false)
            {
                CancelSessionHooksRequest();
                if (!_saveRetryPending)
                {
                    SessionHooksRestoreInfoBar().IsOpen(false);
                }
            }
        }
        // Reset reuses the source object and must still discard page editing state.
        const auto externalReload = settings != _settingsSource;
        _settingsSource = settings;
        _settingsClone = settings.Copy();
        // Reset may reuse a source older than our last save while the watcher
        // is pending. Discard edits without discarding successful-save history.
        if (externalReload)
        {
            _shellIntegrationSaveState.SettingsReloaded(settings.GlobalSettings().EffectiveAutoErrorDetectionEnabled());
        }
        _sessionsToggleEdited = false;

        _UpdateBackgroundForMica();

        // Deduce information about the currently selected item
        IInspectable lastBreadcrumb;
        const auto size = _breadcrumbs.Size();
        if (size > 0)
        {
            lastBreadcrumb = _breadcrumbs.GetAt(size - 1);
        }

        // Collect only the first items out of the menu item source, the static
        // ones that we don't want to regenerate.
        //
        // By manipulating a MenuItemsSource this way, rather than manipulating the
        // MenuItems directly, we avoid a crash in WinUI.
        //
        // By making the vector only _originalNumItems big to start, GetMany
        // will only fill that number of elements out of the current source.
        std::vector<IInspectable> menuItemsSTL(_originalNumItems, nullptr);
        _menuItemSource.GetMany(0, menuItemsSTL);
        // now, just stick them back in.
        _menuItemSource.ReplaceAll(menuItemsSTL);

        // Repopulate profile-related menu items
        _InitializeProfilesList();

        // Update the Nav State with the new version of the settings
        _colorSchemesPageVM.UpdateSettings(_settingsClone);
        _actionsVM.UpdateSettings(_settingsClone);
        _newTabMenuPageVM.UpdateSettings(_settingsClone);
        _extensionsVM.UpdateSettings(_settingsClone, _colorSchemesPageVM);
        _profileDefaultsVM = nullptr; // Lazy-loaded upon navigation

        // Now that the menuItems are repopulated,
        // refresh the current page using the breadcrumb data we collected before the refresh
        if (const auto& crumb{ lastBreadcrumb.try_as<Breadcrumb>() }; crumb && crumb->Tag())
        {
            bool foundNavigationParams = false;
            auto destination = crumb->Tag();
            auto subPage = crumb->SubPage();
            for (const auto& item : _menuItemSource)
            {
                const auto menuItem = item.try_as<MUX::Controls::NavigationViewItem>();
                if (!menuItem)
                {
                    continue;
                }

                const auto& tag = menuItem.Tag();
                if (const auto& stringTag{ tag.try_as<hstring>() })
                {
                    if (const auto& destString{ destination.try_as<hstring>() })
                    {
                        foundNavigationParams = (*stringTag == *destString);
                    }
                    else if (destination.try_as<Editor::FolderEntryViewModel>() && *stringTag == newTabMenuTag)
                    {
                        foundNavigationParams = true;
                        subPage = BreadcrumbSubPage::NewTabMenu_Folder;
                    }
                    else if (destination.try_as<Editor::ExtensionPackageViewModel>() && *stringTag == extensionsTag)
                    {
                        foundNavigationParams = true;
                        subPage = BreadcrumbSubPage::Extensions_Extension;
                    }
                }
                else if (const auto& profileTag{ tag.try_as<ProfileViewModel>() })
                {
                    const auto destProfile = destination.try_as<ProfileViewModel>();
                    if (destProfile && profileTag->OriginalProfileGuid() == destProfile->OriginalProfileGuid())
                    {
                        // Use the new profile VM from the refreshed menu items
                        destination = tag;
                        foundNavigationParams = true;
                    }
                }

                if (foundNavigationParams)
                {
                    if (const auto agentsPage = contentFrame().Content().try_as<Editor::AIAgents>();
                        externalReload && agentsPage && tag.try_as<hstring>() == hstring{ aiAgentsTag } &&
                        agentsPage.ViewModel().TryUpdateSettings(_settingsClone.GlobalSettings()))
                    {
                        SettingsNav().SelectedItem(item);
                        return;
                    }

                    // found the one that was selected before the refresh
                    _Navigate(destination, subPage);
                    return;
                }
            }
        }

        // Couldn't find the selected item, fall back to first menu item
        // This happens when the selected item was a profile which doesn't exist in the new configuration
        // We can use menuItemsSTL here because the only things they miss are profile entries.
        const auto& firstItem{ _menuItemSource.GetAt(0).as<MUX::Controls::NavigationViewItem>() };
        _Navigate(firstItem.Tag(), BreadcrumbSubPage::None);

        _UpdateSearchIndex();
    }

    void MainPage::NavigateToAIAgents()
    {
        // Select the AI Agents nav item and navigate to it.
        if (auto navItem = AIAgentsNavItem())
        {
            SettingsNav().SelectedItem(navItem);
            _Navigate(navItem.Tag(), BreadcrumbSubPage::None);
        }
    }

    static constexpr std::wstring_view AIAgentsPageId{ L"page.aiagents" };

    void MainPage::SetHostingWindow(uint64_t hostingWindow) noexcept
    {
        _hostingHwnd.emplace(reinterpret_cast<HWND>(hostingWindow));
        // Now that we have a HWND, update our own BG to account for if that
        // window is using mica or not.
        _UpdateBackgroundForMica();
    }

    bool MainPage::TryPropagateHostingWindow(IInspectable object) noexcept
    {
        if (_hostingHwnd)
        {
            if (auto initializeWithWindow{ object.try_as<IInitializeWithWindow>() })
            {
                return SUCCEEDED(initializeWithWindow->Initialize(*_hostingHwnd));
            }
        }
        return false;
    }

    // Method Description:
    // - Creates a new profile and navigates to it in the Settings UI
    // Arguments:
    // - profileGuid: the guid of the profile we want to duplicate,
    //                can be empty to indicate that we should create a fresh profile
    void MainPage::_AddProfileHandler(winrt::guid profileGuid)
    {
        uint32_t insertIndex;
        auto selectedItem{ SettingsNav().SelectedItem() };
        if (_menuItemSource)
        {
            _menuItemSource.IndexOf(selectedItem, insertIndex);
        }
        if (profileGuid != winrt::guid{})
        {
            // if we were given a non-empty guid, we want to duplicate the corresponding profile
            const auto profile = _settingsClone.FindProfile(profileGuid);
            if (profile)
            {
                const auto duplicated = _settingsClone.DuplicateProfile(profile);
                _CreateAndNavigateToNewProfile(insertIndex, duplicated);
            }
        }
        else
        {
            // we were given an empty guid, create a new profile
            _CreateAndNavigateToNewProfile(insertIndex, nullptr);
        }
    }

    uint64_t MainPage::GetHostingWindow() const noexcept
    {
        return reinterpret_cast<uint64_t>(_hostingHwnd.value_or(nullptr));
    }

    // Function Description:
    // - Called when the NavigationView is loaded. Navigates to the first item in the NavigationView, if no item is selected
    // Arguments:
    // - <unused>
    // Return Value:
    // - <none>
    void MainPage::SettingsNav_Loaded(const IInspectable&, const RoutedEventArgs&)
    {
        if (SettingsNav().SelectedItem() == nullptr)
        {
            const auto initialItem = SettingsNav().MenuItems().GetAt(0);
            SettingsNav().SelectedItem(initialItem);

            // Manually navigate because setting the selected item programmatically doesn't trigger ItemInvoked.
            if (const auto tag = initialItem.as<MUX::Controls::NavigationViewItem>().Tag())
            {
                _Navigate(tag, BreadcrumbSubPage::None);
            }
        }

        // GH#19927 - Theme the search box's internal popup now that the
        // visual tree is ready and control templates are applied
        const auto theme = _settingsSource.GlobalSettings().CurrentTheme();
        const auto hasThemeForSettings{ theme.Settings() != nullptr };
        const auto requestedTheme = hasThemeForSettings ? theme.Settings().RequestedTheme() : theme.RequestedTheme();
        _setThemeOnPopups(SettingsSearchBox(), requestedTheme);
        _agentProfilesIntroductionTimer.Start();
    }

    void MainPage::_AnnounceNavPaneState(bool opened)
    {
        if (const auto automationPeer{ Automation::Peers::FrameworkElementAutomationPeer::FromElement(SettingsNav()) })
        {
            automationPeer.RaiseNotificationEvent(
                Automation::Peers::AutomationNotificationKind::ActionCompleted,
                Automation::Peers::AutomationNotificationProcessing::MostRecent,
                opened ? RS_(L"Nav_PaneOpenedAnnouncement") : RS_(L"Nav_PaneClosedAnnouncement"),
                L"SettingsNavPaneState");
        }
    }

    void MainPage::SettingsNav_PaneOpened(const MUX::Controls::NavigationView&, const IInspectable&)
    {
        _AnnounceNavPaneState(true);
    }

    void MainPage::SettingsNav_PaneClosed(const MUX::Controls::NavigationView&, const IInspectable&)
    {
        _AnnounceNavPaneState(false);
        _ReleaseAgentProfilesIntroduction();
    }

    void MainPage::SetAgentProfilesIntroductionPresentationGate(const Editor::AgentProfilesIntroductionPresentationGate& gate)
    {
        _agentProfilesIntroductionPresentationGate = gate;
    }

    void MainPage::_TryShowAgentProfilesIntroduction()
    try
    {
        const auto state = ApplicationState::SharedInstance();
        if (_agentProfilesIntroductionPhase != AgentProfilesIntroductionPhase::Idle)
        {
            const auto tip = AgentProfilesIntroductionTip();
            _UpdateAgentProfilesIntroductionPopup();
            if (!tip.IsOpen() || !_CanShowAgentProfilesIntroduction())
            {
                _ReleaseAgentProfilesIntroduction();
                return;
            }
            if (_agentProfilesIntroductionPhase == AgentProfilesIntroductionPhase::Confirmed)
            {
                if (_agentProfilesIntroductionClaim)
                {
                    state.EndAgentProfilesIntroduction(_agentProfilesIntroductionClaim, true);
                    _agentProfilesIntroductionClaim = 0;
                }
            }
            else if (_IsAgentProfilesIntroductionPopupVisible() && !_agentProfilesIntroductionRenderingRevoker)
            {
                _agentProfilesIntroductionRenderingRevoker = Media::CompositionTarget::Rendering(winrt::auto_revoke, [weak = get_weak(), generation = _agentProfilesIntroductionGeneration, claim = _agentProfilesIntroductionClaim, tip](auto&&, const IInspectable& args) {
                    if (const auto page = weak.get();
                        page && page->_agentProfilesIntroductionGeneration == generation &&
                        page->_agentProfilesIntroductionClaim == claim &&
                        page->_agentProfilesIntroductionPhase == AgentProfilesIntroductionPhase::Opening &&
                        page->AgentProfilesIntroductionTip() == tip)
                    {
                        page->_ConfirmAgentProfilesIntroduction(args.as<Media::RenderingEventArgs>().RenderingTime());
                    }
                });
            }
            return;
        }
        if (state.AgentProfilesIntroductionShown())
        {
            _ReleaseAgentProfilesIntroduction();
            _agentProfilesIntroductionTimer.Stop();
            return;
        }
        if (!_CanShowAgentProfilesIntroduction(false))
        {
            _ReleaseAgentProfilesIntroduction();
            return;
        }
        // Do not fight a manual collapse or repeat scrolling after an interrupted reveal.
        if (_agentProfilesIntroductionRevealRequested && !SettingsNav().IsPaneOpen())
        {
            _ReleaseAgentProfilesIntroduction();
            return;
        }
        const auto target = ProfilesNavHeader();
        if (_agentProfilesIntroductionRevealRequested &&
            (target.ActualWidth() <= 0 || target.ActualHeight() <= 0 ||
             (_agentProfilesIntroductionScrollRequested && !_GetAgentProfilesIntroductionTargetBounds())))
        {
            _ReleaseAgentProfilesIntroduction();
            return;
        }
        if (!_agentProfilesIntroductionClaim)
        {
            // Reserve the shared introduction before changing this window's navigation.
            _agentProfilesIntroductionClaim = state.TryBeginAgentProfilesIntroduction();
            if (!_agentProfilesIntroductionClaim)
            {
                return;
            }
        }
        if (!_agentProfilesIntroductionRevealRequested)
        {
            _agentProfilesIntroductionRevealRequested = true;
            SettingsNav().IsPaneOpen(true);
            return;
        }
        if (!_agentProfilesIntroductionScrollRequested)
        {
            BringIntoViewOptions options;
            options.AnimationDesired(false);
            options.VerticalAlignmentRatio(0.5);
            target.StartBringIntoView(options);
            _agentProfilesIntroductionScrollRequested = true;
            return;
        }
        const auto bounds = _GetAgentProfilesIntroductionTargetBounds();
        if (!bounds)
        {
            _ReleaseAgentProfilesIntroduction();
            return;
        }
        if (bounds != _agentProfilesIntroductionTargetBounds)
        {
            _agentProfilesIntroductionTargetBounds = bounds;
            return;
        }
        const auto tip = FindName(L"AgentProfilesIntroductionTip").as<MUX::Controls::TeachingTip>();
        tip.Target(target);
        tip.RequestedTheme(ActualTheme());
        Automation::AutomationProperties::SetName(tip, RS_(L"AgentProfilesIntroductionTitle/Text"));
        Automation::AutomationProperties::SetHelpText(tip, RS_(L"AgentProfilesIntroductionDescription/Text"));
        _agentProfilesIntroductionPhase = AgentProfilesIntroductionPhase::Opening;
        const auto generation = ++_agentProfilesIntroductionGeneration;
        _agentProfilesIntroductionLayoutRevoker = tip.Content().as<FrameworkElement>().LayoutUpdated(winrt::auto_revoke, [weak = get_weak(), generation, claim = _agentProfilesIntroductionClaim, tip](auto&&, auto&&) {
            if (const auto page = weak.get();
                page && page->_agentProfilesIntroductionGeneration == generation &&
                page->_agentProfilesIntroductionClaim == claim &&
                page->_agentProfilesIntroductionPhase == AgentProfilesIntroductionPhase::Opening &&
                page->AgentProfilesIntroductionTip() == tip)
            {
                page->_TryShowAgentProfilesIntroduction();
            }
        });
        tip.IsOpen(true);
        _TryShowAgentProfilesIntroduction();
    }
    catch (...)
    {
        LOG_CAUGHT_EXCEPTION();
        if (_agentProfilesIntroductionPhase != AgentProfilesIntroductionPhase::Confirmed)
        {
            _ReleaseAgentProfilesIntroduction();
        }
    }

    bool MainPage::_CanShowAgentProfilesIntroduction(const bool requireTarget)
    {
        if (!IsLoaded() || !_hostingHwnd || GetForegroundWindow() != *_hostingHwnd ||
            (_agentProfilesIntroductionPresentationGate && !_agentProfilesIntroductionPresentationGate()))
        {
            return false;
        }
        for (auto ancestor = SettingsNav().as<DependencyObject>(); ancestor; ancestor = Media::VisualTreeHelper::GetParent(ancestor))
        {
            if (const auto element = ancestor.try_as<UIElement>(); element && (element.Visibility() != Visibility::Visible || element.Opacity() <= 0))
            {
                return false;
            }
        }
        if (requireTarget)
        {
            const auto bounds = _GetAgentProfilesIntroductionTargetBounds();
            if (!bounds || (_agentProfilesIntroductionPhase != AgentProfilesIntroductionPhase::Idle && bounds != _agentProfilesIntroductionTargetBounds))
            {
                return false;
            }
        }
        const auto hasAgentProfiles = std::ranges::any_of(_profileVMs, [](const auto& profile) {
            return profile.Source() == ::Microsoft::Terminal::AgentProfiles::Source &&
                   profile.IsManagedAgentProfile() && !profile.Orphaned() && !profile.Hidden();
        });
        if (!hasAgentProfiles)
        {
            return false;
        }
        const auto root = XamlRoot();
        if (!root)
        {
            return false;
        }
        const auto openPopups = Media::VisualTreeHelper::GetOpenPopupsForXamlRoot(root);
        for (const auto& popup : openPopups)
        {
            if (popup == _agentProfilesIntroductionPopup)
            {
                continue;
            }
            const auto popupChild = popup.Child();
            if (popupChild.try_as<ToolTip>())
            {
                continue;
            }
            // XAML's path-only light-dismiss mask is not competing popup content.
            const auto panel = popupChild.try_as<Panel>();
            if (!panel || !std::ranges::all_of(panel.Children(), [](const UIElement& child) {
                    return child.try_as<Windows::UI::Xaml::Shapes::Path>() != nullptr;
                }))
            {
                return false;
            }
        }
        return true;
    }

    void MainPage::_UpdateAgentProfilesIntroductionPopup() noexcept
    try
    {
        // The host can close the popup without clearing TeachingTip::IsOpen.
        if (_agentProfilesIntroductionPopup && !_agentProfilesIntroductionPopup.IsOpen())
        {
            _ReleaseAgentProfilesIntroduction();
            return;
        }
        const auto root = XamlRoot();
        if (_agentProfilesIntroductionPhase == AgentProfilesIntroductionPhase::Idle || !root)
        {
            return;
        }
        const auto tip = AgentProfilesIntroductionTip();
        tip.RequestedTheme(ActualTheme());
        _agentProfilesIntroductionPopup = nullptr;
        const auto content = tip.Content().as<FrameworkElement>();
        for (const auto& popup : Media::VisualTreeHelper::GetOpenPopupsForXamlRoot(root))
        {
            if (!popup.IsOpen() || Automation::AutomationProperties::GetAutomationId(popup) != Automation::AutomationProperties::GetAutomationId(tip))
            {
                continue;
            }
            for (auto ancestor = content.as<DependencyObject>(); ancestor; ancestor = Media::VisualTreeHelper::GetParent(ancestor))
            {
                if (ancestor == popup.Child())
                {
                    _agentProfilesIntroductionPopup = popup;
                    break;
                }
            }
            if (_agentProfilesIntroductionPopup)
            {
                break;
            }
        }
        if (_agentProfilesIntroductionPopup)
        {
            if (const auto popupChild = _agentProfilesIntroductionPopup.Child().try_as<FrameworkElement>())
            {
                popupChild.RequestedTheme(ActualTheme());
                const auto header = AgentProfilesIntroductionHeader();
                const auto closeButton = tip.as<IControlProtected>().GetTemplateChild(L"AlternateCloseButton").try_as<Button>();
                if (closeButton && header.ActualHeight() > 0 && closeButton.ActualHeight() > 0)
                {
                    const auto headerBounds = header.TransformToVisual(closeButton.Parent().as<UIElement>()).TransformBounds(Windows::Foundation::Rect{ 0, 0, static_cast<float>(header.ActualWidth()), static_cast<float>(header.ActualHeight()) });
                    auto margin = closeButton.Margin();
                    const auto top = headerBounds.Y + (headerBounds.Height - closeButton.ActualHeight()) / 2;
                    if (margin.Top != top)
                    {
                        margin.Top = top;
                        closeButton.Margin(margin);
                    }
                }
            }
        }
    }
    CATCH_LOG()

    std::optional<Windows::Foundation::Rect> MainPage::_GetAgentProfilesIntroductionTargetBounds()
    {
        const auto root = XamlRoot();
        const auto target = ProfilesNavHeader();
        if (!IsLoaded() || !SettingsNav().IsPaneOpen() || !root ||
            target.ActualWidth() <= 0 || target.ActualHeight() <= 0)
        {
            return std::nullopt;
        }
        return _agentProfilesIntroductionVisibleBounds(target, root.Content().as<FrameworkElement>());
    }

    bool MainPage::_IsAgentProfilesIntroductionPopupVisible()
    {
        const auto root = XamlRoot();
        if (!root || !_agentProfilesIntroductionPopup || !_agentProfilesIntroductionPopup.IsOpen())
        {
            return false;
        }
        const auto rootElement = root.Content().as<FrameworkElement>();
        return _agentProfilesIntroductionVisibleBounds(_agentProfilesIntroductionPopup.Child().try_as<FrameworkElement>(), rootElement).has_value() &&
               _agentProfilesIntroductionVisibleBounds(AgentProfilesIntroductionTip().Content().try_as<FrameworkElement>(), rootElement).has_value();
    }

    void MainPage::_ConfirmAgentProfilesIntroduction(const TimeSpan frame) noexcept
    try
    {
        _UpdateAgentProfilesIntroductionPopup();
        if (!AgentProfilesIntroductionTip().IsOpen() || !_CanShowAgentProfilesIntroduction())
        {
            _ReleaseAgentProfilesIntroduction();
            return;
        }
        if (!_IsAgentProfilesIntroductionPopupVisible())
        {
            _agentProfilesIntroductionRenderingRevoker.revoke();
            _agentProfilesIntroductionFrame.reset();
            return;
        }
        if (!_agentProfilesIntroductionFrame)
        {
            _agentProfilesIntroductionFrame = frame;
            return;
        }
        if (*_agentProfilesIntroductionFrame == frame)
        {
            return;
        }
        _agentProfilesIntroductionLayoutRevoker.revoke();
        _agentProfilesIntroductionRenderingRevoker.revoke();
        _agentProfilesIntroductionPhase = AgentProfilesIntroductionPhase::Confirmed;
        // The existing dismissal API consumes the claim after confirmed presentation.
        // Retain the token and phase if persistence throws so cleanup/timer can retry.
        ApplicationState::SharedInstance().EndAgentProfilesIntroduction(_agentProfilesIntroductionClaim, true);
        _agentProfilesIntroductionClaim = 0;
    }
    catch (...)
    {
        LOG_CAUGHT_EXCEPTION();
        if (_agentProfilesIntroductionPhase != AgentProfilesIntroductionPhase::Confirmed)
        {
            _ReleaseAgentProfilesIntroduction();
        }
    }

    void MainPage::_ReleaseAgentProfilesIntroduction() noexcept
    try
    {
        ++_agentProfilesIntroductionGeneration;
        _agentProfilesIntroductionLayoutRevoker.revoke();
        _agentProfilesIntroductionRenderingRevoker.revoke();
        _agentProfilesIntroductionFrame.reset();
        _agentProfilesIntroductionPopup = nullptr;
        _agentProfilesIntroductionTargetBounds.reset();
        if (const auto tip = AgentProfilesIntroductionTip(); tip && tip.IsOpen())
        {
            tip.IsOpen(false);
        }
        if (_agentProfilesIntroductionClaim)
        {
            ApplicationState::SharedInstance().EndAgentProfilesIntroduction(_agentProfilesIntroductionClaim, _agentProfilesIntroductionPhase == AgentProfilesIntroductionPhase::Confirmed);
            _agentProfilesIntroductionClaim = 0;
        }
        _agentProfilesIntroductionPhase = AgentProfilesIntroductionPhase::Idle;
    }
    CATCH_LOG()

    void MainPage::AgentProfilesIntroductionTip_Closed(const MUX::Controls::TeachingTip& sender, const IInspectable&)
    {
        if (!sender.IsOpen())
        {
            _ReleaseAgentProfilesIntroduction();
        }
    }

    // Function Description:
    // - Called when NavigationView items are invoked. Navigates to the corresponding page.
    // Arguments:
    // - args - additional event info from invoking the NavViewItem
    // Return Value:
    // - <none>
    void MainPage::SettingsNav_ItemInvoked(const MUX::Controls::NavigationView&, const MUX::Controls::NavigationViewItemInvokedEventArgs& args)
    {
        if (const auto clickedItemContainer = args.InvokedItemContainer())
        {
            if (clickedItemContainer.IsSelected())
            {
                // Clicked on the selected item.
                // Don't navigate to the same page again.
                return;
            }
            else
            {
                // If we are navigating to a new page, scroll to the top
                SettingsMainPage_ScrollViewer().ScrollToVerticalOffset(0);
            }

            if (const auto navString = clickedItemContainer.Tag().try_as<hstring>())
            {
                if (*navString == openJsonTag)
                {
                    const auto window = CoreWindow::GetForCurrentThread();
                    const auto rAltState = window.GetKeyState(VirtualKey::RightMenu);
                    const auto lAltState = window.GetKeyState(VirtualKey::LeftMenu);
                    const auto altPressed = WI_IsFlagSet(lAltState, CoreVirtualKeyStates::Down) ||
                                            WI_IsFlagSet(rAltState, CoreVirtualKeyStates::Down);
                    const auto target = altPressed ? SettingsTarget::DefaultsFile : SettingsTarget::SettingsFile;

                    TraceLoggingWrite(
                        g_hTerminalSettingsEditorProvider,
                        "OpenJson",
                        TraceLoggingDescription("Event emitted when the user clicks the Open JSON button in the settings UI"),
                        TraceLoggingValue(target == SettingsTarget::DefaultsFile ? "DefaultsFile" : "SettingsFile", "SettingsTarget", "The target settings file"),
                        TraceLoggingKeyword(MICROSOFT_KEYWORD_MEASURES),
                        TelemetryPrivacyDataTag(PDT_ProductAndServiceUsage));

                    OpenJson.raise(nullptr, target);
                    return;
                }
            }
            _Navigate(clickedItemContainer.Tag(), BreadcrumbSubPage::None);
        }
    }

    void MainPage::_PreNavigateHelper()
    {
        _profileViewModelChangedRevoker.revoke();
        _breadcrumbs.Clear();
    }

    void MainPage::_SetupColorSchemesEventHandling()
    {
        _colorSchemesPageViewModelChangedRevoker = _colorSchemesPageVM.PropertyChanged(winrt::auto_revoke, [=](auto&&, const PropertyChangedEventArgs& args) {
            const auto settingName{ args.PropertyName() };
            const auto boxedTag = box_value(colorSchemesTag);
            if (settingName == L"CurrentPage")
            {
                const auto currentScheme = _colorSchemesPageVM.CurrentScheme();
                if (_colorSchemesPageVM.CurrentPage() == ColorSchemesSubPage::EditColorScheme && currentScheme)
                {
                    contentFrame().Navigate(xaml_typename<Editor::EditColorScheme>(), winrt::make<NavigateToPageArgs>(currentScheme, *this));
                    _breadcrumbs.Append(winrt::make<Breadcrumb>(boxedTag, currentScheme.Name(), BreadcrumbSubPage::ColorSchemes_Edit));
                }
                else if (_colorSchemesPageVM.CurrentPage() == ColorSchemesSubPage::Base)
                {
                    _Navigate(boxedTag, BreadcrumbSubPage::None);
                }
            }
            else if (settingName == L"CurrentSchemeName")
            {
                _breadcrumbs.RemoveAtEnd();
                _breadcrumbs.Append(winrt::make<Breadcrumb>(boxedTag, _colorSchemesPageVM.CurrentScheme().Name(), BreadcrumbSubPage::ColorSchemes_Edit));
            }
        });
    }

    void MainPage::_SetupActionsEventHandling()
    {
        _actionsViewModelChangedRevoker = _actionsVM.PropertyChanged(winrt::auto_revoke, [=](auto&&, const PropertyChangedEventArgs& args) {
            const auto settingName{ args.PropertyName() };
            if (settingName == L"CurrentPage")
            {
                const auto boxedTag = box_value(actionsTag);
                if (_actionsVM.CurrentPage() == ActionsSubPage::Edit)
                {
                    contentFrame().Navigate(xaml_typename<Editor::EditAction>(), winrt::make<NavigateToPageArgs>(_actionsVM.CurrentCommand(), *this));
                    _breadcrumbs.Append(winrt::make<Breadcrumb>(boxedTag, RS_(L"Nav_EditAction/Content"), BreadcrumbSubPage::Actions_Edit));
                }
                else if (_actionsVM.CurrentPage() == ActionsSubPage::Base)
                {
                    _Navigate(boxedTag, BreadcrumbSubPage::None);
                }
            }
        });
    }

    void MainPage::_NavigateToProfileSubPage(const Editor::ProfileViewModel& profile, ProfileSubPage page, const IInspectable& breadcrumbTag, const hstring& elementToFocus)
    {
        if (page == ProfileSubPage::Base)
        {
            _ApplyHostAgentAvailability(profile);
            contentFrame().Navigate(xaml_typename<Editor::Profiles_Base>(), winrt::make<NavigateToPageArgs>(profile, *this, elementToFocus));
        }
        else if (page == ProfileSubPage::Appearance)
        {
            contentFrame().Navigate(xaml_typename<Editor::Profiles_Appearance>(), winrt::make<NavigateToPageArgs>(profile, *this, elementToFocus));
            _breadcrumbs.Append(winrt::make<Breadcrumb>(breadcrumbTag, RS_(L"Profile_Appearance/Header"), BreadcrumbSubPage::Profile_Appearance));
        }
        else if (page == ProfileSubPage::Terminal)
        {
            contentFrame().Navigate(xaml_typename<Editor::Profiles_Terminal>(), winrt::make<NavigateToPageArgs>(profile, *this, elementToFocus));
            _breadcrumbs.Append(winrt::make<Breadcrumb>(breadcrumbTag, RS_(L"Profile_Terminal/Header"), BreadcrumbSubPage::Profile_Terminal));
        }
        else if (page == ProfileSubPage::Advanced)
        {
            contentFrame().Navigate(xaml_typename<Editor::Profiles_Advanced>(), winrt::make<NavigateToPageArgs>(profile, *this, elementToFocus));
            _breadcrumbs.Append(winrt::make<Breadcrumb>(breadcrumbTag, RS_(L"Profile_Advanced/Header"), BreadcrumbSubPage::Profile_Advanced));
        }
        SettingsMainPage_ScrollViewer().ScrollToVerticalOffset(0);
    }

    void MainPage::_SetupProfileEventHandling(const Editor::ProfileViewModel profile)
    {
        // If this is the base layer, the breadcrumb tag should be the globalProfileTag instead of the
        // ProfileViewModel, because the navigation menu item for this profile is the globalProfileTag.
        // See MainPage::UpdateSettings for why this matters
        const auto breadcrumbTag = profile.IsBaseLayer() ? box_value(globalProfileTag) : box_value(profile);
        const auto breadcrumbText = profile.IsBaseLayer() ? RS_(L"Nav_ProfileDefaults/Content") : profile.Name();
        _profileViewModelChangedRevoker = profile.PropertyChanged(winrt::auto_revoke, [=](auto&&, const PropertyChangedEventArgs& args) {
            const auto settingName{ args.PropertyName() };
            if (settingName == L"CurrentPage")
            {
                const auto currentPage = profile.CurrentPage();
                if (currentPage == ProfileSubPage::Base)
                {
                    _breadcrumbs.Clear();
                    _breadcrumbs.Append(winrt::make<Breadcrumb>(breadcrumbTag, breadcrumbText, BreadcrumbSubPage::None));
                }
                _NavigateToProfileSubPage(profile, currentPage, breadcrumbTag, {});
            }
        });
    }

    // Method Description:
    // - Navigates to the page corresponding to the given nav tag. Updates the breadcrumb bar and selected nav view item accordingly.
    // Arguments:
    // - vm: the nav tag of the page to navigate to. Can be either the hstring for static pages or
    //         a view model object (i.e. ProfileViewModel, ColorSchemeViewModel, etc.) for dynamic pages
    // - subPage: the sub page to navigate to, used for pages that have multiple sub pages (i.e. Profile > Appearance/Terminal/Advanced)
    // - elementToFocus: the name of the element to focus on the target page
    void MainPage::_Navigate(const IInspectable& vm, BreadcrumbSubPage subPage, hstring elementToFocus)
    {
        _PreNavigateHelper();

        hstring selectedNavTag;

        if (const auto clickedItemTag = vm.try_as<hstring>())
        {
            selectedNavTag = *clickedItemTag;
            if (*clickedItemTag == launchTag)
            {
                contentFrame().Navigate(xaml_typename<Editor::Launch>(), winrt::make<NavigateToPageArgs>(winrt::make<LaunchViewModel>(_settingsClone), *this, elementToFocus));
                _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, RS_(L"Nav_Launch/Content"), BreadcrumbSubPage::None));
            }
            else if (*clickedItemTag == interactionTag)
            {
                contentFrame().Navigate(xaml_typename<Editor::Interaction>(), winrt::make<NavigateToPageArgs>(winrt::make<InteractionViewModel>(_settingsClone.GlobalSettings()), *this, elementToFocus));
                _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, RS_(L"Nav_Interaction/Content"), BreadcrumbSubPage::None));
            }
            else if (*clickedItemTag == renderingTag)
            {
                contentFrame().Navigate(xaml_typename<Editor::Rendering>(), winrt::make<NavigateToPageArgs>(winrt::make<RenderingViewModel>(_settingsClone), *this, elementToFocus));
                _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, RS_(L"Nav_Rendering/Content"), BreadcrumbSubPage::None));
            }
            else if (*clickedItemTag == compatibilityTag)
            {
                contentFrame().Navigate(xaml_typename<Editor::Compatibility>(), winrt::make<NavigateToPageArgs>(winrt::make<CompatibilityViewModel>(_settingsClone), *this, elementToFocus));
                _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, RS_(L"Nav_Compatibility/Content"), BreadcrumbSubPage::None));
            }
            else if (*clickedItemTag == actionsTag)
            {
                _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, RS_(L"Nav_Actions/Content"), BreadcrumbSubPage::None));
                if (subPage == BreadcrumbSubPage::Actions_Edit && _actionsVM.CurrentCommand() != nullptr)
                {
                    // Suppress the handler to avoid double-navigation
                    _actionsViewModelChangedRevoker.revoke();

                    // Navigate directly to EditAction instead of relying on PropertyChanged,
                    // which won't fire if CurrentPage is already Edit
                    _actionsVM.CurrentPage(ActionsSubPage::Edit);
                    contentFrame().Navigate(xaml_typename<Editor::EditAction>(), winrt::make<NavigateToPageArgs>(_actionsVM.CurrentCommand(), *this, elementToFocus));
                    _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, RS_(L"Nav_EditAction/Content"), BreadcrumbSubPage::Actions_Edit));

                    // Re-register the handler for future user-driven changes
                    _SetupActionsEventHandling();
                }
                else
                {
                    contentFrame().Navigate(xaml_typename<Editor::Actions>(), winrt::make<NavigateToPageArgs>(_actionsVM, *this, elementToFocus));
                    _actionsVM.CurrentPage(ActionsSubPage::Base);
                }
            }
            else if (*clickedItemTag == newTabMenuTag)
            {
                if (_newTabMenuPageVM.CurrentFolder())
                {
                    // Setting CurrentFolder triggers the PropertyChanged event,
                    // which will navigate to the correct page and update the breadcrumbs appropriately
                    _newTabMenuPageVM.CurrentFolder(nullptr);
                }
                else
                {
                    // Navigate to the NewTabMenu page
                    contentFrame().Navigate(xaml_typename<Editor::NewTabMenu>(), winrt::make<NavigateToPageArgs>(_newTabMenuPageVM, *this, elementToFocus));
                    _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, RS_(L"Nav_NewTabMenu/Content"), BreadcrumbSubPage::None));
                }
            }
            else if (*clickedItemTag == extensionsTag)
            {
                if (_extensionsVM.CurrentExtensionPackage())
                {
                    // Setting CurrentExtensionPackage triggers the PropertyChanged event,
                    // which will navigate to the correct page and update the breadcrumbs appropriately
                    _extensionsVM.CurrentExtensionPackage(nullptr);
                }
                else
                {
                    contentFrame().Navigate(xaml_typename<Editor::Extensions>(), winrt::make<NavigateToPageArgs>(_extensionsVM, *this, elementToFocus));
                    _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, RS_(L"Nav_Extensions/Content"), BreadcrumbSubPage::None));
                }
            }
            else if (*clickedItemTag == aiAgentsTag)
            {
                auto aiAgentsVm = winrt::make<AIAgentsViewModel>(_settingsClone.GlobalSettings());
                winrt::get_self<AIAgentsViewModel>(aiAgentsVm)->SessionsToggleEdited([weak = get_weak()](auto&&, bool) {
                    if (const auto page = weak.get())
                    {
                        page->_sessionsToggleEdited = true;
                    }
                });
                aiAgentsVm.InitShellIntegrationRequested([weak = get_weak()](auto&&, auto target) {
                    if (auto s = weak.get())
                    {
                        s->InitShellIntegrationRequested.raise(*s, target);
                    }
                });
                contentFrame().Navigate(xaml_typename<Editor::AIAgents>(), winrt::make<NavigateToPageArgs>(aiAgentsVm, *this, elementToFocus));
                contentFrame().Content().as<Editor::AIAgents>().ShowDialogRequested([weak = get_weak()](auto&&, const ContentDialog& dialog) {
                    if (const auto page = weak.get())
                    {
                        page->ShowDialogRequested.raise(*page, dialog);
                    }
                });
                _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, RS_(L"Nav_AIAgents/Content"), BreadcrumbSubPage::None));

                // Dismiss the "NEW" badge after the user visits the page
                Model::ApplicationState::SharedInstance().DismissBadge(AIAgentsPageId);
                if (auto badge = AIAgentsBadge())
                {
                    badge.Visibility(winrt::Windows::UI::Xaml::Visibility::Collapsed);
                }
            }
            else if (*clickedItemTag == globalProfileTag)
            {
                // lazy load profile defaults VM
                if (!_profileDefaultsVM)
                {
                    _profileDefaultsVM = _viewModelForProfile(_settingsClone.ProfileDefaults(), _settingsClone, Dispatcher());
                    _ApplyHostAgentAvailability(_profileDefaultsVM);
                    _profileDefaultsVM.SetupAppearances(_colorSchemesPageVM.AllColorSchemes());
                    _profileDefaultsVM.IsBaseLayer(true);
                }

                // Set CurrentPage before registering the handler to avoid double-navigation
                const ProfileSubPage profileSubPage = ProfileSubPageFromBreadcrumb(subPage);
                _profileDefaultsVM.CurrentPage(profileSubPage);

                // Navigate directly to the correct sub-page
                _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, RS_(L"Nav_ProfileDefaults/Content"), BreadcrumbSubPage::None));
                _NavigateToProfileSubPage(_profileDefaultsVM, profileSubPage, vm, elementToFocus);

                // Register handler for future user-driven sub-page changes
                _SetupProfileEventHandling(_profileDefaultsVM);
            }
            else if (*clickedItemTag == colorSchemesTag)
            {
                _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, RS_(L"Nav_ColorSchemes/Content"), BreadcrumbSubPage::None));
                contentFrame().Navigate(xaml_typename<Editor::ColorSchemes>(), winrt::make<NavigateToPageArgs>(_colorSchemesPageVM, *this, elementToFocus));

                if (subPage == BreadcrumbSubPage::ColorSchemes_Edit)
                {
                    _colorSchemesPageVM.CurrentPage(ColorSchemesSubPage::EditColorScheme);
                }
            }
            else if (*clickedItemTag == globalAppearanceTag)
            {
                contentFrame().Navigate(xaml_typename<Editor::GlobalAppearance>(), winrt::make<NavigateToPageArgs>(winrt::make<GlobalAppearanceViewModel>(_settingsClone.GlobalSettings()), *this, elementToFocus));
                _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, RS_(L"Nav_Appearance/Content"), BreadcrumbSubPage::None));
            }
            else if (*clickedItemTag == addProfileTag)
            {
                auto addProfileState{ winrt::make<AddProfilePageNavigationState>(_settingsClone) };
                addProfileState.AddNew({ get_weak(), &MainPage::_AddProfileHandler });
                contentFrame().Navigate(xaml_typename<Editor::AddProfile>(), winrt::make<NavigateToPageArgs>(addProfileState, *this, elementToFocus));
                _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, RS_(L"Nav_AddNewProfile/Content"), BreadcrumbSubPage::None));
            }
        }
        else if (const auto& profile = vm.try_as<Editor::ProfileViewModel>())
        {
            if (profile.Orphaned())
            {
                contentFrame().Navigate(xaml_typename<Editor::Profiles_Base_Orphaned>(), winrt::make<NavigateToPageArgs>(profile, *this, elementToFocus));
                _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, profile.Name(), BreadcrumbSubPage::None));
                profile.CurrentPage(ProfileSubPage::Base);
                _SetupProfileEventHandling(profile);
                return;
            }

            // Set CurrentPage before registering the handler to avoid double-navigation
            const ProfileSubPage profileSubPage = ProfileSubPageFromBreadcrumb(subPage);
            profile.CurrentPage(profileSubPage);

            // Navigate directly to the correct sub-page
            _breadcrumbs.Append(winrt::make<Breadcrumb>(vm, profile.Name(), BreadcrumbSubPage::None));
            _NavigateToProfileSubPage(profile, profileSubPage, vm, elementToFocus);

            if (const auto profileNavItem = _FindProfileNavItem(profile.OriginalProfileGuid()))
            {
                SettingsNav().SelectedItem(profileNavItem);
            }

            // Register handler for future user-driven sub-page changes
            _SetupProfileEventHandling(profile);
        }
        else if (const auto& colorSchemeVM = vm.try_as<Editor::ColorSchemeViewModel>())
        {
            selectedNavTag = colorSchemesTag;
            const auto boxedColorSchemesTag = box_value(colorSchemesTag);

            // Suppress the handler to avoid double-navigation
            _colorSchemesPageViewModelChangedRevoker.revoke();

            _breadcrumbs.Append(winrt::make<Breadcrumb>(boxedColorSchemesTag, RS_(L"Nav_ColorSchemes/Content"), BreadcrumbSubPage::None));

            if (subPage == BreadcrumbSubPage::None)
            {
                contentFrame().Navigate(xaml_typename<Editor::ColorSchemes>(), winrt::make<NavigateToPageArgs>(_colorSchemesPageVM, *this, elementToFocus));
                _colorSchemesPageVM.CurrentScheme(nullptr);
                _colorSchemesPageVM.CurrentPage(ColorSchemesSubPage::Base);
            }
            else
            {
                _colorSchemesPageVM.CurrentScheme(colorSchemeVM);
                _colorSchemesPageVM.CurrentPage(ColorSchemesSubPage::EditColorScheme);
                contentFrame().Navigate(xaml_typename<Editor::EditColorScheme>(), winrt::make<NavigateToPageArgs>(colorSchemeVM, *this, elementToFocus));
                _breadcrumbs.Append(winrt::make<Breadcrumb>(boxedColorSchemesTag, colorSchemeVM.Name(), BreadcrumbSubPage::ColorSchemes_Edit));
            }

            // Re-register the handler for future user-driven changes
            _SetupColorSchemesEventHandling();
        }
        else if (const auto& ntmEntryVM = vm.try_as<Editor::NewTabMenuEntryViewModel>())
        {
            selectedNavTag = newTabMenuTag;

            contentFrame().Navigate(xaml_typename<Editor::NewTabMenu>(), winrt::make<NavigateToPageArgs>(_newTabMenuPageVM, *this, elementToFocus));
            _breadcrumbs.Append(winrt::make<Breadcrumb>(box_value(newTabMenuTag), RS_(L"Nav_NewTabMenu/Content"), BreadcrumbSubPage::None));

            if (subPage == BreadcrumbSubPage::None)
            {
                _newTabMenuPageVM.CurrentFolder(nullptr);
            }
            else if (const auto& folderEntryVM = ntmEntryVM.try_as<Editor::FolderEntryViewModel>(); subPage == BreadcrumbSubPage::NewTabMenu_Folder && folderEntryVM)
            {
                // The given ntmEntryVM doesn't exist anymore since the whole tree had to be recreated.
                // Instead, let's look for a match by name and navigate to it.
                if (const auto& folderPath = _newTabMenuPageVM.FindFolderPathByName(folderEntryVM.Name()); folderPath.Size() > 0)
                {
                    for (const auto& step : folderPath)
                    {
                        // Take advantage of the PropertyChanged event to navigate
                        // to the correct folder and build the breadcrumbs as we go
                        _newTabMenuPageVM.CurrentFolder(step);
                    }
                }
                else
                {
                    // If we couldn't find a reasonable match, just go back to the root
                    _newTabMenuPageVM.CurrentFolder(nullptr);
                }
            }
        }
        else if (const auto& extPkgVM = vm.try_as<Editor::ExtensionPackageViewModel>())
        {
            selectedNavTag = extensionsTag;

            contentFrame().Navigate(xaml_typename<Editor::Extensions>(), winrt::make<NavigateToPageArgs>(_extensionsVM, *this, elementToFocus));
            _breadcrumbs.Append(winrt::make<Breadcrumb>(box_value(extensionsTag), RS_(L"Nav_Extensions/Content"), BreadcrumbSubPage::None));

            if (subPage == BreadcrumbSubPage::None)
            {
                _extensionsVM.CurrentExtensionPackage(nullptr);
            }
            else
            {
                bool found = false;
                for (const auto& pkgVM : _extensionsVM.ExtensionPackages())
                {
                    if (pkgVM.Package().Source() == extPkgVM.Package().Source())
                    {
                        // Take advantage of the PropertyChanged event to navigate
                        // to the correct extension package and build the breadcrumbs as we go.
                        const auto wasAlreadyOnExtension = (_extensionsVM.CurrentExtensionPackage() == pkgVM);
                        _extensionsVM.CurrentExtensionPackage(pkgVM);
                        found = true;

                        // If CurrentExtensionPackage was already this extension, PropertyChanged won't fire,
                        // so we add the breadcrumb manually.
                        if (wasAlreadyOnExtension)
                        {
                            _breadcrumbs.Append(winrt::make<Breadcrumb>(box_value(pkgVM), pkgVM.DisplayName(), BreadcrumbSubPage::Extensions_Extension));
                        }
                        break;
                    }
                }
                if (!found)
                {
                    // If we couldn't find a reasonable match, just go back to the root
                    _extensionsVM.CurrentExtensionPackage(nullptr);
                }
            }
        }
        else if (const auto& commandVM = vm.try_as<Editor::CommandViewModel>())
        {
            selectedNavTag = actionsTag;
            const auto boxedActionsTag = box_value(actionsTag);

            _breadcrumbs.Append(winrt::make<Breadcrumb>(boxedActionsTag, RS_(L"Nav_Actions/Content"), BreadcrumbSubPage::None));

            if (subPage == BreadcrumbSubPage::None || !commandVM)
            {
                contentFrame().Navigate(xaml_typename<Editor::Actions>(), winrt::make<NavigateToPageArgs>(_actionsVM, *this, elementToFocus));
                _actionsVM.CurrentCommand(nullptr);
            }
            else
            {
                // Suppress the handler to avoid double-navigation
                _actionsViewModelChangedRevoker.revoke();

                _actionsVM.CurrentCommand(commandVM);
                _actionsVM.CurrentPage(ActionsSubPage::Edit);
                contentFrame().Navigate(xaml_typename<Editor::EditAction>(), winrt::make<NavigateToPageArgs>(commandVM, *this, elementToFocus));
                _breadcrumbs.Append(winrt::make<Breadcrumb>(boxedActionsTag, RS_(L"Nav_EditAction/Content"), BreadcrumbSubPage::Actions_Edit));

                // Re-register the handler for future user-driven changes
                _SetupActionsEventHandling();
            }
        }

        // Select the appropriate nav item
        // NOTE: profiles are special in that they have their own nav item, so those are handled in the profile branch above
        if (!selectedNavTag.empty())
        {
            for (auto&& menuItem : _menuItemSource)
            {
                if (const auto& navViewItem{ menuItem.try_as<MUX::Controls::NavigationViewItem>() })
                {
                    if (const auto& tag{ navViewItem.Tag() })
                    {
                        if (const auto& stringTag{ tag.try_as<hstring>() })
                        {
                            if (*stringTag == selectedNavTag)
                            {
                                SettingsNav().SelectedItem(navViewItem);
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    void MainPage::SaveButton_Click(const IInspectable& /*sender*/, const RoutedEventArgs& /*args*/)
    {
        const auto globals = _settingsClone.GlobalSettings();
        globals.ClearAgentPaneYoloModeIfUnavailableDefault();
        globals.ClearAgentPaneYoloModeIfPolicyBlocked();

        _settingsClone.LogSettingChanges(false);
        std::shared_ptr<SessionHooksRequest> restore;
        bool saved = false;
        {
            std::scoped_lock lock{ sessionHooksRequestMutex };
            wil::unique_handle commitMutex{ CreateMutexW(nullptr, FALSE, HooksRestore::SettingsCommitMutexName) };
            const auto wait = commitMutex ? WaitForSingleObject(commitMutex.get(), 0) : WAIT_FAILED;
            const auto holdsCommitLock = wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED;
            if (!holdsCommitLock)
            {
                _saveRetryPending = true;
                const auto infoBar = SessionHooksRestoreInfoBar();
                infoBar.Severity(MUX::Controls::InfoBarSeverity::Warning);
                infoBar.Message(RS_(L"Settings_SessionHooksSaveBusy"));
                infoBar.IsOpen(true);
                return;
            }
            const auto unlock = wil::scope_exit([&]() noexcept {
                ReleaseMutex(commitMutex.get());
            });
            const auto before = _sessionsToggleEdited ? ReadStoredSessionsSetting() : std::nullopt;
            saved = _settingsClone.WriteSettingsToDisk();
            if (saved)
            {
                _sessionsToggleEdited = false;
                if (std::exchange(_saveRetryPending, false))
                {
                    SessionHooksRestoreInfoBar().IsOpen(false);
                }
            }
            const auto requested = globals.AgentSessionManagementEnabled();
            const auto allowed = !globals.IsAgentSessionHooksPolicyLocked();
            if (saved && (!requested || !allowed))
            {
                RegisterSessionHooksRequest(nullptr);
                CancelSessionHooksRequest();
                SessionHooksRestoreInfoBar().IsOpen(false);
            }
            if (HooksRestore::ShouldRestoreAfterSave(before, requested, saved, allowed))
            {
                CancelSessionHooksRequest();
                SessionHooksRestoreInfoBar().IsOpen(false);
                restore = std::make_shared<SessionHooksRequest>();
                if (RegisterSessionHooksRequest(restore.get()))
                {
                    activeSessionHooksRequest = restore;
                }
                else
                {
                    restore->event.reset();
                }
            }
        }
        const auto requestShellIntegration = _shellIntegrationSaveState.ObserveSave(globals.EffectiveAutoErrorDetectionEnabled(), saved);
        if (!saved)
        {
            ShowLoadWarningsDialog.raise(*this, _settingsClone.Warnings());
            return;
        }
        if (restore)
        {
            _RestoreSessionHooksAsync(std::move(restore));
        }

        // Both enabled modes require OSC 133, but only newly enabling detection
        // requests interactive setup. Unrelated saves (including a fresh user's
        // default true) are not consent to modify shell profiles. Advance the
        // baseline now so saves before the file-watcher reload do not repeat it.
        if (requestShellIntegration)
        {
            InitShellIntegrationRequested.raise(*this, ShellIntegrationTarget::Pwsh);
        }
    }

    winrt::fire_and_forget MainPage::_RestoreSessionHooksAsync(std::shared_ptr<SessionHooksRequest> request)
    try
    {
        // The published event also releases maintenance after this request completes.
        const auto finish = wil::scope_exit([&]() noexcept {
            if (request->event)
            {
                SetEvent(request->event.get());
            }
        });
        const auto weak = get_weak();
        const winrt::apartment_context ui;
        co_await winrt::resume_background();

        namespace Wta = ::Microsoft::Terminal::WtaProcess;
        const auto policy = HookPolicy::GetSnapshot();
        const auto allowClaude = ::Microsoft::Terminal::Settings::Model::AgentRegistry::IsNativeAgentProviderAllowed(L"claude", *policy);
        const auto allowCopilot = ::Microsoft::Terminal::Settings::Model::AgentRegistry::IsNativeAgentProviderAllowed(L"copilot", *policy);
        const auto allowAntigravity = ::Microsoft::Terminal::Settings::Model::AgentRegistry::IsNativeAgentProviderAllowed(L"antigravity", *policy);
        const auto allowGemini = ::Microsoft::Terminal::Settings::Model::AgentRegistry::IsNativeAgentProviderAllowed(L"gemini", *policy);
        const auto allowCodex = ::Microsoft::Terminal::Settings::Model::AgentRegistry::IsNativeAgentProviderAllowed(L"codex", *policy);
        const auto allowOpenCode = ::Microsoft::Terminal::Settings::Model::AgentRegistry::IsNativeAgentProviderAllowed(L"opencode", *policy);
        auto environment = Wta::BuildExtendedPathEnvBlock();
        std::wstring args{ L"hooks restore-sessions --cancel-event " };
        args.append(request->name);
        args.append(L" --settings-path \"");
        args.append(CascadiaSettings::SettingsPath().c_str());
        args.append(L"\"");
        if (allowClaude)
        {
            args.append(L" --allow-claude");
        }
        if (allowCopilot)
        {
            args.append(L" --allow-copilot");
        }
        if (allowAntigravity)
        {
            args.append(L" --allow-antigravity");
        }
        if (allowGemini)
        {
            args.append(L" --allow-gemini");
        }
        if (allowCodex)
        {
            args.append(L" --allow-codex");
        }
        if (allowOpenCode)
        {
            args.append(L" --allow-opencode");
        }
        Wta::CaptureResult result;
        if (request->event && !request->cancelled.load() && WaitForSingleObject(request->event.get(), 0) == WAIT_TIMEOUT &&
            HookPolicy::IsAgentSessionHooksAllowed() && ReadStoredSessionsSetting() == true)
        {
            result = Wta::RunWtaCapture(
                Wta::ResolveWtaExePath(),
                args,
                HooksRestore::RestoreProcessTimeoutMs,
                environment.empty() ? nullptr : environment.data(),
                false,
                &request->cancelled,
                true);
        }

        const auto report = result.completed ? HooksRestore::ParseRestoreReport(result.output) : std::nullopt;
        co_await ui;
        if (const auto page = weak.get();
            page && page->IsLoaded() && HookPolicy::IsAgentSessionHooksAllowed() && ReadStoredSessionsSetting() == true &&
            HooksRestore::CanShowRestoreReport(request->event.get(), request->cancelled.load(), page->_saveRetryPending))
        {
            std::wstring message;
            bool incomplete = true;
            if (report)
            {
                if (const auto restored = DisplayHookProviders(report->reEnabled); !restored.empty())
                {
                    message = RS_fmt(L"Settings_SessionHooksRestored", restored);
                }
                incomplete = !report->notRestored.empty();
                if (const auto notRestored = DisplayHookProviders(report->notRestored); !notRestored.empty())
                {
                    if (!message.empty())
                    {
                        message.append(L"\n");
                    }
                    message.append(RS_fmt(L"Settings_SessionHooksNotRestored", notRestored));
                }
            }
            else
            {
                message.assign(RS_(L"Settings_SessionHooksRestoreUnverified"));
            }
            if (!message.empty())
            {
                const auto infoBar = page->SessionHooksRestoreInfoBar();
                infoBar.Severity(incomplete ? MUX::Controls::InfoBarSeverity::Warning : MUX::Controls::InfoBarSeverity::Informational);
                infoBar.Message(winrt::hstring{ message });
                infoBar.IsOpen(true);
            }
        }
    }
    CATCH_LOG();

    void MainPage::ResetButton_Click(const IInspectable& /*sender*/, const RoutedEventArgs& /*args*/)
    {
        if (std::exchange(_saveRetryPending, false))
        {
            SessionHooksRestoreInfoBar().IsOpen(false);
        }
        UpdateSettings(_settingsSource);
    }

    void MainPage::BreadcrumbBar_ItemClicked(const Microsoft::UI::Xaml::Controls::BreadcrumbBar& /*sender*/, const Microsoft::UI::Xaml::Controls::BreadcrumbBarItemClickedEventArgs& args)
    {
        if (gsl::narrow_cast<uint32_t>(args.Index()) < (_breadcrumbs.Size() - 1))
        {
            const auto crumb = args.Item().as<Breadcrumb>();
            _Navigate(crumb->Tag(), crumb->SubPage());
        }
    }

    void MainPage::_InitializeProfilesList()
    {
        const auto& itemSource{ SettingsNav().MenuItemsSource() };
        if (!itemSource)
        {
            // There wasn't a MenuItemsSource set yet? The only way that's
            // possible is if we haven't used
            // _MoveXamlParsedNavItemsIntoItemSource to move the hardcoded menu
            // entries from XAML into our runtime menu item source. Do that now.

            _MoveXamlParsedNavItemsIntoItemSource();
        }

        // Hide the AI Agents "NEW" badge if the user has already visited the page
        if (Model::ApplicationState::SharedInstance().BadgeDismissed(AIAgentsPageId))
        {
            if (auto badge = AIAgentsBadge())
            {
                badge.Visibility(winrt::Windows::UI::Xaml::Visibility::Collapsed);
            }
        }

        // Manually create a NavigationViewItem and view model for each profile
        // and keep a reference to them in a map so that we
        // can easily modify the correct one when the associated
        // profile changes.
        _profileVMs.Clear();
        for (const auto& profile : _settingsClone.AllProfiles())
        {
            if (!profile.Deleted())
            {
                auto profileVM = _viewModelForProfile(profile, _settingsClone, Dispatcher());
                _ApplyHostAgentAvailability(profileVM);
                profileVM.SetupAppearances(_colorSchemesPageVM.AllColorSchemes());
                auto navItem = _CreateProfileNavViewItem(profileVM);
                _menuItemSource.Append(navItem);
            }
        }

        // Top off (the end of the nav view) with the Add Profile item
        MUX::Controls::NavigationViewItem addProfileItem;
        const auto addProfileText = RS_(L"Nav_AddNewProfile/Content");
        addProfileItem.Content(box_value(addProfileText));
        addProfileItem.Tag(box_value(addProfileTag));
        WUX::Controls::ToolTipService::SetToolTip(addProfileItem, box_value(addProfileText));

        FontIcon icon;
        // This is the "Add" symbol
        icon.Glyph(NavTagIconMap[addProfileTag]);
        addProfileItem.Icon(icon);

        _menuItemSource.Append(addProfileItem);
    }

    // BODGY
    // Does the very wacky business of moving all our MenuItems that we
    // hardcoded in XAML into a runtime MenuItemsSource. We'll then use _that_
    // MenuItemsSource as the source for our nav view entries instead. This
    // lets us hardcode the initial entries in precompiled XAML, but then adjust
    // the items at runtime. Without using a MenuItemsSource, the NavView just
    // crashes when items are removed (see GH#13673)
    void MainPage::_MoveXamlParsedNavItemsIntoItemSource()
    {
        if (SettingsNav().MenuItemsSource())
        {
            // We've already copied over the original items to a source. We can
            // just skip this now.
            return;
        }

        auto menuItems{ SettingsNav().MenuItems() };
        _originalNumItems = menuItems.Size();
        // Remove all the existing items, and move them to a separate vector
        // that we'll use as a MenuItemsSource. By doing this, we avoid a WinUI
        // bug (MUX#6302) where modifying the NavView.Items() directly causes a
        // crash. By leaving these static entries in XAML, we maintain the
        // benefit of instantiating them from the XBF, rather than at runtime.
        //
        // --> Copy it into an STL vector to simplify our code and reduce COM overhead.
        auto original = std::vector<IInspectable>{ _originalNumItems, nullptr };
        menuItems.GetMany(0, original);

        _menuItemSource = winrt::single_threaded_observable_vector<IInspectable>(std::move(original));

        SettingsNav().MenuItemsSource(_menuItemSource);
    }

    void MainPage::_CreateAndNavigateToNewProfile(const uint32_t index, const Model::Profile& profile)
    {
        const auto newProfile{ profile ? profile : _settingsClone.CreateNewProfile() };
        const auto profileViewModel{ _viewModelForProfile(newProfile, _settingsClone, Dispatcher()) };
        _ApplyHostAgentAvailability(profileViewModel);
        profileViewModel.SetupAppearances(_colorSchemesPageVM.AllColorSchemes());
        const auto navItem{ _CreateProfileNavViewItem(profileViewModel) };

        if (_menuItemSource)
        {
            _menuItemSource.InsertAt(index, navItem);
        }

        // Select and navigate to the new profile
        _Navigate(profileViewModel, BreadcrumbSubPage::None);
    }

    static MUX::Controls::InfoBadge _createGlyphIconBadge(wil::zwstring_view glyph)
    {
        MUX::Controls::InfoBadge badge;
        MUX::Controls::FontIconSource icon;
        icon.FontFamily(winrt::Windows::UI::Xaml::Media::FontFamily{ L"Segoe Fluent Icons, Segoe MDL2 Assets" });
        icon.FontSize(12);
        icon.Glyph(glyph);
        badge.IconSource(icon);
        return badge;
    }

    MUX::Controls::NavigationViewItem MainPage::_CreateProfileNavViewItem(const Editor::ProfileViewModel& profile)
    {
        MUX::Controls::NavigationViewItem profileNavItem;
        profileNavItem.Content(box_value(profile.Name()));
        profileNavItem.Tag(box_value<Editor::ProfileViewModel>(profile));
        profileNavItem.Icon(UI::IconPathConverter::IconWUX(profile.EvaluatedIcon()));
        WUX::Controls::ToolTipService::SetToolTip(profileNavItem, box_value(profile.Name()));

        if (profile.Orphaned())
        {
            profileNavItem.InfoBadge(_createGlyphIconBadge(L"\xE7BA") /* Warning Triangle */);
        }
        else if (profile.Hidden())
        {
            profileNavItem.InfoBadge(_createGlyphIconBadge(L"\xED1A") /* Hide */);
        }

        // Update the menu item when the icon/name changes
        auto weakMenuItem{ make_weak(profileNavItem) };
        profile.PropertyChanged([weakMenuItem](const auto&, const WUX::Data::PropertyChangedEventArgs& args) {
            if (auto menuItem{ weakMenuItem.get() })
            {
                const auto& tag{ menuItem.Tag().as<Editor::ProfileViewModel>() };
                if (args.PropertyName() == L"Icon")
                {
                    menuItem.Icon(UI::IconPathConverter::IconWUX(tag.EvaluatedIcon()));
                }
                else if (args.PropertyName() == L"Name")
                {
                    menuItem.Content(box_value(tag.Name()));
                    WUX::Controls::ToolTipService::SetToolTip(menuItem, box_value(tag.Name()));
                }
                else if (args.PropertyName() == L"Hidden")
                {
                    menuItem.InfoBadge(tag.Hidden() ? _createGlyphIconBadge(L"\xED1A") /* Hide */ : nullptr);
                }
            }
        });

        // Add an event handler for when the user wants to delete a profile.
        profile.DeleteProfileRequested({ this, &MainPage::_DeleteProfile });

        // Register the VM so that it appears in the search index
        _profileVMs.Append(profile);

        return profileNavItem;
    }

    void MainPage::_ApplyHostAgentAvailability(const Editor::ProfileViewModel& profile)
    {
        winrt::get_self<implementation::ProfileViewModel>(profile)->SetAvailableHostAgents(_availableHostAcpAgents, _availableHostDelegates);
    }

    safe_void_coroutine MainPage::_ProbeHostAgentAvailabilityAsync()
    {
        const auto dispatcher = Dispatcher();
        auto weakThis = get_weak();
        co_await winrt::resume_background();

        namespace Availability = ::Microsoft::Terminal::AgentAvailability;
        namespace Registry = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
        ::Microsoft::Terminal::WtaProcess::RefreshProcessPath();
        auto availableHostAcpAgents = Availability::ProbeHostAgentIds();
        std::unordered_set<std::wstring> availableHostDelegates;
        for (const auto& agent : Registry::BuiltinDelegateAgents)
        {
            if (Availability::IsAgentCliInstalled(agent.id))
            {
                availableHostDelegates.emplace(agent.id);
            }
        }

        co_await wil::resume_foreground(dispatcher);
        if (auto strongThis = weakThis.get())
        {
            strongThis->_availableHostAcpAgents = std::move(availableHostAcpAgents);
            strongThis->_availableHostDelegates = std::move(availableHostDelegates);
            for (const auto& profile : strongThis->_profileVMs)
            {
                strongThis->_ApplyHostAgentAvailability(profile);
            }
            if (strongThis->_profileDefaultsVM)
            {
                strongThis->_ApplyHostAgentAvailability(strongThis->_profileDefaultsVM);
            }
        }
    }

    void MainPage::_DeleteProfile(const IInspectable /*sender*/, const Editor::DeleteProfileEventArgs& args)
    {
        // Delete profile from settings model
        const auto guid{ args.ProfileGuid() };
        auto profileList{ _settingsClone.AllProfiles() };
        for (uint32_t i = 0; i < profileList.Size(); ++i)
        {
            if (profileList.GetAt(i).Guid() == guid)
            {
                if (!profileList.GetAt(i).IsDeletable())
                {
                    return;
                }
                profileList.RemoveAt(i);
                break;
            }
        }

        // remove selected item
        uint32_t index;
        auto selectedItem{ SettingsNav().SelectedItem() };
        if (_menuItemSource)
        {
            _menuItemSource.IndexOf(selectedItem, index);
            _menuItemSource.RemoveAt(index);

            // Remove it from the list of VMs
            auto profileVM = selectedItem.as<MUX::Controls::NavigationViewItem>().Tag().as<Editor::ProfileViewModel>();
            uint32_t vmIndex;
            if (_menuItemSource.IndexOf(profileVM, vmIndex))
            {
                _profileVMs.RemoveAt(vmIndex);
            }

            // navigate to the profile next to this one
            const auto newSelectedItem{ _menuItemSource.GetAt(index < _menuItemSource.Size() - 1 ? index : index - 1) };
            const auto newTag = newSelectedItem.as<MUX::Controls::NavigationViewItem>().Tag();
            if (const auto profileViewModel = newTag.try_as<ProfileViewModel>())
            {
                profileViewModel->FocusDeleteButton(true);
            }
            _Navigate(newTag, BreadcrumbSubPage::None);
            // Since we are navigating to a new profile after deletion, scroll up to the top
            SettingsMainPage_ScrollViewer().ChangeView(nullptr, 0.0, nullptr);
        }
    }

    IObservableVector<IInspectable> MainPage::Breadcrumbs() noexcept
    {
        return _breadcrumbs;
    }

    void MainPage::_NavigateToProfileHandler(const IInspectable& /*sender*/, winrt::guid profileGuid)
    {
        if (const auto profileNavItem = _FindProfileNavItem(profileGuid))
        {
            _Navigate(profileNavItem.Tag(), BreadcrumbSubPage::None);
        }
        // Silently fail if the profile wasn't found
    }

    MUX::Controls::NavigationViewItem MainPage::_FindProfileNavItem(winrt::guid profileGuid) const
    {
        for (auto&& menuItem : _menuItemSource)
        {
            if (const auto& navViewItem{ menuItem.try_as<MUX::Controls::NavigationViewItem>() })
            {
                if (const auto& tag{ navViewItem.Tag() })
                {
                    if (const auto& profileTag{ tag.try_as<ProfileViewModel>() })
                    {
                        if (profileTag->OriginalProfileGuid() == profileGuid)
                        {
                            return navViewItem;
                        }
                    }
                }
            }
        }
        return nullptr;
    }

    void MainPage::_NavigateToColorSchemeHandler(const IInspectable& /*sender*/, const IInspectable& /*args*/)
    {
        _Navigate(box_value(hstring{ colorSchemesTag }), BreadcrumbSubPage::ColorSchemes_Edit);
    }

    winrt::Windows::UI::Xaml::Media::Brush MainPage::BackgroundBrush()
    {
        return SettingsNav().Background();
    }

    // If the theme asks for Mica, then drop out our background, so that we
    // can have mica too.
    void MainPage::_UpdateBackgroundForMica()
    {
        // If we're in high contrast mode, don't override the theme.
        if (Windows::UI::ViewManagement::AccessibilitySettings accessibilitySettings; accessibilitySettings.HighContrast())
        {
            return;
        }

        bool isMicaAvailable = false;

        // Check to see if our hosting window supports Mica at all. We'll check
        // to see if the window has Mica enabled - if it does, then we can
        // assume that it supports Mica.
        //
        // We're doing this instead of checking if we're on Windows build 22621
        // or higher.
        if (_hostingHwnd.has_value())
        {
            int attribute = DWMSBT_NONE;
            const auto hr = DwmGetWindowAttribute(*_hostingHwnd, DWMWA_SYSTEMBACKDROP_TYPE, &attribute, sizeof(attribute));
            if (SUCCEEDED(hr))
            {
                isMicaAvailable = attribute == DWMSBT_MAINWINDOW;
            }
        }

        const auto theme = _settingsSource.GlobalSettings().CurrentTheme();
        const auto hasThemeForSettings{ theme.Settings() != nullptr };
        const auto appTheme = theme.RequestedTheme();
        const auto requestedTheme = (hasThemeForSettings) ? theme.Settings().RequestedTheme() : appTheme;

        RequestedTheme(requestedTheme);

        // GH#19927 - Theme the search box's internal popup so its
        // dropdown matches the app theme instead of the system theme
        _setThemeOnPopups(SettingsSearchBox(), requestedTheme);

        // Mica gets it's appearance from the app's theme, not necessarily the
        // Page's theme. In the case of dark app, light settings, mica will be a
        // dark color, and the text will also be dark, making the UI _very_ hard
        // to read. (and similarly in the inverse situation).
        //
        // To mitigate this, don't set the transparent background in the case
        // that our theme is different than the app's.
        const bool actuallyUseMica = isMicaAvailable && (appTheme == requestedTheme);

        const auto bgKey = (theme.Window() != nullptr && theme.Window().UseMica()) && actuallyUseMica ?
                               L"SettingsPageMicaBackground" :
                               L"SettingsPageBackground";

        // remember to use ThemeLookup to get the actual correct color for the
        // currently requested theme.
        if (const auto bgColor = ThemeLookup(Resources(), requestedTheme, winrt::box_value(bgKey)))
        {
            SettingsNav().Background(winrt::WUX::Media::SolidColorBrush(winrt::unbox_value<Windows::UI::Color>(bgColor)));
        }
    }

    safe_void_coroutine MainPage::SettingsSearchBox_TextChanged(const AutoSuggestBox& sender, const AutoSuggestBoxTextChangedEventArgs& args)
    {
        if (args.Reason() != AutoSuggestionBoxTextChangeReason::UserInput)
        {
            // Only respond to user input, not programmatic text changes
            co_return;
        }

        // remove leading spaces
        std::wstring queryW{ sender.Text() };
        const auto firstNonSpace{ queryW.find_first_not_of(L' ') };
        if (firstNonSpace == std::wstring::npos)
        {
            // only spaces
            const auto& searchBox = SettingsSearchBox();
            searchBox.ItemsSource(nullptr);
            searchBox.IsSuggestionListOpen(false);
            co_return;
        }

        const hstring sanitizedQuery{ queryW.substr(firstNonSpace) };
        if (sanitizedQuery.empty())
        {
            // empty query
            const auto& searchBox = SettingsSearchBox();
            searchBox.ItemsSource(nullptr);
            searchBox.IsSuggestionListOpen(false);
            co_return;
        }

        if (_currentSearch)
        {
            // a newer search has started, abandon this one
            _currentSearch.Cancel();
            co_return;
        }
        _currentSearch = SearchIndex::Instance().SearchAsync(sanitizedQuery,
                                                             _profileVMs.GetView(),
                                                             get_self<implementation::NewTabMenuViewModel>(_newTabMenuPageVM)->FolderTreeFlatList().GetView(),
                                                             _colorSchemesPageVM.AllColorSchemes().GetView(),
                                                             _extensionsVM.ExtensionPackages().GetView(),
                                                             _actionsVM.CommandList().GetView());
        const auto results = co_await _currentSearch;
        _currentSearch = nullptr;

        // Update the UI with the results
        const auto& searchBox = SettingsSearchBox();
        searchBox.ItemsSource(results);
        searchBox.IsSuggestionListOpen(true);
    }

    void MainPage::SettingsSearchBox_QuerySubmitted(const AutoSuggestBox& /*sender*/, const AutoSuggestBoxQuerySubmittedEventArgs& args)
    {
        if (args.ChosenSuggestion())
        {
            const auto& chosenResult{ args.ChosenSuggestion().as<FilteredSearchResult>() };
            if (chosenResult->IsNoResultsPlaceholder())
            {
                // don't navigate anywhere
                return;
            }

            // Navigate to the target page
            const auto& indexEntry{ chosenResult->SearchIndexEntry() };
            const auto& navigationArg{ chosenResult->NavigationArg() };
            const auto& subpage{ indexEntry.Entry->SubPage };
            const hstring elementToFocus{ indexEntry.Entry->ElementName };
            _Navigate(navigationArg, subpage, elementToFocus);
            SettingsSearchBox().Text(L"");
        }
    }

    void MainPage::SettingsSearchBox_SuggestionChosen(const AutoSuggestBox&, const AutoSuggestBoxSuggestionChosenEventArgs&)
    {
        // Don't navigate on arrow keys
        // Handle Enter/Click with QuerySubmitted() to instead
        // AutoSuggestBox will pass the chosen item to QuerySubmitted() via args.ChosenSuggestion()
    }

    safe_void_coroutine MainPage::_UpdateSearchIndex()
    {
        auto weakThis = get_weak();

        co_await winrt::resume_background();

        if (auto strongThis = weakThis.get())
        {
            if (strongThis->_currentSearch && strongThis->_currentSearch.Status() == AsyncStatus::Started)
            {
                strongThis->_currentSearch.Cancel();
            }
            SearchIndex::Instance().Reset();
        }
    }
}
