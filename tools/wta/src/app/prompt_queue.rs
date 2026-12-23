//! Helper-owned pending work. A queue entry never installs a turn or a responder.
use super::*;

const MAX_REQUESTS: usize = 32;
const MAX_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;
// Reserve context space before capture, then account for the actual snapshot payload.
const SNAPSHOT_RESERVATION: usize = 256 * 1024;
// Allow cold process/COM overhead without inheriting wtcli's 30-second deadline.
const ADMISSION_CAPTURE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RequestKind {
    Prompt,
    AgentCommand,
    ManualFix,
    AutomaticFix,
}

pub(super) struct QueuedRequest {
    pub submission: PromptSubmission,
    pub display_text: String,
    pub kind: RequestKind,
    pub queued_at: std::time::Instant,
    pub needs_resubmission: bool,
    detection_id: Option<uuid::Uuid>,
    restore_text: Option<String>,
    image_token_ranges: Vec<std::ops::Range<usize>>,
}

impl QueuedRequest {
    fn preview(&self, index: usize) -> String {
        let safe: String = self
            .display_text
            .chars()
            .map(|c| {
                if c.is_control()
                    || c.is_whitespace()
                    || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                {
                    ' '
                } else {
                    c
                }
            })
            .take(120)
            .collect();
        let marker = if self.needs_resubmission {
            format!("{} · ", t!("queue.resubmit"))
        } else if self.kind == RequestKind::AutomaticFix {
            format!("{} · ", t!("queue.auto"))
        } else {
            String::new()
        };
        format!("{}. {marker}{safe}", index + 1)
    }

    fn bytes(&self) -> usize {
        self.submission.text.len()
            + self.display_text.len()
            + self.restore_text.as_ref().map_or(0, String::len)
            + self.image_token_ranges.len() * std::mem::size_of::<std::ops::Range<usize>>()
            + self
                .submission
                .pane_context
                .as_ref()
                .map(|context| {
                    [
                        &context.pane_id,
                        &context.tab_id,
                        &context.window_id,
                        &context.cwd,
                        &context.source_pane_id,
                    ]
                    .into_iter()
                    .filter_map(|value| value.as_ref())
                    .map(String::len)
                    .sum::<usize>()
                })
                .unwrap_or(0)
            + self
                .submission
                .images
                .iter()
                .map(|image| image.data_base64.len() + image.label.len() + image.mime_type.len())
                .sum::<usize>()
            + self
                .submission
                .autofix_snapshot
                .as_ref()
                .map(|snapshot| snapshot.payload_bytes())
                .unwrap_or(
                    if matches!(
                        self.kind,
                        RequestKind::ManualFix | RequestKind::AutomaticFix
                    ) {
                        SNAPSHOT_RESERVATION
                    } else {
                        0
                    },
                )
    }

    pub(super) fn source(&self) -> Option<&str> {
        self.submission
            .pane_context
            .as_ref()?
            .source_pane_id
            .as_deref()
    }

    fn require_resubmission(&mut self) {
        self.submission.cancellation_token().cancel();
        self.needs_resubmission = true;
    }

    /// Admission and insertion exclude exactly the same automatic request.
    /// A diagnostic activation promotes it; a typed /fix remains independent FIFO work.
    fn replaces_automatic(&self, entry: &Self) -> bool {
        entry.kind == RequestKind::AutomaticFix
            && entry.source() == self.source()
            && (self.kind == RequestKind::AutomaticFix
                || (self.kind == RequestKind::ManualFix
                    && self.submission.autofix_text_kind
                        == Some(crate::protocol::acp::client::AutofixTextKind::FailureSummary)))
    }
}

#[derive(Default)]
pub(super) struct PromptQueue {
    pub entries: VecDeque<QueuedRequest>,
    pub echoes: HashSet<String>,
    pub active_automatic_id: Option<u64>,
    pub paused: bool,
}

impl PromptQueue {
    pub fn rename(&mut self, tab_id: &str, window_id: Option<&str>) {
        for context in self
            .entries
            .iter_mut()
            .filter_map(|item| item.submission.pane_context.as_mut())
        {
            context.tab_id = Some(tab_id.to_owned());
            if let Some(window) = window_id {
                context.window_id = Some(window.to_owned());
            }
        }
    }

    fn cancel_pending(&mut self) -> usize {
        let discarded = self.entries.len();
        for entry in self.entries.drain(..) {
            entry.submission.cancellation_token().cancel();
        }
        self.echoes.clear();
        self.paused = false;
        discarded
    }

    fn pause(&mut self) {
        self.entries.retain_mut(|entry| {
            if entry.kind == RequestKind::AutomaticFix {
                entry.submission.cancellation_token().cancel();
                return false;
            }
            true
        });
        self.echoes.clear();
        self.paused = !self.entries.is_empty();
    }

    fn invalidate_automatic(&mut self, pane: &str) {
        self.entries.retain(|entry| {
            if entry.kind == RequestKind::AutomaticFix && entry.source() == Some(pane) {
                entry.submission.cancellation_token().cancel();
                false
            } else {
                true
            }
        });
        self.echoes.remove(pane);
    }

    fn can_fit(
        &self,
        item: &QueuedRequest,
        pending_image_bytes: usize,
        captures: &VecDeque<QueuedRequest>,
    ) -> bool {
        // Preparations reserve capacity without becoming visible queued work.
        let (count, bytes) = self
            .entries
            .iter()
            .chain(captures)
            .filter(|entry| !item.replaces_automatic(entry))
            .fold((0, 0usize), |(count, bytes), entry| {
                (count + 1, bytes.saturating_add(entry.bytes()))
            });
        count < MAX_REQUESTS
            && bytes
                .saturating_add(item.bytes())
                .saturating_add(pending_image_bytes)
                <= MAX_PAYLOAD_BYTES
    }

    fn insert(&mut self, item: QueuedRequest) {
        if item.kind == RequestKind::AutomaticFix {
            let old_index = self
                .entries
                .iter()
                .position(|entry| item.replaces_automatic(entry));
            if let Some(index) = old_index {
                self.entries[index].submission.cancellation_token().cancel();
                self.entries[index] = item;
            } else {
                self.entries.push_back(item);
            }
        } else {
            if self
                .entries
                .iter()
                .any(|entry| item.replaces_automatic(entry))
            {
                if let Some(source) = item.source() {
                    self.echoes.remove(source);
                }
            }
            self.entries.retain(|entry| {
                if item.replaces_automatic(entry) {
                    entry.submission.cancellation_token().cancel();
                    false
                } else {
                    true
                }
            });
            let index = self
                .entries
                .iter()
                .position(|entry| {
                    entry.kind == RequestKind::AutomaticFix || entry.queued_at > item.queued_at
                })
                .unwrap_or(self.entries.len());
            self.entries.insert(index, item);
        }
    }
}

impl Drop for PromptQueue {
    fn drop(&mut self) {
        self.cancel_pending();
    }
}

impl TabSession {
    pub(super) fn pause_pending_prompts(&mut self) {
        self.cancel_autofix_captures();
        let was_paused = self.prompt_queue.paused;
        self.prompt_queue.pause();
        if self.prompt_queue.paused && !was_paused {
            self.messages
                .push(ChatMessage::info(t!("queue.stopped").into_owned()));
            self.scroll_to_bottom();
        }
    }

    pub(super) fn invalidate_pending_prompt_session(&mut self) {
        self.pause_pending_prompts();
        for entry in &mut self.prompt_queue.entries {
            if entry.kind == RequestKind::ManualFix {
                entry.require_resubmission();
            }
        }
    }

    /// Discard only pending requests. The active turn, action barrier, and draft
    /// belong to their existing lifecycle owners and remain untouched.
    pub(super) fn cancel_pending_prompts(&mut self) {
        self.cancel_autofix_captures();
        let discarded = self.prompt_queue.cancel_pending();
        if discarded > 0 {
            self.messages.push(ChatMessage::info(
                t!("queue.cancelled", count = discarded).into_owned(),
            ));
            self.scroll_to_bottom();
        }
    }

    pub(super) fn cancel_autofix_captures(&mut self) {
        for item in self.pending_autofix_captures.drain(..) {
            item.submission.cancellation_token().cancel();
        }
    }
}

impl App {
    pub(crate) fn pending_queue_paused(&self) -> bool {
        self.current_tab().prompt_queue.paused
    }

    pub(crate) fn pending_queue_can_recall(&self) -> bool {
        self.waiting_requests_for_tab(self.active_tab_key())
            .any(|entry| entry.kind != RequestKind::AutomaticFix)
    }

    pub(crate) fn pending_queue_can_resume(&self) -> bool {
        let queue = &self.current_tab().prompt_queue;
        queue.paused
            && !queue.entries.is_empty()
            && !self.prompt_tx.is_closed()
            && !queue.entries.iter().any(|entry| entry.needs_resubmission)
            && self.queue_dispatch_barriers_settled(self.active_tab_key())
    }

    pub(crate) fn resume_pending_inputs(&mut self) {
        if !self.pending_queue_can_resume() {
            self.queue_notice(t!("queue.resume_blocked").into_owned());
            return;
        }
        self.current_tab_mut().prompt_queue.paused = false;
        self.dispatch_prompt_queues();
    }

    pub(crate) fn discard_pending_inputs(&mut self) {
        self.current_tab_mut().cancel_pending_prompts();
    }

    pub(crate) fn recall_last_pending_input(&mut self) {
        let tab = self.current_tab();
        if !tab.input.is_empty() || !tab.attachments.is_empty() {
            self.queue_notice(t!("queue.draft_busy").into_owned());
            return;
        }
        let Some(request_id) = self
            .waiting_requests_for_tab(self.active_tab_key())
            .filter(|entry| entry.kind != RequestKind::AutomaticFix)
            .last()
            .map(|entry| entry.submission.id)
        else {
            return;
        };
        let tab = self.current_tab_mut();
        let Some(index) = tab
            .prompt_queue
            .entries
            .iter()
            .position(|entry| entry.submission.id == request_id)
        else {
            return;
        };
        let Some(mut item) = tab.prompt_queue.entries.remove(index) else {
            return;
        };
        tab.reset_input_undo_history();
        item.submission.cancellation_token().cancel();
        let mut input = item.restore_text.take().unwrap_or_else(|| {
            if item.kind == RequestKind::ManualFix {
                format!("/fix {}", item.submission.text)
            } else {
                std::mem::take(&mut item.display_text)
            }
        });
        // Remove old editor tokens, then move (never clone) images into fresh
        // attachment tokens at the same text boundaries.
        for range in item.image_token_ranges.iter().rev() {
            input.replace_range(range.clone(), "");
        }
        let mut removed_bytes = 0;
        let mut inserted_bytes = 0;
        for (image, range) in item
            .submission
            .images
            .into_iter()
            .zip(item.image_token_ranges)
        {
            let mut cursor = range.start - removed_bytes + inserted_bytes;
            let before = input.len();
            tab.attachments.insert_image(&mut input, &mut cursor, image);
            removed_bytes += range.len();
            inserted_bytes += input.len() - before;
        }
        tab.input = input;
        tab.cursor_pos = tab.input.len();
        tab.input_all_selected = false;
        tab.refresh_command_popup();
        if tab.prompt_queue.entries.is_empty() {
            tab.prompt_queue.paused = false;
        }
    }

    pub(crate) fn pending_input_previews(&self) -> impl Iterator<Item = String> + '_ {
        self.waiting_requests_for_tab(self.active_tab_key())
            .enumerate()
            .map(|(index, item)| item.preview(index))
    }

    pub(crate) fn pending_input_count(&self) -> usize {
        self.waiting_requests_for_tab(self.active_tab_key()).count()
    }

    fn waiting_requests_for_tab(&self, tab_id: &str) -> impl Iterator<Item = &QueuedRequest> + '_ {
        self.tab_sessions
            .get(tab_id)
            .into_iter()
            .flat_map(|tab| tab.prompt_queue.entries.iter())
    }

    pub(super) fn queue_notice(&mut self, message: String) {
        let tab = self.current_tab_mut();
        tab.messages.push(ChatMessage::warning(message));
        tab.scroll_to_bottom();
    }

    fn queue_dispatch_ready(&self, tab_id: &str) -> bool {
        self.tab_sessions
            .get(tab_id)
            .is_some_and(|tab| !tab.prompt_queue.paused)
            && self.queue_dispatch_barriers_settled(tab_id)
    }

    fn queue_dispatch_barriers_settled(&self, tab_id: &str) -> bool {
        let Some(tab) = self.tab_sessions.get(tab_id) else {
            return false;
        };
        // This allowlist governs built-in selection, not the trusted custom/default
        // command already resolved by the host and master during initialization.
        let agent_allowed = !crate::agent_registry::is_known_id(&self.current_agent_id)
            || !self.host_agent_allowlist_present
            || self
                .allowed_agent_ids
                .iter()
                .any(|id| id.eq_ignore_ascii_case(&self.current_agent_id));
        self.state == ConnectionState::Connected
            && self.mode == AppMode::Chat
            && agent_allowed
            && matches!(self.agent_reconnect_state, AgentReconnectState::Idle)
            && !tab.loading_session
            && !self
                .pending_session_load
                .as_ref()
                .is_some_and(|load| load.tab_id == tab_id)
            && tab.config_pending_id.is_none()
            && !self.prompt_reconfiguration_pending_for_tab(tab_id)
            && tab.turn.accepts_new_prompt()
            && tab.turn.recommendations().is_none()
            && tab.permission.is_empty()
            && tab.user_input.is_empty()
            && tab.pending_terminal_action_proposal.is_none()
            && tab.pending_queue_action.is_none()
            && tab.pending_autofix_captures.is_empty()
    }

    pub(super) fn dispatch_prompt_queues(&mut self) {
        for tab_id in self.tab_sessions.keys().cloned().collect::<Vec<_>>() {
            self.restore_cancelled_queued_autofix(&tab_id);
            if !self.queue_dispatch_ready(&tab_id) {
                continue;
            }
            let queue = &mut self.tab_mut(&tab_id).prompt_queue;
            if queue
                .entries
                .front()
                .is_none_or(|item| item.needs_resubmission)
            {
                continue;
            }
            let Some(mut item) = queue.entries.pop_front() else {
                continue;
            };
            item.submission = item
                .submission
                .with_byok(self.current_model_is_byok())
                .with_agent_id(self.current_agent_id.clone())
                .with_reattached_session(
                    self.tab_sessions
                        .get(&tab_id)
                        .and_then(|tab| tab.reattached_session_id().map(str::to_string)),
                )
                .with_restore_identity(
                    self.tab_sessions
                        .get(&tab_id)
                        .and_then(|tab| tab.restore_identity()),
                );
            item.submission.submitted_at_unix_s = now_unix_s();
            if let Some(context) = item.submission.pane_context.as_mut() {
                context.tab_id = Some(tab_id.clone());
            }
            let source = item.source().map(str::to_owned);
            let prompt_id = item.submission.id;
            let submitted_at_unix_s = item.submission.submitted_at_unix_s;
            let cancellation = item.submission.cancellation_token();
            let failure_summary = item.submission.autofix_text_kind
                == Some(crate::protocol::acp::client::AutofixTextKind::FailureSummary);
            if let Err(error) = self.prompt_tx.send(item.submission) {
                // Definitely unsent: retain it without installing a turn or
                // replacing the previous transcript.
                item.submission = error.0;
                let tab = self.tab_mut(&tab_id);
                tab.prompt_queue.entries.push_front(item);
                tab.messages
                    .push(ChatMessage::Error(t!("connection.lost").into_owned()));
                tab.pause_pending_prompts();
                tracing::warn!(target: "prompt_queue", prompt_id,
                    "prompt channel closed; pausing pending requests");
                continue;
            }
            self.tab_mut(&tab_id).prompt_queue.active_automatic_id =
                (item.kind == RequestKind::AutomaticFix).then_some(prompt_id);
            let autofix = if matches!(
                item.kind,
                RequestKind::ManualFix | RequestKind::AutomaticFix
            ) {
                let tab = self.tab_mut(&tab_id);
                tab.autofix.generation = tab.autofix.generation.wrapping_add(1);
                tab.autofix.suggested_pane_id = None;
                Some(AutofixContext {
                    generation: tab.autofix.generation,
                })
            } else {
                None
            };
            tracing::info!(target: "prompt_queue", request_id = prompt_id,
                queued_ms = item.queued_at.elapsed().as_millis(), "dispatching queued request");
            let submitted = SubmittedPrompt {
                id: prompt_id,
                text: item.display_text.clone(),
                submitted_at_unix_s,
                context: TurnContext {
                    target_pane_id: source.clone(),
                    ..TurnContext::default()
                },
                autofix,
            };
            self.turn_submit_prompt_for_tab_with_cancellation(&tab_id, submitted, cancellation);
            if failure_summary {
                if let Some(offer) = self.tab_mut(&tab_id).autofix.offer.as_mut() {
                    if let Some(id) = item.detection_id {
                        offer.id = id;
                        offer.source = "Detection";
                    } else {
                        offer.source = "Unknown";
                        tracing::warn!(target: "telemetry", prompt_id, "autofix analysis has no matching detection identity");
                    }
                }
                if let Some(pane) = source {
                    let tab = self.tab_mut(&tab_id);
                    tab.autofix.pane_id = Some(pane.clone());
                    tab.autofix.armed_at = Some(std::time::Instant::now());
                    self.emit_autofix_state_pending(&tab_id, &pane, &item.display_text);
                }
            }
        }
    }

    pub(super) fn ensure_prompt_connection(&mut self) -> bool {
        let tab_id = self.active_tab_key().to_owned();
        self.ensure_prompt_connection_for_tab(&tab_id)
    }

    fn ensure_prompt_connection_for_tab(&mut self, tab_id: &str) -> bool {
        if matches!(
            self.state,
            ConnectionState::Connected | ConnectionState::Connecting(_)
        ) {
            true
        } else {
            let tab = self.tab_mut(tab_id);
            tab.messages
                .push(ChatMessage::Error(t!("connection.lost").into_owned()));
            tab.scroll_to_bottom();
            false
        }
    }

    pub(super) fn enqueue_input(&mut self, manual_fix: Option<String>) {
        if !self.ensure_prompt_connection() {
            return;
        }
        let tab_id = self.active_tab_key().to_owned();
        let tab = self.current_tab();
        let display = tab.input.clone();
        let history_text = tab.attachments.submission_text(display.clone());
        let pending_image_bytes = tab.attachments.payload_bytes();
        let kind = if manual_fix.is_some() {
            RequestKind::ManualFix
        } else if self.agent_command_for_input(&history_text).is_some() {
            RequestKind::AgentCommand
        } else {
            RequestKind::Prompt
        };
        let context = PaneContext {
            pane_id: self.pane_id.clone(),
            tab_id: Some(tab_id.clone()),
            window_id: self.window_id.clone(),
            cwd: self.source_cwd.clone(),
            source_pane_id: self.source_session_id.clone(),
        };
        // Attachment tokens belong to the editor, not the /fix user intent.
        let text = if let Some(hint) = manual_fix {
            commands::parse(&history_text)
                .filter(|command| command.kind == CommandKind::Fix)
                .map(|command| command.rest)
                .unwrap_or(hint)
        } else {
            history_text.clone()
        };
        let submission = match kind {
            RequestKind::AgentCommand => PromptSubmission::new_agent_command(text, Some(context)),
            RequestKind::ManualFix => PromptSubmission::new_autofix(text, Some(context)),
            _ => PromptSubmission::new(text, Some(context)),
        };
        let display_text = if kind == RequestKind::ManualFix {
            format!("/fix {}", submission.text)
        } else {
            display
        };
        let mut item = QueuedRequest {
            submission,
            display_text,
            kind,
            queued_at: std::time::Instant::now(),
            needs_resubmission: false,
            detection_id: None,
            restore_text: (kind == RequestKind::ManualFix && !tab.input.is_empty())
                .then(|| tab.input.clone()),
            image_token_ranges: tab.attachments.token_ranges().collect(),
        };
        if !self.current_tab().prompt_queue.can_fit(
            &item,
            pending_image_bytes,
            &tab.pending_autofix_captures,
        ) {
            self.queue_notice(t!("queue.full").into_owned());
            return;
        }
        let tab = self.current_tab_mut();
        tab.reset_input_undo_history();
        item.submission = item.submission.with_images(tab.attachments.take_images());
        tab.record_input_history(&history_text);
        let request_id = item.submission.id;
        if kind == RequestKind::ManualFix {
            tab.pending_autofix_captures.push_back(item);
        } else {
            tab.prompt_queue.insert(item);
        }
        tab.discard_input();
        if self.show_welcome_hint {
            self.show_welcome_hint = false;
            set_welcome_shown_in_state();
        }
        self.dispatch_prompt_queues();
        self.notify_queued_input(&tab_id, request_id);
    }

    fn notify_queued_input(&mut self, tab_id: &str, request_id: u64) {
        if self
            .waiting_requests_for_tab(tab_id)
            .any(|entry| entry.submission.id == request_id)
        {
            let tab = self.tab_mut(tab_id);
            tab.messages
                .push(ChatMessage::info(if tab.prompt_queue.paused {
                    t!("queue.stopped").into_owned()
                } else {
                    t!("queue.enqueued").into_owned()
                }));
            tab.scroll_to_bottom();
        }
    }

    pub(super) fn queue_blocks_session_change(&mut self) -> bool {
        if self.tab_sessions.values().any(|tab| {
            !tab.prompt_queue.entries.is_empty()
                || !tab.pending_autofix_captures.is_empty()
                || tab.pending_queue_action.is_some()
        }) {
            self.queue_notice(t!("queue.session_busy").into_owned());
            true
        } else {
            false
        }
    }

    pub(super) fn invalidate_prompt_queue_sessions(&mut self) {
        for tab in self.tab_sessions.values_mut() {
            tab.invalidate_pending_prompt_session();
            tab.pending_queue_action = None;
        }
    }

    pub(super) fn enqueue_autofix(
        &mut self,
        tab_id: &str,
        pane: &str,
        summary: &str,
        forced: bool,
    ) {
        if !forced
            && self
                .tab_sessions
                .get(tab_id)
                .is_some_and(|tab| tab.prompt_queue.paused)
        {
            return;
        }
        if !self.ensure_prompt_connection_for_tab(tab_id) {
            return;
        }
        let context = PaneContext {
            pane_id: self.pane_id.clone(),
            tab_id: Some(tab_id.to_owned()),
            window_id: self.window_id.clone(),
            cwd: None,
            source_pane_id: Some(pane.to_owned()),
        };
        let submission = PromptSubmission::new_autofix_failure(summary.to_owned(), Some(context));
        let item = QueuedRequest {
            submission,
            display_text: summary.to_owned(),
            kind: if forced {
                RequestKind::ManualFix
            } else {
                RequestKind::AutomaticFix
            },
            queued_at: std::time::Instant::now(),
            needs_resubmission: false,
            // A later failure can replace the tab's detection before this runs.
            detection_id: self
                .tab_sessions
                .get(tab_id)
                .and_then(|tab| tab.autofix.detected_offer.as_ref())
                .filter(|(source, _)| source == pane)
                .map(|(_, id)| *id),
            restore_text: None,
            image_token_ranges: Vec::new(),
        };
        let tab = self.tab_mut(tab_id);
        if !tab
            .prompt_queue
            .can_fit(&item, 0, &tab.pending_autofix_captures)
        {
            self.tab_mut(tab_id)
                .messages
                .push(ChatMessage::warning(t!("queue.full").into_owned()));
            return;
        }
        let captures = &mut self.tab_mut(tab_id).pending_autofix_captures;
        captures.retain(|entry| {
            if item.replaces_automatic(entry) {
                entry.submission.cancellation_token().cancel();
                false
            } else {
                true
            }
        });
        captures.push_back(item);
        if !forced {
            self.tab_mut(tab_id).autofix.detected_request_id = None;
            self.tab_mut(tab_id).autofix.trigger_echo_pane = Some(pane.to_owned());
            self.emit_autofix_state_detected(tab_id, pane, summary);
        }
    }

    pub(super) async fn capture_pending_autofix_snapshots(&mut self) {
        // One deadline covers the entire event's preparation drain. Dropping the
        // read future also drops CliChannel's kill_on_drop wtcli child.
        let capture = tokio::time::timeout(ADMISSION_CAPTURE_TIMEOUT, async {
            while let Some(item) = self
                .tab_sessions
                .values()
                .flat_map(|tab| &tab.pending_autofix_captures)
                .next()
            {
                let request_id = item.submission.id;
                let result = match (
                    item.submission.pane_context.as_ref(),
                    item.submission.autofix_text_kind,
                ) {
                    (Some(context), Some(text_kind)) => {
                        crate::protocol::acp::client::capture_autofix_snapshot(
                            &self.shell_mgr,
                            context,
                            text_kind,
                        )
                        .await
                    }
                    _ => {
                        tracing::error!(target: "prompt_queue", request_id, "Autofix capture missing request context");
                        Err(t!("queue.snapshot_source_required").into_owned())
                    }
                };
                self.handle_event(AppEvent::AutofixSnapshotReady { request_id, result });
            }
        })
        .await;
        let Err(error) = capture else {
            return;
        };
        while let Some(item) = self
            .tab_sessions
            .values()
            .flat_map(|tab| &tab.pending_autofix_captures)
            .next()
        {
            let request_id = item.submission.id;
            self.handle_event(AppEvent::AutofixSnapshotReady {
                request_id,
                result: Err(error.to_string()),
            });
        }
    }

    pub(super) fn autofix_snapshot_ready(
        &mut self,
        request_id: u64,
        result: Result<crate::protocol::acp::client::AutofixSnapshot, String>,
    ) {
        let Some((tab_id, index)) = self.tab_sessions.iter().find_map(|(tab_id, tab)| {
            tab.pending_autofix_captures
                .iter()
                .position(|entry| entry.submission.id == request_id)
                .map(|index| (tab_id.clone(), index))
        }) else {
            tracing::debug!(target: "prompt_queue", request_id, "ignoring stale context capture");
            return;
        };
        let Some(mut item) = self.tab_mut(&tab_id).pending_autofix_captures.remove(index) else {
            return;
        };
        let result = result.and_then(|snapshot| {
            if let Some(context) = item.submission.pane_context.as_mut() {
                context.source_pane_id = Some(snapshot.source_pane_id().to_owned());
            }
            item.submission.autofix_snapshot = Some(snapshot);
            let tab = &self.tab_sessions[&tab_id];
            if tab
                .prompt_queue
                .can_fit(&item, 0, &tab.pending_autofix_captures)
            {
                Ok(())
            } else {
                Err(t!("queue.full").into_owned())
            }
        });
        match result {
            Ok(()) => {
                tracing::info!(
                    target: "prompt_queue",
                    request_id,
                    source_pane_id = item.source().unwrap_or_default(),
                    "autofix snapshot ready"
                );
                let diagnostic = item.kind == RequestKind::ManualFix
                    && item.submission.autofix_text_kind
                        == Some(crate::protocol::acp::client::AutofixTextKind::FailureSummary);
                let automatic = item.kind == RequestKind::AutomaticFix;
                let typed = item.kind == RequestKind::ManualFix
                    && item.submission.autofix_text_kind
                        == Some(crate::protocol::acp::client::AutofixTextKind::UserRequest);
                let source = item.source().map(str::to_owned);
                let summary = item.display_text.clone();
                self.tab_mut(&tab_id).prompt_queue.insert(item);
                if diagnostic {
                    self.tab_mut(&tab_id).autofix.detected_request_id = Some(request_id);
                    if let Some(pane) = source.as_deref() {
                        self.emit_autofix_state_pending(&tab_id, pane, &summary);
                    }
                } else if automatic {
                    if let Some(pane) = source {
                        self.tab_mut(&tab_id).prompt_queue.echoes.insert(pane);
                    }
                }
                self.dispatch_prompt_queues();
                if typed {
                    self.notify_queued_input(&tab_id, request_id);
                }
            }
            Err(error) => {
                item.submission.cancellation_token().cancel();
                tracing::warn!(target: "prompt_queue", request_id, %error, "context capture failed");
                self.dispatch_prompt_queues();
                let tab = self.tab_mut(&tab_id);
                tab.messages.push(ChatMessage::warning(
                    t!("queue.capture_failed", error = error).into_owned(),
                ));
                tab.scroll_to_bottom();
            }
        }
    }

    pub(super) fn invalidate_pending_autofix(&mut self, tab_id: &str, pane: &str) {
        self.invalidate_pending_autofix_source(tab_id, pane, false);
    }

    pub(super) fn invalidate_pending_autofix_source(
        &mut self,
        tab_id: &str,
        pane: &str,
        closed: bool,
    ) {
        if let Some(tab) = self.tab_sessions.get_mut(tab_id) {
            let mut capture_failed = false;
            tab.pending_autofix_captures.retain(|entry| {
                if entry.source().is_none_or(|source| source == pane) {
                    entry.submission.cancellation_token().cancel();
                    capture_failed |= entry.kind == RequestKind::ManualFix;
                    false
                } else {
                    true
                }
            });
            if capture_failed {
                tab.messages.push(ChatMessage::warning(
                    t!(
                        "queue.capture_failed",
                        error = t!("queue.snapshot_context_changed", pane = pane)
                    )
                    .into_owned(),
                ));
                tab.scroll_to_bottom();
            }
            let explicit_capture_invalidated = tab.prompt_queue.entries.iter().any(|entry| {
                entry.source().is_none_or(|source| source == pane)
                    && entry.kind == RequestKind::ManualFix
                    && closed
            });
            if explicit_capture_invalidated {
                tab.messages.push(ChatMessage::warning(
                    t!(
                        "queue.capture_failed",
                        error = t!("queue.snapshot_context_changed", pane = pane)
                    )
                    .into_owned(),
                ));
                for entry in &mut tab.prompt_queue.entries {
                    if entry.kind == RequestKind::ManualFix
                        && entry.source().is_none_or(|source| source == pane)
                        && closed
                    {
                        entry.require_resubmission();
                    }
                }
                tab.pause_pending_prompts();
                return;
            }
            tab.prompt_queue.invalidate_automatic(pane);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::ShellManager;
    use std::sync::{atomic::AtomicUsize, Mutex};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum AutofixTrigger {
        Automatic,
        Typed,
        Detected,
    }

    struct AdmissionCaptureChannel {
        response: Mutex<serde_json::Value>,
        requests: AtomicUsize,
        fail: bool,
        hang: bool,
        completed: AtomicUsize,
    }

    impl AdmissionCaptureChannel {
        fn new(fail: bool) -> Self {
            Self {
                response: Mutex::new(serde_json::json!({
                    "pane": {
                        "session_id": "source",
                        "shell": "pwsh",
                        "cwd": "C:\\failure",
                        "is_agent_pane": false,
                    },
                    "content": "original-command\r\noriginal failure evidence",
                    "output_source": "last_command",
                    "fallback_reason": "",
                    "line_count": 2,
                    "truncated": false,
                    "has_marks": true,
                })),
                requests: AtomicUsize::new(0),
                fail,
                hang: false,
                completed: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait::async_trait]
    impl crate::shell::wt_channel::WtChannel for AdmissionCaptureChannel {
        async fn request(
            &self,
            method: &str,
            params: serde_json::Value,
        ) -> anyhow::Result<serde_json::Value> {
            assert_eq!(method, "get_pane_context");
            assert_eq!(params["session_id"], "source");
            assert_eq!(params["max_lines"], 30);
            assert_eq!(params["max_chars"], 4000);
            self.requests.fetch_add(1, Ordering::Relaxed);
            if self.hang {
                std::future::pending::<()>().await;
            }
            tokio::task::yield_now().await;
            if self.fail {
                anyhow::bail!("capture unavailable");
            }
            self.completed.fetch_add(1, Ordering::Relaxed);
            Ok(self.response.lock().unwrap().clone())
        }

        fn is_available(&self) -> bool {
            true
        }
    }

    fn admission_event(app: &mut App, kind: AutofixTrigger) -> AppEvent {
        app.source_session_id = Some("source".into());
        match kind {
            AutofixTrigger::Automatic => {
                app.autofix_enabled = true;
                AppEvent::WtEvent {
                    method: "vt_sequence".into(),
                    pane_id: "source".into(),
                    tab_id: Some("queue-tab".into()),
                    params: serde_json::json!({"sequence": "osc:133;D;1"}),
                }
            }
            AutofixTrigger::Typed => {
                app.current_tab_mut().input = "/fix investigate".into();
                app.current_tab_mut().cursor_pos = "/fix investigate".len();
                AppEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            }
            AutofixTrigger::Detected => {
                app.emit_autofix_state_detected("queue-tab", "source", "explicit failure");
                AppEvent::WtEvent {
                    method: "autofix_execute_from_detected".into(),
                    pane_id: "source".into(),
                    tab_id: Some("queue-tab".into()),
                    params: serde_json::json!({}),
                }
            }
        }
    }

    #[tokio::test]
    async fn cold_diagnostics_require_the_owning_helper_and_explicit_demand() {
        let _locale = crate::test_support::lock_locale();
        for (mode, enabled, expected) in [
            ("detected", true, None),
            ("automatic", false, None),
            ("automatic", true, Some(RequestKind::AutomaticFix)),
            ("manual", false, Some(RequestKind::ManualFix)),
        ] {
            let (mut app, _rx) = app();
            app.owner_tab_id = Some("queue-tab".into());
            app.window_id = Some("window".into());
            app.pane_id = Some("helper".into());
            app.autofix_enabled = enabled;
            app.state = ConnectionState::Connecting("agent".into());
            let channel = Arc::new(AdmissionCaptureChannel::new(false));
            app.shell_mgr = Arc::new(ShellManager::new().with_wt_channel(channel.clone()));
            let event = |tab: &str, window: &str, helper: &str| AppEvent::WtEvent {
                method: "autofix_startup".into(),
                pane_id: "source".into(),
                tab_id: Some(tab.into()),
                params: serde_json::json!({
                    "window_id": window, "helper_pane_id": helper, "exit_code": 7,
                    "mode": mode, "awaiting_prompt": false,
                }),
            };
            for wrong_owner in [
                event("other", "window", "helper"),
                event("queue-tab", "other", "helper"),
                event("queue-tab", "window", "previous"),
            ] {
                app.handle_event_and_capture(wrong_owner).await;
                assert!(matches!(
                    app.current_tab().autofix.bar_snapshot,
                    AutofixBarSnapshot::Idle
                ));
            }
            // Duplicate subscription notifications must not accept a second fix.
            for _ in 0..2 {
                app.handle_event_and_capture(event("queue-tab", "window", "helper"))
                    .await;
            }
            let tab = app.current_tab();
            assert!(tab.autofix.trigger_echo_pane.is_none());
            assert_eq!(
                channel.requests.load(Ordering::Relaxed),
                usize::from(expected.is_some())
            );
            assert_eq!(
                tab.prompt_queue.entries.front().map(|entry| entry.kind),
                expected
            );
            if expected.is_none() {
                assert!(matches!(
                    tab.autofix.bar_snapshot,
                    AutofixBarSnapshot::Detected { .. }
                ));
            }
        }
    }

    #[tokio::test]
    async fn autofix_admission_awaits_capture_even_while_dispatch_is_blocked() {
        let _locale = crate::test_support::lock_locale();
        for kind in [
            AutofixTrigger::Automatic,
            AutofixTrigger::Typed,
            AutofixTrigger::Detected,
        ] {
            for connecting in [false, true] {
                let (mut app, mut rx) = app();
                hold(&mut app);
                if connecting {
                    app.state = ConnectionState::Connecting("agent".into());
                }
                let channel = Arc::new(AdmissionCaptureChannel::new(false));
                app.shell_mgr = Arc::new(ShellManager::new().with_wt_channel(channel.clone()));
                let event = admission_event(&mut app, kind);
                // Admission must not rely on a background completion event.
                assert!(app.event_tx.is_none());
                app.handle_event_and_capture(event).await;

                let entry = &app.current_tab().prompt_queue.entries[0];
                assert!(entry.submission.autofix_snapshot.is_some());
                assert!(rx.try_recv().is_err());
                assert_eq!(channel.requests.load(Ordering::Relaxed), 1);

                {
                    let mut response = channel.response.lock().unwrap();
                    response["pane"]["cwd"] = serde_json::json!("C:\\later");
                    response["pane"]["shell"] = serde_json::json!("cmd.exe");
                    response["content"] = serde_json::json!("later unrelated command");
                }
                app.state = ConnectionState::Connected;
                release(&mut app);
                let submission = rx.try_recv().unwrap();
                let (prompt, _, _, source) =
                    crate::protocol::acp::prompt_builder::build_prompt_text(
                        submission.id,
                        submission.submitted_at_unix_s,
                        &submission.text,
                        submission.autofix_text_kind,
                        false,
                        &app.shell_mgr,
                        true,
                        submission.pane_context.as_ref(),
                        submission.autofix_snapshot.as_ref(),
                        None,
                    )
                    .await;
                assert_eq!(source.as_deref(), Some("source"));
                assert!(prompt.contains("original-command"));
                assert!(prompt.contains("original failure evidence"));
                assert!(prompt.contains(r"C:\\failure"));
                assert!(prompt.contains("pwsh"));
                assert!(!prompt.contains("later unrelated command"));
                assert!(!prompt.contains(r"C:\\later"));
                assert!(!prompt.contains("cmd.exe"));
                assert_eq!(channel.requests.load(Ordering::Relaxed), 1);
            }
        }
    }

    #[tokio::test]
    async fn autofix_admission_dispatches_ready_request_with_snapshot_in_same_event() {
        let _locale = crate::test_support::lock_locale();
        for kind in [
            AutofixTrigger::Automatic,
            AutofixTrigger::Typed,
            AutofixTrigger::Detected,
        ] {
            let (mut app, mut rx) = app();
            let channel = Arc::new(AdmissionCaptureChannel::new(false));
            app.shell_mgr = Arc::new(ShellManager::new().with_wt_channel(channel.clone()));
            let event = admission_event(&mut app, kind);
            app.handle_event_and_capture(event).await;

            let submission = rx.try_recv().unwrap();
            assert_eq!(
                submission
                    .autofix_snapshot
                    .as_ref()
                    .unwrap()
                    .source_pane_id(),
                "source"
            );
            assert!(app.current_tab().prompt_queue.entries.is_empty());
            assert!(rx.try_recv().is_err());
            assert_eq!(channel.requests.load(Ordering::Relaxed), 1);
        }
    }

    #[tokio::test]
    async fn autofix_admission_capture_failure_is_settled_before_next_event() {
        let _locale = crate::test_support::lock_locale();
        for kind in [
            AutofixTrigger::Automatic,
            AutofixTrigger::Typed,
            AutofixTrigger::Detected,
        ] {
            let (mut app, mut rx) = app();
            hold(&mut app);
            enter(&mut app, "unrelated queued input");
            let channel = Arc::new(AdmissionCaptureChannel::new(true));
            app.shell_mgr = Arc::new(ShellManager::new().with_wt_channel(channel.clone()));
            let event = admission_event(&mut app, kind);
            app.handle_event_and_capture(event).await;

            assert!(rx.try_recv().is_err());
            assert_eq!(channel.requests.load(Ordering::Relaxed), 1);
            assert!(app.current_tab().messages.iter().any(|message| {
                matches!(
                    message,
                    ChatMessage::Notice {
                        kind: NoticeKind::Warning,
                        ..
                    }
                )
            }));
            let entries = &app.current_tab().prompt_queue.entries;
            assert!(app.current_tab().pending_autofix_captures.is_empty());
            assert!(entries
                .iter()
                .any(|entry| entry.submission.text == "unrelated queued input"));
            assert_eq!(entries.len(), 1);
            assert!(!app.current_tab().prompt_queue.paused);
            assert!(app.current_tab().autofix.detected_request_id.is_none());
            if kind == AutofixTrigger::Detected {
                assert!(matches!(
                    app.current_tab().autofix.bar_snapshot,
                    AutofixBarSnapshot::Detected { .. }
                ));
            }
            release(&mut app);
            assert_eq!(rx.try_recv().unwrap().text, "unrelated queued input");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn autofix_admission_timeout_bounds_event_and_keeps_diagnostics_retryable() {
        let _locale = crate::test_support::lock_locale();
        for kind in [
            AutofixTrigger::Automatic,
            AutofixTrigger::Typed,
            AutofixTrigger::Detected,
        ] {
            let (mut app, mut rx) = app();
            hold(&mut app);
            enter(&mut app, "unrelated queued input");
            let channel = Arc::new(AdmissionCaptureChannel {
                hang: true,
                ..AdmissionCaptureChannel::new(false)
            });
            app.shell_mgr = Arc::new(ShellManager::new().with_wt_channel(channel.clone()));
            let event = admission_event(&mut app, kind);
            // Multiple preparations share the event budget.
            app.handle_event(event);
            enter(&mut app, "/fix second");
            let tokens: Vec<_> = app
                .current_tab()
                .pending_autofix_captures
                .iter()
                .map(|entry| entry.submission.cancellation_token())
                .collect();
            let started = tokio::time::Instant::now();
            app.capture_pending_autofix_snapshots().await;
            assert_eq!(started.elapsed(), ADMISSION_CAPTURE_TIMEOUT);
            assert_eq!(channel.requests.load(Ordering::Relaxed), 1);
            assert_eq!(channel.completed.load(Ordering::Relaxed), 0);
            assert!(tokens.iter().all(|token| token.is_cancelled()));
            assert!(app.current_tab().pending_autofix_captures.is_empty());
            assert!(!app.current_tab().prompt_queue.paused);
            assert!(app.current_tab().messages.iter().any(|message| {
                matches!(message, ChatMessage::Notice { kind: NoticeKind::Warning, text }
                    if text == t!("queue.capture_failed", error = "deadline has elapsed").as_ref())
            }));
            if kind == AutofixTrigger::Detected {
                assert!(matches!(
                    app.current_tab().autofix.bar_snapshot,
                    AutofixBarSnapshot::Detected { .. }
                ));
                let channel = Arc::new(AdmissionCaptureChannel::new(false));
                app.shell_mgr = Arc::new(ShellManager::new().with_wt_channel(channel));
                let event = admission_event(&mut app, kind);
                app.handle_event_and_capture(event).await;
                assert!(app.current_tab().autofix.detected_request_id.is_some());
            }
            release(&mut app);
            assert_eq!(rx.try_recv().unwrap().text, "unrelated queued input");
            tokio::time::advance(std::time::Duration::from_secs(30)).await;
            assert_eq!(channel.completed.load(Ordering::Relaxed), 0);
            assert!(app.current_tab().pending_autofix_captures.is_empty());
        }
    }

    fn app() -> (App, mpsc::UnboundedReceiver<PromptSubmission>) {
        let mut app = super::super::tests::test_app();
        let (tx, rx) = mpsc::unbounded_channel();
        app.prompt_tx = tx;
        app.state = ConnectionState::Connected;
        app.tab_id = Some("queue-tab".into());
        app.tab_mut("queue-tab").session_id = Some("queue-session".into());
        app.session_to_tab
            .insert("queue-session".into(), "queue-tab".into());
        (app, rx)
    }

    fn enter(app: &mut App, text: &str) {
        let tab = app.current_tab_mut();
        tab.input = text.into();
        tab.cursor_pos = text.len();
        tab.refresh_command_popup();
        app.handle_event(AppEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
    }

    fn end(app: &mut App) {
        app.handle_event(AppEvent::AgentMessageEnd {
            session_id: "queue-session".into(),
        });
    }

    fn hold(app: &mut App) {
        app.current_tab_mut().config_pending_id = Some("mode".into());
    }

    fn release(app: &mut App) {
        app.current_tab_mut().config_pending_id = None;
        app.dispatch_prompt_queues();
    }

    fn queued_info_count(app: &App) -> usize {
        app.current_tab()
            .messages
            .iter()
            .filter(|message| {
                matches!(message, ChatMessage::Notice { kind: NoticeKind::Info, text }
                    if text == t!("queue.enqueued").as_ref())
            })
            .count()
    }

    fn has_cancelled_notice(app: &App, count: usize) -> bool {
        let tab = app.current_tab();
        tab.messages
            .iter()
            .chain(
                tab.completed_turns
                    .iter()
                    .filter(|turn| turn.expanded)
                    .flat_map(|turn| &turn.details),
            )
            .any(|message| {
                matches!(message, ChatMessage::Notice { kind: NoticeKind::Info, text }
                if text == t!("queue.cancelled", count = count).as_ref())
            })
    }

    fn pending_tokens(app: &App) -> Vec<tokio_util::sync::CancellationToken> {
        app.current_tab()
            .prompt_queue
            .entries
            .iter()
            .map(|entry| entry.submission.cancellation_token())
            .collect()
    }

    #[test]
    fn trusted_custom_and_legacy_defaults_are_not_filtered_by_builtin_queue_policy() {
        let _locale = crate::test_support::lock_locale();
        for agent_id in ["custom:queue-fixture", "unknown"] {
            let (mut app, mut rx) = app();
            app.current_agent_id = agent_id.into();
            app.host_agent_allowlist_present = true;
            app.allowed_agent_ids = vec!["copilot".into()];
            enter(&mut app, "first");
            assert_eq!(rx.try_recv().unwrap().agent_id(), agent_id);
            enter(&mut app, "second");
            assert!(rx.try_recv().is_err());
            end(&mut app);
            assert_eq!(rx.try_recv().unwrap().text, "second");
            assert!(app.current_tab().prompt_queue.entries.is_empty());
        }
    }

    #[test]
    fn builtin_queue_policy_still_blocks_a_disallowed_agent() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        app.current_agent_id = "claude".into();
        app.host_agent_allowlist_present = true;
        app.allowed_agent_ids = vec!["copilot".into()];
        enter(&mut app, "waiting");
        assert!(rx.try_recv().is_err());
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
        app.allowed_agent_ids.push("claude".into());
        app.dispatch_prompt_queues();
        assert_eq!(rx.try_recv().unwrap().text, "waiting");
    }

    #[test]
    fn waiting_messages_receive_one_info_notice_each_but_immediate_sends_do_not() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        enter(&mut app, "immediate");
        rx.try_recv().unwrap();
        assert_eq!(queued_info_count(&app), 0);
        enter(&mut app, "queued second");
        enter(&mut app, "queued third");
        assert_eq!(queued_info_count(&app), 2);
        app.handle_event(AppEvent::Tick);
        assert_eq!(queued_info_count(&app), 2);
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 2);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn connecting_and_configuration_gates_notify_when_input_is_accepted() {
        let _locale = crate::test_support::lock_locale();
        for connecting in [true, false] {
            let (mut app, mut rx) = app();
            if connecting {
                app.state = ConnectionState::Connecting("startup".into());
            } else {
                hold(&mut app);
            }
            enter(&mut app, "waiting");
            assert_eq!(queued_info_count(&app), 1);
            assert!(app.current_tab().input.is_empty());
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn autofix_preparation_never_counts_as_queued_before_capture_succeeds() {
        let _locale = crate::test_support::lock_locale();
        for gate in ["ready", "connecting", "busy", "configuration", "action"] {
            for kind in [RequestKind::ManualFix, RequestKind::AutomaticFix] {
                for typed in [false, true] {
                    if typed && kind == RequestKind::AutomaticFix {
                        continue;
                    }
                    let (mut app, mut rx) = app();
                    app.show_welcome_hint = false;
                    app.source_session_id = Some("source".into());
                    match gate {
                        "connecting" => app.state = ConnectionState::Connecting("startup".into()),
                        "busy" => {
                            enter(&mut app, "active");
                            rx.try_recv().unwrap();
                        }
                        "configuration" => hold(&mut app),
                        "action" => app.current_tab_mut().pending_queue_action = Some(42),
                        _ => {}
                    }
                    if typed {
                        enter(&mut app, "/fix investigate");
                    } else {
                        app.enqueue_autofix(
                            "queue-tab",
                            "source",
                            "failure",
                            kind == RequestKind::ManualFix,
                        );
                    }
                    let blocked = gate != "ready";
                    assert_eq!(app.pending_input_previews().count(), 0);
                    assert_eq!(queued_info_count(&app), 0);
                    assert!(app.current_tab().prompt_queue.entries.is_empty());
                    assert!(app.current_tab().pending_autofix_captures[0]
                        .submission
                        .autofix_snapshot
                        .is_none());
                    assert!(rx.try_recv().is_err());
                    super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
                    assert_eq!(app.pending_input_previews().count(), usize::from(blocked));
                    assert_eq!(queued_info_count(&app), usize::from(typed && blocked));
                    assert_eq!(rx.try_recv().is_ok(), !blocked);
                }
            }
        }
    }

    #[test]
    fn preparation_preserves_followers_and_tracks_dispatch_barriers() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        app.show_welcome_hint = false;
        app.source_session_id = Some("source".into());
        enter(&mut app, "/fix investigate");
        assert_eq!(queued_info_count(&app), 0);
        enter(&mut app, "follow up");
        assert_eq!(
            app.pending_input_previews().collect::<Vec<_>>(),
            ["1. follow up"]
        );
        assert_eq!(queued_info_count(&app), 1);
        hold(&mut app);
        assert_eq!(app.pending_input_previews().count(), 1);
        release(&mut app);
        assert_eq!(
            app.pending_input_previews().collect::<Vec<_>>(),
            ["1. follow up"]
        );
        assert!(rx.try_recv().is_err());
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        assert_eq!(rx.try_recv().unwrap().text, "investigate");
        assert_eq!(
            app.pending_input_previews().collect::<Vec<_>>(),
            ["1. follow up"]
        );
        end(&mut app);
        assert_eq!(rx.try_recv().unwrap().text, "follow up");
        assert_eq!(app.pending_input_previews().count(), 0);
    }

    #[test]
    fn user_input_connection_admission_preserves_or_moves_attachments() {
        let _locale = crate::test_support::lock_locale();
        for state in [
            ConnectionState::Disconnected,
            ConnectionState::Failed("startup failed".into()),
            ConnectionState::Connecting("startup".into()),
        ] {
            for (text, kind) in [
                ("explain ", RequestKind::Prompt),
                ("/fix investigate ", RequestKind::ManualFix),
                ("/review changes ", RequestKind::AgentCommand),
            ] {
                let (mut app, mut rx) = app();
                app.state = state.clone();
                app.session_commands.insert(
                    "queue-session".into(),
                    vec![crate::app_contracts::AcpSessionCommand {
                        name: "review".into(),
                        description: "Review changes".into(),
                        input_hint: Some("focus".into()),
                        completion_behavior:
                            crate::app_contracts::CompletionBehavior::OptionalFreeText,
                    }],
                );
                let tab = app.current_tab_mut();
                tab.input = text.into();
                tab.cursor_pos = tab.input.len();
                let image = crate::clipboard_image::PastedImage {
                    data_base64: "aW1hZ2U=".into(),
                    mime_type: "image/png".into(),
                    label: "draft.png".into(),
                };
                let payload = image.data_base64.as_ptr();
                tab.attachments
                    .insert_image(&mut tab.input, &mut tab.cursor_pos, image);
                let draft = tab.input.clone();
                let cursor = tab.cursor_pos;
                let ranges = tab.attachments.token_ranges().collect::<Vec<_>>();
                tab.refresh_command_popup();
                app.handle_event(AppEvent::Key(KeyEvent::new(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                )));
                let tab = app.current_tab();
                assert!(rx.try_recv().is_err());
                assert!(tab.turn.is_idle());
                if matches!(state, ConnectionState::Connecting(_)) {
                    assert!(tab.input.is_empty());
                    assert!(tab.attachments.is_empty());
                    let entries = if kind == RequestKind::ManualFix {
                        assert!(tab.prompt_queue.entries.is_empty());
                        &tab.pending_autofix_captures
                    } else {
                        &tab.prompt_queue.entries
                    };
                    assert_eq!(entries.len(), 1);
                    let entry = &entries[0];
                    assert_eq!(entry.kind, kind);
                    assert_eq!(entry.submission.images[0].data_base64.as_ptr(), payload);
                    assert!(entry.submission.autofix_snapshot.is_none());
                    if kind == RequestKind::ManualFix {
                        let id = entry.submission.id;
                        app.autofix_snapshot_ready(
                            id,
                            Ok(crate::protocol::acp::client::AutofixSnapshot::for_test(
                                "source",
                            )),
                        );
                    }
                    app.state = ConnectionState::Connected;
                    app.dispatch_prompt_queues();
                    assert_eq!(
                        rx.try_recv().unwrap().images[0].data_base64.as_ptr(),
                        payload
                    );
                } else {
                    assert_eq!(tab.input, draft);
                    assert_eq!(tab.cursor_pos, cursor);
                    assert_eq!(tab.attachments.token_ranges().collect::<Vec<_>>(), ranges);
                    assert_eq!(
                        tab.attachments
                            .images()
                            .next()
                            .unwrap()
                            .data_base64
                            .as_ptr(),
                        payload
                    );
                    assert!(tab.prompt_queue.entries.is_empty());
                    assert!(matches!(tab.messages.last(), Some(ChatMessage::Error(text))
                        if text == t!("connection.lost").as_ref()));
                }
            }
        }
    }

    #[test]
    fn unavailable_agent_command_popup_preserves_draft_and_local_commands() {
        let _locale = crate::test_support::lock_locale();
        for state in [
            ConnectionState::Disconnected,
            ConnectionState::Failed("startup failed".into()),
        ] {
            for input in ["/sta", "/status"] {
                let (mut app, mut rx) = app();
                app.state = state.clone();
                app.session_commands.insert(
                    "queue-session".into(),
                    vec![crate::app_contracts::AcpSessionCommand {
                        name: "status".into(),
                        description: "Session status".into(),
                        input_hint: None,
                        completion_behavior:
                            crate::app_contracts::CompletionBehavior::ExecuteImmediately,
                    }],
                );
                app.current_tab_mut().replace_input(input.into());
                app.current_tab_mut().refresh_command_popup();
                assert!(app.command_popup_visible());
                enter(&mut app, input);
                assert_eq!(app.current_tab().input, input);
                assert!(app.current_tab().prompt_queue.entries.is_empty());
                assert!(rx.try_recv().is_err());
                assert!(matches!(app.current_tab().messages.last(),
                    Some(ChatMessage::Error(text)) if text == t!("connection.lost").as_ref()));
                enter(&mut app, "/help");
                assert!(app.help_overlay_visible);
            }
        }
    }

    #[test]
    fn unavailable_autofix_rejects_requests_without_blocking_restart_or_retry() {
        let _locale = crate::test_support::lock_locale();
        for state in [
            ConnectionState::Disconnected,
            ConnectionState::Failed("startup failed".into()),
        ] {
            for automatic in [false, true] {
                let (mut app, mut rx) = app();
                app.show_welcome_hint = false;
                app.autofix_enabled = automatic;
                let notification = WtNotification {
                    severity: WtEventSeverity::Actionable,
                    pane_id: "failed-source".into(),
                    tab_id: Some("queue-tab".into()),
                    summary: "Command failed (exit 1)".into(),
                    acknowledged: false,
                    age_ticks: 0,
                };
                if !automatic {
                    app.maybe_trigger_autofix(&notification);
                }
                app.state = state.clone();
                let (restart_tx, mut restart_rx) = mpsc::unbounded_channel();
                app.restart_tx = restart_tx;
                if automatic {
                    app.maybe_trigger_autofix(&notification);
                } else {
                    app.handle_autofix_execute_from_detected("failed-source", Some("queue-tab"));
                }
                let tab = app.current_tab();
                assert!(tab.prompt_queue.entries.is_empty());
                assert!(tab.prompt_queue.echoes.is_empty());
                assert!(tab.autofix.detected_request_id.is_none());
                assert!(tab.turn.is_idle());
                assert!(matches!(tab.messages.last(), Some(ChatMessage::Error(text))
                    if text == t!("connection.lost").as_ref()));
                assert!(rx.try_recv().is_err());

                enter(&mut app, "/restart");
                assert!(matches!(
                    restart_rx.try_recv(),
                    Ok(AgentLifecycleRequest::RestartMaster)
                ));
                assert!(matches!(app.state, ConnectionState::Connecting(_)));
                if automatic {
                    app.maybe_trigger_autofix(&notification);
                } else {
                    app.handle_autofix_execute_from_detected("failed-source", Some("queue-tab"));
                }
                assert!(app.current_tab().prompt_queue.entries.is_empty());
                assert_eq!(app.current_tab().pending_autofix_captures.len(), 1);
                super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
                assert!(rx.try_recv().is_err());
                app.state = ConnectionState::Connected;
                app.dispatch_prompt_queues();
                assert_eq!(rx.try_recv().unwrap().text, notification.summary);
                assert!(rx.try_recv().is_err());
            }
        }
    }

    #[test]
    fn unavailable_autofix_reports_connection_error_only_to_owning_tab() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        app.state = ConnectionState::Failed("startup failed".into());
        app.autofix_enabled = true;
        app.current_tab_mut().replace_input("keep my draft".into());
        let messages_before = app.current_tab().messages.len();
        app.maybe_trigger_autofix(&WtNotification {
            severity: WtEventSeverity::Actionable,
            pane_id: "background-source".into(),
            tab_id: Some("background-tab".into()),
            summary: "Command failed (exit 1)".into(),
            acknowledged: false,
            age_ticks: 0,
        });
        let target = &app.tab_sessions["background-tab"];
        assert!(target.prompt_queue.entries.is_empty());
        assert!(
            matches!(target.messages.last(), Some(ChatMessage::Error(text))
            if text == t!("connection.lost").as_ref())
        );
        assert_eq!(app.current_tab().messages.len(), messages_before);
        assert_eq!(app.current_tab().input, "keep my draft");
        assert!(!app.queue_blocks_session_change());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn typed_fix_history_replays_command_with_fresh_capture_without_image_tokens() {
        let _locale = crate::test_support::lock_locale();
        for input in [
            "/fix ",
            "/fix explain why this failed",
            "/fix first\nsecond ",
        ] {
            for with_image in [false, true] {
                for completed in [false, true] {
                    let (mut app, mut rx) = app();
                    app.show_welcome_hint = false;
                    app.source_session_id = Some("original-source".into());
                    let tab = app.current_tab_mut();
                    tab.replace_input(input.into());
                    if with_image {
                        tab.attachments.insert_image(
                            &mut tab.input,
                            &mut tab.cursor_pos,
                            crate::clipboard_image::PastedImage {
                                data_base64: "aW1hZ2U=".into(),
                                mime_type: "image/png".into(),
                                label: "failure.png".into(),
                            },
                        );
                    }
                    app.handle_event(AppEvent::Key(KeyEvent::new(
                        KeyCode::Enter,
                        KeyModifiers::NONE,
                    )));
                    assert_eq!(
                        app.current_tab().pending_autofix_captures[0].kind,
                        RequestKind::ManualFix
                    );
                    if completed {
                        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
                        assert_eq!(rx.try_recv().unwrap().images.len(), usize::from(with_image));
                        end(&mut app);
                    } else {
                        enter(&mut app, "/stop");
                        assert!(app.current_tab().prompt_queue.entries.is_empty());
                        assert!(app.current_tab().pending_autofix_captures.is_empty());
                        assert!(!app.pending_queue_paused());
                    }
                    app.source_session_id = Some("retry-source".into());
                    app.handle_event(AppEvent::Key(KeyEvent::new(
                        KeyCode::Up,
                        KeyModifiers::NONE,
                    )));
                    assert_eq!(app.current_tab().input, input);
                    assert!(app.current_tab().attachments.is_empty());
                    app.handle_event(AppEvent::Key(KeyEvent::new(
                        KeyCode::Enter,
                        KeyModifiers::NONE,
                    )));
                    let entry = &app.current_tab().pending_autofix_captures[0];
                    assert_eq!(entry.kind, RequestKind::ManualFix);
                    assert!(entry.submission.autofix_snapshot.is_none());
                    assert!(rx.try_recv().is_err());
                    super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
                    let replay = rx.try_recv().unwrap();
                    assert_eq!(replay.text, commands::parse(input).unwrap().rest);
                    assert_eq!(
                        replay.autofix_text_kind,
                        Some(crate::protocol::acp::client::AutofixTextKind::UserRequest)
                    );
                    assert_eq!(
                        replay.autofix_snapshot.unwrap().source_pane_id(),
                        "retry-source"
                    );
                    assert!(replay.images.is_empty());
                }
            }
        }
    }

    #[test]
    fn queued_submission_resets_draft_undo_without_retaining_image_copies() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        hold(&mut app);
        let tab = app.current_tab_mut();
        tab.insert_input_str("inspect ");
        tab.insert_image_attachment(crate::clipboard_image::PastedImage {
            data_base64: "aW1hZ2U=".into(),
            mime_type: "image/png".into(),
            label: "sample.png".into(),
        });
        let payload = tab
            .attachments
            .images()
            .next()
            .unwrap()
            .data_base64
            .as_ptr();
        app.enqueue_input(None);
        let tab = app.current_tab_mut();
        tab.undo_input();
        tab.redo_input();
        assert!(tab.input.is_empty());
        assert!(tab.attachments.is_empty());
        assert_eq!(tab.prompt_queue.entries.len(), 1);
        assert_eq!(
            tab.prompt_queue.entries[0].submission.images[0]
                .data_base64
                .as_ptr(),
            payload
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn queue_recall_starts_fresh_draft_undo_history() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, _) = app();
        hold(&mut app);
        enter(&mut app, "queued request");
        let tab = app.current_tab_mut();
        tab.insert_input_str("discarded draft");
        tab.clear_input();
        app.recall_last_pending_input();
        let tab = app.current_tab_mut();
        tab.undo_input();
        assert_eq!(tab.input, "queued request");
        tab.insert_input_char('!');
        tab.undo_input();
        assert_eq!(tab.input, "queued request");
        assert!(tab.prompt_queue.entries.is_empty());
    }

    #[test]
    fn fifo_keeps_active_stream_contiguous_and_drains_only_at_terminal_boundary() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        enter(&mut app, "first");
        let first = rx.try_recv().unwrap();
        app.handle_event(AppEvent::AgentMessageChunk {
            session_id: "queue-session".into(),
            text: "active answer".into(),
        });
        enter(&mut app, "second");
        enter(&mut app, "third");
        assert_eq!(app.current_tab().turn.prompt_id(), Some(first.id));
        assert!(rx.try_recv().is_err());
        app.handle_event(AppEvent::Tick);
        app.handle_event(AppEvent::AgentMessageChunk {
            session_id: "queue-session".into(),
            text: " continues".into(),
        });
        assert_eq!(
            app.current_tab().active_agent_text(),
            "active answer continues"
        );
        assert_eq!(queued_info_count(&app), 2);
        assert!(rx.try_recv().is_err());
        end(&mut app);
        assert_eq!(rx.try_recv().unwrap().text, "second");
        assert_eq!(app.current_tab().completed_turns.len(), 1);
        end(&mut app);
        assert_eq!(rx.try_recv().unwrap().text, "third");
    }

    #[test]
    fn startup_queue_waits_for_connected_and_configuration() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        app.state = ConnectionState::Connecting("startup".into());
        enter(&mut app, "before connected");
        assert!(app.current_tab().turn.is_idle());
        app.state = ConnectionState::Connected;
        hold(&mut app);
        app.handle_event(AppEvent::Tick);
        assert!(rx.try_recv().is_err());
        release(&mut app);
        assert_eq!(rx.try_recv().unwrap().text, "before connected");
    }

    #[test]
    fn pending_previews_include_automatic_requests_without_mutating_chat_or_queue() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        hold(&mut app);
        for n in 1..=5 {
            enter(&mut app, &format!("request {n}"));
        }
        app.enqueue_autofix(
            "queue-tab",
            "source",
            "error\n\u{1b}[31m\u{202e} context",
            false,
        );
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        let ids: Vec<_> = app
            .current_tab()
            .prompt_queue
            .entries
            .iter()
            .map(|entry| entry.submission.id)
            .collect();
        let tokens = pending_tokens(&app);
        app.current_tab_mut().input = "preserved draft".into();
        let messages = app.current_tab().messages.clone();
        let text = app.pending_input_previews().collect::<Vec<_>>().join("\n");
        assert!(text.contains("5. request 5"));
        assert!(text.contains(t!("queue.auto").as_ref()));
        assert!(!text.contains('\u{1b}') && !text.contains('\u{202e}'));
        assert_eq!(text.lines().count(), 6);
        assert_eq!(app.current_tab().messages, messages);
        assert_eq!(app.current_tab().input, "preserved draft");
        assert_eq!(
            ids,
            app.current_tab()
                .prompt_queue
                .entries
                .iter()
                .map(|entry| entry.submission.id)
                .collect::<Vec<_>>()
        );
        assert!(tokens.iter().all(|token| !token.is_cancelled()));
        assert!(rx.try_recv().is_err());
        assert_eq!(
            app.current_tab().prompt_queue.entries[0].preview(0),
            "1. request 1"
        );
        let item = &mut app.current_tab_mut().prompt_queue.entries[0];
        item.display_text = "x".repeat(1000);
        assert_eq!(item.preview(0).chars().count(), 123);
    }

    #[test]
    fn empty_queue_has_no_previews_and_empty_discard_is_silent() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        assert_eq!(app.pending_input_previews().count(), 0);
        let messages = app.current_tab().messages.clone();
        app.current_tab_mut().cancel_pending_prompts();
        assert_eq!(app.current_tab().messages, messages);
        enter(&mut app, "fresh input");
        assert_eq!(rx.try_recv().unwrap().text, "fresh input");
    }

    #[test]
    fn discard_cancels_only_pending_tokens_and_preserves_active_turn_and_draft() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        enter(&mut app, "active");
        let active = rx.try_recv().unwrap();
        enter(&mut app, "pending manual");
        app.enqueue_autofix("queue-tab", "source", "pending error", false);
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        let tokens = pending_tokens(&app);
        let tab = app.current_tab_mut();
        tab.input = "draft ".into();
        tab.cursor_pos = tab.input.len();
        let image = crate::clipboard_image::PastedImage {
            data_base64: "aW1hZ2U=".into(),
            mime_type: "image/png".into(),
            label: "draft.png".into(),
        };
        tab.attachments
            .insert_image(&mut tab.input, &mut tab.cursor_pos, image.clone());
        let draft = tab.input.clone();
        tab.pending_queue_action = Some(active.id);
        tab.cancel_pending_prompts();
        assert!(tokens.iter().all(|token| token.is_cancelled()));
        assert!(!active.cancellation_token().is_cancelled());
        assert_eq!(app.current_tab().turn.prompt_id(), Some(active.id));
        assert_eq!(app.current_tab().pending_queue_action, Some(active.id));
        assert_eq!(app.current_tab().input, draft);
        assert_eq!(app.current_tab().attachments.images().next(), Some(&image));
        assert!(app.current_tab().prompt_queue.entries.is_empty());
        assert!(app.current_tab().prompt_queue.echoes.is_empty());
        assert!(has_cancelled_notice(&app, 2));
        let messages = app.current_tab().messages.clone();
        app.current_tab_mut().cancel_pending_prompts();
        assert_eq!(app.current_tab().messages, messages);
    }

    #[test]
    fn stop_retains_pending_requests_and_requires_explicit_resume() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        enter(&mut app, "active");
        rx.try_recv().unwrap();
        enter(&mut app, "retain me");
        let token = app.current_tab().prompt_queue.entries[0]
            .submission
            .cancellation_token();
        enter(&mut app, "/stop");
        assert!(!token.is_cancelled());
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
        assert!(app.pending_queue_paused());
        assert!(!app.pending_queue_can_resume());
        app.resume_pending_inputs();
        assert!(rx.try_recv().is_err());
        end(&mut app);
        assert!(rx.try_recv().is_err());
        enter(&mut app, "new explicit request");
        assert!(rx.try_recv().is_err());
        assert!(app.current_tab().messages.iter().any(|message| {
            matches!(message, ChatMessage::Notice { text, .. } if text == t!("queue.stopped").as_ref())
        }));
        app.resume_pending_inputs();
        assert_eq!(rx.try_recv().unwrap().text, "retain me");
        end(&mut app);
        assert_eq!(rx.try_recv().unwrap().text, "new explicit request");
    }

    #[test]
    fn empty_stop_does_not_block_future_input() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        enter(&mut app, "/stop");
        assert!(!has_cancelled_notice(&app, 0));
        enter(&mut app, "next");
        assert_eq!(rx.try_recv().unwrap().text, "next");
    }

    #[test]
    fn ctrl_c_pauses_waiting_input_without_arming_pane_close() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        hold(&mut app);
        enter(&mut app, "waiting for configuration");
        let token = app.current_tab().prompt_queue.entries[0]
            .submission
            .cancellation_token();
        app.handle_event(AppEvent::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )));
        assert!(!token.is_cancelled());
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
        assert!(app.pending_queue_paused());
        assert!(app.close_pane_armed_at.is_none());
        assert!(!app.should_quit);
        release(&mut app);
        assert!(rx.try_recv().is_err());
        enter(&mut app, "new request");
        assert!(rx.try_recv().is_err());
        app.resume_pending_inputs();
        assert_eq!(rx.try_recv().unwrap().text, "waiting for configuration");
        end(&mut app);
        assert_eq!(rx.try_recv().unwrap().text, "new request");
    }

    #[test]
    fn automatic_requests_coalesce_behind_manual_without_changing_active_generation() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        hold(&mut app);
        app.enqueue_autofix("queue-tab", "a", "old error", false);
        let old_id = app.current_tab().pending_autofix_captures[0].submission.id;
        let old_token = app.current_tab().pending_autofix_captures[0]
            .submission
            .cancellation_token();
        app.enqueue_autofix("queue-tab", "b", "other error", false);
        app.enqueue_autofix("queue-tab", "a", "new error", false);
        assert_eq!(queued_info_count(&app), 0);
        assert_eq!(
            app.pending_input_previews().collect::<Vec<_>>(),
            Vec::<String>::new()
        );
        assert!(old_token.is_cancelled());
        assert!(app.current_tab().prompt_queue.entries.is_empty());
        assert_eq!(app.current_tab().pending_autofix_captures.len(), 2);
        assert_eq!(app.current_tab().autofix.generation, 0);
        assert_eq!(
            app.current_tab().pending_autofix_captures[1]
                .submission
                .text,
            "new error"
        );
        app.autofix_snapshot_ready(old_id, Err("stale failure".into()));
        assert!(app.current_tab().prompt_queue.entries.is_empty());
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        enter(&mut app, "human first");
        release(&mut app);
        assert_eq!(rx.try_recv().unwrap().text, "human first");
        app.invalidate_pending_autofix("queue-tab", "a");
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
        assert!(app.current_tab().turn.is_in_flight());
    }

    #[test]
    fn forced_fix_supersedes_only_pending_automatic_work() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, _) = app();
        hold(&mut app);
        enter(&mut app, "manual request");
        app.enqueue_autofix("queue-tab", "source", "automatic failure", false);
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        let automatic = app.current_tab().prompt_queue.entries[1]
            .submission
            .cancellation_token();
        app.enqueue_autofix("queue-tab", "source", "explicit failure", true);
        assert!(!automatic.is_cancelled());
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        assert!(automatic.is_cancelled());
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 2);
        let tokens = pending_tokens(&app);
        app.enqueue_autofix("queue-tab", "source", "another explicit request", true);
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 3);
        assert!(tokens.iter().all(|token| !token.is_cancelled()));
        assert!(!has_cancelled_notice(&app, 2));
    }

    #[test]
    fn queued_error_fix_retains_detection_identity_from_admission() {
        let _locale = crate::test_support::lock_locale();
        for forced in [false, true] {
            let (mut app, mut rx) = app();
            hold(&mut app);
            let detection_id = uuid::Uuid::new_v4();
            app.current_tab_mut().autofix.detected_offer = Some(("source".into(), detection_id));
            app.enqueue_autofix("queue-tab", "source", "original failure", forced);
            super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
            app.current_tab_mut().autofix.detected_offer =
                Some(("source".into(), uuid::Uuid::new_v4()));
            release(&mut app);

            assert_eq!(rx.try_recv().unwrap().text, "original failure");
            let offer = app.current_tab().autofix.offer.as_ref().unwrap();
            assert_eq!(offer.id, detection_id);
            assert_eq!(offer.source, "Detection");
        }
    }

    #[test]
    fn detected_fix_becomes_pending_on_admission_without_rearming_active_turn() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        enter(&mut app, "active user request");
        let active_id = rx.try_recv().unwrap().id;
        let generation = app.current_tab().autofix.generation;
        let event = admission_event(&mut app, AutofixTrigger::Detected);
        app.handle_event(event);

        assert!(matches!(
            &app.current_tab().autofix.bar_snapshot,
            AutofixBarSnapshot::Detected { pane_id, summary, .. }
                if pane_id == "source" && summary == "explicit failure"
        ));
        assert_eq!(app.current_tab().turn.prompt_id(), Some(active_id));
        assert_eq!(app.current_tab().autofix.generation, generation);
        assert!(app.current_tab().autofix.pane_id.is_none());
        assert!(app.current_tab().autofix.armed_at.is_none());
        assert!(rx.try_recv().is_err());
        assert!(app.current_tab().prompt_queue.entries.is_empty());
        assert!(app.current_tab().autofix.detected_request_id.is_none());
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
        assert!(app.current_tab().autofix.detected_request_id.is_some());
        assert!(matches!(
            app.current_tab().autofix.bar_snapshot,
            AutofixBarSnapshot::Pending { .. }
        ));
        app.handle_event(AppEvent::WtEvent {
            method: "autofix_execute_from_detected".into(),
            pane_id: "source".into(),
            tab_id: Some("queue-tab".into()),
            params: serde_json::json!({}),
        });
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
        end(&mut app);
        assert_eq!(rx.try_recv().unwrap().text, "explicit failure");
        assert_eq!(app.current_tab().autofix.pane_id.as_deref(), Some("source"));
        assert!(app.current_tab().autofix.armed_at.is_some());
    }

    #[test]
    fn rejected_detected_fix_keeps_detected_bar() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        hold(&mut app);
        for _ in 0..MAX_REQUESTS {
            enter(&mut app, "queued user input");
        }
        let event = admission_event(&mut app, AutofixTrigger::Detected);
        app.handle_event(event);
        assert!(matches!(
            app.current_tab().autofix.bar_snapshot,
            AutofixBarSnapshot::Detected { .. }
        ));
        assert!(app.current_tab().autofix.detected_request_id.is_none());
        assert_eq!(app.current_tab().prompt_queue.entries.len(), MAX_REQUESTS);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn queued_manual_fix_preserves_images_and_user_intent() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        hold(&mut app);
        app.source_session_id = Some("original-source".into());
        app.source_cwd = Some(r"C:\original".into());
        let image = crate::clipboard_image::PastedImage {
            data_base64: "aW1hZ2U=".into(),
            mime_type: "image/png".into(),
            label: "sample.png".into(),
        };
        let tab = app.current_tab_mut();
        tab.input = "/fix investigate ".into();
        tab.cursor_pos = tab.input.len();
        tab.attachments
            .insert_image(&mut tab.input, &mut tab.cursor_pos, image.clone());
        app.enqueue_input(Some("investigate".into()));
        assert!(rx.try_recv().is_err());
        let entry = &app.current_tab().pending_autofix_captures[0];
        assert!(entry.submission.autofix_snapshot.is_none());
        let request_id = entry.submission.id;
        let snapshot = crate::protocol::acp::client::AutofixSnapshot::for_test("original-source");
        let frozen = format!("{snapshot:?}");
        app.autofix_snapshot_ready(request_id, Ok(snapshot));
        app.source_session_id = Some("different-focused-pane".into());
        app.source_cwd = Some(r"C:\later".into());
        release(&mut app);
        let request = rx.try_recv().unwrap();
        assert_eq!(format!("{:?}", request.autofix_snapshot.unwrap()), frozen);
        let context = request.pane_context.unwrap();
        assert_eq!(context.source_pane_id.as_deref(), Some("original-source"));
        assert_eq!(context.cwd.as_deref(), Some(r"C:\original"));
        assert_eq!(
            request.autofix_text_kind,
            Some(crate::protocol::acp::client::AutofixTextKind::UserRequest)
        );
        assert_eq!(request.images, vec![image]);
        assert_eq!(request.text.trim(), "investigate");
        assert!(!request.text.contains("[image:"));
    }

    #[test]
    fn typed_fixes_capture_before_dispatch_and_preserve_fifo_without_text_deduplication() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        app.source_session_id = Some("source".into());
        enter(&mut app, "/fix investigate");
        enter(&mut app, "/fix investigate");
        let ids: Vec<_> = app
            .current_tab()
            .pending_autofix_captures
            .iter()
            .map(|entry| entry.submission.id)
            .collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        assert!(app.current_tab().turn.is_idle());
        assert!(rx.try_recv().is_err());
        app.handle_event(AppEvent::AutofixSnapshotReady {
            request_id: ids[1],
            result: Ok(crate::protocol::acp::client::AutofixSnapshot::for_test(
                "source",
            )),
        });
        assert!(
            rx.try_recv().is_err(),
            "a later capture cannot overtake the head"
        );
        app.handle_event(AppEvent::AutofixSnapshotReady {
            request_id: ids[0],
            result: Ok(crate::protocol::acp::client::AutofixSnapshot::for_test(
                "source",
            )),
        });
        assert_eq!(rx.try_recv().unwrap().id, ids[0]);
        end(&mut app);
        assert_eq!(rx.try_recv().unwrap().id, ids[1]);
    }

    #[test]
    fn typed_fix_reserves_snapshot_budget_and_preserves_rejected_draft_and_images() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        hold(&mut app);
        enter(&mut app, "existing");
        let existing = &mut app.current_tab_mut().prompt_queue.entries[0];
        let padding = MAX_PAYLOAD_BYTES - SNAPSHOT_RESERVATION / 2 - existing.bytes();
        existing.display_text.push_str(&"x".repeat(padding));
        app.source_session_id = Some("source".into());
        let image = crate::clipboard_image::PastedImage {
            data_base64: "aW1hZ2U=".into(),
            mime_type: "image/png".into(),
            label: "sample.png".into(),
        };
        let tab = app.current_tab_mut();
        tab.input = "/fix investigate ".into();
        tab.cursor_pos = tab.input.len();
        tab.attachments
            .insert_image(&mut tab.input, &mut tab.cursor_pos, image.clone());
        let draft = tab.input.clone();
        let cursor = tab.cursor_pos;
        app.enqueue_input(Some("investigate".into()));
        assert_eq!(app.current_tab().input, draft);
        assert_eq!(app.current_tab().cursor_pos, cursor);
        assert_eq!(app.current_tab().attachments.images().next(), Some(&image));
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn forced_promotion_admission_excludes_replaced_automatic_at_item_and_byte_limits() {
        let _locale = crate::test_support::lock_locale();
        for byte_limit in [false, true] {
            let (mut app, mut rx) = app();
            hold(&mut app);
            let manual_count = if byte_limit { 1 } else { MAX_REQUESTS - 1 };
            for n in 0..manual_count {
                enter(&mut app, &format!("manual {n}"));
            }
            app.enqueue_autofix("queue-tab", "source", "failure", false);
            super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
            let automatic = &app.current_tab().prompt_queue.entries[manual_count];
            let stale_id = automatic.submission.id;
            let cancelled = automatic.submission.cancellation_token();
            if byte_limit {
                let bytes: usize = app
                    .current_tab()
                    .prompt_queue
                    .entries
                    .iter()
                    .map(QueuedRequest::bytes)
                    .sum();
                app.current_tab_mut().prompt_queue.entries[0]
                    .display_text
                    .push_str(&"x".repeat(MAX_PAYLOAD_BYTES - bytes - SNAPSHOT_RESERVATION));
            }
            app.handle_autofix_execute_from_detected("source", Some("queue-tab"));
            assert!(!cancelled.is_cancelled());
            super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
            assert!(cancelled.is_cancelled());
            assert_eq!(
                app.current_tab().prompt_queue.entries.len(),
                manual_count + 1
            );
            let promoted = &app.current_tab().prompt_queue.entries[manual_count];
            assert_eq!(promoted.kind, RequestKind::ManualFix);
            assert_ne!(promoted.submission.id, stale_id);
            let promoted_id = promoted.submission.id;
            app.handle_autofix_execute_from_detected("source", Some("queue-tab"));
            assert_eq!(
                app.current_tab().prompt_queue.entries.len(),
                manual_count + 1
            );
            app.autofix_snapshot_ready(stale_id, Err("obsolete capture".into()));
            assert_eq!(
                app.current_tab().prompt_queue.entries[manual_count]
                    .submission
                    .id,
                promoted_id
            );
            assert!(!app.current_tab().prompt_queue.entries[manual_count]
                .submission
                .cancellation_token()
                .is_cancelled());
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn rejected_promotion_preserves_automatic_and_remains_retryable() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, _) = app();
        hold(&mut app);
        enter(&mut app, "manual");
        app.enqueue_autofix("queue-tab", "source", "failure", false);
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        let automatic = &app.current_tab().prompt_queue.entries[1];
        let automatic_id = automatic.submission.id;
        let token = automatic.submission.cancellation_token();
        let bytes: usize = app
            .current_tab()
            .prompt_queue
            .entries
            .iter()
            .map(QueuedRequest::bytes)
            .sum();
        app.current_tab_mut().prompt_queue.entries[0]
            .display_text
            .push_str(&"x".repeat(MAX_PAYLOAD_BYTES - bytes));
        app.emit_autofix_state_detected("queue-tab", "source", "a larger failure diagnostic");
        app.handle_autofix_execute_from_detected("source", Some("queue-tab"));
        assert_eq!(
            app.current_tab().prompt_queue.entries[1].submission.id,
            automatic_id
        );
        assert!(!token.is_cancelled());
        assert!(app.current_tab().autofix.detected_request_id.is_none());
        app.current_tab_mut().prompt_queue.entries[0].display_text = "manual".into();
        app.handle_autofix_execute_from_detected("source", Some("queue-tab"));
        assert!(!token.is_cancelled());
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        assert!(token.is_cancelled());
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 2);
        assert_eq!(
            app.current_tab().prompt_queue.entries[1].kind,
            RequestKind::ManualFix
        );
    }

    #[test]
    fn typed_fix_never_promotes_automatic_work_to_bypass_the_item_limit() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, _) = app();
        hold(&mut app);
        for _ in 0..MAX_REQUESTS - 1 {
            enter(&mut app, "manual");
        }
        app.source_session_id = Some("source".into());
        app.enqueue_autofix("queue-tab", "source", "failure", false);
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        let token = app.current_tab().prompt_queue.entries[MAX_REQUESTS - 1]
            .submission
            .cancellation_token();
        enter(&mut app, "/fix investigate");
        assert_eq!(app.current_tab().input, "/fix investigate");
        assert_eq!(app.current_tab().prompt_queue.entries.len(), MAX_REQUESTS);
        assert_eq!(
            app.current_tab().prompt_queue.entries[MAX_REQUESTS - 1].kind,
            RequestKind::AutomaticFix
        );
        assert!(!token.is_cancelled());
    }

    #[test]
    fn typed_fix_late_capture_cannot_restore_cancelled_invalidated_or_reset_requests() {
        let _locale = crate::test_support::lock_locale();
        for invalidation in ["cancel", "source", "reset", "failure"] {
            let (mut app, mut rx) = app();
            app.source_session_id = Some("source".into());
            enter(&mut app, "/fix investigate");
            let entry = &app.current_tab().pending_autofix_captures[0];
            let id = entry.submission.id;
            let token = entry.submission.cancellation_token();
            match invalidation {
                "cancel" => app.current_tab_mut().cancel_pending_prompts(),
                "source" => app.invalidate_pending_autofix("queue-tab", "source"),
                "reset" => app.invalidate_prompt_queue_sessions(),
                _ => app.autofix_snapshot_ready(id, Err("capture failed".into())),
            }
            assert!(token.is_cancelled());
            for result in [
                Ok(crate::protocol::acp::client::AutofixSnapshot::for_test(
                    "source",
                )),
                Err("late failure".into()),
            ] {
                app.handle_event(AppEvent::AutofixSnapshotReady {
                    request_id: id,
                    result,
                });
            }
            assert!(app.current_tab().prompt_queue.entries.is_empty());
            assert!(app.current_tab().pending_autofix_captures.is_empty());
            assert!(!app.pending_queue_paused());
            assert!(app.current_tab().turn.is_idle());
            assert!(rx.try_recv().is_err());
            app.discard_pending_inputs();
            enter(&mut app, "fresh");
            assert_eq!(rx.try_recv().unwrap().text, "fresh");
        }
    }

    #[test]
    fn typed_fix_capture_survives_tab_rename_without_rebinding_source() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        app.owner_tab_id = Some("queue-tab".into());
        app.source_session_id = Some("original-source".into());
        enter(&mut app, "/fix investigate");
        let id = app.current_tab().pending_autofix_captures[0].submission.id;
        app.rename_tab_session("queue-tab", "renamed", Some("new-window"));
        app.source_session_id = Some("other-source".into());
        app.handle_event(AppEvent::AutofixSnapshotReady {
            request_id: id,
            result: Ok(crate::protocol::acp::client::AutofixSnapshot::for_test(
                "original-source",
            )),
        });
        let request = rx.try_recv().unwrap();
        assert_eq!(request.id, id);
        assert!(request.autofix_snapshot.is_some());
        let context = request.pane_context.unwrap();
        assert_eq!(context.tab_id.as_deref(), Some("renamed"));
        assert_eq!(context.window_id.as_deref(), Some("new-window"));
        assert_eq!(context.source_pane_id.as_deref(), Some("original-source"));
    }

    #[test]
    fn bounds_reject_without_losing_text_or_attachments() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, _) = app();
        hold(&mut app);
        for n in 0..MAX_REQUESTS {
            enter(&mut app, &format!("request {n}"));
        }
        enter(&mut app, "keep this");
        assert_eq!(queued_info_count(&app), MAX_REQUESTS);
        assert_eq!(app.current_tab().input, "keep this");
        assert_eq!(app.current_tab().prompt_queue.entries.len(), MAX_REQUESTS);
        app.current_tab_mut().cancel_pending_prompts();
        let tab = app.current_tab_mut();
        tab.clear_input();
        let image = crate::clipboard_image::PastedImage {
            data_base64: "x".repeat(MAX_PAYLOAD_BYTES),
            mime_type: "image/png".into(),
            label: "large.png".into(),
        };
        let payload = image.data_base64.as_ptr();
        tab.attachments
            .insert_image(&mut tab.input, &mut tab.cursor_pos, image);
        let draft = tab.input.clone();
        let cursor = tab.cursor_pos;
        let ranges = tab.attachments.token_ranges().collect::<Vec<_>>();
        app.enqueue_input(None);
        assert_eq!(app.current_tab().input, draft);
        assert_eq!(app.current_tab().cursor_pos, cursor);
        assert_eq!(
            app.current_tab()
                .attachments
                .token_ranges()
                .collect::<Vec<_>>(),
            ranges
        );
        assert_eq!(
            app.current_tab()
                .attachments
                .images()
                .next()
                .unwrap()
                .data_base64
                .as_ptr(),
            payload
        );
        assert!(app.current_tab().prompt_queue.entries.is_empty());
    }

    #[test]
    fn borrowed_attachment_preflight_enforces_exact_byte_limit() {
        let _locale = crate::test_support::lock_locale();
        for overflow in [0, 1] {
            let (mut app, _) = app();
            hold(&mut app);
            let set_draft = |app: &mut App, size: usize| {
                let tab = app.current_tab_mut();
                tab.clear_input();
                tab.input = "inspect ".into();
                tab.cursor_pos = tab.input.len();
                let image = crate::clipboard_image::PastedImage {
                    data_base64: "x".repeat(size),
                    mime_type: "image/png".into(),
                    label: "sample.png".into(),
                };
                tab.attachments
                    .insert_image(&mut tab.input, &mut tab.cursor_pos, image);
            };
            set_draft(&mut app, 1);
            app.enqueue_input(None);
            let overhead = app.current_tab().prompt_queue.entries[0].bytes() - 1;
            app.current_tab_mut().cancel_pending_prompts();
            set_draft(&mut app, MAX_PAYLOAD_BYTES - overhead + overflow);
            let draft = app.current_tab().input.clone();
            let payload = app
                .current_tab()
                .attachments
                .images()
                .next()
                .unwrap()
                .data_base64
                .as_ptr();
            app.enqueue_input(None);
            let tab = app.current_tab();
            if overflow == 0 {
                assert_eq!(tab.prompt_queue.entries[0].bytes(), MAX_PAYLOAD_BYTES);
                assert_eq!(
                    tab.prompt_queue.entries[0].submission.images[0]
                        .data_base64
                        .as_ptr(),
                    payload
                );
                assert!(tab.input.is_empty());
                assert!(tab.attachments.is_empty());
            } else {
                assert!(tab.prompt_queue.entries.is_empty());
                assert_eq!(tab.input, draft);
                assert_eq!(
                    tab.attachments
                        .images()
                        .next()
                        .unwrap()
                        .data_base64
                        .as_ptr(),
                    payload
                );
            }
        }
    }

    #[test]
    fn session_changes_block_and_session_invalidation_pauses_explicit_work() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        hold(&mut app);
        enter(&mut app, "manual");
        app.enqueue_autofix("queue-tab", "source", "error", false);
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        assert!(app.queue_blocks_session_change());
        app.cmd_clear();
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 2);
        let tokens = pending_tokens(&app);
        app.current_tab_mut().pending_queue_action = Some(71);
        app.invalidate_prompt_queue_sessions();
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
        assert!(app.current_tab().pending_queue_action.is_none());
        assert!(!tokens[0].is_cancelled());
        assert!(tokens[1].is_cancelled());
        assert!(app.pending_queue_paused());
        assert!(app.queue_blocks_session_change());
        release(&mut app);
        assert!(rx.try_recv().is_err());
        enter(&mut app, "new session request");
        assert!(rx.try_recv().is_err());
        app.resume_pending_inputs();
        assert_eq!(rx.try_recv().unwrap().text, "manual");
        end(&mut app);
        assert_eq!(rx.try_recv().unwrap().text, "new session request");
    }

    #[test]
    fn action_handoff_still_blocks_dispatch_and_explicit_session_changes() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        app.current_tab_mut().pending_queue_action = Some(72);
        enter(&mut app, "after action");
        assert!(app.queue_blocks_session_change());
        assert!(rx.try_recv().is_err());
        app.current_tab_mut().pending_queue_action = None;
        app.dispatch_prompt_queues();
        assert_eq!(rx.try_recv().unwrap().text, "after action");
    }

    #[test]
    fn rename_updates_routing_but_never_changes_pinned_source() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        app.owner_tab_id = Some("queue-tab".into());
        app.source_session_id = Some("source-original".into());
        hold(&mut app);
        enter(&mut app, "queued");
        app.rename_tab_session("queue-tab", "renamed", Some("new-window"));
        app.source_session_id = Some("different-focus".into());
        release(&mut app);
        let context = rx.try_recv().unwrap().pane_context.unwrap();
        assert_eq!(context.tab_id.as_deref(), Some("renamed"));
        assert_eq!(context.window_id.as_deref(), Some("new-window"));
        assert_eq!(context.source_pane_id.as_deref(), Some("source-original"));
    }

    #[test]
    fn capture_ready_follows_request_identity_across_rename_and_replacement() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        app.owner_tab_id = Some("queue-tab".into());
        app.enqueue_autofix("queue-tab", "source", "old", false);
        let stale_id = app.current_tab().pending_autofix_captures[0].submission.id;
        app.enqueue_autofix("queue-tab", "source", "latest", false);
        let id = app.current_tab().pending_autofix_captures[0].submission.id;
        app.rename_tab_session("queue-tab", "renamed", Some("window"));
        app.handle_event(AppEvent::AutofixSnapshotReady {
            request_id: stale_id,
            result: Ok(crate::protocol::acp::client::AutofixSnapshot::for_test(
                "source",
            )),
        });
        assert!(rx.try_recv().is_err());
        app.handle_event(AppEvent::AutofixSnapshotReady {
            request_id: id,
            result: Ok(crate::protocol::acp::client::AutofixSnapshot::for_test(
                "source",
            )),
        });
        let request = rx.try_recv().unwrap();
        assert_eq!(request.id, id);
        assert_eq!(request.text, "latest");
        assert!(request.autofix_snapshot.is_some());
        assert_eq!(
            request.pane_context.unwrap().tab_id.as_deref(),
            Some("renamed")
        );
    }

    #[test]
    fn automatic_capture_failure_does_not_discard_unrelated_user_work() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        hold(&mut app);
        enter(&mut app, "manual");
        app.enqueue_autofix("queue-tab", "source", "error", false);
        let id = app.current_tab().pending_autofix_captures[0].submission.id;
        app.handle_event(AppEvent::AutofixSnapshotReady {
            request_id: id,
            result: Err("capture failed".into()),
        });
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
        assert!(!has_cancelled_notice(&app, 1));
        assert!(matches!(
            app.current_tab().messages.last(),
            Some(ChatMessage::Notice {
                kind: NoticeKind::Warning,
                ..
            })
        ));
        release(&mut app);
        assert_eq!(rx.try_recv().unwrap().text, "manual");
    }

    #[test]
    fn failed_replacement_capture_preserves_previously_captured_automatic_work() {
        let _locale = crate::test_support::lock_locale();
        for forced in [false, true] {
            let (mut app, mut rx) = app();
            hold(&mut app);
            app.enqueue_autofix("queue-tab", "source", "original failure", false);
            super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
            let original = &app.current_tab().prompt_queue.entries[0];
            let original_id = original.submission.id;
            let token = original.submission.cancellation_token();
            app.enqueue_autofix("queue-tab", "source", "replacement failure", forced);
            let replacement_id = app.current_tab().pending_autofix_captures[0].submission.id;
            app.autofix_snapshot_ready(replacement_id, Err("capture unavailable".into()));
            assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
            assert_eq!(
                app.current_tab().prompt_queue.entries[0].submission.id,
                original_id
            );
            assert!(!token.is_cancelled());
            assert!(!app.pending_queue_paused());
            release(&mut app);
            assert_eq!(rx.try_recv().unwrap().id, original_id);
        }
    }

    #[test]
    fn capture_failure_preserves_active_turn_and_existing_paused_state() {
        let _locale = crate::test_support::lock_locale();
        for paused in [false, true] {
            let (mut app, mut rx) = app();
            enter(&mut app, "active");
            let active = rx.try_recv().unwrap();
            enter(&mut app, "unrelated follower");
            let follower_token = app.current_tab().prompt_queue.entries[0]
                .submission
                .cancellation_token();
            app.current_tab_mut().prompt_queue.paused = paused;
            let event = admission_event(&mut app, AutofixTrigger::Detected);
            app.handle_event(event);
            let id = app.current_tab().pending_autofix_captures[0].submission.id;
            app.autofix_snapshot_ready(id, Err("capture unavailable".into()));
            assert_eq!(app.current_tab().turn.prompt_id(), Some(active.id));
            assert!(!active.cancellation_token().is_cancelled());
            assert!(!follower_token.is_cancelled());
            assert_eq!(app.pending_queue_paused(), paused);
            assert_eq!(app.pending_input_count(), 1);
            assert!(app.current_tab().autofix.detected_request_id.is_none());
            assert!(matches!(
                app.current_tab().autofix.bar_snapshot,
                AutofixBarSnapshot::Detected { .. }
            ));
            assert!(rx.try_recv().is_err());
            end(&mut app);
            assert_eq!(rx.try_recv().is_ok(), !paused);
        }
    }

    #[test]
    fn failed_capture_warning_survives_immediate_follower_dispatch() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        enter(&mut app, "/fix investigate");
        let id = app.current_tab().pending_autofix_captures[0].submission.id;
        enter(&mut app, "unrelated follower");
        app.handle_event(AppEvent::AutofixSnapshotReady {
            request_id: id,
            result: Err("capture unavailable".into()),
        });
        assert_eq!(rx.try_recv().unwrap().text, "unrelated follower");
        assert!(app.current_tab().messages.iter().any(|message| matches!(
            message, ChatMessage::Notice { kind: NoticeKind::Warning, text }
                if text == t!("queue.capture_failed", error = "capture unavailable").as_ref()
        )));
        assert!(app.current_tab().pending_autofix_captures.is_empty());
        assert!(!app.pending_queue_paused());
    }

    #[test]
    fn preparations_reserve_item_and_byte_capacity_without_counting_as_queued() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        hold(&mut app);
        for _ in 0..MAX_REQUESTS {
            enter(&mut app, "/fix investigate");
        }
        assert_eq!(
            app.current_tab().pending_autofix_captures.len(),
            MAX_REQUESTS
        );
        assert_eq!(app.pending_input_count(), 0);
        enter(&mut app, "keep this draft");
        assert_eq!(app.current_tab().input, "keep this draft");
        assert!(app.current_tab().prompt_queue.entries.is_empty());
        let tokens: Vec<_> = app
            .current_tab()
            .pending_autofix_captures
            .iter()
            .map(|entry| entry.submission.cancellation_token())
            .collect();
        app.discard_pending_inputs();
        assert!(tokens.iter().all(|token| token.is_cancelled()));

        enter(&mut app, "/fix investigate");
        let capture = &mut app.current_tab_mut().pending_autofix_captures[0];
        let padding = MAX_PAYLOAD_BYTES - capture.bytes();
        capture.display_text.push_str(&"x".repeat(padding));
        assert_eq!(capture.bytes(), MAX_PAYLOAD_BYTES);
        enter(&mut app, "/fix keep this too");
        assert_eq!(app.current_tab().input, "/fix keep this too");
        assert_eq!(app.current_tab().pending_autofix_captures.len(), 1);
        assert_eq!(app.pending_input_count(), 0);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn captured_admission_enforces_exact_payload_limit_before_changing_diagnostic_state() {
        let _locale = crate::test_support::lock_locale();
        for overflow in [0, 1] {
            let (mut app, mut rx) = app();
            hold(&mut app);
            enter(&mut app, "existing");
            let event = admission_event(&mut app, AutofixTrigger::Detected);
            app.handle_event(event);
            let preparation = &app.current_tab().pending_autofix_captures[0];
            let id = preparation.submission.id;
            let token = preparation.submission.cancellation_token();
            let snapshot = crate::protocol::acp::client::AutofixSnapshot::for_test("source");
            let admitted_bytes =
                preparation.bytes() - SNAPSHOT_RESERVATION + snapshot.payload_bytes();
            let existing = &mut app.current_tab_mut().prompt_queue.entries[0];
            let padding = MAX_PAYLOAD_BYTES - admitted_bytes - existing.bytes() + overflow;
            existing.display_text.push_str(&"x".repeat(padding));
            app.autofix_snapshot_ready(id, Ok(snapshot));
            assert!(app.current_tab().pending_autofix_captures.is_empty());
            assert!(!app.pending_queue_paused());
            if overflow == 0 {
                assert_eq!(app.current_tab().prompt_queue.entries.len(), 2);
                assert_eq!(
                    app.current_tab()
                        .prompt_queue
                        .entries
                        .iter()
                        .map(QueuedRequest::bytes)
                        .sum::<usize>(),
                    MAX_PAYLOAD_BYTES
                );
                assert_eq!(app.current_tab().autofix.detected_request_id, Some(id));
                assert!(matches!(
                    app.current_tab().autofix.bar_snapshot,
                    AutofixBarSnapshot::Pending { .. }
                ));
                assert!(!token.is_cancelled());
            } else {
                assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
                assert!(app.current_tab().autofix.detected_request_id.is_none());
                assert!(matches!(
                    app.current_tab().autofix.bar_snapshot,
                    AutofixBarSnapshot::Detected { .. }
                ));
                assert!(token.is_cancelled());
                assert!(matches!(
                    app.current_tab().messages.last(),
                    Some(ChatMessage::Notice {
                        kind: NoticeKind::Warning,
                        ..
                    })
                ));
            }
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn explicit_capture_failure_drops_only_preparation_without_pausing_followers() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        hold(&mut app);
        app.enqueue_autofix("queue-tab", "source", "explicit error", true);
        let preparation = &app.current_tab().pending_autofix_captures[0];
        let id = preparation.submission.id;
        let capture_token = preparation.submission.cancellation_token();
        enter(&mut app, "queued next");
        let tokens = pending_tokens(&app);
        app.handle_event(AppEvent::AutofixSnapshotReady {
            request_id: id,
            result: Err("capture failed".into()),
        });
        assert!(capture_token.is_cancelled());
        assert!(!tokens[0].is_cancelled());
        assert!(app.current_tab().pending_autofix_captures.is_empty());
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
        assert!(!app.pending_queue_paused());
        assert!(app.current_tab().messages.iter().any(|message| matches!(
            message, ChatMessage::Notice { kind: NoticeKind::Warning, text }
                if text == t!("queue.capture_failed", error = "capture failed").as_ref()
        )));
        release(&mut app);
        assert_eq!(rx.try_recv().unwrap().text, "queued next");
    }

    #[test]
    fn explicit_capture_context_expiry_discards_preparation_and_ignores_late_snapshot() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        hold(&mut app);
        app.enqueue_autofix("queue-tab", "source", "old failure", true);
        let id = app.current_tab().pending_autofix_captures[0].submission.id;
        enter(&mut app, "queued next");
        app.invalidate_pending_autofix("queue-tab", "source");
        assert!(!app.pending_queue_paused());
        app.handle_event(AppEvent::AutofixSnapshotReady {
            request_id: id,
            result: Ok(crate::protocol::acp::client::AutofixSnapshot::for_test(
                "source",
            )),
        });
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
        assert!(app.current_tab().pending_autofix_captures.is_empty());
        let changed = t!("queue.snapshot_context_changed", pane = "source");
        assert!(app.current_tab().messages.iter().any(|message| {
            matches!(message, ChatMessage::Notice { text, .. } if text.contains(changed.as_ref()))
        }));
        release(&mut app);
        assert_eq!(rx.try_recv().unwrap().text, "queued next");
        enter(&mut app, "fresh request");
        assert!(rx.try_recv().is_err());
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
    }

    #[test]
    fn per_pane_echoes_and_prompt_end_preserve_pending_failures() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, _) = app();
        app.autofix_enabled = true;
        hold(&mut app);
        enter(&mut app, "unrelated manual");
        let event = |pane: &str, sequence: &str| AppEvent::WtEvent {
            method: "vt_sequence".into(),
            pane_id: pane.into(),
            tab_id: Some("queue-tab".into()),
            params: serde_json::json!({ "session_id": pane, "sequence": sequence }),
        };
        app.handle_event(event("pane-a", "osc:133;D;1"));
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        app.handle_event(event("pane-b", "osc:133;D;2"));
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        app.handle_event(event("pane-a", "osc:133;A"));
        app.handle_event(event("pane-b", "osc:133;A"));
        app.handle_event(event("pane-a", "osc:133;B"));
        app.handle_event(event("pane-b", "osc:133;B"));
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 3);
        app.handle_event(event("pane-a", "osc:133;C"));
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 2);
        app.handle_event(event("pane-b", "osc:133;D;0"));
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
        assert_eq!(
            app.current_tab().prompt_queue.entries[0].submission.text,
            "unrelated manual"
        );
        assert!(!has_cancelled_notice(&app, 1));
    }

    #[test]
    fn shell_prompt_end_preserves_active_autofix_but_command_start_cancels_it() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        app.autofix_enabled = true;
        let event = |sequence: &str| AppEvent::WtEvent {
            method: "vt_sequence".into(),
            pane_id: "source".into(),
            tab_id: Some("queue-tab".into()),
            params: serde_json::json!({"sequence": sequence}),
        };
        app.handle_event(event("osc:133;D;1"));
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        let request = rx.try_recv().unwrap();
        app.handle_event(event("osc:133;A"));
        app.handle_event(event("osc:133;B"));
        assert_eq!(app.current_tab().turn.prompt_id(), Some(request.id));
        assert!(!request.cancellation_token().is_cancelled());
        app.handle_event(event("osc:133;C"));
        assert!(request.cancellation_token().is_cancelled());
        assert!(app.current_tab().turn.is_cancelling());
    }

    #[test]
    fn permission_responder_is_preserved_while_input_waits() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        app.current_tab_mut().permission.push_back(PermissionState {
            tool_call_id: "permission".into(),
            description: "allow?".into(),
            title: "tool".into(),
            kind_label: None,
            target: None,
            target_is_command: false,
            options: Vec::new(),
            selected: 0,
            responder: Some(sender),
        });
        app.current_tab_mut().input = "waiting input".into();
        app.enqueue_input(None);
        assert!(rx.try_recv().is_err());
        assert!(matches!(
            receiver.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        let mut permission = app.current_tab_mut().permission.pop_front().unwrap();
        permission
            .responder
            .take()
            .unwrap()
            .send("allow".into())
            .unwrap();
        app.handle_event(AppEvent::Tick);
        assert_eq!(rx.try_recv().unwrap().text, "waiting input");
        assert_eq!(receiver.try_recv().unwrap(), "allow");
    }

    #[test]
    fn manual_fix_is_never_cancelled_by_background_auto_invalidation() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        app.source_session_id = Some("source".into());
        app.cmd_fix(false, "manual investigation".into());
        super::super::tests::complete_autofix_capture(&mut app, "queue-tab");
        let manual = rx.try_recv().unwrap();
        app.enqueue_autofix("queue-tab", "source", "background failure", false);
        app.handle_autofix_pane_closed(Some("queue-tab"), "source");
        assert_eq!(app.current_tab().turn.prompt_id(), Some(manual.id));
        assert!(!manual.cancellation_token().is_cancelled());
    }

    #[test]
    fn errors_and_soft_stops_pause_pending_without_replaying_active_work() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        enter(&mut app, "first");
        let first = rx.try_recv().unwrap();
        app.handle_event(AppEvent::AgentMessageChunk {
            session_id: "queue-session".into(),
            text: "partial answer".into(),
        });
        enter(&mut app, "retain after soft stop");
        app.handle_event(AppEvent::AgentSoftStop {
            session_id: "queue-session".into(),
            reason: crate::protocol::acp::soft_stop::SoftStopReason::MaxTokens,
        });
        assert!(app.pending_queue_paused());
        end(&mut app);
        assert!(rx.try_recv().is_err());
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
        assert!(app.current_tab().completed_turns[0]
            .details
            .iter()
            .any(|message| {
                matches!(message, ChatMessage::Notice { kind: NoticeKind::Warning, text }
                if text == t!("system.stopped_max_tokens").as_ref())
            }));
        enter(&mut app, "fresh after soft stop");
        assert!(rx.try_recv().is_err());
        app.resume_pending_inputs();
        assert_eq!(rx.try_recv().unwrap().text, "retain after soft stop");
        end(&mut app);
        let second = rx.try_recv().unwrap();
        assert_ne!(first.id, second.id);
        enter(&mut app, "retain after error");
        app.handle_event(AppEvent::PromptError {
            tab_id: "queue-tab".into(),
            prompt_id: second.id,
            message: "transport failed".into(),
        });
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 1);
        assert!(app.pending_queue_paused());
        assert!(rx.try_recv().is_err());
        enter(&mut app, "fresh after failure");
        assert!(rx.try_recv().is_err());
        app.resume_pending_inputs();
        assert_eq!(rx.try_recv().unwrap().text, "retain after error");
        end(&mut app);
        assert_eq!(rx.try_recv().unwrap().text, "fresh after failure");
    }

    #[test]
    fn closed_local_channel_retains_unsent_work_and_preserves_history_and_draft() {
        let _locale = crate::test_support::lock_locale();
        let (mut app, mut rx) = app();
        enter(&mut app, "completed request");
        rx.try_recv().unwrap();
        app.handle_event(AppEvent::AgentMessageChunk {
            session_id: "queue-session".into(),
            text: "completed answer".into(),
        });
        end(&mut app);
        let history = app.current_tab().completed_turns.clone();
        let turn_id = app.current_tab().turn.prompt_id();
        app.current_tab_mut()
            .messages
            .push(ChatMessage::Agent("prior transcript".into()));
        hold(&mut app);
        enter(&mut app, "unsent first");
        enter(&mut app, "unsent second");
        let tokens = pending_tokens(&app);
        app.current_tab_mut().input = "preserved draft".into();
        drop(rx);
        release(&mut app);
        assert!(tokens.iter().all(|token| !token.is_cancelled()));
        assert_eq!(app.current_tab().completed_turns, history);
        assert_eq!(app.current_tab().turn.prompt_id(), turn_id);
        assert!(app.current_tab().turn.accepts_new_prompt());
        assert!(app.current_tab().messages.iter().any(|message| {
            matches!(message, ChatMessage::Agent(text) if text == "prior transcript")
        }));
        assert_eq!(app.current_tab().input, "preserved draft");
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 2);
        assert!(app.pending_queue_paused());
        let notices = queued_info_count(&app);
        enter(&mut app, "also unsent");
        assert_eq!(queued_info_count(&app), notices);
        assert!(app.current_tab().turn.accepts_new_prompt());
        assert_eq!(app.current_tab().prompt_queue.entries.len(), 3);
        let (tx, mut rx) = mpsc::unbounded_channel();
        app.prompt_tx = tx;
        enter(&mut app, "fresh after reconnect");
        assert!(rx.try_recv().is_err());
        app.resume_pending_inputs();
        let request = rx.try_recv().unwrap();
        assert_eq!(request.text, "unsent first");
        assert!(
            rx.try_recv().is_err(),
            "only the first retained request should dispatch"
        );
    }
}
