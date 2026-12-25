// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"
#include "TerminalPage.h"
#include "TabStrip.h"
#include "Utils.h"
#include <winrt/Windows.Devices.Input.h>

using namespace winrt;
using namespace winrt::Windows::Foundation;
using namespace winrt::Windows::UI::Xaml;
using namespace winrt::Microsoft::Terminal::Settings::Model;

namespace winrt::TerminalApp::implementation
{
    namespace
    {
        constexpr float dragThreshold = 5.f;

        bool pastThreshold(const Point start, const Point current) noexcept
        {
            return std::abs(current.X - start.X) >= dragThreshold || std::abs(current.Y - start.Y) >= dragThreshold;
        }

        Rect boundsIn(const FrameworkElement& element, const UIElement& relativeTo)
        {
            return element.TransformToVisual(relativeTo).TransformBounds(
                { 0, 0, static_cast<float>(element.ActualWidth()), static_cast<float>(element.ActualHeight()) });
        }

        bool containsPoint(const Rect bounds, const Point position) noexcept
        {
            return position.X >= bounds.X && position.Y >= bounds.Y &&
                   position.X < bounds.X + bounds.Width && position.Y < bounds.Y + bounds.Height;
        }
    }

    void TerminalPage::_SetupPaneDrag()
    {
        get_self<TabStrip>(_tabStrip)->PaneTitlePressed([weak = get_weak()](const auto& item, uint32_t id, const auto& args) {
            if (const auto page = weak.get())
            {
                if (const auto owner = page->_GetTabByTabViewItem(item))
                {
                    page->_BeginPaneDrag(page->_GetTabImpl(owner), id, args);
                }
            }
        });
        Root().Unloaded([weak = get_weak()](auto&&, auto&&) {
            if (const auto page = weak.get())
            {
                page->_CancelPaneDrag(false);
            }
        });
    }

    // Capture on the page before the containing Button or TreeViewList starts
    // a click/tab drag. Keyboard, UIA, middle button and touch scrolling keep
    // using the original controls. There is no external drag payload.
    void TerminalPage::_BeginPaneDrag(const com_ptr<Tab>& tab, const uint32_t id, const Input::PointerRoutedEventArgs& args)
    {
        if (!tab || _paneGesture || _rearranging || _changingTabLayout || _receivingContentTransfer ||
            _railSplitterPointer || tab->OrdinaryPaneCount() < 2 || !tab->GetRootPane())
        {
            return;
        }
        const auto pointer = args.Pointer();
        const auto root = Root();
        const auto point = args.GetCurrentPoint(root);
        if (pointer.PointerDeviceType() == Windows::Devices::Input::PointerDeviceType::Touch ||
            !point.Properties().IsLeftButtonPressed() || point.Properties().IsRightButtonPressed() || point.Properties().IsMiddleButtonPressed())
        {
            return;
        }
        const auto source = tab->FindOrdinaryPane(id);
        if (!source || !root.CapturePointer(pointer))
        {
            return;
        }

        args.Handled(true);
        auto& gesture = _paneGesture.emplace();
        gesture.pointer = pointer;
        gesture.owner = tab->get_weak();
        gesture.source = source;
        gesture.contentId = id;
        gesture.session = source->GetSessionId();
        gesture.origin = point.Position();
        gesture.moved = root.PointerMoved(auto_revoke, { get_weak(), &TerminalPage::_TrackPaneDrag });
        gesture.released = root.PointerReleased(auto_revoke, { get_weak(), &TerminalPage::_EndPaneDrag });
        const auto cancel = [weak = get_weak()](const IInspectable&, const Input::PointerRoutedEventArgs& e) {
            if (const auto page = weak.get(); page && page->_paneGesture && page->_paneGesture->pointer.PointerId() == e.Pointer().PointerId())
            {
                page->_CancelPaneDrag(false);
            }
        };
        gesture.canceled = root.PointerCanceled(auto_revoke, cancel);
        gesture.lost = root.PointerCaptureLost(auto_revoke, cancel);
        gesture.keyDown = root.PreviewKeyDown(auto_revoke, [weak = get_weak()](const IInspectable&, const Input::KeyRoutedEventArgs& e) {
            if (const auto page = weak.get(); page && page->_paneGesture && e.Key() == Windows::System::VirtualKey::Escape)
            {
                e.Handled(true);
                page->_CancelPaneDrag();
            }
        });
    }

    void TerminalPage::_CancelPaneDrag(const bool releaseCapture)
    {
        if (!_paneGesture)
        {
            return;
        }
        const auto pointer = _paneGesture->pointer;
        const auto dragging = _paneGesture->dragging;
        _paneGesture.reset(); // revoke listeners before releasing capture
        if (dragging)
        {
            PaneDragLayer().Visibility(Visibility::Collapsed);
        }
        if (releaseCapture && pointer)
        {
            Root().ReleasePointerCapture(pointer);
        }
    }

    TerminalPage::PaneDropSite TerminalPage::_PaneDropAt(const Point position)
    {
        const auto root = Root();
        if (position.X < 0 || position.Y < 0 || position.X >= root.ActualWidth() || position.Y >= root.ActualHeight())
        {
            return {};
        }
        if (_isVerticalLayout && _isVerticalRailVisible && containsPoint(boundsIn(_tabStrip, root), position))
        {
            // Hit-test realized rows, not tab indices: scrolled/filtered and
            // collapsed groups need not correspond to canonical tab order.
            const auto host = root.TransformToVisual(nullptr).TransformPoint(position);
            for (const auto& hit : Media::VisualTreeHelper::FindElementsInHostCoordinates(host, _tabStrip))
            {
                const auto grid = hit.try_as<Controls::Grid>();
                if (!grid)
                {
                    continue;
                }
                if (grid.Name() == L"SidebarPaneRow")
                {
                    if (const auto row = grid.DataContext().try_as<TerminalApp::TabStripPaneItem>())
                    {
                        if (const auto owner = _GetTabByTabViewItem(row.Tab()))
                        {
                            const auto tab = _GetTabImpl(owner);
                            if (tab)
                            {
                                return { tab, tab->FindOrdinaryPane(row.ContentId()), boundsIn(grid, root) };
                            }
                        }
                    }
                    return {};
                }
                if (grid.Name() == L"TabHeaderGrid")
                {
                    if (const auto row = grid.DataContext().try_as<TerminalApp::TabStripDisplayItem>())
                    {
                        if (const auto owner = _GetTabByTabViewItem(row.Tab()))
                        {
                            const auto tab = _GetTabImpl(owner);
                            return { tab, _SourceTerminalPaneForTab(tab, true), boundsIn(grid, root), true };
                        }
                    }
                    return {};
                }
            }
            return {}; // history, search, scrollbar or whitespace
        }
        if (containsPoint(boundsIn(_tabContent, root), position))
        {
            const auto tab = _GetFocusedTabImpl();
            if (tab && tab->GetRootPane())
            {
                // A drop anywhere on a visible pane (not only on its short
                // title) swaps it. Zoomed-out siblings have no loaded root.
                Rect bounds{};
                const auto hit = [&](const auto& pane) {
                    const auto element = pane->GetRootElement();
                    if (!element.IsLoaded())
                    {
                        return false;
                    }
                    bounds = boundsIn(element, root);
                    return containsPoint(bounds, position);
                };
                // Most moves stay in the same leaf. Check its live bounds
                // first instead of transforming every preceding pane again.
                auto anchor = _paneGesture ? _paneGesture->hovered.lock() : nullptr;
                if (!tab->OwnsPane(anchor) || anchor->IsHidden() || !hit(anchor))
                {
                    anchor = tab->GetRootPane()->WalkTree([&](const auto& p) -> std::shared_ptr<Pane> {
                        return p->ContentId() && !p->IsAgentPane() && hit(p) ? p : nullptr;
                    }, true);
                }
                if (anchor)
                {
                    return { tab, anchor, bounds };
                }
            }
        }
        return {};
    }

    void TerminalPage::_TrackPaneDrag(const IInspectable&, const Input::PointerRoutedEventArgs& args)
    {
        if (!_paneGesture || args.Pointer().PointerId() != _paneGesture->pointer.PointerId())
        {
            return;
        }
        args.Handled(true);
        const auto point = args.GetCurrentPoint(Root());
        if (!point.Properties().IsLeftButtonPressed())
        {
            _CancelPaneDrag();
            return;
        }
        _TrackPaneDragAt(point.Position());
    }

    void TerminalPage::_TrackPaneDragAt(const Point position)
    {
        auto& drag = _paneGesture.value();
        const auto tab = drag.owner.get();
        const auto source = drag.source.lock();
        if (!tab || !tab->OwnsPane(source) || source->ContentId() != drag.contentId || source->GetSessionId() != drag.session)
        {
            _CancelPaneDrag();
            return;
        }
        if (!drag.dragging)
        {
            if (!pastThreshold(drag.origin, position))
            {
                return;
            }
            if (!FindName(L"PaneDragLayer"))
            {
                _CancelPaneDrag();
                return;
            }
            PaneDragLabel().Text(RS_(L"PaneDragHint"));
            PaneDropOutline().Visibility(Visibility::Collapsed);
            PaneDragLayer().Visibility(Visibility::Visible);
            drag.dragging = true;
        }
        const auto hit = _PaneDropAt(position);
        // The same pane has two distinct targets: its sidebar row and its
        // canvas rectangle. The outline must follow the pointer between them.
        if (drag.hovered.lock() != hit.anchor || drag.hoveredTab.get() != hit.owner || drag.tabHeader != hit.tabHeader ||
            drag.hoveredBounds != hit.bounds || (drag.accepted && !hit.anchor))
        {
            drag.hoveredTab = hit.owner ? hit.owner->get_weak() : weak_ref<Tab>{};
            drag.tabHeader = hit.tabHeader;
            drag.hovered = hit.anchor;
            drag.hoveredBounds = hit.bounds;
            drag.hoveredContentId = hit.anchor ? hit.anchor->ContentId().value_or(0) : 0;
            drag.hoveredSession = hit.anchor ? hit.anchor->GetSessionId() : guid{};
            drag.accepted = _PlanPaneDrop(tab, source, hit).has_value();
            PaneDragLabel().Text(!drag.accepted ? RS_(L"PaneDragHint") : tab == hit.owner ? RS_(L"PaneDragSwap") : RS_(L"PaneDragMove"));
            const auto outline = PaneDropOutline();
            outline.Visibility(drag.accepted ? Visibility::Visible : Visibility::Collapsed);
            if (drag.accepted)
            {
                Controls::Canvas::SetLeft(outline, hit.bounds.X);
                Controls::Canvas::SetTop(outline, hit.bounds.Y);
                outline.Width(hit.bounds.Width);
                outline.Height(hit.bounds.Height);
            }
        }
        const auto caption = PaneDragCaption();
        const auto x = std::clamp(position.X + 14.0, 0.0, std::max(0.0, Root().ActualWidth() - caption.ActualWidth()));
        const auto y = std::clamp(position.Y + 14.0, 0.0, std::max(0.0, Root().ActualHeight() - caption.ActualHeight()));
        Controls::Canvas::SetLeft(caption, x);
        Controls::Canvas::SetTop(caption, y);
    }

    void TerminalPage::_EndPaneDrag(const IInspectable&, const Input::PointerRoutedEventArgs& args)
    {
        if (!_paneGesture || args.Pointer().PointerId() != _paneGesture->pointer.PointerId())
        {
            return;
        }
        args.Handled(true);
        _FinishPaneDragAt(args.GetCurrentPoint(Root()).Position());
    }

    void TerminalPage::_FinishPaneDragAt(const Point position)
    {
        const auto& drag = _paneGesture.value();
        const auto tab = drag.owner.get();
        const auto source = drag.source.lock();
        const auto id = drag.contentId;
        const auto click = !drag.dragging && !pastThreshold(drag.origin, position);
        const auto valid = tab && tab->OwnsPane(source) && source->ContentId() == id && source->GetSessionId() == drag.session;
        const auto target = valid && drag.dragging ? _PaneDropAt(position) : PaneDropSite{};
        const auto drop = drag.dragging && drag.accepted && target.anchor && drag.hovered.lock() == target.anchor &&
                          drag.hoveredTab.get() == target.owner && drag.tabHeader == target.tabHeader &&
                          drag.hoveredContentId == target.anchor->ContentId() && drag.hoveredSession == target.anchor->GetSessionId();
        _CancelPaneDrag();

        if (valid && click)
        {
            _ActivatePaneFromTabStrip(make<TabStripPaneEventArgs>(tab->TabViewItem(), id));
        }
        else if (drop)
        {
            _CommitPaneDrop(tab, source, target);
        }
    }

    // An empty plan is an inert drop: in particular, no detach, unzoom or
    // activation. Automatic here denotes a swap, not a new split.
    std::optional<SplitDirection> TerminalPage::_PlanPaneDrop(const com_ptr<Tab>& sourceTab,
                                                              const std::shared_ptr<Pane>& source,
                                                              const PaneDropSite& target) const
    {
        const auto& destination = target.owner;
        if (!sourceTab || !destination || !source || !target.anchor || source == target.anchor ||
            _changingTabLayout || _rearranging || _removing || _mutatingTabCollections || _receivingContentTransfer ||
            _windowCloseAccepted || _windowPanesShutdown || !_GetTabIndex(*sourceTab) || !_GetTabIndex(*destination) ||
            *sourceTab == _settingsTab || *destination == _settingsTab || sourceTab->OrdinaryPaneCount() < 2 ||
            source->IsAgentPane() || target.anchor->IsAgentPane() || (sourceTab == destination && target.tabHeader) ||
            sourceTab->IsChangingPaneVisibility() || destination->IsChangingPaneVisibility() ||
            !sourceTab->OwnsPane(source) || !destination->OwnsPane(target.anchor))
        {
            return std::nullopt;
        }
        for (const auto& p : { source, target.anchor })
        {
            if (const auto control = p->GetTerminalControl(); control && control.TransferState() != Microsoft::Terminal::Control::ContentTransferState::Owned)
            {
                return std::nullopt;
            }
        }
        if (sourceTab == destination)
        {
            return SplitDirection::Automatic;
        }
        if (sourceTab->GetPaneCloseScope(*source->ContentId()).size() != 1)
        {
            return std::nullopt; // cannot leave an orphaned assistant
        }
        const Size available{ static_cast<float>(_tabContent.ActualWidth()), static_cast<float>(_tabContent.ActualHeight()) };
        return destination->GetRootPane()->PreCalculateCanSplit(target.anchor, SplitDirection::Automatic, 0.5f, available).value_or(std::nullopt);
    }

    bool TerminalPage::_CommitPaneDrop(const com_ptr<Tab>& sourceTab, const std::shared_ptr<Pane>& source, const PaneDropSite& target)
    {
        const auto plan = _PlanPaneDrop(sourceTab, source, target);
        if (!plan)
        {
            return false;
        }
        const auto keepAlive = get_strong();
        SidebarUpdateBatch batch{ *this, _isVerticalLayout };
        const auto& destination = target.owner;
        if (sourceTab == destination)
        {
            const auto swapped = sourceTab->SwapPanePositions(source, target.anchor);
            batch.Commit();
            return swapped;
        }

        // This is a move inside this TerminalPage, never a close/relaunch or
        // cross-window serialization. Rebind the existing pane's handlers.
        if (sourceTab->IsZoomed())
        {
            sourceTab->ExitZoom();
        }
        if (destination->IsZoomed())
        {
            destination->ExitZoom();
        }
        const auto destinationSession = target.anchor->GetSessionId();
        const auto moved = sourceTab->DetachPane(source);
        if (!moved)
        {
            return false;
        }
        // Detach can synchronously invoke application callbacks. If they
        // removed the target, put the live content back in its owning tab.
        if (!_GetTabIndex(*destination) || !destination->OwnsPane(target.anchor) || target.anchor->GetSessionId() != destinationSession)
        {
            sourceTab->AttachPane(moved, _SourceTerminalPaneForTab(sourceTab, true));
            batch.Commit();
            return false;
        }
        destination->AttachPane(moved, target.anchor, *plan);
        _NotifyRestoredSessionBindings(destination);
        _ApplyTabListProjection();
        batch.Commit();
        if (_isVerticalLayout && !_isVerticalRailCollapsed)
        {
            get_self<TabStrip>(_tabStrip)->ExpandPaneGroup(destination->TabViewItem());
        }
        if (!moved->IsHidden())
        {
            _SetFocusedTab(*destination);
            destination->RequestFocusActiveControl.raise();
        }
        return true;
    }
}
