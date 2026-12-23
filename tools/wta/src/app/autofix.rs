//! Per-tab autofix bottom-bar state machine.
//!
//! Owns the bar-snapshot data types and the `impl App` methods that drive
//! the Detected -> Analyzing -> Review lifecycle (trigger / emit / execute /
//! clear). Split out of app.rs to keep that file focused; the methods stay
//! on `App` (via `impl App` here) so they share its per-tab state directly.
//!
//! See app/turn_state.rs for the sibling per-tab turn lifecycle.

use super::*;

/// Per-tab autofix state machine. Each tab tracks its own diagnostic,
/// analysis, and result independently so a background failure cannot
/// overwrite another tab's work.
/// The bottom-bar projection is per-tab too: WTA only emits
/// `autofix_state` events to C++ when the target tab is currently
/// active, and re-emits the active tab's snapshot on tab_changed.
#[derive(Debug, Clone, Default)]
pub struct TabAutofixState {
    /// A helper can inherit at most one failure from its shell-only tab.
    startup_diagnostic_received: bool,
    /// Identity of the current analysis flow, retained when its card is regenerated.
    pub(super) offer: Option<ErrorFixOffer>,
    pub(super) detected_offer: Option<(String, uuid::Uuid)>,
    /// Failing pane for an active analysis. Cleared when the user dismisses
    /// (Esc), the error resolves (exit 0 on the same pane), or the fix
    /// is executed.
    pub pane_id: Option<String>,
    /// Monotonic analysis-start timestamp captured when `pane_id` is armed.
    /// This does not indicate that a fix has been applied.
    pub armed_at: Option<std::time::Instant>,
    /// Failing pane whose completed result is available for review.
    pub suggested_pane_id: Option<String>,
    /// Bumped when an autofix turn starts or is cancelled. Snapshotted into
    /// `AutofixContext.generation` at dispatch time; chunks whose
    /// snapshot diverges are dropped as stale.
    pub generation: u64,
    /// Accepted activation of the current Detected diagnostic. New failure
    /// notifications reset this identity even when their pane and text are identical.
    /// Independent of `generation`, which fences output from the active turn.
    pub detected_request_id: Option<u64>,
    /// Original manually admitted diagnostic, retained across result projection.
    pub(super) admitted_diagnostic: Option<(u64, String, String, Option<uuid::Uuid>)>,
    /// Last bottom-bar state we emitted (or would have emitted, if the
    /// tab wasn't active). Used to re-emit on tab_changed so the bar
    /// shows the right state when the user comes back to this tab.
    pub bar_snapshot: AutofixBarSnapshot,
    /// PaneID where the most recent D-synchronous state set happened
    /// (Detected or Pending — both fire ~1ms before PowerShell emits the
    /// next `osc:133;A`). The next prompt-start in that pane is consumed
    /// as the trigger's echo rather than as a "user moved on" dismiss,
    /// otherwise the state we just set would be cleared before reaching
    /// the user. Cleared when the echo A arrives, or when the state
    /// transitions out (set_bar_snapshot → Idle).
    pub trigger_echo_pane: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct ErrorFixOffer {
    pub(super) id: uuid::Uuid,
    pub(super) source: &'static str,
    pub(super) prompt_id: u64,
    pub(super) offered: bool,
    pub(super) accepted: bool,
}

/// Snapshot of the bottom-bar autofix state for one tab. Mirrors the
/// `state` field of the `autofix_state` protocol event so we can rebuild
/// the payload from the cached snapshot when the tab becomes active.
#[derive(Debug, Clone, Default)]
pub enum AutofixBarSnapshot {
    #[default]
    Idle,
    /// Suggest mode: an error was detected but the LLM has not been
    /// invoked. The bar shows a hint inviting the user to press the
    /// hotkey / click the pill to request a fix. Carries enough
    /// context to replay the LLM trigger when the user activates it.
    Detected {
        pane_id: String,
        summary: String,
        hotkey_hint: String,
    },
    /// Accepted fix waiting in the queue or being analyzed ("Analyzing…").
    /// Non-interactive; accepting a diagnostic does not start a turn yet.
    Pending { pane_id: String, summary: String },
    /// Analysis finished; a result (a fix or an explanation) is waiting in
    /// the agent pane chat. Surfaced ONLY when the pane is not open — the
    /// bar invites the user to open the pane and review. Once the pane
    /// opens, the snapshot flips to `Idle` (the result is already visible
    /// there, so the bar goes quiet). A fix and an explanation surface
    /// identically (open pane → review → act manually).
    Review {
        pane_id: String,
        hotkey_hint: String,
    },
}

fn autofix_pane_matches(tab: &TabSession, pane_id: &str) -> (bool, bool) {
    let turn_matches = tab.turn.prompt().is_some_and(|prompt| {
        tab.prompt_queue.active_automatic_id == Some(prompt.id)
            && prompt.autofix.is_some()
            && prompt.context.target_pane_id() == Some(pane_id)
    });
    let snapshot_matches = match &tab.autofix.bar_snapshot {
        AutofixBarSnapshot::Detected {
            pane_id: source, ..
        }
        | AutofixBarSnapshot::Pending {
            pane_id: source, ..
        }
        | AutofixBarSnapshot::Review {
            pane_id: source, ..
        } => source == pane_id,
        AutofixBarSnapshot::Idle => false,
    };
    let state_matches = tab.autofix.pane_id.as_deref() == Some(pane_id)
        || tab.autofix.suggested_pane_id.as_deref() == Some(pane_id)
        || snapshot_matches;
    (turn_matches, state_matches)
}

impl App {
    /// Called only after a successfully flushed frame. Hidden/stashed cards
    /// remain eligible until they are actually displayed.
    pub(super) fn log_error_fix_offered_if_visible(&mut self) {
        if !self.recommendation_rendered || !self.current_tab().pane_open {
            return;
        }
        let tab = self.current_tab_mut();
        if !tab.turn.is_autofix()
            || tab.turn.recommendations().is_none()
            || tab.turn.autofix_generation() != Some(tab.autofix.generation)
        {
            return;
        }
        let Some(offer) = tab.autofix.offer.as_mut() else {
            return;
        };
        if tab.turn.prompt_id() == Some(offer.prompt_id) && !offer.offered {
            offer.offered = true;
            crate::telemetry::log_error_fix_offered(offer.id, offer.source);
        }
    }

    pub(super) fn error_fix_run_identity(
        &self,
        session_id: &str,
    ) -> Option<crate::telemetry::FixRunIdentity> {
        let tab = self.session_tab(session_id);
        if !tab.turn.is_autofix()
            || tab.turn.recommendations().is_none()
            || tab.turn.autofix_generation() != Some(tab.autofix.generation)
        {
            return None;
        }
        let offer = tab.autofix.offer.as_ref()?;
        if tab.turn.prompt_id() == Some(offer.prompt_id) && offer.offered && !offer.accepted {
            Some(crate::telemetry::FixRunIdentity {
                offer_id: offer.id,
                run_id: uuid::Uuid::new_v4(),
                source: offer.source,
            })
        } else {
            None
        }
    }

    /// One diagnostic predating this helper's subscription. Never accept a
    /// handoff for another helper, even a previous one on the same tab.
    pub(super) fn handle_startup_diagnostic(
        &mut self,
        pane: &str,
        tab_id: Option<&str>,
        params: &serde_json::Value,
    ) {
        let (Some(tab), Some(window), Some(helper), Some(code)) = (
            tab_id,
            params["window_id"].as_str(),
            params["helper_pane_id"].as_str(),
            params["exit_code"]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok()),
        ) else {
            return;
        };
        if pane.is_empty()
            || helper.is_empty()
            || pane.eq_ignore_ascii_case(helper)
            || code == 0
            || self.owner_tab_id.as_deref() != Some(tab)
            || self.window_id.as_deref() != Some(window)
            || !self
                .pane_id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(helper))
            || self.autofix_policy_state == crate::telemetry::AutoFixPolicyState::Disabled
        {
            return;
        }
        let mode = params["mode"].as_str();
        if !matches!(mode, Some("detected" | "manual" | "automatic")) {
            return;
        }
        let diagnostic = &mut self.tab_mut(tab).autofix;
        if diagnostic.startup_diagnostic_received {
            return;
        }
        diagnostic.startup_diagnostic_received = true;
        let offer_id = uuid::Uuid::new_v4();
        diagnostic.detected_offer = Some((pane.to_owned(), offer_id));
        diagnostic.detected_request_id = None;
        crate::telemetry::log_error_detected(
            "Actionable",
            "vt_sequence",
            pane,
            self.autofix_policy_state,
            self.autofix_enabled,
            offer_id,
        );
        let summary = format!("Command failed (exit {code})");
        if mode == Some("automatic") && self.autofix_enabled {
            self.enqueue_autofix(tab, pane, &summary, false);
        } else {
            self.emit_autofix_state_detected(tab, pane, &summary);
            if mode == Some("manual") {
                self.handle_autofix_execute_from_detected(pane, Some(tab));
            }
        }
        self.tab_mut(tab).autofix.trigger_echo_pane =
            (params["awaiting_prompt"] == true).then(|| pane.to_owned());
    }

    /// Auto-fix: when a command fails in another pane, ask the coordinator
    /// agent to suggest a fix. The user confirms before execution.
    pub(super) fn maybe_trigger_autofix(&mut self, notification: &WtNotification) {
        self.trigger_autofix_inner(notification, false);
    }

    /// Core autofix-trigger logic. `forced=true` bypasses the
    /// `autofix_enabled` gate (used when the user explicitly activates a
    /// Detected pill via click or hotkey). When `forced=false` and the
    /// auto-suggest setting is off, this just emits the Detected
    /// snapshot — the LLM is not invoked.
    pub(super) fn trigger_autofix_inner(&mut self, notification: &WtNotification, forced: bool) {
        // No `is_agent_pane` suppression here. This path is reached only
        // for `vt_sequence` notifications (see the dispatcher in
        // `handle_event`), and `vt_sequence` Actionable events come from
        // shell integration's `osc:133;D;<exit>` markers — the agent CLI
        // doesn't emit OSC 133, so a D arriving implies the shell is the
        // current foreground process and there's no agent teardown to
        // filter. The two genuine "agent exited" paths are handled
        // elsewhere: `osc:133;A` triggers a `PaneClosed` demotion above
        // `classify_wt_event`, and pane-process exit surfaces as
        // `connection_state: closed/failed`, which the dispatcher routes
        // to the banner only — not here. A stale agent binding sitting in
        // the registry (e.g. left by a hook that misreported `pane_id`)
        // must not be allowed to eat a real shell command failure.

        // Only the tab owning the failing pane can supply its ACP session.
        // Missing routing identity must never fall back to the focused tab.
        let target_tab_id = match notification.tab_id.clone() {
            Some(t) => t,
            None => {
                tracing::warn!(
                    target: "autofix",
                    pane_id = %notification.pane_id,
                    "dropping autofix: notification missing tab_id (older WT build?)",
                );
                return;
            }
        };

        // Suggest-mode: when auto-suggest is off AND this isn't a user-
        // forced activation, just surface the Detected pill and let the
        // user decide whether to call the LLM. No request is accepted until
        // the user activates this diagnostic.
        if !forced
            && (!self.autofix_enabled
                || self
                    .tab_sessions
                    .get(&target_tab_id)
                    .is_some_and(|tab| tab.prompt_queue.paused))
        {
            self.tab_mut(&target_tab_id).autofix.detected_request_id = None;
            tracing::info!(
                target: "autofix",
                pane_id = %notification.pane_id,
                tab_id = %target_tab_id,
                "auto-suggest off — surfacing Detected pill, no LLM call",
            );
            // D-driven: PowerShell will emit an immediate echo A within
            // ~1ms. Arm the gate so it gets consumed rather than
            // dismissing the pill we just set.
            self.tab_mut(&target_tab_id).autofix.trigger_echo_pane =
                Some(notification.pane_id.clone());
            self.emit_autofix_state_detected(
                &target_tab_id,
                &notification.pane_id,
                &notification.summary,
            );
            return;
        }

        self.enqueue_autofix(
            &target_tab_id,
            &notification.pane_id,
            &notification.summary,
            forced,
        );
    }

    // ── autofix_state signalling ───────────────────────────────────────────
    //
    // Notifies the TerminalPage about autofix progress via a JSON event on
    // the SendEvent bus. The COM server special-cases method=="autofix_state"
    // and dispatches to TerminalPage.OnAutofixStateChanged (UI thread).
    //
    // Per-tab projection: the bar shows the ACTIVE tab's autofix state. Each
    // emit_autofix_state_* stores the new snapshot on the target tab AND
    // only forwards to WT when the target tab is currently active. On
    // tab_changed, `project_active_tab_state` re-emits the new active
    // tab's snapshot so the bar matches.

    pub(super) fn emit_autofix_state_pending(
        &mut self,
        target_tab_id: &str,
        pane_id: &str,
        summary: &str,
    ) {
        let snapshot = AutofixBarSnapshot::Pending {
            pane_id: pane_id.to_string(),
            summary: summary.to_string(),
        };
        // NOTE: `trigger_echo_pane` is armed by the *caller*, not here —
        // only D-driven calls expect an immediate echo A. The
        // `execute_from_detected` path also funnels through Pending but
        // runs on a stable prompt (no D), so arming inside this helper
        // would consume the user's first real Enter as a fake echo.
        self.set_bar_snapshot(target_tab_id, snapshot);
    }

    /// Suggest-mode entry: error detected but LLM not yet invoked. The
    /// bar shows a clickable hint; the user activates the fix via the
    /// pill or the hotkey, which fires `autofix_execute_from_detected`
    /// and replays through `trigger_autofix_inner` with `force=true`.
    pub(super) fn emit_autofix_state_detected(
        &mut self,
        target_tab_id: &str,
        pane_id: &str,
        summary: &str,
    ) {
        self.tab_mut(target_tab_id).autofix.admitted_diagnostic = None;
        self.tab_mut(target_tab_id).autofix.suggested_pane_id = None;
        let snapshot = AutofixBarSnapshot::Detected {
            pane_id: pane_id.to_string(),
            summary: summary.to_string(),
            hotkey_hint: "Ctrl+Alt+.".to_string(),
        };
        // See note in `emit_autofix_state_pending`: caller arms the echo
        // gate when (and only when) a D-driven trigger is in progress.
        self.set_bar_snapshot(target_tab_id, snapshot);
    }

    /// Surface the terminal "result ready" state after analysis finishes
    /// (a fix or an explanation — both land in the agent pane chat). When
    /// the pane is closed, show a `Review` hint inviting the user to open
    /// it; when it's already open the result is visible there, so the bar
    /// goes quiet (`Idle`). Re-invoked from the `pane_open` handler so the
    /// bar tracks the pane without the C++ side computing anything.
    pub(super) fn emit_autofix_state_result(&mut self, target_tab_id: &str, pane_id: &str) {
        let pane_open = self
            .tab_sessions
            .get(target_tab_id)
            .map(|t| t.pane_open)
            .unwrap_or(false);
        let snapshot = if pane_open {
            AutofixBarSnapshot::Idle
        } else {
            AutofixBarSnapshot::Review {
                pane_id: pane_id.to_string(),
                hotkey_hint: "Ctrl+Alt+.".to_string(),
            }
        };
        self.set_bar_snapshot(target_tab_id, snapshot);
    }

    pub(super) fn restore_cancelled_queued_autofix(&mut self, tab_id: &str) {
        let diagnostic = self.tab_sessions.get(tab_id).and_then(|tab| {
            let request_id = tab.autofix.detected_request_id?;
            if tab.turn.prompt_id() == Some(request_id)
                || tab
                    .prompt_queue
                    .entries
                    .iter()
                    .any(|entry| entry.submission.id == request_id && !entry.needs_resubmission)
            {
                return None;
            }
            match &tab.autofix.bar_snapshot {
                AutofixBarSnapshot::Pending { pane_id, summary } => {
                    Some((pane_id.clone(), summary.clone()))
                }
                _ => None,
            }
        });
        if let Some((pane, summary)) = diagnostic {
            self.emit_autofix_state_detected(tab_id, &pane, &summary);
        }
    }

    /// User activated the Detected pill (click or hotkey). Read the
    /// active tab's cached snapshot, synthesize a `WtNotification` from
    /// it, and replay through `trigger_autofix_inner` with `forced=true`
    /// so the auto-suggest off gate is bypassed and the LLM call fires.
    pub(super) fn handle_autofix_execute_from_detected(
        &mut self,
        requested_pane_id: &str,
        requested_tab_id: Option<&str>,
    ) {
        let active_tab = self.active_tab_key().to_string();
        if requested_pane_id.is_empty()
            || requested_tab_id.is_some_and(|tab| tab != active_tab)
            || self
                .owner_tab_id
                .as_deref()
                .is_some_and(|owner| owner != active_tab)
        {
            tracing::debug!(
                target: "autofix",
                requested_pane_id,
                requested_tab_id,
                active_tab,
                "ignoring detected Autofix action: target is missing or tab does not match"
            );
            return;
        }
        self.restore_cancelled_queued_autofix(&active_tab);
        let snapshot = self.current_tab().autofix.bar_snapshot.clone();
        let (pane_id, summary) = match snapshot {
            AutofixBarSnapshot::Detected {
                pane_id, summary, ..
            } if pane_id == requested_pane_id => (pane_id, summary),
            other => {
                tracing::info!(
                    target: "autofix",
                    requested_pane_id,
                    state = ?other,
                    "autofix_execute_from_detected: no matching Detected pane — ignoring",
                );
                return;
            }
        };
        let tab = self.current_tab();
        if tab.pending_autofix_captures.iter().any(|entry| {
            entry.kind == prompt_queue::RequestKind::ManualFix
                && entry.source() == Some(requested_pane_id)
                && entry.submission.autofix_text_kind
                    == Some(crate::protocol::acp::client::AutofixTextKind::FailureSummary)
        }) {
            return;
        }
        if tab.autofix.detected_request_id.is_some_and(|request_id| {
            tab.turn.prompt_id() == Some(request_id)
                || tab
                    .prompt_queue
                    .entries
                    .iter()
                    .any(|entry| entry.submission.id == request_id)
        }) {
            tracing::debug!(target: "autofix", request_id = ?tab.autofix.detected_request_id,
                requested_pane_id, "diagnostic activation already accepted");
            return;
        }
        let notification = WtNotification {
            severity: WtEventSeverity::Actionable,
            pane_id,
            tab_id: Some(active_tab),
            summary,
            acknowledged: false,
            age_ticks: 0,
        };
        self.trigger_autofix_inner(&notification, true);
    }

    pub(super) fn handle_autofix_execute_request(&mut self, requested_pane_id: &str) {
        let active_tab = self.active_tab_key().to_string();
        let active_armed = self.current_tab().autofix.pane_id.clone();
        tracing::info!(target: "autofix", requested_pane = %requested_pane_id, armed_pane = ?active_armed, has_recs = self.current_tab().turn.recommendations().is_some(), "autofix_execute received");
        // Only execute if the active tab's armed pane matches the request.
        // The bar always reflects the active tab, so the click must target
        // it. The pane_id check prevents a stale UI click from running
        // against an unrelated, more recent error.
        let armed_pane = match active_armed {
            Some(p) if p == requested_pane_id => p,
            _ => {
                tracing::info!(target: "autofix", "autofix_execute: no armed fix for this pane");
                // Tell the UI anyway so it returns to Idle.
                self.emit_autofix_state_cleared(&active_tab);
                return;
            }
        };
        let rec = match self.current_tab().turn.recommendations().cloned() {
            Some(r) => r,
            None => {
                self.emit_autofix_state_cleared(&active_tab);
                let autofix = &mut self.current_tab_mut().autofix;
                autofix.pane_id = None;
                autofix.armed_at = None;
                return;
            }
        };
        let idx = rec
            .recommended_choice
            .unwrap_or(self.current_tab_mut().selected_recommendation)
            .min(rec.choices.len().saturating_sub(1));
        let Some(mut choice) = rec.choices.get(idx).cloned() else {
            self.emit_autofix_state_cleared(&active_tab);
            let autofix = &mut self.current_tab_mut().autofix;
            autofix.pane_id = None;
            autofix.armed_at = None;
            return;
        };
        // Auto-fill parent for Send actions, same as Enter path.
        for action in &mut choice.actions {
            if let crate::coordinator::RecommendedAction::Send { ref mut parent, .. } = action {
                if parent.is_empty() {
                    *parent = armed_pane.clone();
                }
            }
        }
        // Drive the cutover state machine: if the current tab's turn is
        // still in `Surfaced{Recommendation,..}`, route through
        // `turn_execute_card`; otherwise fall back to the lightweight
        // dispatch path (the user may have already cleared the card via
        // some other input).
        let session_id = self.current_tab().session_id.clone();
        let routed = if let Some(sid) = session_id {
            if matches!(
                self.current_tab().turn,
                TurnState::Surfaced {
                    outcome: TurnOutcome::Recommendation(_),
                    ..
                }
            ) {
                self.turn_execute_card(&sid);
                true
            } else {
                false
            }
        } else {
            false
        };
        let choice_label = choice.choice;
        if !routed {
            let Some(prompt_id) = self.current_tab().turn.prompt_id() else {
                return;
            };
            self.current_tab_mut().pending_queue_action = Some(prompt_id);
            let autofix = &mut self.current_tab_mut().autofix;
            autofix.pane_id = None;
            autofix.armed_at = None;
            self.clear_recommendations();
            if self
                .recommendation_tx
                .send(crate::coordinator::ChoiceExecution {
                    run: None,
                    choice,
                    insert_only: false,
                    context: TurnContext::with_target_pane(armed_pane),
                    completion: Some((active_tab.clone(), prompt_id)),
                })
                .is_err()
            {
                let tab = self.current_tab_mut();
                tab.pending_queue_action = None;
                tab.pause_pending_prompts();
                tab.messages
                    .push(ChatMessage::Error(t!("connection.lost").into_owned()));
                self.emit_autofix_state_cleared(&active_tab);
                return;
            }
        }
        self.push_execution_info(format!("Auto-executing choice {}.", choice_label));
        self.emit_autofix_state_cleared(&active_tab);
        // Defensive: covers the fall-back path above where we dispatched the
        // choice directly without going through `turn_execute_card`. The
        // matched-path case already recomputes via that callee.
        self.recompute_chip_override(&active_tab);
    }

    /// Clear autofix state whose source pane has closed. Cancelling a matching
    /// turn also advances its generation so late agent output cannot restore
    /// a result for a pane that no longer exists.
    pub(super) fn handle_autofix_pane_closed(&mut self, event_tab_id: Option<&str>, pane_id: &str) {
        if let Some(tab_id) = event_tab_id {
            self.invalidate_pending_autofix_source(tab_id, pane_id, true);
        } else {
            for tab_id in self.tab_sessions.keys().cloned().collect::<Vec<_>>() {
                self.invalidate_pending_autofix_source(&tab_id, pane_id, true);
            }
        }
        let target_tab_id = event_tab_id.map(str::to_string).or_else(|| {
            self.tab_sessions.iter().find_map(|(tab_id, tab)| {
                let (turn_matches, state_matches) = autofix_pane_matches(tab, pane_id);
                (turn_matches || state_matches).then(|| tab_id.clone())
            })
        });
        let Some(target_tab_id) = target_tab_id else {
            return;
        };
        let Some(tab) = self.tab_sessions.get(&target_tab_id) else {
            return;
        };
        let (turn_matches, state_matches) = autofix_pane_matches(tab, pane_id);

        if turn_matches {
            self.request_background_turn_cancel_for_tab(&target_tab_id);
        } else if state_matches {
            let tab = self.tab_mut(&target_tab_id);
            if tab.autofix.pane_id.as_deref() == Some(pane_id) {
                tab.autofix.pane_id = None;
                tab.autofix.armed_at = None;
            }
            self.emit_autofix_state_cleared(&target_tab_id);
        }
    }

    pub(super) fn emit_autofix_state_cleared(&mut self, target_tab_id: &str) {
        self.tab_mut(target_tab_id).autofix.admitted_diagnostic = None;
        // `cleared` carries no pane info — C++ clears its
        // `lastErrorSessionId` based on the state alone. Reusing the
        // `Idle` snapshot means a subsequent tab switch re-emits a
        // clean state rather than something stale.
        // Also drop any pending trigger-echo gate: once we're back to
        // Idle there's no state to protect, and leaving the pane
        // armed would silently swallow the next real prompt-start.
        self.tab_mut(target_tab_id).autofix.trigger_echo_pane = None;
        // Clearing the bar also ends any "pending review" result, so the
        // pane_open handler won't resurrect a Review hint after a dismiss /
        // exit-0 / Esc. (Completion sets `suggested_pane_id` and surfaces
        // via `emit_autofix_state_result`, never through here.)
        self.tab_mut(target_tab_id).autofix.suggested_pane_id = None;
        self.set_bar_snapshot(target_tab_id, AutofixBarSnapshot::Idle);
    }

    /// Store a fresh bar snapshot on the target tab and, if that tab is
    /// currently active, forward it to WT so the bottom bar updates.
    pub(super) fn set_bar_snapshot(&mut self, target_tab_id: &str, snapshot: AutofixBarSnapshot) {
        if matches!(snapshot, AutofixBarSnapshot::Idle) {
            self.tab_mut(target_tab_id).autofix.detected_offer = None;
        }
        self.tab_mut(target_tab_id).autofix.bar_snapshot = snapshot.clone();
        if target_tab_id == self.active_tab_key() {
            send_bar_event(&snapshot, Some(target_tab_id));
        }
    }
}

/// Build and send an `autofix_state` protocol event from a cached bar
/// snapshot. Used by both fresh state transitions (active tab) and the
/// tab_changed re-emit path. Field shape mirrors what C++
/// `OnAutofixStateChanged` consumes.
pub(super) fn send_bar_event(snapshot: &AutofixBarSnapshot, tab_id: Option<&str>) {
    let mut evt = match snapshot {
        AutofixBarSnapshot::Idle => serde_json::json!({
            "type": "event",
            "method": "autofix_state",
            "params": { "state": "cleared" }
        }),
        AutofixBarSnapshot::Detected {
            pane_id,
            summary,
            hotkey_hint,
        } => serde_json::json!({
            "type": "event",
            "method": "autofix_state",
            "params": {
                "state": "detected",
                "pane_id": pane_id,
                "summary": summary,
                "hotkey_hint": hotkey_hint,
            }
        }),
        AutofixBarSnapshot::Pending { pane_id, summary } => serde_json::json!({
            "type": "event",
            "method": "autofix_state",
            "params": {
                "state": "pending",
                "pane_id": pane_id,
                "summary": summary,
            }
        }),
        AutofixBarSnapshot::Review {
            pane_id,
            hotkey_hint,
        } => serde_json::json!({
            "type": "event",
            "method": "autofix_state",
            "params": {
                "state": "review",
                "pane_id": pane_id,
                "hotkey_hint": hotkey_hint,
            }
        }),
    };
    // Tag with tab_id so C++ routes the bottom-bar update to the right
    // tab's AgentPaneContent (window-level bar reflects active tab's
    // autofix state). Without this, the event fans out and a non-active
    // tab's autofix would clobber the bar.
    if let Some(t) = tab_id {
        if let Some(params) = evt.get_mut("params").and_then(|v| v.as_object_mut()) {
            params.insert(
                "tab_id".to_string(),
                serde_json::Value::String(t.to_string()),
            );
        }
    }
    send_wt_protocol_event(evt.to_string());
}
