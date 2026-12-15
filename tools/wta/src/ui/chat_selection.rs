// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::*;
use std::collections::HashMap;
use std::sync::Arc;

use crate::app::agent_markdown::ProjectionLimit;
use crate::transcript_selection::{
    Block as DisplayBlock, Document, PresentationKey, ReadingSource,
};

pub(crate) struct SelectionFrame {
    tab: String,
    session: Option<String>,
    pane: Option<String>,
    window: Option<String>,
    owner_tab: Option<String>,
    pane_open: bool,
    pub(crate) area: Rect,
    pub(crate) offset: usize,
    pub(crate) document: Option<Arc<Document>>,
    message_count: usize,
    agent_lengths: HashMap<usize, usize>,
    markdown: HashMap<usize, Option<Arc<DisplayBlock>>>,
    streaming_index: Option<usize>,
    stream_bytes: usize,
    activity_frame: usize,
    recommendation: usize,
    completed_count: usize,
    epoch: u64,
    valid: bool,
    welcome: bool,
}

impl SelectionFrame {
    pub(crate) fn new(app: &App, area: Rect) -> Self {
        let tab = app.current_tab();
        let streaming_index = tab.streaming_agent_message_index();
        let stream_bytes = pending_render_text(tab).map_or(0, |text| {
            text.char_indices()
                .nth(tab.reveal_chars.max(1))
                .map_or(text.len(), |(byte, _)| byte)
        });
        let mut agent_lengths = HashMap::new();
        let mut markdown = HashMap::new();
        let mut segment = 0;
        for (index, message) in tab.messages.iter().enumerate() {
            if let ChatMessage::Agent(text) = message {
                agent_lengths.insert(index, text.len());
                if !tab.loading_session && tab.turn.accepts_new_prompt() {
                    if let Some(block) = tab
                        .messages
                        .revision(index)
                        .and_then(|revision| tab.selected_markdown_block(revision))
                    {
                        markdown.insert(index, Some(block));
                        segment += 1;
                        continue;
                    }
                    let cache = tab.agent_markdown.borrow();
                    if tab.markdown_source_matches(None)
                        && !tab.messages.revision(index).is_some_and(|revision| {
                            tab.selected_raw_messages.contains(&revision.id)
                        })
                        && cache.current_rows(segment, area.width.into()).is_some()
                    {
                        markdown.insert(
                            index,
                            cache.selection_block(None, segment, area.width.into()),
                        );
                    }
                }
                segment += 1;
            }
        }
        Self {
            tab: app.active_tab_key().to_owned(),
            session: tab.session_id.clone(),
            pane: app.pane_id.clone(),
            window: app.window_id.clone(),
            owner_tab: app.owner_tab_id.clone(),
            pane_open: tab.pane_open,
            area,
            offset: tab.chat_scroll.offset,
            document: None,
            message_count: tab.messages.len(),
            agent_lengths,
            markdown,
            streaming_index,
            stream_bytes,
            activity_frame: tab.activity_frame,
            recommendation: tab.selected_recommendation,
            completed_count: tab.completed_turns.len(),
            epoch: tab.transcript_epoch,
            valid: true,
            welcome: app.show_welcome_hint && app.state == crate::app::ConnectionState::Connected,
        }
    }

    pub(crate) fn matches(&self, app: &App) -> bool {
        self.tab == app.active_tab_key()
            && self.epoch == app.current_tab().transcript_epoch
            && self.session == app.current_tab().session_id
            && self.pane == app.pane_id
            && self.window == app.window_id
            && self.owner_tab == app.owner_tab_id
            && self.pane_open == app.current_tab().pane_open
            && app.mode == crate::app::AppMode::Chat
            && app.current_tab().current_view == crate::app::View::Chat
            && !app.help_overlay_visible
            && !app.show_debug_panel
    }

    pub(crate) fn capture(&mut self, app: &App) -> Result<(), ProjectionLimit> {
        if !self.valid {
            return Err(ProjectionLimit::SourceMapping);
        }
        if self.document.is_some() {
            return Ok(());
        }
        let tab = app.current_tab();
        let current_entities = tab
            .messages
            .iter()
            .enumerate()
            .filter_map(|(index, _)| tab.messages.revision(index).map(|revision| revision.id))
            .collect::<std::collections::HashSet<_>>();
        tab.active_selection_blocks
            .borrow_mut()
            .retain(|id, _| current_entities.contains(id));
        let width = usize::from(self.area.width);
        let mut blocks = Vec::new();
        let mut origins = Vec::new();
        if self.welcome {
            blocks.push(Arc::new(DisplayBlock::lines(vec![welcome_line()], width)?));
            origins.push(ReadingSource {
                turn: self.completed_count,
                message: None,
                promoted_message: None,
                active: true,
                welcome: true,
            });
        }
        for (index, turn) in tab.completed_turns.iter().enumerate() {
            let selected = tab.selected_completed_turn_idx == Some(index);
            let held = tab.held_active_prompt(index);
            let cached = (!selected && held.is_none())
                .then(|| tab.cached_selection_blocks(index, width))
                .flatten();
            if let Some((cached, cached_origins)) = cached {
                blocks.extend(cached);
                origins.extend(cached_origins.into_iter().map(|message| ReadingSource {
                    turn: index,
                    message,
                    promoted_message: message,
                    active: false,
                    welcome: false,
                }));
                continue;
            }
            let mut captured = Vec::new();
            let mut captured_origins = Vec::new();
            let selected_style = if app.pane_focused {
                theme::SELECTED
            } else {
                theme::SELECTED_INACTIVE
            };
            let prompt_style = if selected {
                selected_style
            } else {
                theme::USER_PROMPT
            };
            if let Some(show) = held {
                if show {
                    captured.push(Arc::new(DisplayBlock::prefixed(
                        &turn.prompt,
                        "> ",
                        prompt_style,
                        prompt_style,
                        width,
                        true,
                        true,
                    )?));
                }
            } else if turn.expanded {
                captured.push(Arc::new(
                    DisplayBlock::prefixed(
                        &turn.prompt,
                        "▼ > ",
                        prompt_style,
                        prompt_style,
                        width,
                        turn.details.is_empty(),
                        true,
                    )?
                    .restyle_prefix(
                        "▼ ".len(),
                        if selected { selected_style } else { theme::DIM },
                    ),
                ));
            } else {
                let prompt = crate::app::CompletedTurn {
                    prompt: turn.prompt.clone(),
                    details: Vec::new().into(),
                    expanded: turn.expanded,
                    trailing_marker: if turn.details.is_empty() || !turn.expanded {
                        turn.trailing_marker.clone()
                    } else {
                        None
                    },
                };
                let built = build_completed_turn_lines_with_geometry(
                    &prompt,
                    selected,
                    app.pane_focused,
                    width,
                    |_| false,
                    |_| None,
                    None,
                );
                captured.push(Arc::new(DisplayBlock::lines(owned(built.lines), width)?));
            }
            if turn.expanded {
                let detail_start = captured.len();
                captured_origins.resize(captured.len(), None);
                self.messages(
                    app,
                    &turn.details,
                    Some(index),
                    &mut captured,
                    &mut captured_origins,
                )?;
                if held.is_none() {
                    if let Some(marker) = &turn.trailing_marker {
                        let target = if captured.len() > detail_start {
                            detail_start
                        } else {
                            0
                        };
                        if let Some(block) = captured.get_mut(target) {
                            DisplayBlock::append_marker(block, marker, width)?;
                        }
                    }
                }
                if let Some(block) = captured.last_mut() {
                    DisplayBlock::finish_turn(block);
                }
            } else {
                captured_origins.resize(captured.len(), None);
            }
            if !selected && held.is_none() {
                tab.cache_selection_blocks(
                    index,
                    width,
                    captured.clone(),
                    captured_origins.clone(),
                );
            }
            blocks.extend(captured);
            origins.extend(captured_origins.into_iter().map(|message| ReadingSource {
                turn: index,
                message,
                promoted_message: message,
                active: false,
                welcome: false,
            }));
        }
        let mut active_origins = Vec::new();
        self.messages(
            app,
            &tab.messages[..self.message_count.min(tab.messages.len())],
            None,
            &mut blocks,
            &mut active_origins,
        )?;
        let mut detail = 0;
        let promoted: Vec<_> = tab
            .messages
            .iter()
            .map(|message| {
                if matches!(message, ChatMessage::User(_)) {
                    None
                } else {
                    let index = detail;
                    detail += 1;
                    Some(index)
                }
            })
            .collect();
        origins.extend(active_origins.into_iter().map(|message| ReadingSource {
            turn: self.completed_count,
            message,
            promoted_message: message.and_then(|index| promoted.get(index).copied().flatten()),
            active: true,
            welcome: false,
        }));
        if let Some(choice) = tab
            .turn
            .recommendations()
            .and_then(|set| set.choices.get(self.recommendation))
        {
            let text = super::super::recommendations::recommendation_full_display_text(choice);
            blocks.push(Arc::new(DisplayBlock::lines(
                text.split('\n')
                    .map(|text| Line::from(Span::styled(text.to_owned(), theme::CARD_CODE)))
                    .collect(),
                width,
            )?));
            origins.push(ReadingSource {
                turn: self.completed_count,
                message: None,
                promoted_message: None,
                active: true,
                welcome: false,
            });
        }
        let keys = origins
            .iter()
            .map(|origin| {
                if origin.welcome {
                    return PresentationKey {
                        members: vec![crate::transcript_entities::Revision {
                            id: tab.welcome_entity,
                            version: 0,
                            replaced_at: 0,
                            change: crate::transcript_entities::Change::Replace,
                            source_base: 0,
                        }],
                        raw: false,
                        agent: false,
                    };
                }
                let messages = if origin.active {
                    &tab.messages
                } else {
                    &tab.completed_turns[origin.turn].details
                };
                if let Some(index) = origin.message {
                    let mut end = index + 1;
                    let kind = compact_group_kind(
                        &messages[index],
                        matches!(&messages[index],
                    ChatMessage::ToolCall { id, .. } if tab.completed_tool_call_expanded(id)),
                    );
                    if let Some(kind) = kind {
                        while end < messages.len()
                            && compact_group_kind(
                                &messages[end],
                                matches!(&messages[end],
                        ChatMessage::ToolCall { id, .. } if tab.completed_tool_call_expanded(id)),
                            ) == Some(kind)
                        {
                            end += 1;
                        }
                    }
                    let members = (index..end)
                        .filter_map(|index| messages.revision(index))
                        .collect();
                    let raw = matches!(messages[index], ChatMessage::Agent(_))
                        && if origin.active {
                            !self.markdown.contains_key(&index)
                        } else {
                            let segment = messages[..index]
                                .iter()
                                .filter(|message| matches!(message, ChatMessage::Agent(_)))
                                .count();
                            !tab.has_completed_markdown(origin.turn, segment, width)
                        };
                    PresentationKey {
                        members,
                        raw,
                        agent: matches!(messages[index], ChatMessage::Agent(_)),
                    }
                } else {
                    let revision = if origin.active {
                        crate::transcript_entities::Revision {
                            id: tab.recommendation_entity,
                            version: 0,
                            replaced_at: 0,
                            change: crate::transcript_entities::Change::Replace,
                            source_base: 0,
                        }
                    } else {
                        tab.completed_turns
                            .revision(origin.turn)
                            .expect("captured turn exists")
                    };
                    PresentationKey {
                        members: vec![revision],
                        raw: false,
                        agent: false,
                    }
                }
            })
            .collect();
        self.document = Some(Arc::new(
            Document::with_origins(blocks, origins)
                .with_keys(keys)
                .with_source_revisions(source_revisions(tab)),
        ));
        Ok(())
    }

    pub(crate) fn invalidate(&mut self) {
        self.valid = false;
        self.document = None;
    }

    fn messages(
        &self,
        app: &App,
        messages: &[ChatMessage],
        completed: Option<usize>,
        blocks: &mut Vec<Arc<DisplayBlock>>,
        origins: &mut Vec<Option<usize>>,
    ) -> Result<(), ProjectionLimit> {
        let tab = app.current_tab();
        let width = usize::from(self.area.width);
        let mut index = 0;
        let mut agent_segment = 0;
        while index < messages.len() {
            let message = &messages[index];
            let expanded = matches!(message, ChatMessage::ToolCall { id, .. }
                if tab.completed_tool_call_expanded(id));
            let kind = compact_group_kind(message, expanded);
            let mut end = index + 1;
            if let Some(kind) = kind {
                while end < messages.len() {
                    let expanded = matches!(&messages[end], ChatMessage::ToolCall { id, .. }
                        if tab.completed_tool_call_expanded(id));
                    if compact_group_kind(&messages[end], expanded) != Some(kind) {
                        break;
                    }
                    end += 1;
                }
            }
            let block = if let ChatMessage::Agent(source) = message {
                let revision = if let Some(turn) = completed {
                    tab.completed_turns[turn].details.revision(index)
                } else {
                    tab.messages.revision(index)
                };
                let raw_held = revision
                    .is_some_and(|revision| tab.selected_raw_messages.contains(&revision.id));
                let markdown = if let Some(block) =
                    revision.and_then(|revision| tab.selected_markdown_block(revision))
                {
                    Some(Some(block))
                } else if raw_held {
                    None
                } else if let Some(turn) =
                    completed.filter(|turn| tab.markdown_source_matches(Some(*turn)))
                {
                    let cache = tab.agent_markdown.borrow();
                    cache
                        .rows(turn, agent_segment, width)
                        .map(|_| cache.selection_block(Some(turn), agent_segment, width))
                } else if completed.is_none() {
                    self.markdown.get(&index).cloned()
                } else {
                    None
                };
                agent_segment += 1;
                if let Some(markdown) = markdown {
                    let markdown = markdown.ok_or(ProjectionLimit::SourceMapping)?;
                    blocks.push(markdown);
                    origins.push(Some(index));
                    index = end;
                    continue;
                }
                let streaming = completed.is_none() && self.streaming_index == Some(index);
                let length = if completed.is_some() {
                    source.len()
                } else {
                    self.agent_lengths
                        .get(&index)
                        .copied()
                        .unwrap_or(source.len())
                };
                let source = source.get(..length).ok_or(ProjectionLimit::SourceMapping)?;
                let source = if streaming {
                    let Some(source) = user_visible_stream_text(source) else {
                        index = end;
                        continue;
                    };
                    source
                } else {
                    Cow::Borrowed(source)
                };
                let source = if streaming {
                    source
                        .get(..self.stream_bytes)
                        .ok_or(ProjectionLimit::SourceMapping)?
                } else {
                    source.as_ref()
                };
                let cache_key = revision.filter(|_| completed.is_none()).map(|revision| {
                    (
                        revision.id,
                        (revision.version, width, streaming, source.len()),
                    )
                });
                if cache_key.is_some() {
                    if let Some(block) =
                        tab.cached_active_selection_block(index, width, streaming, source.len())
                    {
                        blocks.push(block);
                        origins.push(Some(index));
                        index = end;
                        continue;
                    }
                }
                let block = Arc::new(DisplayBlock::prefixed(
                    source,
                    "● ",
                    theme::DOT_AGENT,
                    theme::AGENT_TEXT,
                    width,
                    !streaming,
                    false,
                )?);
                if let Some((id, key)) = cache_key {
                    tab.active_selection_blocks
                        .borrow_mut()
                        .insert(id, (key, block.clone()));
                }
                blocks.push(block);
                origins.push(Some(index));
                index = end;
                continue;
            } else if let ChatMessage::User(source) = message {
                DisplayBlock::prefixed(
                    source,
                    "> ",
                    theme::USER_PROMPT,
                    theme::USER_PROMPT,
                    width,
                    true,
                    true,
                )?
            } else if let ChatMessage::Error(source) = message {
                DisplayBlock::prefixed(
                    source,
                    "● ",
                    theme::DOT_ERROR,
                    theme::ERROR_STYLE,
                    width,
                    true,
                    false,
                )?
            } else if let ChatMessage::Notice { kind, text } = message {
                let (marker, style) = notice_presentation(kind);
                let (text, rows) = crate::transcript_selection::prose_rows(
                    text,
                    width.saturating_sub(2),
                    false,
                    false,
                );
                DisplayBlock::prose(
                    text,
                    rows,
                    &format!("{marker} "),
                    (style, style),
                    width,
                    true,
                    false,
                )?
            } else if let ChatMessage::Thought {
                text,
                expanded: true,
                duration_ms,
                ..
            } = message
            {
                if text.trim().is_empty() {
                    index = end;
                    continue;
                }
                let style = theme::DIM.add_modifier(Modifier::ITALIC);
                let mut block =
                    DisplayBlock::lines(vec![thought_header_line(true, *duration_ms)], width)?;
                block.append_mapped(
                    text,
                    wrap_thought_text(text, width),
                    thought_gutter(width),
                    style,
                )?;
                block
            } else {
                let mut mappings = Vec::new();
                let lines = if end > index + 1 {
                    build_compact_tool_group_lines(&messages[index..end])
                } else {
                    build_message_lines_with_sources(
                        message,
                        (
                            end == messages.len(),
                            completed.is_none() && tab.turn.is_streaming(),
                        ),
                        permission_tool_call_id(tab),
                        self.activity_frame,
                        width,
                        ToolDisplay::Completed { expanded },
                        Some(&mut mappings),
                    )
                };
                DisplayBlock::mapped_lines(owned(lines), mappings, width)?
            };
            blocks.push(Arc::new(block));
            origins.push(Some(index));
            index = end;
        }
        Ok(())
    }
}

pub(super) fn owned(lines: Vec<Line<'_>>) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|line| {
            let mut owned = Line::from(
                line.spans
                    .into_iter()
                    .map(|span| Span::styled(span.content.into_owned(), span.style))
                    .collect::<Vec<_>>(),
            )
            .style(line.style);
            owned.alignment = line.alignment;
            owned
        })
        .collect()
}

fn source_revisions(
    tab: &crate::app::TabSession,
) -> impl Iterator<Item = crate::transcript_entities::Revision> + '_ {
    (0..tab.completed_turns.len())
        .filter_map(|index| tab.completed_turns.revision(index))
        .chain((0..tab.messages.len()).filter_map(|index| tab.messages.revision(index)))
}

pub(crate) fn selection_sources_changed(app: &App) -> bool {
    app.text_selection
        .transcript
        .as_ref()
        .is_some_and(|selection| {
            !selection
                .document
                .matches_source_revisions(source_revisions(app.current_tab()))
        })
}

pub(crate) fn validate_live_selection(app: &mut App) {
    let Some(selection) = &app.text_selection.transcript else {
        return;
    };
    let mut candidate = selection.clone();
    let mut live = SelectionFrame::new(app, selection.area);
    let valid = match live.capture(app) {
        Ok(()) => live
            .document
            .is_some_and(|document| candidate.reconcile(document)),
        Err(reason) => {
            tracing::warn!(target: "text_selection", ?reason, "could not validate selected display");
            false
        }
    };
    if valid {
        app.text_selection.transcript = Some(candidate);
    } else {
        tracing::debug!(target: "text_selection", "selected content changed; cancelling selection and menu snapshot");
        app.text_selection.clear();
        app.invalidate_context_menu();
        app.sync_agent_markdown_selection();
    }
}

pub(super) fn prepare(app: &mut App, area: Rect) {
    let Some(selection) = &app.text_selection.transcript else {
        return;
    };
    if selection.area.x != area.x
        || selection.area.y != area.y
        || selection.area.width != area.width
        || !app
            .transcript_frame
            .as_ref()
            .is_some_and(|painted| painted.matches(app))
    {
        app.text_selection.clear();
        app.invalidate_context_menu();
        app.transcript_frame = None;
        return;
    }
    let mut live = SelectionFrame::new(app, area);
    match live.capture(app) {
        Ok(()) => {
            if let (Some(selection), Some(document)) =
                (&mut app.text_selection.transcript, live.document)
            {
                if selection.reconcile(document) {
                    selection.area = area;
                    selection.top = selection.top.min(
                        selection
                            .document
                            .height()
                            .saturating_sub(usize::from(area.height)),
                    );
                    let offset = selection
                        .document
                        .height()
                        .saturating_sub(usize::from(area.height) + selection.top);
                    app.current_tab_mut().chat_scroll.offset = offset;
                    app.current_tab_mut().chat_scroll.max =
                        app.current_tab().chat_scroll.max.max(offset);
                    return;
                }
            }
            tracing::debug!(target: "text_selection", "selected presentation changed; cancelling selection");
        }
        Err(reason) => {
            tracing::warn!(target: "text_selection", ?reason, "could not map live transcript")
        }
    }
    app.text_selection.clear();
    app.invalidate_context_menu();
    app.sync_agent_markdown_selection();
}
