// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"
#include "Tab.h"
#include "TabHeaderControl.h"
#include "Utils.h"

using namespace winrt;
using namespace winrt::Windows::UI::Xaml;
using namespace winrt::Windows::System;
using namespace winrt::Microsoft::Terminal::Control;
namespace PP = ::Microsoft::Terminal::PanePresentation;

namespace winrt::TerminalApp::implementation
{
    void Tab::SetPaneUI(const DataTemplate& header, std::function<PaneActivity(const TermControl&)> resolver)
    {
        _paneHeaderTemplate = header;
        _resolvePaneActivity = std::move(resolver);
        _RebuildPaneTree();
    }

    // Only structural changes rebuild this index. No strong references to
    // removed content and no use of tab-local navigation IDs as content IDs.
    void Tab::_RebuildPaneTree(const bool geometryOnly)
    {
        if (!geometryOnly)
        {
            _ordinaryPanes.clear();
        }
        std::vector<PP::Node> layout;
        const auto visit = [&](const auto& self, const std::shared_ptr<Pane>& pane) -> std::optional<size_t> {
            if (!pane || pane->IsAgentPane())
            {
                return std::nullopt;
            }
            if (pane->_IsLeaf())
            {
                if (!pane->_contentId || !pane->_content)
                {
                    return std::nullopt;
                }
                const auto id = *pane->_contentId;
                if (!geometryOnly)
                {
                    _ordinaryPanes.emplace(id, pane);
                }
                layout.push_back({ .id = id });
            }
            else
            {
                const auto first = self(self, pane->_firstChild);
                const auto second = self(self, pane->_secondChild);
                if (!first || !second)
                {
                    return first ? first : second;
                }
                layout.push_back({ .first = *first, .second = *second, .columns = pane->_splitState == SplitState::Vertical, .fraction = pane->_desiredSplitPosition });
            }
            return layout.size() - 1;
        };
        visit(visit, _rootPane);
        if (layout != _paneLayout)
        {
            _paneLayout = std::move(layout);
            if (geometryOnly && _paneMap)
            {
                const auto scale = _mapScale;
                auto tiles = PP::Arrange(_paneLayout, static_cast<int>(std::lround(16 * scale)), static_cast<int>(std::lround(14 * scale)),
                                         std::max(3, static_cast<int>(std::lround(3 * scale))), std::max(1, static_cast<int>(std::lround(scale))));
                if (_paneTiles == tiles)
                {
                    return;
                }
                _paneTiles = std::move(tiles);
            }
            else
            {
                _paneTiles.clear();
            }
            _mapDirty = true;
        }
        if (!geometryOnly)
        {
            _UpdatePaneHeaders();
        }
        _UpdatePaneMap();
    }

    void Tab::_QueuePaneGeometryUpdate()
    {
        if (!_geometryQueued)
        {
            _geometryQueued = DispatcherQueue::GetForCurrentThread().TryEnqueue(DispatcherQueuePriority::Low, [weak = get_weak()] {
                if (const auto tab = weak.get())
                {
                    tab->_geometryQueued = false;
                    if (tab->_rootPane)
                    {
                        tab->_RebuildPaneTree(true);
                    }
                }
            });
        }
    }

    std::shared_ptr<Pane> Tab::_PreferredPane(const bool includeHidden) const
    {
        std::unordered_map<uint32_t, std::shared_ptr<Pane>> byNavigationId;
        std::shared_ptr<Pane> first;
        for (const auto& node : _paneLayout)
        {
            if (node.id)
            {
                if (const auto p = _ordinaryPanes.at(node.id).lock(); p && (includeHidden || !p->IsHidden()))
                {
                    if (p == _activePane)
                    {
                        return p;
                    }
                    if (!first)
                    {
                        first = p;
                    }
                    if (const auto id = p->Id())
                    {
                        byNavigationId.emplace(*id, p);
                    }
                }
            }
        }
        for (const auto id : _mruPanes)
        {
            if (const auto it = byNavigationId.find(id); it != byNavigationId.end())
            {
                return it->second;
            }
        }
        return first;
    }

    bool Tab::IsVisibleTerminal(const TermControl& control) const
    {
        return control && _rootPane && _rootPane->WalkTree([&](const auto& pane) {
            return pane->GetTerminalControl() == control;
        }, true);
    }

    void Tab::_ReturnFocusFromPaneCommand()
    {
        if (const auto host = Content(); host && host.IsLoaded())
        {
            const auto old = std::exchange(_changingPaneVisibility, true);
            const auto reset = wil::scope_exit([&] { _changingPaneVisibility = old; });
            RequestFocusActiveControl.raise();
        }
    }

    void Tab::_FocusAfterVisibilityChange(const std::shared_ptr<Pane>& pane, const bool requestFocus)
    {
        if (!pane || pane->IsHidden())
        {
            return;
        }
        if (_activePane != pane || !pane->WasLastFocused())
        {
            _UpdateActivePane(pane);
            _RecalculateAndApplyTabColor();
        }
        if (!requestFocus || !Content() || !Content().XamlRoot())
        {
            return;
        }
        const auto root = Content().XamlRoot();
        const auto previous = Input::FocusManager::GetFocusedElement(root);
        // A just-reattached control isn't focusable until the next layout pass.
        // Don't steal focus from a different tab, menu or freshly focused input.
        DispatcherQueue::GetForCurrentThread().TryEnqueue(DispatcherQueuePriority::Low, [weak = get_weak(), target = std::weak_ptr{ pane }, root, previous] {
            const auto tab = weak.get();
            const auto leaf = target.lock();
            if (tab && leaf && leaf == tab->_activePane && !leaf->IsHidden() && leaf->GetContent() &&
                leaf->GetRootElement().IsLoaded() && leaf->GetRootElement().XamlRoot() == root &&
                Input::FocusManager::GetFocusedElement(root) == previous)
            {
                tab->_changingPaneVisibility = true;
                const auto reset = wil::scope_exit([&] { tab->_changingPaneVisibility = false; });
                leaf->GetContent().Focus(FocusState::Programmatic);
            }
        });
    }

    // A close/exit/move may promote the content of a hidden sibling into
    // another Pane object. Repair focus by membership, not pointer position.
    void Tab::_OnPaneStructureChanged()
    {
        if (!_rootPane || _reconcilingPaneTree || _changingPaneVisibility)
        {
            return;
        }
        _reconcilingPaneTree = true;
        const auto reset = wil::scope_exit([&] { _reconcilingPaneTree = false; });
        _rootPane->_UpdateHiddenBranches();
        _RebuildPaneTree();
        auto preferred = _PreferredPane();
        if (!preferred && !_ordinaryPanes.empty())
        {
            preferred = _PreferredPane(true);
            if (preferred)
            {
                preferred->_visibility = PaneVisibility::No;
                _rootPane->_UpdateHiddenBranches();
                _mapDirty = true;
                _UpdatePaneHeaders();
                _UpdatePaneMap();
            }
        }
        if (preferred && !_zoomedPane)
        {
            _rootPane->_borders = Borders::None;
            _rootPane->_ApplySplitDefinitions();
            if (!_activePane || (!_activePane->IsAgentPane() &&
                                 (_activePane->IsHidden() || (_activePane->_IsLeaf() && !OwnsPane(_activePane)) || !_rootPane->GetActivePane())))
            {
                _FocusAfterVisibilityChange(preferred, IsFocused());
            }
        }
        _UpdateAgentPaneIndicators();
        _UpdateConnectionClosedState();
        PaneProjectionChanged.raise();
    }

    std::vector<PP::Entry> Tab::_PaneEntries(const bool refreshActivity) const
    {
        std::vector<PP::Entry> result;
        result.reserve(_ordinaryPanes.size());
        for (const auto& node : _paneLayout)
        {
            if (!node.id)
            {
                continue;
            }
            if (const auto p = _ordinaryPanes.at(node.id).lock(); p && p->_contentId == node.id && p->_content)
            {
                const auto activity = refreshActivity && _resolvePaneActivity && !p->IsHidden() ?
                                          _resolvePaneActivity(p->GetTerminalControl()) : p->_activity;
                result.push_back({ node.id, p->_visibility, activity });
            }
        }
        return result;
    }

    bool Tab::ApplyPaneVisibility(const PaneAction action, const uint32_t contentId)
    {
        if (!_rootPane || _changingPaneVisibility || _reconcilingPaneTree)
        {
            return false;
        }
        const auto preferred = _PreferredPane();
        auto plan = _PaneEntries(action == PaneAction::HideRunning);
        const auto restoreOne = action == PaneAction::Restore || action == PaneAction::ShowOnly;
        if (restoreOne)
        {
            const auto target = FindOrdinaryPane(contentId);
            if (!target || !target->IsHidden())
            {
                return false; // stale flyout, never hide a different pane
            }
        }
        if (PP::Plan(plan, action, contentId, preferred ? preferred->ContentId().value_or(0) : 0) == 0)
        {
            return false;
        }
        return _CommitVisibility(plan, restoreOne ? contentId : 0,
                                 action == PaneAction::Restore || action == PaneAction::RestoreBatch || action == PaneAction::RestoreAll);
    }

    bool Tab::_CommitVisibility(const std::span<const PP::Entry> plan, const uint32_t focus, const bool checkSize)
    {
        if (plan.empty() || plan.size() != _ordinaryPanes.size() || std::ranges::none_of(plan, [](const auto& e) { return e.hidden == PaneVisibility::No; }))
        {
            return false;
        }
        // Validate and measure the proposed tree without changing any visuals.
        std::unordered_map<uint32_t, PaneVisibility> reasons;
        std::vector<std::shared_ptr<Pane>> leaves;
        leaves.reserve(plan.size());
        for (const auto& e : plan)
        {
            const auto it = _ordinaryPanes.find(e.id);
            const auto leaf = it != _ordinaryPanes.end() ? it->second.lock() : nullptr;
            if (!leaf || !leaf->_content || leaf->_contentId != e.id)
            {
                return false;
            }
            leaves.push_back(leaf);
            reasons.emplace(e.id, e.hidden);
        }
        if (checkSize)
        {
            using Windows::Foundation::Size;
            const auto measure = [&](const auto& self, const std::shared_ptr<Pane>& p) -> std::optional<Size> {
                if (p->_IsLeaf())
                {
                    if (!p->_content || (p->IsAgentPane() ? p->IsHidden() : reasons.at(*p->_contentId) != PaneVisibility::No))
                    {
                        return std::nullopt;
                    }
                    auto size = p->_content.MinimumSize();
                    if (_paneHeaderTemplate && !p->IsAgentPane() && plan.size() > 1)
                    {
                        size.Width = std::max(size.Width, Pane::HeaderMinWidth);
                        size.Height += Pane::HeaderHeight;
                    }
                    return size;
                }
                const auto first = self(self, p->_firstChild);
                const auto second = self(self, p->_secondChild);
                if (!first || !second)
                {
                    return first ? first : second;
                }
                return p->_splitState == SplitState::Vertical ?
                           Size{ first->Width + second->Width + 4.f, std::max(first->Height, second->Height) } :
                           Size{ std::max(first->Width, second->Width), first->Height + second->Height + 4.f };
            };
            const auto size = measure(measure, _rootPane);
            const auto host = Content();
            if (size && host && host.ActualWidth() > 0 && host.ActualHeight() > 0 &&
                (size->Width > host.ActualWidth() || size->Height > host.ActualHeight()))
            {
                PaneRestoreFailed.raise();
                return false;
            }
        }
        const auto wasFocused = IsFocused();
        _changingPaneVisibility = true;
        const auto reset = wil::scope_exit([&] { _changingPaneVisibility = false; });
        if (_zoomedPane)
        {
            ExitZoom();
        }
        for (size_t i = 0; i < plan.size(); ++i)
        {
            leaves[i]->_visibility = plan[i].hidden;
        }
        _rootPane->_UpdateHiddenBranches();
        _rootPane->_borders = Borders::None;
        _rootPane->_ApplySplitDefinitions();
        if (focus || !_activePane || _activePane->IsHidden())
        {
            _FocusAfterVisibilityChange(focus ? _ordinaryPanes.at(focus).lock() : _PreferredPane(), wasFocused);
        }
        _mapDirty = true;
        _UpdatePaneHeaders();
        _UpdatePaneMap();
        _UpdateAgentPaneIndicators();
        _UpdateConnectionClosedState();
        PaneProjectionChanged.raise();
        return true;
    }

    void Tab::HidePane()
    {
        if (!_activePane || !_rootPane)
        {
            return;
        }
        if (_activePane->IsAgentPane())
        {
            StashAgentPane();
        }
        else if (const auto id = _activePane->ContentId())
        {
            ApplyPaneVisibility(PaneAction::Hide, *id);
        }
        else
        {
            // A parent selection is a set of leaves, not a second hide mask.
            auto plan = _PaneEntries(false);
            std::unordered_set<uint32_t> selected;
            _activePane->WalkTree([&](const auto& p) {
                if (const auto id = p->ContentId())
                {
                    selected.insert(*id);
                }
            }, true);
            for (auto& e : plan)
            {
                if (selected.contains(e.id))
                {
                    e.hidden = PaneVisibility::Manual;
                }
            }
            _CommitVisibility(plan, 0, false);
        }
    }

    bool Tab::HasHiddenPane() const
    {
        return _rootPane && _rootPane->ContainsHiddenPane();
    }

    void Tab::ShowPane()
    {
        uint32_t id = 0;
        for (const auto& e : _PaneEntries(false))
        {
            if (e.hidden != PaneVisibility::No)
            {
                if (id)
                {
                    _ShowRestoreMenu();
                    return;
                }
                id = e.id;
            }
        }
        if (id)
        {
            ApplyPaneVisibility(PaneAction::Restore, id);
        }
    }

    std::shared_ptr<Pane> Tab::FindOrdinaryPane(const uint32_t contentId) const
    {
        const auto it = _ordinaryPanes.find(contentId);
        const auto pane = it != _ordinaryPanes.end() ? it->second.lock() : nullptr;
        return pane && pane->ContentId() == contentId && !pane->IsAgentPane() ? pane : nullptr;
    }

    bool Tab::OwnsPane(const std::shared_ptr<Pane>& pane) const
    {
        return pane && pane->ContentId() && FindOrdinaryPane(*pane->ContentId()) == pane;
    }

    Tab::VisibilityMap Tab::CapturePaneVisibility(const std::shared_ptr<Pane>& root) const
    {
        VisibilityMap result;
        if (root)
        {
            root->WalkTree([&](const auto& p) {
                if (p->IsHidden() && !p->IsAgentPane())
                {
                    if (const auto control = p->GetTerminalControl())
                    {
                        result.emplace(control.ContentId(), p->_visibility);
                    }
                }
            });
        }
        return result;
    }

    void Tab::RestorePaneVisibility(const VisibilityMap& visibility)
    {
        if (visibility.empty())
        {
            return;
        }
        auto plan = _PaneEntries(false);
        size_t found = 0;
        for (auto& e : plan)
        {
            if (const auto p = _ordinaryPanes.at(e.id).lock())
            {
                if (const auto control = p->GetTerminalControl())
                {
                    if (const auto match = visibility.find(control.ContentId()); match != visibility.end())
                    {
                        ++found;
                        e.hidden = match->second;
                    }
                }
            }
        }
        THROW_HR_IF(E_ABORT, found != visibility.size() || !_CommitVisibility(plan, 0, false));
    }

    void Tab::_ShowRestoreMenu()
    {
        if (const auto host = Content(); host && host.IsLoaded())
        {
            _contextMenuFlyout.ShowAt(host);
        }
    }

    hstring Tab::_PaneActivityText(const PP::Activity state)
    {
        switch (state)
        {
        case PP::Activity::Working: return RS_(L"VerticalTabsHistoryStatusWorking");
        case PP::Activity::Attention: return RS_(L"VerticalTabsHistoryStatusAttention");
        case PP::Activity::Error: return RS_(L"VerticalTabsHistoryStatusError");
        case PP::Activity::Done: return RS_(L"ProgramStatusCompleted");
        case PP::Activity::Idle: return RS_(L"VerticalTabsHistoryStatusIdle");
        case PP::Activity::Paused: return RS_(L"PaneProgressStatusPaused");
        case PP::Activity::Exited: return RS_(L"PaneExited");
        default: return {};
        }
    }

    hstring Tab::_PaneTitle(const std::shared_ptr<Pane>& p)
    {
        return hstring{ ::Microsoft::Terminal::ProgramStatusPresentation::DisplayText(p->GetContent().Title()) };
    }

    void Tab::_UpdatePaneMenu()
    {
        const auto multiple = _ordinaryPanes.size() > 1;
        _SetContextMenuItemEnabled(_closePaneMenuItem, _activePane && !_activePane->ContainsHiddenPane());
        if (!_hideRunningItem && !multiple)
        {
            return;
        }
        const auto weak = get_weak();
        if (!_hideRunningItem)
        {
            _hideRunningItem = Controls::MenuFlyoutItem{};
            _restorePanesItem = Controls::MenuFlyoutSubItem{};
            _hideRunningItem.Click([weak](auto&&, auto&&) {
                if (const auto tab = weak.get())
                {
                    tab->ApplyPaneVisibility(PaneAction::HideRunning);
                }
            });
            const auto items = _contextMenuFlyout.Items();
            uint32_t index{};
            items.IndexOf(_splitTabMenuItem, index);
            items.InsertAt(index + 1, _hideRunningItem);
            items.InsertAt(index + 2, _restorePanesItem);
        }
        const auto restore = _restorePanesItem.Items();
        restore.Clear();
        _hideRunningItem.Visibility(multiple ? Visibility::Visible : Visibility::Collapsed);
        _restorePanesItem.Visibility(multiple ? Visibility::Visible : Visibility::Collapsed);
        if (!multiple)
        {
            return;
        }
        auto entries = _PaneEntries(true);
        const auto preferred = _PreferredPane();
        const auto append = [weak](const auto& items, const hstring& text, PaneAction action, uint32_t id) {
            Controls::MenuFlyoutItem item;
            item.Text(text);
            item.Click([weak, action, id](auto&&, auto&&) {
                if (const auto tab = weak.get())
                {
                    tab->ApplyPaneVisibility(action, id);
                }
            });
            items.Append(item);
        };
        Controls::MenuFlyoutSubItem only;
        only.Text(RS_(L"PaneShowOnly"));
        uint32_t ordinal = 0;
        uint32_t batch = 0;
        for (const auto& e : entries)
        {
            ++ordinal;
            if (e.hidden == PaneVisibility::No)
            {
                continue;
            }
            if (const auto p = _ordinaryPanes.at(e.id).lock())
            {
                const auto title = _PaneTitle(p);
                const auto status = _PaneActivityText(e.activity);
                const hstring label{ fmt::format(FMT_COMPILE(L"{} · \u2068{}\u2069{}{}"), ordinal, title, status.empty() ? L"" : L" · ", status) };
                append(restore, label, PaneAction::Restore, e.id);
                append(only.Items(), label, PaneAction::ShowOnly, e.id);
                batch += e.hidden == PaneVisibility::RunningBatch;
            }
        }
        const auto count = restore.Size();
        const auto candidates = PP::Plan(entries, PaneAction::HideRunning, 0, preferred ? preferred->ContentId().value_or(0) : 0);
        _hideRunningItem.Text(RS_fmt(L"PaneHideRunning", candidates));
        _restorePanesItem.Text(RS_fmt(L"PaneRestoreMenu", count));
        _SetContextMenuItemEnabled(_hideRunningItem, candidates != 0);
        _SetContextMenuItemEnabled(_restorePanesItem, count != 0);
        if (count)
        {
            restore.Append(Controls::MenuFlyoutSeparator{});
            restore.Append(only);
            if (batch)
            {
                append(restore, hstring{ RS_fmt(L"PaneRestoreBatch", batch) }, PaneAction::RestoreBatch, 0);
            }
            append(restore, hstring{ RS_fmt(L"PaneRestoreAll", count) }, PaneAction::RestoreAll, 0);
        }
    }
}
