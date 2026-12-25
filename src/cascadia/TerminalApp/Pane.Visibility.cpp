// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"
#include "Pane.h"

using namespace winrt::Windows::UI::Xaml;

bool Pane::ContainsHiddenPane()
{
    return WalkTree([](const auto& p) { return p->_IsLeaf() && !p->IsAgentPane() && p->IsHidden(); });
}

void Pane::_ClearPaneHeader()
{
    if (_paneHeader)
    {
        uint32_t index{};
        if (_root.Children().IndexOf(_paneHeader, index))
        {
            _root.Children().RemoveAt(index);
        }
        _paneHeader = nullptr;
        _borderFirst.Margin({});
    }
}

// The postorder pass must finish before the first grid is changed. In
// particular, hiding both halves of a split collapses the *whole* branch.
void Pane::_UpdateHiddenBranches()
{
    if (!_IsLeaf())
    {
        _firstChild->_UpdateHiddenBranches();
        _secondChild->_UpdateHiddenBranches();
        _childrenHidden = _firstChild->IsHidden() && _secondChild->IsHidden();
        if (_childrenHidden && _splitterDragging)
        {
            _PositionSplitter(); // Release capture even if this whole branch is removed.
        }
        if (const auto path = _parentChildPath.lock(); path && (path->IsHidden() || (path != _firstChild && path != _secondChild)))
        {
            _parentChildPath.reset();
        }
    }
}

// Reconcile only the missing/extra border. Clearing Children() here would
// unload the sibling too, losing XAML focus, selection and IME state. A
// hidden TermControl stays alive and is never arranged into a zero-size cell.
bool Pane::_ProjectSplit()
{
    const auto first = !_firstChild->IsHidden();
    const auto second = !_secondChild->IsHidden();
    const auto children = _root.Children();
    const auto project = [&](const auto& border, const auto& child, bool shown, uint32_t position) {
        uint32_t index{};
        const auto attached = children.IndexOf(border, index);
        if (!shown)
        {
            if (attached)
            {
                children.RemoveAt(index);
            }
            border.Child(nullptr);
        }
        else if (!attached)
        {
            border.Child(child->GetRootElement());
            children.InsertAt(position, border);
        }
    };
    project(_borderFirst, _firstChild, first, 0);
    project(_borderSecond, _secondChild, second, first ? 1u : 0u);

    const auto columns = _splitState == SplitState::Vertical;
    const auto tracks = columns ? _root.ColumnDefinitions().Size() : _root.RowDefinitions().Size();
    if (first && second)
    {
        if (tracks != 2)
        {
            _CreateRowColDefinitions();
        }
        return false; // Normal two-child border propagation.
    }

    _PositionSplitter();
    if (tracks != (first || second ? 1u : 0u))
    {
        _root.ColumnDefinitions().Clear();
        _root.RowDefinitions().Clear();
        if (first || second)
        {
            if (columns)
            {
                _root.ColumnDefinitions().Append(Controls::ColumnDefinition{});
            }
            else
            {
                _root.RowDefinitions().Append(Controls::RowDefinition{});
            }
        }
    }
    if (first || second)
    {
        const auto& border = first ? _borderFirst : _borderSecond;
        Controls::Grid::SetRow(border, 0);
        Controls::Grid::SetColumn(border, 0);
        border.BorderThickness({});
        const auto& child = first ? _firstChild : _secondChild;
        child->_borders = _borders;
        child->_ApplySplitDefinitions();
    }
    return true;
}
