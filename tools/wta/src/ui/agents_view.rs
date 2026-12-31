use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph},
    Frame,
};
use std::{
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};
use unicode_width::UnicodeWidthStr;

use crate::agent_sessions::{
    AgentSession, AgentSessionRegistry, AgentStatus, CliSource, OriginFilter, SessionLocation,
    SessionOrigin,
};
use crate::session_registry::{PaneAgentStatus, ProgramState, SessionInfo};
use crate::theme;
use crate::ui::shimmer;

// Status accents use named ANSI colors (not fixed RGB from Figma) so they map
// through the active color scheme and stay readable on light schemes too — a
// hardcoded bright yellow/cyan washed out on a light background (#234).
const ACCENT_GREEN: Color = Color::Green; // Active status badge
const ACCENT_YELLOW: Color = Color::Yellow; // Waiting for input
const ACCENT_RED: Color = Color::Red; // Error
                                      // Idle / timestamp: a fixed mid-gray reads as "muted" on both light and dark
                                      // backgrounds (a true middle gray, unlike ANSI 7/8 which flip per scheme).
const SOFT_WHITE: Color = Color::Rgb(0x8b, 0x8b, 0x8b); // Idle
const MUTED_WHITE: Color = Color::Rgb(0x8b, 0x8b, 0x8b); // timestamp

pub fn render(
    f: &mut Frame,
    area: Rect,
    reg: &AgentSessionRegistry,
    snapshot: Option<&[SessionInfo]>,
    list_state: &mut ListState,
    activity_frame: usize,
    cli_filter: Option<&CliSource>,
    // Execution source of the agent this pane drives. Host Copilot and
    // Copilot in a WSL distro share a `CliSource`, so the CLI filter alone
    // leaves every Copilot pane rendering one merged list. Must match whatever
    // `App::agents_rows_for_tab` applies; caller threads
    // `App::current_location_filter`.
    source_filter: &SessionLocation,
    // MVP origin filter — `ShellOnly` by default, see
    // `app.rs::MVP_SESSIONS_ORIGIN_FILTER`. Must match whatever filter
    // `App::agents_rows_for_tab` applies so the rendered rows line
    // up with the cursor / Enter dispatch model. Caller threads the
    // stored `app.sessions_origin_filter`.
    origin_filter: OriginFilter,
    // True while the loading shimmer should replace the list: either waiting on
    // the first `session/list` snapshot from master (empty placeholder + a
    // refetch in flight) OR an F5 rescan is in flight, so a refresh is visible
    // even when the list already has rows. Caller (ui::layout) computes it from
    // `refetch_in_flight && (snapshot.is_empty() || rescan_in_flight)`.
    show_loading: bool,
    search_query: &str,
    search_focused: bool,
    pane_focused: bool,
) {
    // No in-TUI header: the "Agent sessions" title lives in the C++ agent
    // bar above this pane (AgentPaneContent::SetSessionsView), so we render
    // the list flush against the top of `area` and don't reserve any space
    // for chrome there.
    //
    // Layout (column 0 is the pane's left edge):
    //   col 0  → leftmost vertical separator (only over list rows; the
    //            spacer row and the hint sit "outside" / below the bar)
    //   col 2+ → list rows / loading / hint, rendered into `inner`
    let inner = Rect {
        x: area.x + 2,
        y: area.y,
        width: area.width.saturating_sub(2),
        height: area.height,
    };

    // Footer keybinding hint: reserve the bottom row of `area` so the
    // shortcut legend stays anchored to the pane bottom regardless of how
    // many session rows are visible. We also reserve one blank spacer row
    // above the hint so it has visible breathing room from the last
    // session — at narrow heights we collapse those reservations gracefully.
    //
    // The hint spans the full pane width (starting at `area.x`, not
    // `inner.x`) so it reads as chrome that lives *outside* the vertical
    // bar, matching the Figma where the bar terminates at the bottom of
    // the list and the hint sits below it flush with the left edge.
    let (content_area, hint_area) = if inner.height >= 3 {
        let hint = Rect {
            x: area.x,
            y: area.y + area.height - 1,
            width: area.width,
            height: 1,
        };
        let list = Rect {
            height: inner.height - 2,
            ..inner
        };
        (list, Some(hint))
    } else if inner.height >= 2 {
        let hint = Rect {
            x: area.x,
            y: area.y + area.height - 1,
            width: area.width,
            height: 1,
        };
        let list = Rect {
            height: inner.height - 1,
            ..inner
        };
        (list, Some(hint))
    } else {
        (inner, None)
    };

    let search_visible = search_focused || !search_query.is_empty();
    let (search_area, list_area) = if search_visible && content_area.height > 0 {
        let search = Rect {
            height: 1,
            ..content_area
        };
        let list = Rect {
            y: content_area.y.saturating_add(1),
            height: content_area.height.saturating_sub(1),
            ..content_area
        };
        (Some(search), list)
    } else {
        (None, content_area)
    };
    if let Some(search_area) = search_area {
        render_search(f, search_area, search_query, search_focused, pane_focused);
    }

    let folded_query = search_query.to_lowercase();
    let using_snapshot = snapshot.is_some();
    let filter_start = std::time::Instant::now();
    let (mut sorted, pre_filter_total): (Vec<AgentSession>, usize) =
        if let Some(snapshot) = snapshot {
            let mut rows: Vec<_> = snapshot
                .iter()
                .map(crate::app::session_info_to_agent_session)
                .collect();
            rows.sort_by(|a, b| b.last_activity_at.cmp(&a.last_activity_at));
            let total = rows.len();
            if let Some(want) = cli_filter {
                rows.retain(|s| {
                    &s.cli_source == want
                        || matches!(&s.cli_source, CliSource::Unknown(v) if v.is_empty())
                });
            }
            // MVP origin filter. Stays in sync with the same retain inside
            // `App::agents_rows_for_tab` (which feeds the cursor / Enter
            // dispatch); both call sites read `app.sessions_origin_filter`.
            // `session_info_to_agent_session` collapses None origin to
            // SessionOrigin::Unknown so `matches(&s.origin)` is correct
            // for the snapshot path too.
            rows.retain(|s| origin_filter.matches(&s.origin));
            rows.retain(|s| matches_source(s, source_filter));
            (rows, total)
        } else {
            let total = reg.iter_sorted().len();
            let rows: Vec<AgentSession> = reg
                .iter_sorted_with_filters(cli_filter, origin_filter)
                .into_iter()
                .cloned()
                .filter(|s| matches_source(s, source_filter))
                .collect();
            (rows, total)
        };
    sorted.retain(|session| matches_folded_query(session, &folded_query));
    let filter_elapsed_us = filter_start.elapsed().as_micros() as u64;
    // These three fire on every render frame while the F2 view is open (the TUI
    // redraws continuously), so they're trace-only — at info/debug a single
    // open F2 view balloons the helper log by thousands of lines.
    tracing::trace!(
        target: "f2_filter_perf",
        total      = pre_filter_total,
        kept       = sorted.len(),
        cli_filter = ?cli_filter,
        origin     = ?origin_filter,
        search_active = search_visible,
        elapsed_us = filter_elapsed_us,
        source     = if using_snapshot { "snapshot" } else { "registry" },
        "f2 origin/cli filter applied"
    );
    tracing::trace!(
        target: "agents_view_filter",
        filter = ?cli_filter,
        origin = ?origin_filter,
        search_active = search_visible,
        visible = sorted.len(),
        total = pre_filter_total,
        "rendering agent sessions list"
    );
    tracing::trace!(
        target: "agents_render",
        total = sorted.len(),
        filter = ?cli_filter,
        origin = ?origin_filter,
        search_active = search_visible,
        // Session titles are agent-generated from conversation content — log
        // only key + status here, not the title.
        first_three = ?sorted.iter().take(3).map(|s| (
            s.key.clone(),
            format!("{:?}", s.status),
        )).collect::<Vec<_>>(),
        area_w = area.width,
        area_h = area.height,
        "rendering agents view"
    );

    // While loading — the first `session/list` snapshot, or an F5 rescan —
    // replace the whole list with a single shimmer-styled loading row. Showing
    // live rows alongside a dim "loading…" hint led users to think the list was
    // complete and dismiss the view before the snapshot arrived; replacing the
    // list also gives F5 an unmistakable "refreshing now" signal even when rows
    // are already present.
    if show_loading {
        render_left_bar(f, area.x, list_area, None, pane_focused);
        let mut spans: Vec<Span<'static>> = vec![Span::raw("  ")];
        let loading_label = t!("agents.loading").into_owned();
        spans.extend(shimmer::shimmer_spans(&loading_label, activity_frame));
        let loading = Paragraph::new(Line::from(spans)).alignment(crate::rtl::text_alignment());
        f.render_widget(loading, list_area);
        if let Some(hint_area) = hint_area {
            render_footer_hint(f, hint_area);
        }
        return;
    }

    let program_panes: HashMap<(&str, &str, &SessionLocation), &PaneAgentStatus> = snapshot
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some((
                (
                    row.session_id.0.as_ref(),
                    row.pane_session_id.as_deref()?,
                    &row.location,
                ),
                row.pane_status.as_ref()?,
            ))
        })
        .collect();
    let selected = list_state.selected();
    let row_width = list_area.width as usize;
    let rows: Vec<ListItem> = sorted
        .iter()
        .enumerate()
        .map(|(i, s)| {
            row_for(
                s,
                Some(i) == selected,
                pane_focused,
                row_width,
                &folded_query,
                s.pane_session_id.as_deref().and_then(|pane| {
                    program_panes
                        .get(&(s.key.as_str(), pane, &s.location))
                        .copied()
                }),
            )
        })
        .collect();

    // No `highlight_style` — selection is conveyed by the `>` prefix and
    // cyan title rendered inside `row_for`, mirroring the Figma cursor
    // rather than a full-row reverse-video bar.
    let list = List::new(rows);
    f.render_stateful_widget(list, list_area, list_state);

    // Paint the leftmost vertical bar *after* the list renders so we can
    // read the post-render scroll offset and color the bar segment in
    // front of the selected row with the cyan selection accent — keeping
    // the bar/title/caret in visual sync.
    let offset = list_state.offset();
    let selected_visible_row = selected
        .and_then(|s| s.checked_sub(offset))
        .filter(|v| (*v as u16) < list_area.height);
    render_left_bar(f, area.x, list_area, selected_visible_row, pane_focused);

    if let Some(hint_area) = hint_area {
        render_footer_hint(f, hint_area);
    }
}

fn render_search(f: &mut Frame, area: Rect, query: &str, focused: bool, pane_focused: bool) {
    if area.width == 0 {
        return;
    }
    let selected_style = if pane_focused {
        theme::SELECTED
    } else {
        theme::SELECTED_INACTIVE
    };
    let label_style = if focused {
        selected_style.add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(MUTED_WHITE)
    };
    let mut spans = vec![
        Span::styled("/ ", label_style),
        Span::raw(trunc(query, area.width.saturating_sub(3) as usize)),
    ];
    if focused {
        spans.push(Span::styled("▏", selected_style));
    }
    f.render_widget(
        Paragraph::new(Line::from(spans)).alignment(crate::rtl::text_alignment()),
        area,
    );
}

/// Draw the leftmost vertical separator. Spans only `list_area`'s row
/// range — the hint (and the blank spacer above it) live *below* the bar.
/// `selected_row`, when set, is the list-relative row index whose bar
/// segment paints cyan instead of muted, mirroring the selection cursor
/// in the row itself.
fn render_left_bar(
    f: &mut Frame,
    bar_x: u16,
    list_area: Rect,
    selected_row: Option<usize>,
    pane_focused: bool,
) {
    if list_area.height == 0 {
        return;
    }
    let bar_lines: Vec<Line<'static>> = (0..list_area.height)
        .map(|i| {
            let style = if Some(i as usize) == selected_row {
                if pane_focused {
                    theme::SELECTED
                } else {
                    theme::SELECTED_INACTIVE
                }
            } else {
                Style::default().fg(MUTED_WHITE)
            };
            Line::from(Span::styled("┃", style))
        })
        .collect();
    let bar_area = Rect {
        x: bar_x,
        y: list_area.y,
        width: 1,
        height: list_area.height,
    };
    f.render_widget(Paragraph::new(bar_lines), bar_area);
}

/// Bottom-of-pane keybinding legend. Single line, dim foreground so it
/// reads as chrome and not as a row. Truncated with an ellipsis when the
/// pane is too narrow to fit the full text — a partial hint is still more
/// useful than a wrapped or clipped one.
fn render_footer_hint(f: &mut Frame, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let hint = t!("agents.footer_hint").into_owned();
    // No leading gutter: the caller offsets `area` past the leftmost
    // vertical bar, so the hint already sits one column inside the bar and
    // reads as left-aligned chrome rather than another row.
    let text = trunc(&hint, area.width as usize);
    let line = Line::from(vec![Span::styled(text, Style::default().fg(MUTED_WHITE))]);
    f.render_widget(
        Paragraph::new(line).alignment(crate::rtl::text_alignment()),
        area,
    );
}

fn row_for(
    s: &AgentSession,
    selected: bool,
    pane_focused: bool,
    row_width: usize,
    folded_query: &str,
    program: Option<&PaneAgentStatus>,
) -> ListItem<'static> {
    let origin_prefix = origin_prefix_for(s);
    let prefix_w = origin_prefix
        .as_deref()
        .map(UnicodeWidthStr::width)
        .unwrap_or(0);
    let title_text = display_title(s, prefix_w);
    let (badge, badge_style) = program
        .filter(|_| {
            matches!(
                s.status,
                AgentStatus::Idle
                    | AgentStatus::Working
                    | AgentStatus::Attention
                    | AgentStatus::Error
            )
        })
        .and_then(program_status_badge)
        .unwrap_or_else(|| (status_badge(s), badge_style(s)));
    let age = relative_age(s.last_activity_at);

    // Unselected rows: no `.fg(...)` override — fall through to the
    // terminal's default foreground so titles match the surrounding pane
    // text exactly (Color::White is ANSI white #7 and renders noticeably
    // dimmer than the default fg in most schemes, which made the list
    // look faded compared to a normal pane).
    //
    // Only the selection cursor is colored: cyan accent on the keyboard-
    // selected row. The status badge after the title (Working / Waiting for
    // input / Error) carries its own color, independent of selection — so
    // an unselected Working session still gets a cyan "Working" badge but
    // its title stays the default foreground.
    let title_style = if selected {
        if pane_focused {
            theme::SELECTED
        } else {
            theme::SELECTED_INACTIVE
        }
    } else {
        Style::default()
    };

    // Leftmost column: `>` cursor for the selected row, blank otherwise.
    // Two cells (caret + space) so titles line up regardless of selection.
    let caret = if selected {
        let caret_style = if pane_focused {
            title_style.add_modifier(Modifier::BOLD)
        } else {
            title_style
        };
        Span::styled("> ", caret_style)
    } else {
        Span::raw("  ")
    };

    let cli_suffix = cli_suffix_for(s, selected);

    // Compose the row by measuring everything except trailing whitespace,
    // then padding to right-align the timestamp at row_width. The origin
    // marker is rendered as a prefix (between caret and title) rather than
    // a suffix so it stays visible even when a long title pushes the
    // trailing columns off the right edge.
    //
    // When the pane is narrower than the row's natural width, the title
    // is adaptively truncated so the timestamp (right edge) stays
    // visible. If the title would have to shrink below TITLE_FLOOR
    // characters to make room, the optional trailing pieces are dropped
    // in priority order — cli suffix first, then status badge — before
    // squeezing the title any further. The age column is never dropped.
    const TITLE_FLOOR: usize = 8;
    const MIN_PAD: usize = 1;

    let caret_w = 2_usize;
    let badge_w = if badge.is_empty() {
        0
    } else {
        badge.width() + 2
    }; // "  badge"
    let cli_w = if cli_suffix.is_empty() {
        0
    } else {
        cli_suffix.width() + 1
    };
    let age_w = age.width();

    let leading = caret_w + prefix_w;
    let reserved_tail = MIN_PAD + age_w;

    let mut keep_badge = badge_w > 0;
    let mut keep_cli = cli_w > 0;
    let mut title_cap = row_width.saturating_sub(leading + reserved_tail + badge_w + cli_w);

    if title_cap < TITLE_FLOOR && keep_cli {
        keep_cli = false;
        title_cap = row_width.saturating_sub(leading + reserved_tail + badge_w);
    }
    if title_cap < TITLE_FLOOR && keep_badge {
        keep_badge = false;
        title_cap = row_width.saturating_sub(leading + reserved_tail);
    }

    let title_text = trunc(&title_text, title_cap.max(1));

    let title_w = title_text.width();
    let final_badge_w = if keep_badge { badge_w } else { 0 };
    let final_cli_w = if keep_cli { cli_w } else { 0 };
    let used = caret_w + prefix_w + title_w + final_badge_w + final_cli_w + age_w;
    let pad = row_width.saturating_sub(used).max(1);

    let mut spans = vec![caret];
    if let Some(prefix) = origin_prefix {
        // Same style as title: no dim/gray override. Selected rows pick
        // up the cyan accent the same way the title does; unselected
        // rows fall through to the terminal's default foreground.
        spans.push(Span::styled(prefix, title_style));
    }
    spans.extend(highlight_matches(&title_text, folded_query, title_style));
    if keep_badge && !badge.is_empty() {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(badge, badge_style));
    }
    if keep_cli && !cli_suffix.is_empty() {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            cli_suffix,
            Style::default().fg(MUTED_WHITE).add_modifier(Modifier::DIM),
        ));
    }
    spans.push(Span::raw(" ".repeat(pad)));
    spans.push(Span::styled(age, Style::default().fg(MUTED_WHITE)));

    ListItem::new(Line::from(spans))
}

/// Whether a row's artefacts live where this pane's agent runs.
///
/// Host Copilot, Copilot in WSL Debian, and Copilot in WSL Ubuntu all report
/// `CliSource::Copilot`, so filtering by CLI alone leaves a Debian pane listing
/// host and Ubuntu sessions it cannot resume — those session files sit on
/// another filesystem, reachable only by that distro's own CLI. Match the
/// execution source exactly.
pub(crate) fn matches_source(session: &AgentSession, pane_location: &SessionLocation) -> bool {
    &session.location == pane_location
}

pub(crate) fn matches_folded_query(session: &AgentSession, folded_query: &str) -> bool {
    if folded_query.is_empty() {
        return true;
    }
    session.title.to_lowercase().contains(folded_query)
}

fn highlight_matches(text: &str, folded_query: &str, base_style: Style) -> Vec<Span<'static>> {
    let ranges = case_insensitive_match_ranges(text, folded_query);
    if ranges.is_empty() {
        return vec![Span::styled(text.to_string(), base_style)];
    }

    let highlight_style = base_style
        .fg(ACCENT_YELLOW)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    let mut spans = Vec::with_capacity(ranges.len() * 2 + 1);
    let mut cursor = 0;
    for (start, end) in ranges {
        if cursor < start {
            spans.push(Span::styled(text[cursor..start].to_string(), base_style));
        }
        spans.push(Span::styled(text[start..end].to_string(), highlight_style));
        cursor = end;
    }
    if cursor < text.len() {
        spans.push(Span::styled(text[cursor..].to_string(), base_style));
    }
    spans
}

fn case_insensitive_match_ranges(text: &str, folded_query: &str) -> Vec<(usize, usize)> {
    if folded_query.is_empty() {
        return Vec::new();
    }

    let mut normalized = String::new();
    let mut original_ranges = Vec::new();
    for (start, character) in text.char_indices() {
        let end = start + character.len_utf8();
        let folded = character.to_lowercase().to_string();
        original_ranges.extend(std::iter::repeat_n((start, end), folded.len()));
        normalized.push_str(&folded);
    }

    normalized
        .match_indices(folded_query)
        .filter_map(|(start, matched)| {
            let end = start + matched.len();
            Some((
                original_ranges.get(start)?.0,
                original_ranges.get(end - 1)?.1,
            ))
        })
        .collect()
}

/// Clean session title for display. Falls back to the working-directory
/// basename when the agent hasn't surfaced a title yet (fresh sessions
/// before the first prompt).
///
/// `prefix_w` is the width of any row-prefix span (e.g. the
/// `Agent pane session <id>: ` marker) that will be rendered *before*
/// the title; the title cap is reduced by that much so the combined
/// `prefix + title` chunk stays within the same visual budget that
/// rows without a prefix get. A floor of 20 keeps even very long
/// prefixes from squashing the title to uselessness.
fn display_title(s: &AgentSession, prefix_w: usize) -> String {
    let raw = if s.title.is_empty() {
        cwd_basename(s)
    } else {
        s.title.clone()
    };
    const TITLE_BUDGET: usize = 64;
    const TITLE_MIN: usize = 20;
    let cap = TITLE_BUDGET.saturating_sub(prefix_w).max(TITLE_MIN);
    trunc(&raw, cap)
}

fn cwd_basename(s: &AgentSession) -> String {
    s.cwd
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("?")
        .to_string()
}

fn program_status_badge(pane: &PaneAgentStatus) -> Option<(String, Style)> {
    let state = pane.program_display_state()?;
    let (mut label, color) = match state {
        ProgramState::Blocked => (
            t!("agents.status.waiting_for_input").into_owned(),
            ACCENT_YELLOW,
        ),
        ProgramState::Error => (t!("agents.status.error").into_owned(), ACCENT_RED),
        ProgramState::Working => (t!("agents.status.active").into_owned(), ACCENT_GREEN),
        ProgramState::Done => (t!("agents.status.completed").into_owned(), ACCENT_GREEN),
        ProgramState::Idle => (t!("agents.status.idle").into_owned(), SOFT_WHITE),
    };
    if let Some(program) = &pane.program_status {
        if state == ProgramState::Working && program.working == 1 {
            if let Some(progress) = program.progress {
                label.push_str(&format!(" {progress}%"));
            }
        }
        let description = if pane.input_required
            || (pane.status == AgentStatus::Attention
                && program.blocked == 0
                && !pane.canonical_error)
        {
            pane.input_message.as_deref()
        } else if !pane.canonical_error && program.state == Some(state) {
            program
                .message
                .as_deref()
                .filter(|message| !message.is_empty())
                .or(program.title.as_deref())
        } else {
            None
        };
        if let Some(description) = description {
            let description: String = description
                .chars()
                .filter(|ch| {
                    !ch.is_control()
                        && !matches!(
                            ch,
                            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                        )
                })
                .collect();
            if !description.is_empty() {
                label.push_str(" · \u{2068}");
                label.push_str(&description);
                label.push('\u{2069}');
            }
        }
    }
    Some((label, Style::default().fg(color)))
}

/// Inline canonical activity; ended and historical rows carry no live badge.
fn status_badge(s: &AgentSession) -> String {
    match s.status {
        AgentStatus::Working => t!("agents.status.active").into_owned(),
        AgentStatus::Attention => t!("agents.status.waiting_for_input").into_owned(),
        AgentStatus::Error => t!("agents.status.error").into_owned(),
        AgentStatus::Idle => t!("agents.status.idle").into_owned(),
        AgentStatus::InUse => t!("agents.status.in_use").into_owned(),
        AgentStatus::Ended | AgentStatus::Historical => String::new(),
    }
}

fn badge_style(s: &AgentSession) -> Style {
    match s.status {
        // "Working" reads as a healthy / running state, so green — leaving
        // cyan as the dedicated "selection cursor" color so the two don't
        // collide visually when a non-selected row is running a tool.
        AgentStatus::Working => Style::default().fg(ACCENT_GREEN),
        AgentStatus::Attention => Style::default().fg(ACCENT_YELLOW),
        AgentStatus::Error => Style::default().fg(ACCENT_RED),
        // Idle: muted off-white so it reads as a real status badge but
        // stays visually quieter than the colored Working/Waiting tags.
        AgentStatus::Idle | AgentStatus::InUse => Style::default().fg(SOFT_WHITE),
        AgentStatus::Ended | AgentStatus::Historical => Style::default(),
    }
}

/// Show the CLI provider (`claude`, `codex`, `copilot`, `gemini`, `opencode`) and,
/// for in-distro rows, the WSL distro that runs it — only on the active row or
/// the keyboard-selected row, matching the Figma where the agent icon appears
/// only on the currently-engaged session and avoids cluttering the historical
/// list.
///
/// The distro rides this suffix ("· copilot · Ubuntu") rather than a leading
/// `[WSL-Ubuntu]` tag: `matches_source` already narrows the list to the viewing
/// pane's own execution source, so every visible row shares one location and the
/// distro reads as identity, not as disambiguation.
fn cli_suffix_for(s: &AgentSession, selected: bool) -> String {
    let surface = selected || matches!(s.status, AgentStatus::Working | AgentStatus::Attention);
    if !surface {
        return String::new();
    }
    let cli = match s.cli_source {
        CliSource::Claude => Some("claude"),
        CliSource::Codex => Some("codex"),
        CliSource::Copilot => Some("copilot"),
        CliSource::Gemini => Some("gemini"),
        CliSource::OpenCode => Some("opencode"),
        CliSource::Antigravity => Some("antigravity"),
        CliSource::Unknown(_) => None,
    };
    let distro = match &s.location {
        SessionLocation::Wsl { distro } => Some(distro.as_str()),
        SessionLocation::Host | SessionLocation::Unknown => None,
    };
    [cli, distro]
        .into_iter()
        .flatten()
        .map(|part| format!("· {part}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Surface a tiny "originated from the Intelligent Terminal agent pane"
/// marker on rows whose session WTA started for an agent pane (vs.
/// sessions the user kicked off themselves in a regular shell). Returns
/// `None` for non-agent-pane rows so the prefix collapses entirely.
///
/// Rendered as a row prefix (between caret and title) rather than a
/// suffix so a long title can never push it off the right edge.
/// Applies uniformly across statuses — live rows benefit from the marker
/// because the status badge alone doesn't reveal *which kind* of session
/// is live, and historical rows benefit because their badge area is
/// empty.
fn origin_prefix_for(s: &AgentSession) -> Option<String> {
    if s.origin == SessionOrigin::AgentPane {
        // Take the first 8 chars of the ACP/CLI session id. For real
        // sessions this is the leading group of the UUID
        // (`e1619fc0-...` -> `e1619fc0`), which is enough to visually
        // disambiguate rows that share the same title. Synthetic keys
        // (`pane:<guid>`) shouldn't reach this branch in practice
        // because they're never written to the agent-pane origin index,
        // but `.chars().take(8)` keeps us safe if one does.
        let short_id: String = s.key.chars().take(8).collect();
        Some(format!("Agent pane session {}: ", short_id))
    } else {
        None
    }
}

/// Human-readable age, matching the Figma:
///   < 60s   → "just now"
///   < 60m   → "N minute(s) ago"
///   < 24h   → "N hour(s) ago"
///   < 7d    → "N day(s) ago"
///   ≥ 7d    → "Month D, YYYY"   (UTC — close enough for week-old rows)
///
/// All strings come from rust-i18n. rust-i18n 3.x has no CLDR plural
/// support, so we pick `_singular` for n=1 and `_other` for n≠1; locales
/// with no singular/plural distinction can map both keys to the same
/// template.
fn relative_age(t: SystemTime) -> String {
    let now = SystemTime::now();
    let secs = now.duration_since(t).map(|d| d.as_secs()).unwrap_or(0);
    if secs < 60 {
        rust_i18n::t!("time.just_now").into_owned()
    } else if secs < 3600 {
        let n = secs / 60;
        let key = if n == 1 {
            "time.minute_singular"
        } else {
            "time.minutes_other"
        };
        rust_i18n::t!(key, count = n.to_string()).into_owned()
    } else if secs < 86_400 {
        let n = secs / 3600;
        let key = if n == 1 {
            "time.hour_singular"
        } else {
            "time.hours_other"
        };
        rust_i18n::t!(key, count = n.to_string()).into_owned()
    } else if secs < 7 * 86_400 {
        let n = secs / 86_400;
        let key = if n == 1 {
            "time.day_singular"
        } else {
            "time.days_other"
        };
        rust_i18n::t!(key, count = n.to_string()).into_owned()
    } else {
        format_calendar_date(t)
    }
}

/// Format a SystemTime as a locale-aware calendar date using Windows'
/// built-in `GetDateFormatEx`. Microsoft maintains the full CLDR data for
/// every locale Windows supports, so day/month/year ordering and month
/// names are correct by construction — far higher confidence than
/// hand-translating these per-locale in our yml files.
///
/// Uses Hinnant's `civil_from_days` for the UNIX-epoch → Gregorian
/// conversion, then hands the broken-down date to `GetDateFormatEx` with
/// `DATE_LONGDATE` (e.g. "Wednesday, May 22, 2026" en-US; the OS-correct
/// long-date form for every other locale). Returns "—" for pre-epoch /
/// unreadable timestamps and an ISO fallback if the OS call fails.
fn format_calendar_date(t: SystemTime) -> String {
    let secs = match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(_) => return "—".to_string(),
    };
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));

    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::Globalization::{GetDateFormatEx, DATE_LONGDATE};

    let st = SYSTEMTIME {
        wYear: y as u16,
        wMonth: m as u16,
        wDayOfWeek: 0, // ignored by GetDateFormatEx
        wDay: d as u16,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };

    // Convert our current rust-i18n locale (e.g. "zh-CN") to a wide,
    // null-terminated string for the Win32 API. The set of locale names
    // wta uses (BCP-47 with hyphens) matches what GetDateFormatEx
    // accepts.
    let locale = rust_i18n::locale().to_string();
    let locale_w: Vec<u16> = locale.encode_utf16().chain(std::iter::once(0)).collect();

    let mut buf = [0u16; 256];
    let n = unsafe {
        GetDateFormatEx(
            locale_w.as_ptr(),
            DATE_LONGDATE,
            &st,
            std::ptr::null(),
            buf.as_mut_ptr(),
            buf.len() as i32,
            std::ptr::null(),
        )
    };
    if n > 0 {
        // GetDateFormatEx returns the character count including the
        // terminating null; drop that.
        let len = (n as usize).saturating_sub(1);
        String::from_utf16_lossy(&buf[..len])
    } else {
        // ISO fallback if the OS call fails for any reason.
        format!("{:04}-{:02}-{:02}", y, m, d)
    }
}

/// Civil date from days since the Unix epoch (1970-01-01).
/// Source: Hinnant, "chrono-Compatible Low-Level Date Algorithms".
fn civil_from_days(days: i64) -> (i32, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    (year, m, d)
}

fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!(
            "{}…",
            s.chars().take(n.saturating_sub(1)).collect::<String>()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// All locale-sensitive tests must hold the crate-wide locale guard
    /// from [`crate::test_support::lock_locale`]. It serializes parallel
    /// tests on the global `rust_i18n` locale AND restores the previous
    /// locale on drop, so the suite stays order-independent.

    /// Ensure tests use en-US locale so the hardcoded English assertions match
    /// (regardless of what the running shell's locale is). Must be called
    /// while holding the locale guard.
    fn set_test_locale() {
        rust_i18n::set_locale("en-US");
    }

    fn sample_session() -> AgentSession {
        AgentSession {
            session_universe: None,
            key: "sample".into(),
            cli_source: CliSource::Copilot,
            pane_session_id: None,
            window_id: None,
            tab_id: None,
            title: "sample".into(),
            cwd: std::path::PathBuf::from("."),
            started_at: SystemTime::UNIX_EPOCH,
            last_activity_at: SystemTime::UNIX_EPOCH,
            status: AgentStatus::Historical,
            last_error: None,
            current_tool: None,
            attention_reason: None,
            attention_timestamp_ms: None,
            attention_cooldown_until_ms: None,
            log_path: None,
            origin: SessionOrigin::Unknown,
            location: crate::agent_sessions::SessionLocation::Host,
        }
    }

    #[test]
    fn relative_age_just_now_under_a_minute() {
        let _g = crate::test_support::lock_locale();
        set_test_locale();
        let t = SystemTime::now() - Duration::from_secs(5);
        assert_eq!(relative_age(t), "just now");
    }

    #[test]
    fn relative_age_singular_and_plural_minutes() {
        let _g = crate::test_support::lock_locale();
        set_test_locale();
        let t1 = SystemTime::now() - Duration::from_secs(60);
        assert_eq!(relative_age(t1), "1 minute ago");
        let t2 = SystemTime::now() - Duration::from_secs(180);
        assert_eq!(relative_age(t2), "3 minutes ago");
    }

    #[test]
    fn relative_age_days() {
        let _g = crate::test_support::lock_locale();
        set_test_locale();
        let t = SystemTime::now() - Duration::from_secs(3 * 86_400);
        assert_eq!(relative_age(t), "3 days ago");
    }

    #[test]
    fn relative_age_falls_back_to_calendar_date_after_a_week() {
        // 8 days ago — must produce a calendar date string, not "8 days ago".
        let _g = crate::test_support::lock_locale();
        set_test_locale();
        let t = SystemTime::now() - Duration::from_secs(8 * 86_400);
        let s = relative_age(t);
        assert!(!s.is_empty(), "expected calendar date, got empty");
        assert!(!s.ends_with("ago"), "expected calendar date, got {:?}", s);
    }

    /// Host Copilot and Copilot inside a WSL distro report the same
    /// `CliSource`, so the CLI filter alone cannot separate them — every
    /// Copilot pane would render one merged list of sessions from every
    /// source, including rows whose files live on another filesystem and which
    /// that pane's CLI cannot resume.
    #[test]
    fn source_filter_keeps_only_rows_from_the_panes_own_execution_source() {
        let debian = SessionLocation::Wsl {
            distro: "Debian".into(),
        };
        let ubuntu = SessionLocation::Wsl {
            distro: "Ubuntu".into(),
        };

        let mut row = sample_session();

        // A host pane sees host rows only.
        row.location = SessionLocation::Host;
        assert!(matches_source(&row, &SessionLocation::Host));
        assert!(!matches_source(&row, &debian));

        // A Debian pane sees Debian rows, not host or a sibling distro's.
        row.location = debian.clone();
        assert!(matches_source(&row, &debian));
        assert!(!matches_source(&row, &SessionLocation::Host));
        assert!(!matches_source(&row, &ubuntu));
    }

    #[test]
    fn folded_search_matches_title_only_case_insensitively() {
        let mut session = sample_session();
        session.title = "PowerShell".into();
        session.cwd = std::path::PathBuf::from(r"C:\Windows");
        assert!(matches_folded_query(&session, &"po".to_lowercase()));
        assert!(matches_folded_query(&session, &"POWER".to_lowercase()));

        session.title = "review changes".into();
        session.cwd = std::path::PathBuf::from(r"C:\repos\Portal");
        assert!(!matches_folded_query(&session, &"PORTAL".to_lowercase()));
        assert!(!matches_folded_query(&session, &"bash".to_lowercase()));
    }

    #[test]
    fn search_highlights_each_match_without_breaking_unicode() {
        let folded_query = "PO".to_lowercase();
        let spans = highlight_matches("PowerShell empower", &folded_query, Style::default());
        let highlighted = spans
            .iter()
            .filter(|span| span.style.fg == Some(ACCENT_YELLOW))
            .map(|span| span.content.as_ref())
            .collect::<Vec<_>>();
        assert_eq!(highlighted, vec!["Po", "po"]);
        assert!(spans
            .iter()
            .filter(|span| span.style.fg == Some(ACCENT_YELLOW))
            .all(|span| span.style.add_modifier.contains(Modifier::UNDERLINED)));

        let folded_query = "İ".to_lowercase();
        assert_eq!(folded_query, "i\u{307}");
        let unicode = highlight_matches("İ!", &folded_query, Style::default());
        assert_eq!(
            unicode
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>(),
            "İ!"
        );
        assert_eq!(unicode[0].content.as_ref(), "İ");
    }

    /// Locale coverage smoke-test: walk a representative set of locales
    /// and verify `relative_age` produces well-formed output for each.
    ///
    /// Behavior we want to guarantee, **without hard-coding any locale-
    /// specific strings** (those are data and would force test changes on
    /// every re-translation):
    ///
    ///   1. No raw rust-i18n key leaks ("time.minutes_other" etc.) — that
    ///      would indicate a key-resolution bug or yml schema drift.
    ///   2. Output is non-empty for every (locale, duration) pair.
    ///   3. Switching locales actually changes the output — guards against
    ///      a regression where `rust_i18n::set_locale()` is a no-op or the
    ///      yml load picks the wrong file.
    ///   4. Calendar date (>7 days old) is non-empty, contains at least
    ///      one digit, and doesn't end with the English literal "ago".
    #[test]
    fn relative_age_covers_representative_locales() {
        let _g = crate::test_support::lock_locale();
        let one_minute = SystemTime::now() - Duration::from_secs(60);
        let many_minutes = SystemTime::now() - Duration::from_secs(180);
        let many_hours = SystemTime::now() - Duration::from_secs(5 * 3600);
        let many_days = SystemTime::now() - Duration::from_secs(3 * 86_400);
        let week_old = SystemTime::now() - Duration::from_secs(8 * 86_400);

        // Representative cross-section of locales: CJK (no plurals), RTL
        // (Arabic/Hebrew), Cyrillic, Western European, plus en-US as the
        // reference. No locale-specific content asserted — just that
        // each locale's output is well-formed and distinct.
        let locales = &[
            "en-US", "zh-CN", "zh-TW", "ja-JP", "ko-KR", "de-DE", "fr-FR", "es-ES", "ru-RU",
            "ar-SA", "he-IL",
        ];

        // Reference output (en-US) — used to assert that other locales
        // produce DIFFERENT output (i.e. set_locale actually flipped the
        // resource backing).
        rust_i18n::set_locale("en-US");
        let en_minute = relative_age(many_minutes);

        for locale in locales {
            rust_i18n::set_locale(locale);

            for (t, label) in &[
                (one_minute, "one_minute"),
                (many_minutes, "many_minutes"),
                (many_hours, "many_hours"),
                (many_days, "many_days"),
            ] {
                let s = relative_age(*t);
                assert!(!s.is_empty(), "[{}] {}: empty output", locale, label);
                // Raw key leak — any output starting with "time." means
                // rust-i18n didn't find the key.
                assert!(
                    !s.starts_with("time."),
                    "[{}] {}: raw key leaked: {:?}",
                    locale,
                    label,
                    s,
                );
            }

            // Non-English locales must produce different output from
            // en-US for the same input. (Skip en-US itself.)
            if *locale != "en-US" {
                let localized = relative_age(many_minutes);
                assert_ne!(
                    localized, en_minute,
                    "[{}] output matches en-US — locale switching didn't take effect",
                    locale,
                );
            }

            // Calendar fallback (Windows GetDateFormatEx).
            let date_str = relative_age(week_old);
            assert!(!date_str.is_empty(), "[{}] calendar date empty", locale);
            assert!(
                date_str
                    .chars()
                    .any(|c| c.is_ascii_digit() || c.is_numeric()),
                "[{}] calendar date has no digits: {:?}",
                locale,
                date_str,
            );
            // English "ago" must never appear in the calendar fallback —
            // that would mean we hit the relative-time path by accident.
            assert!(
                !date_str.to_lowercase().ends_with("ago"),
                "[{}] expected calendar date, got {:?}",
                locale,
                date_str,
            );
        }
    }

    /// Verify the Windows `GetDateFormatEx` path produces well-formed
    /// calendar dates across locales. As above, we don't hard-code any
    /// locale-specific strings — just check the output is non-empty,
    /// contains digits, and is distinct across locales.
    #[test]
    fn format_calendar_date_locale_smoke() {
        let _g = crate::test_support::lock_locale();
        // 2026-05-22 in UTC.
        let target = UNIX_EPOCH + Duration::from_secs(20_595 * 86_400);

        let locales = &[
            "en-US", "zh-CN", "zh-TW", "ja-JP", "ko-KR", "de-DE", "fr-FR", "ru-RU", "ar-SA",
        ];

        // Track unique outputs — different locales should generally
        // produce different strings (month name + ordering differ).
        let mut outputs: Vec<(&str, String)> = Vec::new();
        for locale in locales {
            rust_i18n::set_locale(locale);
            let s = format_calendar_date(target);
            assert!(!s.is_empty(), "[{}] empty calendar date", locale);
            assert!(
                s.chars().any(|c| c.is_ascii_digit() || c.is_numeric()),
                "[{}] no digits in {:?}",
                locale,
                s,
            );
            outputs.push((locale, s));
        }

        // At least half the locales should produce a string distinct
        // from en-US — guards against the Windows API silently falling
        // back to en-US for all input locales (e.g. if locale-name
        // formatting goes wrong).
        let en_us = outputs
            .iter()
            .find(|(l, _)| *l == "en-US")
            .unwrap()
            .1
            .clone();
        let distinct = outputs
            .iter()
            .filter(|(l, s)| *l != "en-US" && *s != en_us)
            .count();
        assert!(
            distinct >= outputs.len() / 2,
            "expected most non-en-US locales to differ from en-US date; got {}/{} distinct\nOutputs: {:?}",
            distinct, outputs.len() - 1, outputs,
        );
    }

    #[test]
    fn civil_from_days_matches_known_dates() {
        // Unix epoch.
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        // 2026-04-20 → days = 20_563 (verified against `date -u -d 2026-04-20 +%s` / 86400).
        assert_eq!(civil_from_days(20_563), (2026, 4, 20));
        // Leap-day handling: 2024-02-29.
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    }

    #[test]
    fn format_calendar_date_renders_month_name() {
        let _g = crate::test_support::lock_locale();
        rust_i18n::set_locale("en-US");
        let t = UNIX_EPOCH + Duration::from_secs(20_563 * 86_400);
        let s = format_calendar_date(t);
        // Windows DATE_LONGDATE for en-US emits "Monday, April 20, 2026"
        // (weekday + month name + day + year). We only verify the parts
        // we care about — the rest is OS-controlled and may change.
        assert!(s.contains("April"), "expected month name in {:?}", s);
        assert!(s.contains("20"), "expected day in {:?}", s);
        assert!(s.contains("2026"), "expected year in {:?}", s);
    }

    #[test]
    fn cli_suffix_renders_codex_label_on_selected_row() {
        let s = AgentSession {
            session_universe: None,
            key: "k".to_string(),
            cli_source: CliSource::Codex,
            pane_session_id: None,
            window_id: None,
            tab_id: None,
            title: "codex — test".to_string(),
            cwd: std::path::PathBuf::from("."),
            started_at: SystemTime::now(),
            last_activity_at: SystemTime::now(),
            status: AgentStatus::Idle,
            last_error: None,
            current_tool: None,
            attention_reason: None,
            attention_timestamp_ms: None,
            attention_cooldown_until_ms: None,
            log_path: None,
            origin: SessionOrigin::default(),
            location: crate::agent_sessions::SessionLocation::Host,
        };
        assert_eq!(cli_suffix_for(&s, true), "· codex");
        assert_eq!(cli_suffix_for(&s, false), String::new());
    }

    #[test]
    fn cli_suffix_appends_the_wsl_distro() {
        let s = AgentSession {
            session_universe: None,
            key: "abc".to_string(),
            cli_source: CliSource::Copilot,
            pane_session_id: None,
            window_id: None,
            tab_id: None,
            title: "hi".to_string(),
            cwd: std::path::PathBuf::from("/home/u"),
            started_at: std::time::SystemTime::UNIX_EPOCH,
            last_activity_at: std::time::SystemTime::UNIX_EPOCH,
            status: AgentStatus::Historical,
            last_error: None,
            current_tool: None,
            attention_reason: None,
            attention_timestamp_ms: None,
            attention_cooldown_until_ms: None,
            log_path: None,
            origin: SessionOrigin::Unknown,
            location: crate::agent_sessions::SessionLocation::Wsl {
                distro: "Ubuntu".to_string(),
            },
        };
        assert_eq!(cli_suffix_for(&s, true), "· copilot · Ubuntu");
        // The distro follows the provider's surfacing rule, so an unselected
        // idle row stays clean.
        assert_eq!(cli_suffix_for(&s, false), String::new());
        // No provider to name still leaves the distro worth showing.
        let unknown = AgentSession {
            cli_source: CliSource::Unknown(String::new()),
            ..s.clone()
        };
        assert_eq!(cli_suffix_for(&unknown, true), "· Ubuntu");
        // WSL rows no longer carry a leading tag.
        assert_eq!(origin_prefix_for(&s), None);
    }

    /// Release checklist §4 "Session states": the inline activity badge shown next to a session
    /// row must reflect the session's status. This is the deterministic, render-layer counterpart
    /// to the manual/live verification (a live shell copilot session that finished its turn renders
    /// the "Idle" badge) — the picker's live-badge path can't be driven reliably end-to-end because
    /// it needs a live shell session whose pane contends with the finicky SessionToggleButton, so
    /// the badge TEXT is locked down here instead.
    ///
    /// Contract (status_badge):
    ///   Working  -> "Working"           (running/working state)
    ///   Attention-> "Waiting for input" (waiting-for-input state)
    ///   Idle     -> "Idle"              (live, ready-for-next-prompt state)
    ///   Error    -> "Error"
    ///   InUse    -> "In use"            (unregistered in IT; activity is not shown)
    ///   Ended / Historical -> ""        (terminal/on-disk rows carry NO badge, so an Ended row is
    ///                                     visually distinct from any live/idle row — this is why an
    ///                                     Ended row cannot be "falsely live").
    #[test]
    fn status_badge_renders_expected_text_per_state() {
        let _g = crate::test_support::lock_locale();
        set_test_locale();
        let mk = |status: AgentStatus| AgentSession {
            session_universe: None,
            key: "k".to_string(),
            cli_source: CliSource::Copilot,
            pane_session_id: None,
            window_id: None,
            tab_id: None,
            title: "t".to_string(),
            cwd: std::path::PathBuf::from("."),
            started_at: std::time::SystemTime::UNIX_EPOCH,
            last_activity_at: std::time::SystemTime::UNIX_EPOCH,
            status,
            last_error: None,
            current_tool: None,
            attention_reason: None,
            attention_timestamp_ms: None,
            attention_cooldown_until_ms: None,
            log_path: None,
            origin: SessionOrigin::default(),
            location: crate::agent_sessions::SessionLocation::Host,
        };
        assert_eq!(status_badge(&mk(AgentStatus::Working)), "Working");
        assert_eq!(
            status_badge(&mk(AgentStatus::Attention)),
            "Waiting for input"
        );
        assert_eq!(status_badge(&mk(AgentStatus::Idle)), "Idle");
        assert_eq!(status_badge(&mk(AgentStatus::InUse)), "In use");
        assert_eq!(status_badge(&mk(AgentStatus::Error)), "Error");
        // Terminal / on-disk rows render an empty badge — no live activity to show.
        assert_eq!(status_badge(&mk(AgentStatus::Ended)), "");
        assert_eq!(status_badge(&mk(AgentStatus::Historical)), "");
    }

    #[test]
    fn program_status_badge_preserves_canonical_authority() {
        let _guard = crate::test_support::lock_locale();
        set_test_locale();
        let mut pane: PaneAgentStatus = serde_json::from_value(serde_json::json!({
            "pane_id": "pane", "provider_id": "codex", "status": "Idle",
            "program_status": {
                "revision": 1, "observed": true, "state": "done",
                "done": 1, "unseen_done": 1
            }
        }))
        .unwrap();
        assert_eq!(program_status_badge(&pane).unwrap().0, "Completed");
        pane.canonical_working = true;
        assert_eq!(program_status_badge(&pane).unwrap().0, "Working");
        pane.program_status.as_mut().unwrap().unseen_error = 1;
        assert_eq!(program_status_badge(&pane).unwrap().0, "Working");
        pane.program_status.as_mut().unwrap().unseen_error = 0;
        pane.canonical_error = true;
        assert_eq!(program_status_badge(&pane).unwrap().0, "Error");
        pane.input_required = true;
        pane.input_message = Some("Approve deployment".into());
        assert_eq!(
            program_status_badge(&pane).unwrap().0,
            "Waiting for input · \u{2068}Approve deployment\u{2069}"
        );
        assert_eq!(pane.status, AgentStatus::Idle);
        pane.program_status.as_mut().unwrap().observed = false;
        assert!(program_status_badge(&pane).is_none());
        pane.input_required = false;
        pane.canonical_error = false;
        pane.canonical_working = false;
        pane.program_status.as_mut().unwrap().observed = true;
        rust_i18n::set_locale("zh-CN");
        assert_eq!(program_status_badge(&pane).unwrap().0, "已完成");
    }

    #[test]
    fn program_status_badge_appends_current_messages_without_result_badges() {
        let _guard = crate::test_support::lock_locale();
        set_test_locale();
        for (state, label, unseen_done, unseen_error) in [
            ("idle", "Idle", 0, 0),
            ("working", "Working", 1, 1),
            ("blocked", "Waiting for input", 1, 1),
            ("done", "Completed", 1, 0),
            ("error", "Error", 1, 1),
            ("error", "Error", 0, 0),
        ] {
            let mut pane: PaneAgentStatus = serde_json::from_value(serde_json::json!({
                "pane_id": "pane", "provider_id": "codex", "status": "Idle",
                "program_status": {
                    "revision": 1, "observed": true, "state": state,
                    "working": u32::from(state == "working"),
                    "blocked": u32::from(state == "blocked"),
                    "done": u32::from(state == "done"),
                    "error": u32::from(state == "error"),
                    "unseen_done": unseen_done,
                    "unseen_error": unseen_error,
                    "title": "Task title",
                    "message": "Current\u{202e} message"
                }
            }))
            .unwrap();
            assert_eq!(
                program_status_badge(&pane).unwrap().0,
                format!("{label} · \u{2068}Current message\u{2069}")
            );
            pane.program_status.as_mut().unwrap().message = Some(String::new());
            assert_eq!(
                program_status_badge(&pane).unwrap().0,
                format!("{label} · \u{2068}Task title\u{2069}")
            );
        }
    }
}
