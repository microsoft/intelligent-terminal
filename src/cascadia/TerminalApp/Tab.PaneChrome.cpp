// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"
#include "Tab.h"
#include "TabHeaderControl.h"
#include "Utils.h"

#include <winrt/Windows.Storage.Streams.h>

using namespace winrt;
using namespace winrt::Windows::UI::Xaml;
namespace PP = ::Microsoft::Terminal::PanePresentation;

namespace winrt::TerminalApp::implementation
{
    // Keep the status cue even if the user disabled the rich metadata line.
    static Windows::UI::Color paneColor(const PP::Activity state, const ElementTheme theme)
    {
        const auto light = theme == ElementTheme::Light;
        using Windows::UI::Color;
        switch (state)
        {
        case PP::Activity::Working: return light ? Color{ 255, 15, 112, 72 } : Color{ 255, 97, 214, 163 };
        case PP::Activity::Attention: return light ? Color{ 255, 151, 83, 0 } : Color{ 255, 255, 196, 102 };
        case PP::Activity::Error: return light ? Color{ 255, 175, 30, 42 } : Color{ 255, 255, 129, 137 };
        case PP::Activity::Done: return light ? Color{ 255, 0, 88, 165 } : Color{ 255, 120, 183, 255 };
        case PP::Activity::Paused: return light ? Color{ 255, 105, 59, 175 } : Color{ 255, 194, 164, 244 };
        default: return light ? Color{ 255, 83, 96, 111 } : Color{ 255, 150, 164, 184 };
        }
    }

    static void updateStatus(const Controls::Grid& header, const PP::Activity activity, const hstring& label)
    {
        const auto text = header.FindName(L"PaneHeaderStatus").as<Controls::TextBlock>();
        text.Text(label);
        text.Foreground(Media::SolidColorBrush{ paneColor(activity, header.ActualTheme()) });
    }

    void Tab::UpdatePaneActivity(const std::shared_ptr<Pane>& pane, const PaneActivity activity)
    {
        if (!pane->IsAgentPane() && pane->_activity != activity)
        {
            pane->_activity = activity;
            if (pane->_paneHeader)
            {
                updateStatus(pane->_paneHeader, activity, _PaneActivityText(activity));
            }
            _mapDirty = true;
        }
    }

    void Tab::_UpdatePaneHeader(const std::shared_ptr<Pane>& pane, const bool canHide)
    {
        if (!_paneHeaderTemplate || _ordinaryPanes.size() < 2 || pane->IsHidden() || !pane->_contentId || !pane->_content)
        {
            pane->_ClearPaneHeader();
            return;
        }
        const auto id = *pane->_contentId;
        const auto title = _PaneTitle(pane);
        auto& header = pane->_paneHeader;
        if (!header)
        {
            header = _paneHeaderTemplate.LoadContent().as<Controls::Grid>();
            const auto weak = get_weak();
            header.FindName(L"PaneHeaderDragHandle").as<Controls::Grid>().PointerPressed([weak, id](auto&&, const Input::PointerRoutedEventArgs& args) {
                if (const auto tab = weak.get())
                {
                    tab->PaneTitlePressed.raise(id, args);
                }
            });
            header.FindName(L"PaneHeaderActivate").as<Controls::Button>().Click([weak, id](auto&&, auto&&) {
                if (const auto tab = weak.get(); tab && tab->_rootPane)
                {
                    if (const auto target = tab->FindOrdinaryPane(id); target && !target->IsHidden() && target->Id())
                    {
                        tab->FocusPane(*target->Id());
                        tab->RequestFocusActiveControl.raise();
                    }
                }
            });
            header.FindName(L"PaneHeaderHide").as<Controls::Button>().Click([weak, id](auto&&, auto&&) {
                if (const auto tab = weak.get(); tab && tab->ApplyPaneVisibility(PaneAction::Hide, id))
                {
                    tab->_ReturnFocusFromPaneCommand();
                }
            });
            header.FindName(L"PaneHeaderClose").as<Controls::Button>().Click([weak, id](auto&&, auto&&) {
                if (const auto tab = weak.get())
                {
                    tab->PaneCloseRequested.raise(id);
                }
            });
            header.SizeChanged([](const IInspectable& sender, const SizeChangedEventArgs& args) {
                const auto grid = sender.as<Controls::Grid>();
                grid.FindName(L"PaneHeaderStatus").as<FrameworkElement>().Visibility(args.NewSize().Width >= 240 ? Visibility::Visible : Visibility::Collapsed);
            });
            // Leave the content root and its focus subscriptions untouched.
            pane->_borderFirst.Margin({ 0, Pane::HeaderHeight, 0, 0 });
            pane->_root.Children().Append(header);
        }
        const auto activate = header.FindName(L"PaneHeaderActivate").as<Controls::Button>();
        const auto hide = header.FindName(L"PaneHeaderHide").as<Controls::Button>();
        const auto close = header.FindName(L"PaneHeaderClose").as<Controls::Button>();
        header.FindName(L"PaneHeaderTitle").as<Controls::TextBlock>().Text(title);
        hide.IsEnabled(canHide);
        Automation::AutomationProperties::SetName(activate, title);
        Automation::AutomationProperties::SetName(hide, hstring{ RS_(L"PaneHide") } + L": " + title);
        Automation::AutomationProperties::SetName(close, hstring{ RS_(L"PaneClose") } + L": " + title);
        const auto dragHelp = RS_(L"PaneDragHelp");
        Automation::AutomationProperties::SetHelpText(activate, dragHelp);
        Controls::ToolTipService::SetToolTip(activate, box_value(title + L"\n" + dragHelp));
        Controls::ToolTipService::SetToolTip(hide, box_value(canHide ? RS_(L"PaneHide") : RS_(L"PaneHideLast")));
        Controls::ToolTipService::SetToolTip(close, box_value(RS_(L"PaneClose")));
        updateStatus(header, pane->_activity, _PaneActivityText(pane->_activity));
    }

    void Tab::_UpdatePaneHeaders()
    {
        const auto shown = std::ranges::count_if(_ordinaryPanes, [](const auto& item) {
            const auto p = item.second.lock();
            return p && !p->IsHidden();
        });
        if (_paneHeaderTemplate)
        {
            for (const auto& [id, weak] : _ordinaryPanes)
            {
                if (const auto p = weak.lock())
                {
                    _UpdatePaneHeader(p, shown > 1);
                }
            }
        }
        const auto count = _ordinaryPanes.size() - static_cast<size_t>(shown);
        if (count != _hiddenPaneCount)
        {
            _hiddenPaneCount = count;
            _headerControl.Presentation().HiddenPaneSummary(count ? L"  " + hstring{ RS_fmt(L"PaneHiddenCount", count) } : hstring{});
            _UpdateAutomationName();
        }
    }

    // A single tiny reusable bitmap, not a screenshot. Rasterize in physical
    // pixels so even one-pixel separators are stable across fractional DPIs.
    void Tab::_DrawPaneMap(const Controls::Canvas& canvas, const bool preview)
    {
        const auto scale = _mapScale;
        const auto width = static_cast<int>(std::lround(canvas.Width() * scale));
        const auto height = static_cast<int>(std::lround(canvas.Height() * scale));
        const auto gap = std::max(1, static_cast<int>(std::lround(scale * (preview ? 4 : 1))));
        const auto minimum = std::max(3, static_cast<int>(std::lround(scale * (preview ? 24 : 3))));
        std::vector<PP::Tile> largeTiles;
        auto& tiles = preview ? largeTiles : _paneTiles;
        if (tiles.empty())
        {
            tiles = PP::Arrange(_paneLayout, width, height, minimum, gap);
        }
        const auto children = canvas.Children();
        Controls::Image image{ nullptr };
        if (children.Size())
        {
            image = children.GetAt(0).as<Controls::Image>();
        }
        else
        {
            image = Controls::Image{};
            image.Width(canvas.Width());
            image.Height(canvas.Height());
            children.Append(image);
        }
        auto source = image.Source().try_as<Media::Imaging::WriteableBitmap>();
        if (!source || source.PixelWidth() != width || source.PixelHeight() != height)
        {
            source = Media::Imaging::WriteableBitmap{ width, height };
            image.Source(source);
        }
        const auto buffer = source.PixelBuffer();
        const auto pixels = reinterpret_cast<uint32_t*>(buffer.data());
        std::fill_n(pixels, static_cast<size_t>(width) * height, 0u);
        const auto theme = TabViewItem().ActualTheme();
        const auto highContrast = Windows::UI::ViewManagement::AccessibilitySettings{}.HighContrast();
        const auto foreground = highContrast ? Windows::UI::ViewManagement::UISettings{}.GetColorValue(Windows::UI::ViewManagement::UIColorType::Foreground) : Windows::UI::Color{};
        const auto stripe = std::max(3, static_cast<int>(std::lround(scale * (preview ? 8 : 3))));
        for (size_t i = 0; i < tiles.size(); ++i)
        {
            const auto& tile = tiles[i];
            const auto r = tile.rect;
            auto activity = PaneActivity::None;
            bool hidden = false;
            bool active = false;
            // Dense fallback: a shared pixel must not discard an input request.
            const auto ordinal = i + 1;
            for (;;)
            {
                if (const auto p = _ordinaryPanes.at(tiles[i].id).lock())
                {
                    if (!PP::NeedsAttention(activity))
                    {
                        activity = p->_activity;
                    }
                    hidden |= p->IsHidden();
                    active |= p == _activePane;
                }
                if (i + 1 == tiles.size() || tiles[i + 1].rect != r)
                {
                    break;
                }
                ++i;
            }
            const auto c = highContrast ? foreground : paneColor(activity, theme);
            const auto color = 0xff000000u | (static_cast<uint32_t>(c.R) << 16) | (static_cast<uint32_t>(c.G) << 8) | c.B;
            const auto contrast = (c.R * 299 + c.G * 587 + c.B * 114 > 128000) ? 0xff101318u : 0xffffffffu;
            for (int y = 0; y < r.height; ++y)
            {
                for (int x = 0; x < r.width; ++x)
                {
                    const auto edge = std::min({ x, y, r.width - 1 - x, r.height - 1 - y });
                    auto value = color;
                    if (!preview && tiles.size() == 1 && y < r.height - 2 * scale)
                    {
                        // Status stripe underneath a singleton's profile glyph.
                        continue;
                    }
                    if (hidden && (edge != 0 || std::min(r.width, r.height) < 3) && (x + y) % stripe >= std::max(1, stripe / 3))
                    {
                        value = 0;
                    }
                    if (preview && active && edge < 2)
                    {
                        value = contrast;
                    }
                    if (!preview && tiles.size() > 1 && r.width >= 5 && r.height >= 6)
                    {
                        const auto dx = x - r.width / 2;
                        const auto dy = y - r.height / 2;
                        if ((activity == PaneActivity::Attention && dx == 0 && ((dy >= -2 && dy <= 0) || dy == 2)) ||
                            (activity == PaneActivity::Error && std::abs(dx) <= 1 && std::abs(dx) == std::abs(dy)) ||
                            (activity == PaneActivity::Working && dx >= -1 && dx <= 1 && std::abs(dy) <= 1 - dx) ||
                            (activity == PaneActivity::Paused && std::abs(dx) == 1 && std::abs(dy) <= 2) ||
                            (activity == PaneActivity::Done && dx >= -2 && dx <= 2 && dy == 1 - std::abs(dx + 1)))
                        {
                            value = contrast;
                        }
                    }
                    pixels[(r.y + y) * width + r.x + x] = value;
                }
            }
            if (preview && r.width >= 20 * scale && r.height >= 20 * scale)
            {
                Controls::TextBlock label;
                label.Text(to_hstring(ordinal));
                label.FontSize(12);
                label.TextAlignment(TextAlignment::Center);
                label.Width(r.width / scale);
                label.Foreground(Media::SolidColorBrush{ hidden ? c : contrast == 0xffffffffu ? Windows::UI::Colors::White() : Windows::UI::Colors::Black() });
                Controls::Canvas::SetLeft(label, r.x / scale);
                Controls::Canvas::SetTop(label, (r.y + r.height / 2.0) / scale - 9);
                children.Append(label);
            }
        }
        source.Invalidate();
    }

    void Tab::_UpdatePaneMap()
    {
        if (!_mapDirty)
        {
            return;
        }
        _mapDirty = false;
        const auto header = get_self<TabHeaderControl>(_headerControl);
        // A true singleton keeps its existing one-slot profile, progress and
        // bell presentation. One *visible* pane in a group is not a singleton.
        const auto group = _ordinaryPanes.size() > 1;
        const auto single = _ordinaryPanes.size() == 1 ? _ordinaryPanes.begin()->second.lock() : nullptr;
        if (_isVerticalTabLayout || (!group && (!single || single->_activity == PaneActivity::None)))
        {
            if (_paneMap)
            {
                _mapRootChanged.revoke();
                _paneMap = nullptr;
                header->SetPaneMap(nullptr, false);
                _UpdateIconVisibility();
            }
            return;
        }
        if (!_paneMap)
        {
            _paneMap = Controls::Canvas{};
            _paneMap.Name(L"HorizontalPaneMap");
            _paneMap.Width(16);
            _paneMap.Height(14);
            _paneMap.VerticalAlignment(VerticalAlignment::Center);
            _paneMap.IsHitTestVisible(false);
            Automation::AutomationProperties::SetAccessibilityView(_paneMap, Automation::Peers::AccessibilityView::Raw);
            const auto onScaleChanged = [weak = get_weak()](const XamlRoot& root, const auto&) {
                if (const auto tab = weak.get(); tab && tab->_paneMap && root && root.RasterizationScale() != tab->_mapScale)
                {
                    tab->_mapScale = root.RasterizationScale();
                    tab->_paneTiles.clear();
                    tab->_mapDirty = true;
                    tab->_UpdatePaneMap();
                }
            };
            _paneMap.Loaded([weak = get_weak(), onScaleChanged](auto&&, auto&&) {
                if (const auto tab = weak.get(); tab && tab->_paneMap)
                {
                    if (const auto root = tab->_paneMap.XamlRoot())
                    {
                        tab->_mapRootChanged = root.Changed(auto_revoke, onScaleChanged);
                        onScaleChanged(root, nullptr);
                    }
                }
            });
            _paneMap.Unloaded([weak = get_weak()](auto&&, auto&&) {
                if (const auto tab = weak.get())
                {
                    tab->_mapRootChanged.revoke();
                }
            });
        }
        if (header->SetPaneMap(_paneMap, group))
        {
            _UpdateIconVisibility();
        }
        _DrawPaneMap(_paneMap, false);
        if (const auto tip = Controls::ToolTipService::GetToolTip(TabViewItem()).try_as<Controls::ToolTip>(); tip && tip.IsOpen())
        {
            _UpdatePanePreview(tip);
        }
    }

    void Tab::_UpdatePanePreview(const Controls::ToolTip& tip)
    {
        if (!_paneMap)
        {
            return;
        }
        Controls::StackPanel panel;
        panel.Spacing(6);
        const auto title = ToolTipContentForKeyChord(_keyChord);
        panel.Children().Append(title);
        Controls::Canvas preview;
        preview.Width(280);
        preview.Height(144);
        preview.IsHitTestVisible(false);
        _DrawPaneMap(preview, true);
        panel.Children().Append(preview);
        uint32_t ordinal = 0;
        for (const auto& e : _PaneEntries(false))
        {
            if (const auto p = _ordinaryPanes.at(e.id).lock())
            {
                const auto state = _PaneActivityText(e.activity);
                const auto visibility = e.hidden != PaneVisibility::No ? hstring{ RS_(L"PaneHidden") } : hstring{};
                Controls::TextBlock line;
                line.Text(hstring{ fmt::format(FMT_COMPILE(L"{} · {}{}{}{}\u2068{}\u2069"), ++ordinal, visibility, visibility.empty() ? L"" : L" · ", state, state.empty() ? L"" : L" · ", _PaneTitle(p)) });
                line.TextTrimming(TextTrimming::CharacterEllipsis);
                panel.Children().Append(line);
            }
        }
        tip.Content(panel);
    }
}
