// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"
#include "ScrollBarVisualStateManager.h"
#include "ScrollBarVisualStateManager.g.cpp"

using namespace winrt::Windows::UI::Xaml::Media;

namespace winrt::Microsoft::Terminal::Control::implementation
{
    bool ScrollBarVisualStateManager::GoToStateCore(
        winrt::Windows::UI::Xaml::Controls::Control const& control,
        winrt::Windows::UI::Xaml::FrameworkElement const& templateRoot,
        winrt::hstring const& stateName,
        winrt::Windows::UI::Xaml::VisualStateGroup const& group,
        winrt::Windows::UI::Xaml::VisualState const& state,
        bool useTransitions)
    {
        auto termControl = _termControl.get();
        if (!termControl)
        {
            // XAML can measure a pane's template before it has a visual parent,
            // including when moving it between tabs. Don't cache a failed lookup:
            // use the default state until a transition can resolve the owner.
            for (auto parent = VisualTreeHelper::GetParent(control); parent; parent = VisualTreeHelper::GetParent(parent))
            {
                if (const auto owner = parent.try_as<Control::TermControl>())
                {
                    termControl.copy_from(winrt::get_self<TermControl>(owner));
                    _termControl = termControl->get_weak();
                    break;
                }
            }
        }

        if (termControl && (stateName == L"Collapsed" || stateName == L"CollapsedWithoutAnimation") &&
            termControl->Settings().ScrollState() == ScrollbarState::Always)
        {
            for (const auto& foundState : group.States())
            {
                if (foundState.Name() == L"ExpandedWithoutAnimation")
                {
                    return base_type::GoToStateCore(control, templateRoot, foundState.Name(), group, foundState, false);
                }
            }
        }

        return base_type::GoToStateCore(control, templateRoot, stateName, group, state, useTransitions);
    }
}
