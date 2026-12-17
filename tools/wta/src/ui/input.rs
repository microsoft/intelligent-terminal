use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Padding, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, ConnectionState};
use crate::theme;

pub(crate) const INPUT_MIN_HEIGHT: u16 = 3;
pub(crate) const INPUT_MAX_HEIGHT: u16 = 8;
const INPUT_LEFT_PAD: u16 = 1;
// Persistent prompt prefix: rendered in its own column at the very left of
// every visible line so it stays put when the user types, and so the
// placeholder, typed text and cursor all align under it. Width matches the
// span's literal cell width.
const INPUT_PROMPT: &str = "> ";
const INPUT_PROMPT_WIDTH: u16 = 2;
// Continuation lines (wrap rows past the first) get a space-only prefix of
// the same width so typed text stays vertically aligned with the column
// right of "> ".
const INPUT_PROMPT_CONT: &str = "  ";
const INPUT_MIN_INNER_ROWS: usize = (INPUT_MIN_HEIGHT - 2) as usize;
const INPUT_MAX_INNER_ROWS: usize = (INPUT_MAX_HEIGHT - 2) as usize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InputViewport {
    pub visible_lines: Vec<String>,
    pub visible_line_starts: Vec<usize>,
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub scroll_row: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WrappedInput {
    lines: Vec<String>,
    line_starts: Vec<usize>,
    cursor_row: usize,
    cursor_col: usize,
}

pub fn render(frame: &mut Frame, app: &App, area: Rect) {
    let tab = app.current_tab();
    let border_style = if app.pane_focused {
        theme::INPUT_BORDER_FOCUSED
    } else {
        theme::INPUT_BORDER
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .style(Style::new().bg(theme::INPUT_BG))
        .padding(Padding::new(INPUT_LEFT_PAD, 0, 0, 0));
    let text_width = input_text_width(area.width);
    let viewport = input_viewport_with_max_rows(
        &tab.input,
        tab.cursor_pos,
        text_width,
        area.height.saturating_sub(2) as usize,
    );
    let attachment_ranges = tab.attachments.token_ranges().collect::<Vec<_>>();
    let prepared_command_range = app.prepared_command_range();
    let ghost_suffix = app.command_ghost_suffix();

    // The caret is painted as a buffer cell (not the OS cursor) in every
    // state, but only when the input box is the live caret target: the pane
    // has XAML focus *and* the TUI's arrow keys land in the input (not in a
    // recommendation card or a selected completed turn). See
    // TabSession::input_has_nav_focus.
    let input_active = app.pane_focused && tab.input_has_nav_focus();
    app.set_input_caret_cell(if input_active {
        let anchor_col = viewport
            .visible_lines
            .get(viewport.cursor_row)
            .map_or(viewport.cursor_col, |line| {
                caret_anchor_col(line, viewport.cursor_col)
            });
        caret_cell(area, viewport.cursor_row, anchor_col)
    } else {
        None
    });

    let lines: Vec<Line> = if tab.input.is_empty() {
        // Show a placeholder reflecting connection state. The "> " is its
        // own span so the placeholder/typed text/cursor all sit in the same
        // column regardless of whether the input is empty.
        let placeholder = match &app.state {
            ConnectionState::Connected => t!("input.placeholder.connected").into_owned(),
            ConnectionState::Connecting(_) => t!("input.placeholder.connecting").into_owned(),
            ConnectionState::Disconnected => t!("input.placeholder.disconnected").into_owned(),
            ConnectionState::Failed(_) => t!("input.placeholder.disconnected").into_owned(),
        };
        // Paint the first cell of the placeholder as the caret using reverse
        // video (swap the scheme's fg/bg) so it reads as a solid block in the
        // scheme's own colors. A hardcoded white block was invisible on light
        // schemes once the pane background follows the scheme (#234). The OS
        // cursor stays hidden (`terminal.hide_cursor`), so this painted cell
        // is the only caret.
        let mut placeholder_spans = vec![Span::styled(INPUT_PROMPT, theme::DIM)];
        let mut chars = placeholder.chars();
        if let Some(first) = chars.next() {
            let first_style = if input_active {
                Style::new().add_modifier(Modifier::REVERSED)
            } else {
                theme::DIM
            };
            placeholder_spans.push(Span::styled(first.to_string(), first_style));
            let rest: String = chars.collect();
            if !rest.is_empty() {
                placeholder_spans.push(Span::styled(rest, theme::DIM));
            }
        }
        let mut placeholder_lines = vec![Line::from(placeholder_spans)];
        // Keep the same number of visible rows so layout doesn't jump.
        while placeholder_lines.len() < viewport.visible_lines.len() {
            placeholder_lines.push(Line::default());
        }
        placeholder_lines
    } else {
        viewport
            .visible_lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                // The "> " marker only marks wrap-row 0 of the input;
                // continuations get a same-width space prefix so text stays
                // column-aligned.
                let absolute_row = viewport.scroll_row + i;
                let prefix = if absolute_row == 0 {
                    Span::styled(INPUT_PROMPT, theme::DIM)
                } else {
                    Span::raw(INPUT_PROMPT_CONT)
                };
                // Paint the caret as an inverse cell on the row/column the
                // cursor sits on. This replaces the OS block cursor so there
                // is nothing for WT to blink or tear, and lets `draw_frame`
                // keep the OS cursor hidden in every state.
                if input_active && tab.input_all_selected {
                    let mut spans = vec![prefix];
                    push_styled_input(
                        &mut spans,
                        line,
                        viewport.visible_line_starts[i],
                        &attachment_ranges,
                        prepared_command_range.as_ref(),
                    );
                    for span in spans.iter_mut().skip(1) {
                        span.style = span.style.add_modifier(Modifier::REVERSED);
                    }
                    Line::from(spans)
                } else if input_active && i == viewport.cursor_row {
                    let mut spans = vec![prefix];
                    push_caret_spans(
                        &mut spans,
                        line,
                        viewport.visible_line_starts[i],
                        &attachment_ranges,
                        prepared_command_range.as_ref(),
                        viewport.cursor_col,
                        ghost_suffix,
                    );
                    Line::from(spans)
                } else {
                    let mut spans = vec![prefix];
                    push_styled_input(
                        &mut spans,
                        line,
                        viewport.visible_line_starts[i],
                        &attachment_ranges,
                        prepared_command_range.as_ref(),
                    );
                    if i == viewport.cursor_row {
                        if let Some(suffix) = ghost_suffix {
                            spans.push(Span::styled(suffix.to_string(), theme::DIM));
                        }
                    }
                    Line::from(spans)
                }
            })
            .collect()
    };

    let paragraph = Paragraph::new(lines).block(block);
    frame.render_widget(paragraph, area);
}

/// Display column, within `line`, of the painted caret.
///
/// `caret_col` comes from `wrap_input`, which counts every char as at least one
/// cell (a combining accent included). The caret itself is painted after the
/// text before it (see `push_caret_spans`), so its on-screen column is the
/// *rendered* width of that text, where a combining mark adds no cell. Using
/// the rendered width keeps the parked cursor on the painted caret.
fn caret_anchor_col(line: &str, caret_col: usize) -> usize {
    let mut before_len = 0;
    let mut col = 0;
    for ch in line.chars() {
        if col >= caret_col {
            break;
        }
        before_len += ch.len_utf8();
        col += char_display_width(ch);
    }
    // Match Paragraph: skip controls and advance one grapheme at a time.
    // Measuring the whole string can collapse separate cells (e.g. lam-alef).
    Span::raw(&line[..before_len])
        .styled_graphemes(Style::default())
        .map(|grapheme| grapheme.symbol.width())
        .sum()
}

/// Screen cell of the painted caret: border + left pad + prompt column, then
/// the display column within the wrapped row. Clamped inside the text area so a
/// caret at a full row never lands on the border.
///
/// Returns `None` when the box is too small to hold any text cell (fewer than
/// three rows, or no column right of the border, padding and prompt), so the
/// cursor is never parked on a border or outside the input.
pub(crate) fn caret_cell(area: Rect, cursor_row: usize, cursor_col: usize) -> Option<(u16, u16)> {
    let left = area
        .x
        .saturating_add(1 + INPUT_LEFT_PAD + INPUT_PROMPT_WIDTH);
    let right = area.x.saturating_add(area.width).checked_sub(2)?;
    let top = area.y.saturating_add(1);
    let bottom = area.y.saturating_add(area.height).checked_sub(2)?;
    if left > right || top > bottom {
        return None;
    }
    let column = left.saturating_add(cursor_col.min(usize::from(u16::MAX)) as u16);
    let row = top.saturating_add(cursor_row.min(usize::from(u16::MAX)) as u16);
    Some((column.min(right), row.min(bottom)))
}

pub(crate) fn input_height(input: &str, cursor_pos: usize, total_width: u16) -> u16 {
    let viewport = input_viewport(input, cursor_pos, input_text_width(total_width));
    (viewport.visible_lines.len() as u16 + 2).clamp(INPUT_MIN_HEIGHT, INPUT_MAX_HEIGHT)
}

/// Split `line` at the caret display-column and push up to three spans onto
/// `spans`: the text before the caret, the caret cell (the glyph under it, or
/// a space when the caret sits past the last char at end of line) painted as
/// an inverse block, and the text after. `caret_col` is a display-cell column
/// produced by `wrap_input`, so it always lands on a char boundary.
fn push_caret_spans(
    spans: &mut Vec<Span<'static>>,
    line: &str,
    line_start: usize,
    attachment_ranges: &[std::ops::Range<usize>],
    prepared_command_range: Option<&std::ops::Range<usize>>,
    caret_col: usize,
    ghost_suffix: Option<&str>,
) {
    let mut before = String::new();
    let mut col = 0usize;
    let mut chars = line.chars();
    let mut caret_ch: Option<char> = None;
    for ch in chars.by_ref() {
        if col >= caret_col {
            caret_ch = Some(ch);
            break;
        }
        before.push(ch);
        col += char_display_width(ch);
    }
    let after: String = chars.collect();
    let mut ghost_chars = ghost_suffix.unwrap_or_default().chars();
    let ghost_caret = if caret_ch.is_none() {
        ghost_chars.next()
    } else {
        None
    };
    let caret_text = caret_ch
        .or(ghost_caret)
        .map(|c| c.to_string())
        .unwrap_or_else(|| " ".to_string());

    push_styled_input(
        spans,
        &before,
        line_start,
        attachment_ranges,
        prepared_command_range,
    );
    // Reverse video so the caret block uses the scheme's own fg/bg and stays
    // visible on light schemes too (a hardcoded white block vanished on a
    // light background once the pane follows the scheme — #234).
    spans.push(Span::styled(
        caret_text,
        if ghost_caret.is_some() {
            theme::DIM.add_modifier(Modifier::REVERSED)
        } else {
            Style::new().add_modifier(Modifier::REVERSED)
        },
    ));
    if !after.is_empty() {
        let after_start =
            line_start + before.len() + caret_ch.map(|ch| ch.len_utf8()).unwrap_or_default();
        push_styled_input(
            spans,
            &after,
            after_start,
            attachment_ranges,
            prepared_command_range,
        );
    }

    let ghost_rest: String = ghost_chars.collect();
    if !ghost_rest.is_empty() {
        spans.push(Span::styled(ghost_rest, theme::DIM));
    }
}

fn push_styled_input(
    spans: &mut Vec<Span<'static>>,
    text: &str,
    source_start: usize,
    attachment_ranges: &[std::ops::Range<usize>],
    prepared_command_range: Option<&std::ops::Range<usize>>,
) {
    if text.is_empty() {
        return;
    }

    let mut run = String::new();
    let mut run_style = None;
    for (offset, ch) in text.char_indices() {
        let source_pos = source_start + offset;
        let style = if attachment_ranges
            .iter()
            .any(|range| range.contains(&source_pos))
        {
            theme::ATTACHMENT_TOKEN
        } else if prepared_command_range.is_some_and(|range| range.contains(&source_pos)) {
            theme::COMMAND_TOKEN
        } else {
            theme::INPUT_TEXT
        };
        if run_style.is_some_and(|current| current != style) {
            spans.push(Span::styled(
                std::mem::take(&mut run),
                run_style.unwrap_or(theme::INPUT_TEXT),
            ));
        }
        run_style = Some(style);
        run.push(ch);
    }
    spans.push(Span::styled(run, run_style.unwrap_or(theme::INPUT_TEXT)));
}

pub(crate) fn input_viewport(input: &str, cursor_pos: usize, total_width: u16) -> InputViewport {
    input_viewport_with_max_rows(input, cursor_pos, total_width, INPUT_MAX_INNER_ROWS)
}

fn input_text_width(total_width: u16) -> u16 {
    total_width
        .saturating_sub(INPUT_LEFT_PAD + 2 + INPUT_PROMPT_WIDTH)
        .max(1)
}

pub(crate) fn input_cursor_at(
    input: &str,
    cursor_pos: usize,
    area: Rect,
    column: u16,
    row: u16,
) -> Option<usize> {
    let text_start = area
        .x
        .saturating_add(1 + INPUT_LEFT_PAD + INPUT_PROMPT_WIDTH);
    if column < text_start
        || column >= area.right().saturating_sub(1)
        || row <= area.y
        || row >= area.bottom().saturating_sub(1)
    {
        return None;
    }
    let viewport = input_viewport_with_max_rows(
        input,
        cursor_pos,
        input_text_width(area.width),
        area.height.saturating_sub(2) as usize,
    );
    let visible_row = usize::from(row - area.y - 1);
    let line = viewport.visible_lines.get(visible_row)?;
    let start = viewport.visible_line_starts[visible_row];
    let target_column = usize::from(column - text_start);
    let mut display_column = 0;
    for (offset, ch) in line.char_indices() {
        display_column += char_display_width(ch);
        if target_column < display_column {
            return Some(start + offset);
        }
    }
    Some(start + line.len())
}

pub(crate) fn adjacent_input_cursor(
    input: &str,
    cursor_pos: usize,
    total_width: u16,
    upward: bool,
    preferred_column: Option<usize>,
) -> Option<(usize, usize)> {
    let width = usize::from(input_text_width(total_width));
    let cursor_pos = clamp_cursor_to_boundary(input, cursor_pos);
    // Keep a trailing caret row reachable during an established vertical sequence,
    // without inventing an initial Down target for a full-width single visible row.
    let layout_cursor = if preferred_column.is_some() {
        input.len()
    } else {
        cursor_pos
    };
    let wrapped = wrap_input(input, layout_cursor, width);
    let row = wrapped
        .line_starts
        .partition_point(|start| *start <= cursor_pos)
        .saturating_sub(1);
    let in_line = cursor_pos
        .saturating_sub(wrapped.line_starts[row])
        .min(wrapped.lines[row].len());
    let column = preferred_column.unwrap_or_else(|| {
        wrapped.lines[row][..in_line]
            .chars()
            .map(char_display_width)
            .sum()
    });
    let target_row = if upward {
        row.checked_sub(1)?
    } else {
        row.checked_add(1)?
    };
    let line = wrapped.lines.get(target_row)?;
    let start = wrapped.line_starts[target_row];
    let mut position = start;
    let mut display_column = 0;
    for (offset, ch) in line.char_indices() {
        let next_column = display_column + char_display_width(ch);
        // A full-row end would put the caret on the next row or behind the border.
        if next_column > column || next_column >= width {
            break;
        }
        position = start + offset + ch.len_utf8();
        display_column = next_column;
    }
    Some((position, column))
}

fn input_viewport_with_max_rows(
    input: &str,
    cursor_pos: usize,
    total_width: u16,
    max_visible_rows: usize,
) -> InputViewport {
    let inner_width = total_width.max(1) as usize;
    let wrapped = wrap_input(input, cursor_pos, inner_width);
    let max_visible_rows = max_visible_rows.clamp(INPUT_MIN_INNER_ROWS, INPUT_MAX_INNER_ROWS);
    let visible_rows = wrapped
        .lines
        .len()
        .clamp(INPUT_MIN_INNER_ROWS, max_visible_rows);
    let scroll_row = if wrapped.cursor_row + 1 > visible_rows {
        wrapped.cursor_row + 1 - visible_rows
    } else {
        0
    };
    let visible_lines = wrapped.lines[scroll_row..scroll_row + visible_rows].to_vec();
    let visible_line_starts = wrapped.line_starts[scroll_row..scroll_row + visible_rows].to_vec();

    InputViewport {
        visible_lines,
        visible_line_starts,
        cursor_row: wrapped.cursor_row.saturating_sub(scroll_row),
        cursor_col: wrapped.cursor_col,
        scroll_row,
    }
}

fn wrap_input(input: &str, cursor_pos: usize, max_width: usize) -> WrappedInput {
    let cursor_pos = clamp_cursor_to_boundary(input, cursor_pos);
    let max_width = max_width.max(1);

    let mut lines = vec![String::new()];
    let mut line_starts = vec![0usize];
    let mut row = 0usize;
    let mut col = 0usize;
    let mut cursor = if cursor_pos == 0 {
        Some((0usize, 0usize))
    } else {
        None
    };

    for (idx, ch) in input.char_indices() {
        if cursor.is_none() && idx == cursor_pos {
            cursor = Some((row, col));
        }

        if ch == '\n' {
            row += 1;
            lines.push(String::new());
            line_starts.push(idx + ch.len_utf8());
            col = 0;

            if cursor.is_none() && idx + ch.len_utf8() == cursor_pos {
                cursor = Some((row, col));
            }
            continue;
        }

        let char_width = char_display_width(ch);
        if col > 0 && col + char_width > max_width {
            row += 1;
            lines.push(String::new());
            line_starts.push(idx);
            col = 0;
            if idx == cursor_pos {
                cursor = Some((row, col));
            }
        }

        lines[row].push(ch);
        col += char_width;

        if cursor.is_none() && idx + ch.len_utf8() == cursor_pos {
            cursor = Some((row, col));
        }
    }

    let (mut cursor_row, mut cursor_col) = cursor.unwrap_or((row, col));

    // When the caret is at the very end of the input and sits at the right
    // edge of a full line, show it at the start of a fresh next line instead
    // of the overflow column (where the appended caret cell would be clipped).
    // The next typed glyph wraps down there anyway, so the caret just leads
    // it. Gated on end-of-input: a caret in the middle of text that happens to
    // land on a wrap boundary (e.g. just before a `\n` or wrapped content) is
    // left where it is so it doesn't jump onto the following line's glyph.
    if cursor_col >= max_width && cursor_pos == input.len() {
        cursor_row += 1;
        cursor_col = 0;
        if lines.len() <= cursor_row {
            lines.push(String::new());
            line_starts.push(input.len());
        }
    }

    WrappedInput {
        lines,
        line_starts,
        cursor_row,
        cursor_col,
    }
}

fn char_display_width(ch: char) -> usize {
    match ch {
        '\t' => 4,
        _ => UnicodeWidthChar::width(ch).unwrap_or(0).max(1),
    }
}

fn clamp_cursor_to_boundary(input: &str, cursor_pos: usize) -> usize {
    let mut clamped = cursor_pos.min(input.len());
    while clamped > 0 && !input.is_char_boundary(clamped) {
        clamped -= 1;
    }
    clamped
}

#[cfg(test)]
mod tests {
    use super::{
        caret_anchor_col, caret_cell, input_height, input_viewport, push_caret_spans,
        push_styled_input,
    };
    use crate::theme;

    #[test]
    fn caret_cell_follows_wide_hangul_columns() {
        use ratatui::layout::Rect;
        let area = Rect::new(0, 10, 40, 3);
        let input = "한글";
        let viewport = input_viewport(input, input.len(), 36);
        // border(1) + pad(1) + "> "(2) + two double-width glyphs (4 cells).
        assert_eq!(
            caret_cell(area, viewport.cursor_row, viewport.cursor_col),
            Some((8, 11))
        );
    }

    #[test]
    fn caret_cell_stays_inside_the_box() {
        use ratatui::layout::Rect;
        let area = Rect::new(2, 5, 10, 3);
        // Border column is x=11, so the last inner cell is x=10.
        assert_eq!(caret_cell(area, 0, 500), Some((10, 6)));
        assert_eq!(caret_cell(area, 9, 0), Some((6, 6)));
    }

    #[test]
    fn caret_cell_is_none_when_no_text_cell_fits() {
        use ratatui::layout::Rect;
        // Fewer than three rows: only borders, no text row.
        assert_eq!(caret_cell(Rect::new(0, 0, 40, 2), 0, 0), None);
        assert_eq!(caret_cell(Rect::new(0, 0, 40, 0), 0, 0), None);
        // Narrower than border + pad + prompt + one text column (6 cells).
        assert_eq!(caret_cell(Rect::new(0, 0, 5, 3), 0, 0), None);
        assert_eq!(caret_cell(Rect::new(0, 0, 0, 3), 0, 0), None);
        // Smallest box that still holds a text cell.
        assert_eq!(caret_cell(Rect::new(0, 0, 6, 3), 0, 0), Some((4, 1)));
    }

    /// Paints one wrapped row exactly like `render` does (via
    /// `push_caret_spans`) into a real buffer and returns the x of the
    /// reversed caret cell, relative to the start of the text.
    fn painted_caret_x(input: &str, cursor_pos: usize) -> usize {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::style::Modifier;
        use ratatui::text::Line;
        use ratatui::widgets::{Paragraph, Widget};

        let viewport = input_viewport(input, cursor_pos, 30);
        let line = &viewport.visible_lines[viewport.cursor_row];
        let mut spans = Vec::new();
        push_caret_spans(
            &mut spans,
            line,
            viewport.visible_line_starts[viewport.cursor_row],
            &[],
            None,
            viewport.cursor_col,
            None,
        );
        let area = Rect::new(0, 0, 40, 1);
        let mut buffer = Buffer::empty(area);
        Paragraph::new(Line::from(spans)).render(area, &mut buffer);
        (0..area.width)
            .find(|x| buffer[(*x, 0)].modifier.contains(Modifier::REVERSED))
            .map(usize::from)
            .expect("the caret is painted as a reversed cell")
    }

    /// The anchor `render` records must land on the painted caret cell.
    fn anchor_col(input: &str, cursor_pos: usize) -> usize {
        let viewport = input_viewport(input, cursor_pos, 30);
        caret_anchor_col(
            &viewport.visible_lines[viewport.cursor_row],
            viewport.cursor_col,
        )
    }

    #[test]
    fn caret_anchor_matches_painted_caret_for_plain_and_wide_text() {
        for input in ["", "abc", "한글", "a한b", "테스트"] {
            assert_eq!(
                anchor_col(input, input.len()),
                painted_caret_x(input, input.len()),
                "caret at end of {input:?}"
            );
        }
    }

    #[test]
    fn caret_anchor_matches_painted_caret_after_lam_alef() {
        for input in ["\u{0644}\u{0627}", "\u{0644}\t\u{0627}"] {
            assert_eq!(
                anchor_col(input, input.len()),
                painted_caret_x(input, input.len()),
                "caret at end of {input:?}"
            );
        }
    }

    #[test]
    fn caret_anchor_ignores_combining_marks_like_the_painted_caret() {
        // `e` + U+0301 renders as one cell, but `wrap_input` counts two.
        let decomposed = "e\u{0301}";
        assert_eq!(
            input_viewport(decomposed, decomposed.len(), 30).cursor_col,
            2
        );
        assert_eq!(anchor_col(decomposed, decomposed.len()), 1);
        assert_eq!(painted_caret_x(decomposed, decomposed.len()), 1);

        // Mixed with Hangul, at the end and in the middle of the text.
        let mixed = "e\u{0301}한";
        for cursor_pos in ["e\u{0301}".len(), mixed.len()] {
            assert_eq!(
                anchor_col(mixed, cursor_pos),
                painted_caret_x(mixed, cursor_pos),
                "caret at byte {cursor_pos} of {mixed:?}"
            );
        }
    }

    #[test]
    fn caret_anchor_ignores_tabs_like_the_painted_caret() {
        // `Paragraph` paints no cell for a tab, but `wrap_input` budgets four.
        let input = "a\tb";
        assert_eq!(input_viewport(input, input.len(), 30).cursor_col, 6);
        assert_eq!(anchor_col(input, input.len()), 2);
        assert_eq!(painted_caret_x(input, input.len()), 2);

        // Caret right before the tab: the caret glyph would be the tab itself,
        // which `Paragraph` does not paint, so there is no painted cell to
        // compare with. The anchor still sits where the tab would start.
        assert_eq!(anchor_col(input, "a".len()), 1);

        // Caret right after the tab and at the end.
        for cursor_pos in ["a\t".len(), input.len()] {
            assert_eq!(
                anchor_col(input, cursor_pos),
                painted_caret_x(input, cursor_pos),
                "caret at byte {cursor_pos} of {input:?}"
            );
        }

        // Tab-indented text with Hangul after it.
        let indented = "\t테스트";
        assert_eq!(
            anchor_col(indented, indented.len()),
            painted_caret_x(indented, indented.len())
        );
    }

    #[test]
    fn empty_input_uses_single_visible_row() {
        let viewport = input_viewport("", 0, 20);

        assert_eq!(viewport.visible_lines, vec![String::new()]);
        assert_eq!(viewport.cursor_row, 0);
        assert_eq!(viewport.cursor_col, 0);
        assert_eq!(input_height("", 0, 20), 3);
    }

    #[test]
    fn long_input_wraps_and_grows_box() {
        // `input_viewport` doesn't subtract borders/padding itself, so this
        // call wraps at exactly width=8.
        let viewport = input_viewport("abcdefghij", 10, 8);

        assert_eq!(
            viewport.visible_lines,
            vec!["abcdefgh".to_string(), "ij".to_string()]
        );
        assert_eq!(viewport.cursor_row, 1);
        assert_eq!(viewport.cursor_col, 2);

        // `input_height` subtracts INPUT_LEFT_PAD + 2 (borders) +
        // INPUT_PROMPT_WIDTH from the total width before wrapping, so the
        // usable inner text width here is 8 - 5 = 3. "abcdefghij" wraps to
        // 4 rows of width 3 → box height = 4 + 2 (borders) = 6.
        assert_eq!(input_height("abcdefghij", 10, 8), 6);
    }

    #[test]
    fn viewport_scrolls_when_wrapped_content_exceeds_max_height() {
        let viewport = input_viewport(
            "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOP!",
            53,
            8,
        );

        assert_eq!(viewport.visible_lines.len(), 6);
        assert!(viewport.scroll_row > 0);
        assert_eq!(viewport.cursor_row, 5);
    }

    #[test]
    fn caret_at_end_of_full_line_moves_to_next_line() {
        // "abcdefgh" exactly fills width 8 with the cursor at the end. Rather
        // than stranding the caret in the overflow column (where it would be
        // clipped), it shows at the start of a fresh empty line below, and the
        // box grows a row to make room.
        let viewport = input_viewport("abcdefgh", 8, 8);

        assert_eq!(
            viewport.visible_lines,
            vec!["abcdefgh".to_string(), String::new()]
        );
        assert_eq!(viewport.cursor_row, 1);
        assert_eq!(viewport.cursor_col, 0);
        // inner width 8 (= 13 - 5 borders/pad/prefix): 2 rows + 2 borders.
        assert_eq!(input_height("abcdefgh", 8, 13), 4);
    }

    #[test]
    fn input_vertical_soft_wrap_boundary_uses_the_next_row() {
        let viewport = input_viewport("alpha bravo delta echo", 12, 6);
        assert_eq!((viewport.cursor_row, viewport.cursor_col), (2, 0));
    }

    #[test]
    fn caret_mid_text_at_wrap_boundary_does_not_jump_to_next_line() {
        // Caret just before a hard '\n' that lands on the wrap boundary is
        // mid-text, not end-of-input, so it must stay on its own line instead
        // of jumping onto the following line's glyph.
        let viewport = input_viewport("abcdefgh\nx", 8, 8);
        assert_eq!(viewport.cursor_row, 0);
    }

    #[test]
    fn caret_past_end_of_short_line_uses_blank_cell() {
        // Short line: the caret sits in the blank cell right after the text.
        let mut spans = Vec::new();
        push_caret_spans(&mut spans, "ab", 0, &[], None, 2, None);

        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].content.as_ref(), "ab");
        assert_eq!(spans[1].content.as_ref(), " ");
    }

    #[test]
    fn caret_in_middle_splits_before_glyph_after() {
        let mut spans = Vec::new();
        push_caret_spans(&mut spans, "abcd", 0, &[], None, 1, None);

        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].content.as_ref(), "a");
        assert_eq!(spans[1].content.as_ref(), "b");
        assert_eq!(spans[2].content.as_ref(), "cd");
    }

    #[test]
    fn ghost_suffix_starts_under_end_caret() {
        let mut spans = Vec::new();
        push_caret_spans(&mut spans, "/agent co", 0, &[], None, 9, Some("pilot"));

        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].content.as_ref(), "/agent co");
        assert_eq!(spans[1].content.as_ref(), "p");
        assert_eq!(spans[2].content.as_ref(), "ilot");
    }

    #[test]
    fn attachment_range_renders_as_a_distinct_chip() {
        let token = "[image: image-1.png]";
        let text = format!("a{token}b");
        let mut spans = Vec::new();

        push_styled_input(&mut spans, &text, 0, &[1..1 + token.len()], None);

        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].content.as_ref(), "a");
        assert_eq!(spans[1].content.as_ref(), token);
        assert_eq!(spans[1].style, theme::ATTACHMENT_TOKEN);
        assert_eq!(spans[2].content.as_ref(), "b");
    }

    #[test]
    fn prepared_command_range_renders_as_a_distinct_token() {
        let mut spans = Vec::new();

        push_styled_input(&mut spans, "/intent describe it", 0, &[], Some(&(0..7)));

        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].content.as_ref(), "/intent");
        assert_eq!(spans[0].style, theme::COMMAND_TOKEN);
        assert_eq!(spans[1].content.as_ref(), " describe it");
        assert_eq!(spans[1].style, theme::INPUT_TEXT);
    }
}
