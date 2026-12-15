use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::app_contracts::{PermOption, PlanEntry};
use crate::commands::{CommandSpec, MovePositionSpec};

use super::input_edit::{InputEditHistory, InputHistory};
use super::{TabAutofixState, TurnState};

pub(crate) const DEFAULT_TAB_ID: &str = "0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoticeKind {
    Success,
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolCallKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    #[default]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallOutput {
    pub text: String,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallLocation {
    pub path: String,
    #[serde(default)]
    pub line: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolCallContent {
    Text(ToolCallOutput),
    Diff {
        path: String,
        #[serde(default)]
        old_text: Option<ToolCallOutput>,
        new_text: ToolCallOutput,
    },
    Terminal {
        id: String,
        #[serde(default)]
        output: Option<ToolCallOutput>,
        #[serde(default)]
        exit_code: Option<i64>,
    },
    Attachment {
        label: String,
        #[serde(default)]
        uri: Option<String>,
    },
}

/// Stable across transcript moves and cache round trips, independent of text and position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThoughtId([u8; 16]);

impl Default for ThoughtId {
    fn default() -> Self {
        Self(*uuid::Uuid::new_v4().as_bytes())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ChatMessage {
    User(String),
    Agent(String),
    /// ACP-provided reasoning, retained in transcript order independently of answers.
    Thought {
        #[serde(default)]
        id: ThoughtId,
        text: String,
        #[serde(default)]
        expanded: bool,
        /// Replay does not provide phase timing.
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    /// Legacy untyped system message retained for persisted chat compatibility.
    System(String),
    Notice {
        kind: NoticeKind,
        text: String,
    },
    ToolCall {
        id: String,
        title: String,
        status: String,
        #[serde(default)]
        kind: ToolCallKind,
        /// Bounded, verbatim search input, independent of the provider's short title.
        #[serde(default)]
        query: Option<ToolCallOutput>,
        /// Concise path/command hint pulled from the ACP tool call's
        /// `locations` or summarized `raw_input`. `None` when no useful
        /// target was reported or the title already states it verbatim.
        location: Option<String>,
        /// True when `location` is a shell command rather than a file path.
        /// Commands render on their own indented line below the title.
        #[serde(default)]
        location_is_command: bool,
        /// Working directory reported by the Agent for an execute tool.
        #[serde(default)]
        cwd: Option<String>,
        /// Bounded text reported through ACP tool-call content/raw output.
        #[serde(default)]
        output: Option<ToolCallOutput>,
        /// Process exit code, only when explicitly reported by the Agent.
        #[serde(default)]
        exit_code: Option<i64>,
        /// Standard ACP tool content, retained for expanded details.
        #[serde(default)]
        content: Vec<ToolCallContent>,
        /// All standard ACP locations, including optional line numbers.
        #[serde(default)]
        locations: Vec<ToolCallLocation>,
    },
    Plan(Vec<PlanEntry>),
    Error(String),
    /// Informational WT event surfaced inline in the chat (e.g. shell exit
    /// codes, OSC sequences). Distinct from `Error` so we can theme it
    /// differently and skip autofix wiring.
    AgentEvent(String),
    /// "Intelligent Terminal uses AI." disclaimer.
    /// Pushed on every agent-pane startup,
    /// no persistence gating — getting cleared by the next turn is fine,
    /// the next pane startup re-pushes it.
    Disclaimer,
}

impl ChatMessage {
    pub fn success(text: impl Into<String>) -> Self {
        Self::Notice {
            kind: NoticeKind::Success,
            text: text.into(),
        }
    }

    pub fn info(text: impl Into<String>) -> Self {
        Self::Notice {
            kind: NoticeKind::Info,
            text: text.into(),
        }
    }

    pub fn warning(text: impl Into<String>) -> Self {
        Self::Notice {
            kind: NoticeKind::Warning,
            text: text.into(),
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self::Notice {
            kind: NoticeKind::Error,
            text: text.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompletedTurn {
    pub prompt: String,
    #[serde(default)]
    pub details: crate::transcript_entities::Entities<ChatMessage>,
    /// Whether the turn's `details` are visible in the UI. Tab to select +
    /// Enter to toggle. Default false (collapsed) so history stays compact.
    #[serde(default)]
    pub expanded: bool,
    /// Trailing inline status marker rendered in DIM next to the turn's
    /// first content line (e.g. "(canceled)" / "→ executed: Run Get-Date").
    /// Set when the user dismisses or executes a recommendation card, or
    /// cancels a mid-stream turn — `None` for normal chat turns.
    #[serde(default)]
    pub trailing_marker: Option<String>,
}

#[derive(Clone, Copy)]
pub(super) struct RawActivePresentation {
    prompt_id: u64,
    has_user_prompt: bool,
}

pub(super) struct MarkdownSelectionHold {
    active: Option<RawActivePresentation>,
    completed_turn: Option<usize>,
    was_following: bool,
    // Queue dispatch may reset ordinary scrolling before this selection is released.
    reading_position: Option<ChatReadingPosition>,
}

/// Maximum displayed characters for a collapsed turn header preview.
/// Picked so the `▶ > <preview>…` row stays well under a typical 120-col
/// wrap width even after the chevron + prompt prefix; longer prompts get
/// truncated with a trailing ellipsis.
const COLLAPSED_PROMPT_PREVIEW_CHARS: usize = 80;

/// Build the single-line preview shown in a collapsed `CompletedTurn`
/// header. Takes the first non-blank line of the prompt and clips it to
/// `COLLAPSED_PROMPT_PREVIEW_CHARS`. Multi-line prompts (system prompts,
/// pasted blocks, etc.) collapse to one row instead of wrapping over
/// dozens of lines in the chat scrollback.
pub fn collapsed_prompt_preview(text: &str) -> String {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let mut iter = first_line.chars();
    let mut out: String = (&mut iter).take(COLLAPSED_PROMPT_PREVIEW_CHARS).collect();
    // Append ellipsis if the prompt has more content than the preview
    // covered — either the first line itself was longer, or there are
    // additional non-empty lines below.
    let truncated = iter.next().is_some()
        || text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .nth(1)
            .is_some();
    if truncated {
        out.push('…');
    }
    out
}

fn replay_user_request(text: &str) -> &str {
    const DELIMITER: &str = "## User Request\n";
    text.rsplit_once(DELIMITER)
        .map(|(_, request)| request.trim())
        .filter(|request| !request.is_empty())
        .unwrap_or_else(|| text.trim())
}

pub struct PermissionState {
    pub tool_call_id: String,
    /// Fallback single-line text used when the panel cannot fit a full card.
    pub description: String,
    /// The agent's unmodified tool-call title.
    pub title: String,
    /// Locale-neutral icon derived from ACP `ToolKind`.
    pub kind_label: Option<String>,
    /// Concrete path, command, or URL shown in the full permission card.
    pub target: Option<String>,
    /// True when `target` is a shell command rather than a file path.
    pub target_is_command: bool,
    pub options: Vec<PermOption>,
    pub selected: usize,
    pub responder: Option<tokio::sync::oneshot::Sender<String>>,
}

pub struct UserInputState {
    pub request_id: String,
    pub request: crate::agent_tools::user_input::UserInputRequest,
    pub selected: usize,
    pub input: String,
    pub cursor_pos: usize,
    pub responder:
        Option<tokio::sync::oneshot::Sender<crate::agent_tools::user_input::UserInputResponse>>,
}

pub(crate) struct ActivePromptCancellation {
    pub prompt_id: u64,
    pub token: tokio_util::sync::CancellationToken,
    pub session_id: Option<String>,
    pub attachment_valid: bool,
}

impl UserInputState {
    pub fn selection_count(&self) -> usize {
        self.request.choices.len() + usize::from(self.request.allow_freeform)
    }

    pub fn freeform_selected(&self) -> bool {
        self.request.allow_freeform && self.selected == self.request.choices.len()
    }

    pub fn insert_input_char(&mut self, character: char) {
        super::input_edit::TextEditor::new(&mut self.input, &mut self.cursor_pos)
            .insert_char(character);
    }

    pub fn delete_before_cursor(&mut self) {
        super::input_edit::TextEditor::new(&mut self.input, &mut self.cursor_pos)
            .delete_before_cursor();
    }

    pub fn delete_at_cursor(&mut self) {
        super::input_edit::TextEditor::new(&mut self.input, &mut self.cursor_pos)
            .delete_at_cursor();
    }

    pub fn move_cursor_left(&mut self) {
        super::input_edit::TextEditor::new(&mut self.input, &mut self.cursor_pos).move_left();
    }

    pub fn move_cursor_right(&mut self) {
        super::input_edit::TextEditor::new(&mut self.input, &mut self.cursor_pos).move_right();
    }

    pub fn move_cursor_word_left(&mut self) {
        super::input_edit::TextEditor::new(&mut self.input, &mut self.cursor_pos).move_word_left();
    }

    pub fn move_cursor_word_right(&mut self) {
        super::input_edit::TextEditor::new(&mut self.input, &mut self.cursor_pos).move_word_right();
    }

    pub fn move_cursor_home(&mut self) {
        super::input_edit::TextEditor::new(&mut self.input, &mut self.cursor_pos).move_home();
    }

    pub fn move_cursor_end(&mut self) {
        super::input_edit::TextEditor::new(&mut self.input, &mut self.cursor_pos).move_end();
    }

    pub fn delete_word_before_cursor(&mut self) {
        super::input_edit::TextEditor::new(&mut self.input, &mut self.cursor_pos)
            .delete_word_before_cursor();
    }
}

impl PermissionState {
    /// Index of the first "allow" option, used by the `y` quick-key and the
    /// `[Y]` button label.
    pub fn allow_index(&self) -> Option<usize> {
        self.options.iter().position(PermOption::is_allow)
    }

    /// Index of the first "reject" option, used by the `n` quick-key and the
    /// `[N]` button label.
    pub fn reject_index(&self) -> Option<usize> {
        self.options.iter().position(PermOption::is_reject)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum RecommendationFocus {
    #[default]
    Button,
    Input,
}

/// Single-axis scroll cursor. All mutations go through methods so callers
/// don't reinvent saturating-math; the upper bound `max` is established by
/// the layout/render pass once total content height is known and re-clamps
/// on every frame.
///
/// `by` deliberately does NOT clamp to `max` — the bound may be stale at
/// input time (the lazy chat build only learns `max` after exhausting
/// history). Rendering clamps and retries in the same frame when it discovers
/// that the requested offset exceeds the real history.
#[derive(Debug, Default, Clone, Copy)]
pub struct Scroll {
    pub offset: usize,
    pub max: usize,
}

#[derive(Debug, Default)]
struct CompletedTurnHeightCache {
    wrap_width: usize,
    turn_count: usize,
    heights: Vec<Option<usize>>,
    known_height_sum: usize,
    known_height_count: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct CompletedTurnViewportAnchor {
    pub index: usize,
    pub row: usize,
    pub row_offset: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ChatReadingPosition {
    // The next completed-turn index denotes the active transcript. Message
    // indices are remapped when messages are removed or the transcript is captured.
    pub turn_index: usize,
    pub message_index: Option<usize>,
    pub row_offset: usize,
    pub scroll_offset: usize,
    // UTF-8 source boundary in this thought, independent of wrapping or head retention.
    pub thought_source: Option<(ThoughtId, usize)>,
}

type SelectionBlocks = (
    Vec<std::sync::Arc<crate::transcript_selection::Block>>,
    Vec<Option<usize>>,
);

type ActiveSelectionBlock = (
    (u64, usize, bool, usize),
    std::sync::Arc<crate::transcript_selection::Block>,
);

#[derive(Debug, Default)]
pub(crate) struct CompletedTurnLayoutState {
    height_cache: RefCell<CompletedTurnHeightCache>,
    visible_anchors: Vec<CompletedTurnViewportAnchor>,
    viewport_anchor: Option<CompletedTurnViewportAnchor>,
    selection_blocks: RefCell<std::collections::HashMap<usize, (usize, u64, SelectionBlocks)>>,
}

impl CompletedTurnHeightCache {
    fn clear(&mut self) {
        *self = Self::default();
    }

    fn sync(&mut self, wrap_width: usize, turn_count: usize) {
        if self.wrap_width != wrap_width || turn_count < self.turn_count {
            self.wrap_width = wrap_width;
            self.heights.clear();
            self.known_height_sum = 0;
            self.known_height_count = 0;
        }
        self.turn_count = turn_count;
        self.heights.resize(turn_count, None);
    }

    fn get(&mut self, index: usize, wrap_width: usize, turn_count: usize) -> Option<usize> {
        self.sync(wrap_width, turn_count);
        self.heights.get(index).copied().flatten()
    }

    fn set(&mut self, index: usize, height: usize, wrap_width: usize, turn_count: usize) {
        self.sync(wrap_width, turn_count);
        if let Some(entry) = self.heights.get_mut(index) {
            if let Some(previous) = entry.replace(height) {
                self.known_height_sum = self
                    .known_height_sum
                    .saturating_sub(previous)
                    .saturating_add(height);
            } else {
                self.known_height_sum = self.known_height_sum.saturating_add(height);
                self.known_height_count = self.known_height_count.saturating_add(1);
            }
        }
    }

    fn invalidate(&mut self, index: usize) {
        if let Some(entry) = self.heights.get_mut(index) {
            if let Some(height) = entry.take() {
                self.known_height_sum = self.known_height_sum.saturating_sub(height);
                self.known_height_count = self.known_height_count.saturating_sub(1);
            }
        }
    }

    fn estimated_total(&mut self, wrap_width: usize, turn_count: usize) -> usize {
        self.sync(wrap_width, turn_count);
        if self.known_height_count == 0 {
            return turn_count;
        }
        let average_height = self
            .known_height_sum
            .saturating_add(self.known_height_count - 1)
            / self.known_height_count;
        self.known_height_sum.saturating_add(
            turn_count
                .saturating_sub(self.known_height_count)
                .saturating_mul(average_height),
        )
    }
}

impl Scroll {
    pub fn by(&mut self, delta: isize) {
        self.offset = if delta >= 0 {
            self.offset.saturating_add(delta as usize)
        } else {
            self.offset.saturating_sub(delta.unsigned_abs())
        };
    }

    /// Jump to an absolute offset, clamped to current `max`. Only meaningful
    /// after `max` has been set this frame.
    pub fn set(&mut self, offset: usize) {
        self.offset = offset.min(self.max);
    }

    pub fn set_max(&mut self, max: usize) {
        self.max = max;
        if self.offset > max {
            self.offset = max;
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

pub(crate) struct PendingTerminalActionProposal {
    pub proposal_id: String,
    pub session_id: String,
    pub prompt_id: u64,
    pub is_autofix: bool,
    pub recommendations: super::RecommendationSet,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum ConfigPickerState {
    #[default]
    Closed,
    Options {
        selected: usize,
    },
    Values {
        option_id: String,
        selected: usize,
        parent_selected: Option<usize>,
    },
}

impl ConfigPickerState {
    pub fn is_open(&self) -> bool {
        !matches!(self, Self::Closed)
    }

    pub fn selected(&self) -> usize {
        match self {
            Self::Closed => 0,
            Self::Options { selected } | Self::Values { selected, .. } => *selected,
        }
    }

    pub fn option_id(&self) -> Option<&str> {
        match self {
            Self::Values { option_id, .. } => Some(option_id),
            _ => None,
        }
    }

    pub fn reconcile(&mut self, options: &[crate::app_contracts::AcpSessionConfigOption]) {
        let next = match std::mem::take(self) {
            Self::Closed => Self::Closed,
            Self::Options { selected } if !options.is_empty() => Self::Options {
                selected: selected.min(options.len() - 1),
            },
            Self::Values {
                option_id,
                selected,
                parent_selected,
            } => {
                let value_count = options
                    .iter()
                    .find(|option| option.id == option_id)
                    .map(|option| option.values.len());
                match value_count {
                    Some(value_count) if value_count > 0 => Self::Values {
                        option_id,
                        selected: selected.min(value_count - 1),
                        parent_selected,
                    },
                    _ => parent_selected
                        .filter(|_| !options.is_empty())
                        .map(|selected| Self::Options {
                            selected: selected.min(options.len() - 1),
                        })
                        .unwrap_or(Self::Closed),
                }
            }
            Self::Options { .. } => Self::Closed,
        };
        *self = next;
    }
}

/// Everything that conceptually belongs to one tab's conversation: the
/// message history, the streaming buffer of the in-flight prompt, the
/// pending tool calls, the recommendations panel state, etc.
///
/// `App` holds a `HashMap<TabId, TabSession>` and a `tab_id` pointing at
/// the currently focused entry. Renderers read via `app.current_tab()`;
/// event handlers route updates to the relevant `TabSession` rather than
/// mutating shared `App` fields.
#[derive(Default)]
pub struct TabSession {
    pub(crate) pending_queue_action: Option<u64>,
    pub(super) prompt_queue: super::prompt_queue::PromptQueue,
    pub(super) pending_autofix_captures: VecDeque<super::prompt_queue::QueuedRequest>,
    pub(crate) last_telemetry_session_id: Option<String>,
    pub(crate) telemetry_observation: Option<(String, uuid::Uuid)>,
    pub(crate) pending_telemetry_observation: Option<(String, uuid::Uuid)>,
    pub(crate) telemetry_model_pending: Option<(String, uuid::Uuid)>,
    /// Per-tab autofix state machine (see `TabAutofixState`).
    pub autofix: TabAutofixState,
    pub(crate) pending_terminal_action_proposal: Option<PendingTerminalActionProposal>,
    pub(crate) active_direct_proposal_id: Option<String>,
    pub usage: Option<crate::usage::UsageSnapshot>,
    pub usage_staleness: crate::usage::UsageStaleness,

    // Conversation history
    pub messages: crate::transcript_entities::Entities<ChatMessage>,
    pub completed_turns: crate::transcript_entities::Entities<CompletedTurn>,
    pub(crate) transcript_epoch: u64,
    pub(crate) selected_raw_messages: HashSet<crate::transcript_entities::EntityId>,
    pub(crate) selected_markdown_messages: std::collections::HashMap<
        crate::transcript_entities::EntityId,
        (u64, std::sync::Arc<crate::transcript_selection::Block>),
    >,
    pub(crate) active_selection_blocks: RefCell<
        std::collections::HashMap<crate::transcript_entities::EntityId, ActiveSelectionBlock>,
    >,
    pub(crate) recommendation_entity: crate::transcript_entities::EntityId,
    pub(crate) welcome_entity: crate::transcript_entities::EntityId,
    pub(super) promoted_prompt: Option<crate::transcript_entities::EntityId>,
    pub(crate) agent_markdown: std::cell::RefCell<super::agent_markdown::AgentMarkdownCache>,
    pub(super) last_raw_active_presentation: Option<RawActivePresentation>,
    pub(super) markdown_selection_hold: Option<MarkdownSelectionHold>,
    /// UI-only disclosure state keyed by the ACP session's tool-call IDs.
    pub(crate) expanded_completed_tool_calls: HashSet<String>,
    pub(crate) active_tool_viewport_anchor: Option<(String, u16)>,
    pub(crate) chat_reading_position: Option<ChatReadingPosition>,
    pub(crate) completed_turn_layout: CompletedTurnLayoutState,
    /// Latched after the first prompt or session/load. A pre-warmed session/new
    /// alone must not become resumable; `/clear` keeps the same session resumable.
    pub has_meaningful_conversation: bool,
    /// Preserves whether the current session is resumable while a replacement
    /// `session/load` is in flight so a failed load can roll back cleanly.
    pub(crate) meaningful_conversation_before_load: Option<bool>,
    /// Tab/Shift+Tab selects a past turn (most recent first). Enter then
    /// toggles `CompletedTurn.expanded`. None means no selection — Enter
    /// goes to the input/prompt path as before.
    pub selected_completed_turn_idx: Option<usize>,
    /// Set when keyboard navigation changes the completed-turn selection.
    /// The chat render pass consumes it after adjusting scroll just enough to
    /// reveal the selected turn.
    pub completed_turn_selection_visible_pending: bool,
    pub chat_scroll: Scroll,

    // Session replay state. These buffers are used only while loading_session
    // is true and never share storage with a live turn.
    pub replay_agent_buffer: String,
    pub replay_user_buffer: String,
    /// ACP message id for `replay_user_buffer`. Chunks with the same id belong
    /// to one user message; an id change is a turn boundary even when the
    /// preceding turn produced only an out-of-band recommendation card.
    pub replay_user_message_id: Option<String>,
    /// True between the inbound `load_session` event and the
    /// `SessionAttached` event that closes out the ACP `session/load`
    /// call. While set, session/update chunk handlers accept chunks
    /// even though no `TurnState::Submitted` was created for the
    /// replay — `turn` stays Idle through the load.
    pub loading_session: bool,
    /// The session id we're currently loading into this tab, set when
    /// `loading_session` flips to true. The `SessionAttached` handler
    /// closes the replay window only when an attach event arrives whose
    /// `session_id` matches this value — otherwise an unrelated
    /// `SessionAttached` (e.g. the helper's bootstrap `session/new`
    /// that completed while a Plan-C `--initial-load-session-id` was
    /// still being processed) would prematurely flip `loading_session`
    /// off and the agent's replay chunks would be dropped at the chunk
    /// handlers' `if !loading_session { return; }` gate.
    pub loading_target_session_id: Option<String>,
    // Explicit per-turn lifecycle. Source of truth in the new state machine
    // (see `doc/specs/turn-state-refactor.md`).
    pub turn: TurnState,
    pub(crate) active_prompt_cancellation: Option<ActivePromptCancellation>,
    pub activity_frame: usize,
    /// Local clock for the latest thought block; never serialized or shared across tabs.
    pub(crate) streaming_thought: Option<std::time::Instant>,
    /// Typewriter reveal cursor for the current assistant-text item.
    pub reveal_chars: usize,
    pub timing_note: Option<String>,
    pub selection_visible_pending: bool,

    // Blocking action queues
    /// FIFO of pending permission requests for this session. The front
    /// entry is the one currently rendered and accepting keys; the rest
    /// queue up.
    pub permission: VecDeque<PermissionState>,
    /// FIFO of blocking clarification requests from the session MCP tool.
    pub user_input: VecDeque<UserInputState>,
    // Recommendation card UI focus (the set itself lives on
    // `turn.recommendations()`).
    pub selected_recommendation: usize,
    pub selected_button: usize,
    pub recommendation_focus: RecommendationFocus,
    pub rec_scroll: Scroll,
    pub rec_viewport_height: u16,

    /// Last value the helper published for this tab in a
    /// `set_agent_chip_target` event.
    pub last_emitted_chip_override: Option<String>,

    // Input editor state — per-tab so each tab keeps its own draft text,
    // cursor, and slash-command popup across switches.
    pub input: String,
    pub cursor_pos: usize,
    pub(super) input_history: InputHistory,
    pub(super) input_edits: InputEditHistory,
    pub(crate) input_all_selected: bool,
    /// Preferred display column, valid only for the same input-box width.
    pub(super) input_vertical_goal: Option<(u16, usize)>,
    pub(crate) attachments: super::attachments::PendingAttachments,
    /// True while a host-triggered paste is reading the clipboard on a
    /// blocking worker.
    pub paste_pending: bool,
    /// Monotonic generation for async clipboard paste.
    pub paste_generation: u64,
    /// Recomputed on every input mutation. Empty when not in
    /// command-prefix mode.
    pub command_popup_candidates: Vec<&'static CommandSpec>,
    /// Position candidates shown after `/move `.
    pub move_position_candidates: Vec<&'static MovePositionSpec>,
    /// Index into whichever popup candidate list is active.
    pub command_popup_selected: usize,

    // Filled in Milestone 2 once each tab has its own ACP SessionId.
    #[allow(dead_code)]
    pub session_id: Option<String>,
    pub(crate) reattached_session_id: Option<String>,
    pub(crate) restore_identity: Option<crate::telemetry::RestoreIdentity>,

    /// Per-pane ACP model override, set by the `/model` picker.
    pub model_override: Option<String>,
    /// True while the `/model` picker modal is up for this tab.
    pub model_picker_open: bool,
    /// Highlighted row in the open model picker.
    pub model_picker_selected: usize,
    /// Navigation state for the ACP session configuration picker.
    pub config_picker: ConfigPickerState,
    /// Config option currently awaiting a `session/set_config_option` response.
    pub config_pending_id: Option<String>,
    /// The pending config option is the provider-native Yolo channel, so no
    /// prompt may start until its provider acknowledgement arrives.
    pub native_yolo_config_pending: bool,
    /// True while the `/agent` picker is open for this tab.
    pub agent_picker_open: bool,
    /// Highlighted row in `App::available_agents`.
    pub agent_picker_selected: usize,

    // agent session view (`/sessions`) — per-tab so each WT tab keeps
    // its own open/closed state and selected row across tab switches.
    pub current_view: View,
    pub agents_list_state: ratatui::widgets::ListState,
    pub agents_view: AgentsViewState,

    // "Does this tab want the agent pane visible?" — per-tab user intent.
    pub pane_open: bool,
    pub copy_on_select: bool,
    /// Transient position override for this tab's agent pane.
    pub agent_pane_position: Option<&'static str>,

    /// Pre-entry pane visibility, remembered when the user opens the
    /// session-management (Agents) view.
    pub agents_view_prev_pane_open: Option<bool>,
}

impl TabSession {
    const MAX_STREAMING_THOUGHT_CHARS: usize = 4000;

    pub(crate) fn is_reattached_session(&self) -> bool {
        self.reattached_session_id().is_some()
    }

    pub(crate) fn restore_identity(&self) -> Option<crate::telemetry::RestoreIdentity> {
        self.reattached_session_id().and(self.restore_identity)
    }

    pub(crate) fn reattached_session_id(&self) -> Option<&str> {
        self.reattached_session_id
            .as_deref()
            .filter(|id| self.session_id.as_deref() == Some(*id))
    }

    /// Returns the ACP session id only after the conversation is worth restoring.
    pub(crate) fn resumable_session_id(&self) -> Option<&str> {
        self.has_meaningful_conversation.then_some(
            self.loading_target_session_id
                .as_deref()
                .or(self.session_id.as_deref()),
        )?
    }

    pub(crate) fn set_prompt_cancellation(
        &mut self,
        prompt_id: u64,
        token: tokio_util::sync::CancellationToken,
    ) {
        self.active_prompt_cancellation = Some(ActivePromptCancellation {
            prompt_id,
            token,
            session_id: self.session_id.clone(),
            attachment_valid: true,
        });
    }

    pub(crate) fn can_attach_prompt_session(&self, prompt_id: u64, session_id: &str) -> bool {
        self.active_prompt_cancellation
            .as_ref()
            .is_some_and(|active| {
                active.prompt_id == prompt_id
                    && active.attachment_valid
                    && active
                        .session_id
                        .as_deref()
                        .is_none_or(|known| known == session_id)
            })
    }

    pub(crate) fn bind_active_prompt_session(&mut self, prompt_id: u64, session_id: &str) {
        if let Some(active) = self.active_prompt_cancellation.as_mut().filter(|active| {
            active.prompt_id == prompt_id && active.attachment_valid && active.session_id.is_none()
        }) {
            active.session_id = Some(session_id.to_string());
        }
    }

    pub(crate) fn invalidate_active_prompt_attachment(&mut self) {
        if let Some(active) = self.active_prompt_cancellation.as_mut() {
            active.attachment_valid = false;
        }
    }

    pub(crate) fn cancel_active_prompt(&self, prompt_id: u64) {
        if let Some(active) = self
            .active_prompt_cancellation
            .as_ref()
            .filter(|active| active.prompt_id == prompt_id)
        {
            active.token.cancel();
        }
    }

    pub(crate) fn active_prompt_matches_session(&self, prompt_id: u64, session_id: &str) -> bool {
        self.active_prompt_cancellation
            .as_ref()
            .is_some_and(|active| {
                active.prompt_id == prompt_id && active.session_id.as_deref() == Some(session_id)
            })
    }

    pub(crate) fn finish_active_prompt(&mut self, prompt_id: u64) {
        if self
            .active_prompt_cancellation
            .as_ref()
            .is_some_and(|active| active.prompt_id == prompt_id)
        {
            self.active_prompt_cancellation = None;
        }
    }

    pub(crate) fn cached_completed_turn_height(
        &self,
        index: usize,
        wrap_width: usize,
    ) -> Option<usize> {
        self.completed_turn_layout.height_cache.borrow_mut().get(
            index,
            wrap_width,
            self.completed_turns.len(),
        )
    }

    pub(crate) fn cache_completed_turn_height(
        &self,
        index: usize,
        wrap_width: usize,
        height: usize,
    ) {
        self.completed_turn_layout.height_cache.borrow_mut().set(
            index,
            height,
            wrap_width,
            self.completed_turns.len(),
        );
    }

    pub(crate) fn invalidate_completed_turn_height(&self, index: usize) {
        self.completed_turn_layout
            .selection_blocks
            .borrow_mut()
            .remove(&index);
        self.completed_turn_layout
            .height_cache
            .borrow_mut()
            .invalidate(index);
    }

    pub(crate) fn cached_active_selection_block(
        &self,
        index: usize,
        width: usize,
        streaming: bool,
        source_bytes: usize,
    ) -> Option<std::sync::Arc<crate::transcript_selection::Block>> {
        let revision = self.messages.revision(index)?;
        self.active_selection_blocks
            .borrow()
            .get(&revision.id)
            .filter(|(key, _)| *key == (revision.version, width, streaming, source_bytes))
            .map(|(_, block)| block.clone())
    }

    pub(crate) fn cached_selection_blocks(
        &self,
        index: usize,
        width: usize,
    ) -> Option<SelectionBlocks> {
        self.completed_turn_layout
            .selection_blocks
            .borrow()
            .get(&index)
            .filter(|(cached_width, version, _)| {
                *cached_width == width
                    && self
                        .completed_turns
                        .revision(index)
                        .is_some_and(|revision| revision.version == *version)
            })
            .map(|(_, _, blocks)| blocks.clone())
    }

    pub(crate) fn cache_selection_blocks(
        &self,
        index: usize,
        width: usize,
        blocks: Vec<std::sync::Arc<crate::transcript_selection::Block>>,
        origins: Vec<Option<usize>>,
    ) {
        self.completed_turn_layout
            .selection_blocks
            .borrow_mut()
            .insert(
                index,
                (
                    width,
                    self.completed_turns
                        .revision(index)
                        .map_or(0, |revision| revision.version),
                    (blocks, origins),
                ),
            );
    }

    pub(crate) fn held_completed_turn(&self) -> Option<usize> {
        self.markdown_selection_hold
            .as_ref()
            .and_then(|held| held.completed_turn)
    }

    pub(crate) fn pin_transcript_reading_position(&mut self, position: ChatReadingPosition) {
        if let Some(held) = &mut self.markdown_selection_hold {
            held.was_following = false;
            held.reading_position = Some(position);
        }
        self.chat_scroll.offset = position.scroll_offset;
        self.chat_scroll.max = self.chat_scroll.max.max(position.scroll_offset);
        self.chat_reading_position = Some(position);
    }

    pub(crate) fn estimated_completed_turn_height(&self, wrap_width: usize) -> usize {
        self.completed_turn_layout
            .height_cache
            .borrow_mut()
            .estimated_total(wrap_width, self.completed_turns.len())
    }

    pub(crate) fn completed_turn_viewport_anchor(&self) -> Option<CompletedTurnViewportAnchor> {
        self.completed_turn_layout.viewport_anchor
    }

    pub(crate) fn finish_completed_turn_layout(
        &mut self,
        visible_anchors: Vec<CompletedTurnViewportAnchor>,
    ) {
        self.completed_turn_layout.visible_anchors = visible_anchors;
        self.completed_turn_layout.viewport_anchor = None;
    }

    pub(crate) fn clear_completed_turns(&mut self) {
        self.transcript_epoch = self
            .transcript_epoch
            .checked_add(1)
            .expect("transcript epoch exhausted");
        self.selected_raw_messages.clear();
        self.selected_markdown_messages.clear();
        self.completed_turns.clear();
        self.agent_markdown.get_mut().clear();
        self.last_raw_active_presentation = None;
        self.markdown_selection_hold = None;
        self.expanded_completed_tool_calls.clear();
        self.active_tool_viewport_anchor = None;
        self.chat_reading_position = None;
        self.completed_turn_layout = CompletedTurnLayoutState::default();
    }

    pub(crate) fn begin_agent_markdown_frame(&mut self, enabled: bool, allow_publication: bool) {
        if self
            .agent_markdown
            .get_mut()
            .set_enabled(enabled, allow_publication)
        {
            self.completed_turn_layout.height_cache.get_mut().clear();
            self.completed_turn_layout
                .selection_blocks
                .get_mut()
                .clear();
        }
        self.agent_markdown.get_mut().begin_frame();
        for index in self.agent_markdown.get_mut().poll(allow_publication) {
            self.invalidate_completed_turn_height(index);
        }
    }

    pub(crate) fn sync_markdown_selection(&mut self, _enabled: bool, selecting: bool) {
        if selecting {
            if self.markdown_selection_hold.is_none() {
                self.markdown_selection_hold = Some(MarkdownSelectionHold {
                    active: self.last_raw_active_presentation,
                    completed_turn: None,
                    was_following: self.chat_scroll.offset == 0,
                    reading_position: self.chat_reading_position,
                });
            }
        } else if let Some(held) = self.markdown_selection_hold.take() {
            if let Some(index) = held.completed_turn {
                self.invalidate_completed_turn_height(index);
            }
        }
    }

    pub(crate) fn holds_markdown_selection(&self) -> bool {
        self.markdown_selection_hold.is_some()
    }

    pub(crate) fn markdown_reading_position(&self) -> Option<ChatReadingPosition> {
        self.markdown_selection_hold
            .as_ref()
            .and_then(|held| held.reading_position)
            .or(self.chat_reading_position)
    }

    pub(crate) fn held_active_prompt(&self, index: usize) -> Option<bool> {
        self.markdown_selection_hold
            .as_ref()
            .filter(|held| held.completed_turn == Some(index))
            .and_then(|held| held.active)
            .map(|active| active.has_user_prompt)
    }

    pub(crate) fn record_raw_active_presentation(&mut self, visible: bool) {
        self.last_raw_active_presentation = if visible && self.turn.is_in_flight() {
            self.turn
                .prompt_id()
                .map(|prompt_id| RawActivePresentation {
                    prompt_id,
                    has_user_prompt: self
                        .messages
                        .iter()
                        .any(|message| matches!(message, ChatMessage::User(_))),
                })
        } else {
            None
        };
    }

    pub(crate) fn end_agent_markdown_frame(&mut self) {
        for index in self.agent_markdown.get_mut().end_frame() {
            self.invalidate_completed_turn_height(index);
        }
    }

    pub(crate) fn prepare_completed_markdown(&self, index: usize, width: usize) {
        let Some(turn) = self.completed_turns.get(index) else {
            return;
        };
        let mut cache = self.agent_markdown.borrow_mut();
        if turn.expanded {
            cache.request_versioned(
                Some(index),
                width,
                turn.details.iter().filter_map(|message| match message {
                    ChatMessage::Agent(text) => Some(text.as_str()),
                    _ => None,
                }),
                turn.details
                    .iter()
                    .enumerate()
                    .filter(|(_, message)| matches!(message, ChatMessage::Agent(_)))
                    .filter_map(|(index, _)| {
                        turn.details
                            .revision(index)
                            .map(|revision| (revision.id, revision.version))
                    })
                    .collect(),
            );
        } else {
            cache.touch(index);
        }
    }

    pub(crate) fn completed_markdown_lines(
        &self,
        index: usize,
        segment: usize,
        width: usize,
    ) -> Option<Vec<ratatui::text::Line<'static>>> {
        let messages = &self.completed_turns.get(index)?.details;
        let message = messages
            .iter()
            .enumerate()
            .filter(|(_, message)| matches!(message, ChatMessage::Agent(_)))
            .nth(segment)
            .map(|(index, _)| index)?;
        if let Some(block) = messages
            .revision(message)
            .and_then(|revision| self.selected_markdown_block(revision))
        {
            return Some(block.display_body_rows());
        }
        if messages
            .revision(message)
            .is_some_and(|revision| self.selected_raw_messages.contains(&revision.id))
        {
            return None;
        }
        if !self.markdown_source_matches(Some(index)) {
            return None;
        }
        self.agent_markdown
            .borrow()
            .rows(index, segment, width)
            .map(<[_]>::to_vec)
    }

    pub(crate) fn has_completed_markdown(
        &self,
        index: usize,
        segment: usize,
        width: usize,
    ) -> bool {
        let Some(messages) = self.completed_turns.get(index).map(|turn| &turn.details) else {
            return false;
        };
        let Some(revision) = messages
            .iter()
            .enumerate()
            .filter(|(_, message)| matches!(message, ChatMessage::Agent(_)))
            .nth(segment)
            .and_then(|(message, _)| messages.revision(message))
        else {
            return false;
        };
        if self.selected_markdown_block(revision).is_some() {
            return true;
        }
        !self.selected_raw_messages.contains(&revision.id)
            && self.markdown_source_matches(Some(index))
            && self
                .agent_markdown
                .borrow()
                .rows(index, segment, width)
                .is_some()
    }

    pub(crate) fn prepare_current_markdown(&self, width: usize) {
        if self.loading_session || !self.turn.accepts_new_prompt() {
            return;
        }
        self.agent_markdown.borrow_mut().request_versioned(
            None,
            width,
            self.messages.iter().filter_map(|message| match message {
                ChatMessage::Agent(text) => Some(text.as_str()),
                _ => None,
            }),
            self.messages
                .iter()
                .enumerate()
                .filter(|(_, message)| matches!(message, ChatMessage::Agent(_)))
                .filter_map(|(index, _)| {
                    self.messages
                        .revision(index)
                        .map(|revision| (revision.id, revision.version))
                })
                .collect(),
        );
    }

    pub(crate) fn current_markdown_lines(
        &self,
        message_index: usize,
        width: usize,
    ) -> Option<Vec<ratatui::text::Line<'static>>> {
        if let Some(block) = self
            .messages
            .revision(message_index)
            .and_then(|revision| self.selected_markdown_block(revision))
        {
            return Some(block.display_body_rows());
        }
        if self.loading_session
            || !self.turn.accepts_new_prompt()
            || self
                .messages
                .revision(message_index)
                .is_some_and(|revision| self.selected_raw_messages.contains(&revision.id))
        {
            return None;
        }
        let segment = self.messages[..message_index]
            .iter()
            .filter(|message| matches!(message, ChatMessage::Agent(_)))
            .count();
        if !self.markdown_source_matches(None) {
            return None;
        }
        self.agent_markdown
            .borrow()
            .current_rows(segment, width)
            .map(<[_]>::to_vec)
    }

    pub(crate) fn refresh_selected_markdown(
        &self,
        held: &mut std::collections::HashMap<
            crate::transcript_entities::EntityId,
            (u64, std::sync::Arc<crate::transcript_selection::Block>),
        >,
        width: usize,
    ) -> Result<(), super::agent_markdown::ProjectionLimit> {
        if held.is_empty() {
            return Ok(());
        }
        for messages in std::iter::once(&self.messages)
            .chain(self.completed_turns.iter().map(|turn| &turn.details))
        {
            for (index, message) in messages.iter().enumerate() {
                let Some(revision) = messages.revision(index) else {
                    continue;
                };
                let Some((version, block)) = held.get_mut(&revision.id) else {
                    continue;
                };
                if *version == revision.version {
                    continue;
                }
                let ChatMessage::Agent(source) = message else {
                    continue;
                };
                // Changed published text must be reconciled before returning to
                // the event loop, not briefly replaced by its raw Markdown.
                *block = if let Some(cached) = self.selected_markdown_block(revision) {
                    cached
                } else {
                    super::agent_markdown::project_selected_source(source, width)?
                };
                *version = revision.version;
            }
        }
        Ok(())
    }

    pub(crate) fn selected_markdown_block(
        &self,
        revision: crate::transcript_entities::Revision,
    ) -> Option<std::sync::Arc<crate::transcript_selection::Block>> {
        self.selected_markdown_messages
            .get(&revision.id)
            .filter(|(version, _)| *version == revision.version)
            .map(|(_, block)| block.clone())
    }

    pub(crate) fn markdown_source_matches(&self, turn: Option<usize>) -> bool {
        let messages = if let Some(turn) = turn {
            let Some(turn) = self.completed_turns.get(turn) else {
                return false;
            };
            &turn.details
        } else {
            &self.messages
        };
        self.agent_markdown.borrow().source_matches(
            turn,
            messages
                .iter()
                .enumerate()
                .filter(|(_, message)| matches!(message, ChatMessage::Agent(_)))
                .filter_map(|(index, _)| {
                    messages
                        .revision(index)
                        .map(|revision| (revision.id, revision.version))
                }),
        )
    }

    pub(crate) fn completed_tool_call_expanded(&self, id: &str) -> bool {
        self.expanded_completed_tool_calls.contains(id)
    }

    pub(crate) fn toggle_completed_tool_call(
        &mut self,
        turn_index: usize,
        detail_index: usize,
    ) -> bool {
        let Some(ChatMessage::ToolCall { id, .. }) = self
            .completed_turns
            .get(turn_index)
            .and_then(|turn| turn.details.get(detail_index))
        else {
            return false;
        };
        let id = id.clone();
        self.completed_turn_layout.viewport_anchor = self
            .completed_turn_layout
            .visible_anchors
            .iter()
            .copied()
            .find(|anchor| anchor.index == turn_index);
        if !self.expanded_completed_tool_calls.insert(id.clone()) {
            self.expanded_completed_tool_calls.remove(&id);
        }
        self.invalidate_completed_turn_height(turn_index);
        true
    }

    pub(crate) fn toggle_completed_tool_group(
        &mut self,
        turn_index: usize,
        first_detail_index: usize,
        detail_count: usize,
    ) -> bool {
        let Some(turn) = self.completed_turns.get(turn_index) else {
            return false;
        };
        let ids = turn
            .details
            .iter()
            .skip(first_detail_index)
            .take(detail_count)
            .filter_map(|message| match message {
                ChatMessage::ToolCall { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        if ids.len() != detail_count || ids.is_empty() {
            return false;
        }

        self.completed_turn_layout.viewport_anchor = self
            .completed_turn_layout
            .visible_anchors
            .iter()
            .copied()
            .find(|anchor| anchor.index == turn_index);
        let expand = ids
            .iter()
            .any(|id| !self.expanded_completed_tool_calls.contains(id));
        if expand {
            self.expanded_completed_tool_calls.extend(ids);
        } else {
            for id in ids {
                self.expanded_completed_tool_calls.remove(&id);
            }
        }
        self.invalidate_completed_turn_height(turn_index);
        true
    }

    pub(crate) fn toggle_all_completed_tool_calls(&mut self) -> bool {
        let tool_calls = self
            .completed_turns
            .iter()
            .flat_map(|turn| &turn.details)
            .chain(&self.messages)
            .filter_map(|message| match message {
                ChatMessage::ToolCall { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        if tool_calls.is_empty() {
            return false;
        }

        self.completed_turn_layout.viewport_anchor = self
            .completed_turn_layout
            .visible_anchors
            .iter()
            .rev()
            .copied()
            .find(|anchor| anchor.row_offset == 0);
        let expand = tool_calls
            .iter()
            .any(|id| !self.expanded_completed_tool_calls.contains(id));
        if expand {
            self.expanded_completed_tool_calls.extend(tool_calls);
        } else {
            self.expanded_completed_tool_calls.clear();
        }
        self.completed_turn_layout.height_cache.get_mut().clear();
        self.completed_turn_layout
            .selection_blocks
            .get_mut()
            .clear();
        true
    }

    pub(crate) fn toggle_active_tool_group(&mut self, start: usize, count: usize) -> bool {
        let ids = self
            .messages
            .iter()
            .skip(start)
            .take(count)
            .filter_map(|message| match message {
                ChatMessage::ToolCall { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        if ids.is_empty() || ids.len() != count {
            return false;
        }
        let expand = ids.iter().any(|id| !self.completed_tool_call_expanded(id));
        for id in ids {
            if expand {
                self.expanded_completed_tool_calls.insert(id);
            } else {
                self.expanded_completed_tool_calls.remove(&id);
            }
        }
        true
    }

    pub(crate) fn invalidate_pending_paste(&mut self) {
        self.paste_pending = false;
        self.paste_generation = self.paste_generation.wrapping_add(1);
    }

    pub fn scroll_to_bottom(&mut self) {
        self.chat_scroll.offset = 0;
        self.chat_reading_position = None;
    }

    fn can_show_turn_activity(&self) -> bool {
        self.turn.is_in_flight()
            && self.turn.recommendations().is_none()
            && self.permission.is_empty()
            && self.user_input.is_empty()
            && self
                .streaming_agent_text()
                .is_none_or(|text| text.trim().is_empty())
            && !self.messages.iter().any(|message| {
                matches!(
                    message,
                    ChatMessage::ToolCall { status, .. }
                        if status.eq_ignore_ascii_case("pending")
                            || status.eq_ignore_ascii_case("inprogress")
                            || status.eq_ignore_ascii_case("running")
                )
            })
    }

    fn has_visible_streaming_thought(&self) -> bool {
        self.streaming_thought_text()
            .is_some_and(|text| !text.trim().is_empty())
    }

    pub(crate) fn should_show_thinking(&self) -> bool {
        self.can_show_turn_activity() && !self.has_visible_streaming_thought()
    }

    /// Whether the input box is the live, enterable caret target.
    pub fn input_has_nav_focus(&self) -> bool {
        self.selected_completed_turn_idx.is_none() && self.input_can_receive_nav_focus()
    }

    pub fn input_can_receive_nav_focus(&self) -> bool {
        (self.turn.recommendations().is_none()
            || self.recommendation_focus == RecommendationFocus::Input)
            && self.permission.is_empty()
            && self.user_input.is_empty()
            && !self.paste_pending
            && !self.model_picker_open
            && !self.config_picker.is_open()
            && !self.agent_picker_open
    }

    pub fn clear_recommendations(&mut self) {
        self.selected_recommendation = 0;
        self.selected_button = 0;
        self.recommendation_focus = RecommendationFocus::Button;
        self.rec_scroll.reset();
        self.rec_viewport_height = 0;
    }

    /// The pane the "Agent" chip should be pinned to while this tab has a
    /// recommendation card with a `Send` action selected.
    pub fn compute_chip_card_target(&self) -> Option<String> {
        if self.recommendation_focus == RecommendationFocus::Input {
            return None;
        }
        let recs = self.turn.recommendations()?;
        let choice = recs.choices.get(self.selected_recommendation)?;
        if choice
            .actions
            .iter()
            .any(|action| matches!(action, crate::coordinator::RecommendedAction::Send { .. }))
        {
            return self
                .turn
                .prompt()
                .and_then(|prompt| prompt.context.target_pane_id().map(str::to_string));
        }
        None
    }

    pub fn clear_chat_history(&mut self) {
        self.transcript_epoch = self
            .transcript_epoch
            .checked_add(1)
            .expect("transcript epoch exhausted");
        self.selected_raw_messages.clear();
        self.selected_markdown_messages.clear();
        self.active_selection_blocks.get_mut().clear();
        let cancellation_barrier = match &self.turn {
            TurnState::Submitted(prompt)
            | TurnState::Streaming { prompt }
            | TurnState::Surfaced {
                prompt,
                end_pending: true,
                ..
            } => Some(prompt.id),
            TurnState::Cancelling { prompt_id } => Some(*prompt_id),
            TurnState::Idle
            | TurnState::Surfaced {
                end_pending: false, ..
            } => None,
        };
        if let Some(prompt_id) = cancellation_barrier {
            self.cancel_active_prompt(prompt_id);
        } else {
            self.active_prompt_cancellation = None;
        }
        self.messages.clear();
        self.agent_markdown.get_mut().invalidate_current();
        self.streaming_thought = None;
        self.permission.clear();
        self.user_input.clear();
        self.activity_frame = 0;
        self.replay_agent_buffer.clear();
        self.replay_user_buffer.clear();
        self.replay_user_message_id = None;
        self.chat_scroll.reset();
        self.chat_reading_position = None;
        self.timing_note = None;
        self.selection_visible_pending = false;
        self.clear_completed_turn_selection();
        self.turn = cancellation_barrier
            .map(|prompt_id| TurnState::Cancelling { prompt_id })
            .unwrap_or(TurnState::Idle);
        self.clear_recommendations();
        self.reset_input_undo_history();
        self.input_vertical_goal = None;
        self.attachments
            .remove_tokens_from_input(&mut self.input, &mut self.cursor_pos);
        self.clear_history_draft_attachments();
        self.invalidate_pending_paste();
    }

    pub fn flush_load_replay_pending(&mut self) {
        self.flush_replay_user_buffer();
        if !self.replay_agent_buffer.is_empty() {
            let text = std::mem::take(&mut self.replay_agent_buffer);
            self.agent_markdown.get_mut().invalidate_current();
            self.messages.push(ChatMessage::Agent(text));
        }
    }

    pub fn flush_replay_user_buffer(&mut self) {
        if !self.replay_user_buffer.is_empty() {
            let text = std::mem::take(&mut self.replay_user_buffer);
            self.messages.push(ChatMessage::User(text));
        }
        self.replay_user_message_id = None;
    }

    pub fn append_agent_chunk(&mut self, text: &str) {
        if !text.is_empty() {
            self.agent_markdown.get_mut().invalidate_current();
        }
        match self.messages.append_to_last() {
            Some(ChatMessage::Agent(current)) => current.push_str(text),
            _ => {
                self.messages.push(ChatMessage::Agent(text.to_string()));
                self.reveal_chars = 0;
            }
        }
    }

    pub fn append_thought_chunk(&mut self, text: &str) {
        if text.is_empty() {
            self.finish_thought();
            return;
        }
        let index = if let Some(index) = self.streaming_thought_message_index() {
            index
        } else {
            let index = self.messages.len();
            self.messages.push(ChatMessage::Thought {
                id: ThoughtId::default(),
                text: String::new(),
                expanded: !self.loading_session,
                duration_ms: None,
            });
            self.streaming_thought = Some(std::time::Instant::now());
            index
        };
        let Some(ChatMessage::Thought {
            id, text: current, ..
        }) = self.messages.get_mut(index)
        else {
            return;
        };
        current.push_str(text);
        let char_count = current.chars().count();
        let remove_chars = char_count.saturating_sub(Self::MAX_STREAMING_THOUGHT_CHARS);
        if remove_chars > 0 {
            let cut_at = current
                .char_indices()
                .nth(remove_chars)
                .map_or(current.len(), |(index, _)| index);
            current.drain(..cut_at);
            for position in self.chat_reading_position.iter_mut().chain(
                self.markdown_selection_hold
                    .as_mut()
                    .and_then(|held| held.reading_position.as_mut()),
            ) {
                if position.turn_index == self.completed_turns.len()
                    && position.message_index == Some(index)
                {
                    if let Some((anchor_id, byte)) = &mut position.thought_source {
                        if anchor_id == id {
                            *byte = byte.saturating_sub(cut_at);
                        }
                    }
                }
            }
            self.messages.trim_head_bytes(index, cut_at);
        }
    }

    /// Finish the current phase without losing its text or its position in history.
    pub fn finish_thought(&mut self) {
        let index = self.streaming_thought_message_index();
        if let (Some(index), Some(started)) = (index, self.streaming_thought.take()) {
            if let Some(ChatMessage::Thought {
                expanded,
                duration_ms,
                ..
            }) = self.messages.get_mut(index)
            {
                *expanded = false;
                if !self.loading_session {
                    *duration_ms = Some(started.elapsed().as_millis().min(u64::MAX as u128) as u64);
                }
            }
        }
    }

    pub fn streaming_thought_text(&self) -> Option<&str> {
        let index = self.streaming_thought_message_index()?;
        match self.messages.get(index)? {
            ChatMessage::Thought { text, .. } => Some(text),
            _ => None,
        }
    }

    fn streaming_thought_message_index(&self) -> Option<usize> {
        self.streaming_thought?;
        // Tool removals and notice cleanup can shift transcript indices during a phase.
        self.messages
            .iter()
            .rposition(|message| matches!(message, ChatMessage::Thought { .. }))
    }

    pub(crate) fn toggle_thought(
        &mut self,
        turn_index: usize,
        detail_index: usize,
        active: bool,
    ) -> bool {
        let messages = if active {
            &mut self.messages
        } else if let Some(turn) = self.completed_turns.get_mut(turn_index) {
            &mut turn.details
        } else {
            return false;
        };
        let Some(ChatMessage::Thought { expanded, .. }) = messages.get_mut(detail_index) else {
            return false;
        };
        *expanded = !*expanded;
        if !active {
            self.completed_turn_layout.viewport_anchor = self
                .completed_turn_layout
                .visible_anchors
                .iter()
                .copied()
                .find(|anchor| anchor.index == turn_index);
            self.invalidate_completed_turn_height(turn_index);
        }
        true
    }

    pub(crate) fn toggle_thinking_details(&mut self) -> bool {
        let active = self.selected_completed_turn_idx.is_none()
            && self
                .messages
                .iter()
                .any(|message| matches!(message, ChatMessage::Thought { .. }));
        let turn_index = self
            .selected_completed_turn_idx
            .or_else(|| self.completed_turns.len().checked_sub(1))
            .unwrap_or(0);
        let messages = if active {
            Some(&self.messages)
        } else {
            self.completed_turns
                .get(turn_index)
                .map(|turn| &turn.details)
        };
        let Some(messages) = messages else {
            return false;
        };
        let thoughts = messages
            .iter()
            .enumerate()
            .filter_map(|(index, message)| {
                if let ChatMessage::Thought { text, expanded, .. } = message {
                    (!text.trim().is_empty()).then_some((index, *expanded))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        if thoughts.is_empty() {
            return false;
        }
        let expand = thoughts.iter().any(|(_, expanded)| !expanded);
        for (index, expanded) in thoughts {
            if expanded != expand {
                self.toggle_thought(turn_index, index, active);
            }
        }
        if !active && expand {
            self.completed_turns[turn_index].expanded = true;
            self.invalidate_completed_turn_height(turn_index);
        }
        true
    }

    pub fn streaming_agent_message_index(&self) -> Option<usize> {
        self.turn
            .is_streaming()
            .then(|| self.messages.len().checked_sub(1))
            .flatten()
            .filter(|index| matches!(self.messages.get(*index), Some(ChatMessage::Agent(_))))
    }

    pub fn streaming_agent_text(&self) -> Option<&str> {
        let index = self.streaming_agent_message_index()?;
        match self.messages.get(index) {
            Some(ChatMessage::Agent(text)) => Some(text),
            _ => None,
        }
    }

    pub fn active_agent_text(&self) -> String {
        self.messages
            .iter()
            .filter_map(|message| match message {
                ChatMessage::Agent(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }

    pub fn take_current_turn_details(
        &mut self,
    ) -> crate::transcript_entities::Entities<ChatMessage> {
        self.promoted_prompt = self
            .messages
            .iter()
            .position(|message| matches!(message, ChatMessage::User(_)))
            .and_then(|index| self.messages.revision(index))
            .map(|revision| revision.id);
        self.finish_thought();
        self.agent_markdown.get_mut().invalidate_current();
        let prompt_id = self.turn.prompt_id();
        if let Some(held) = &mut self.markdown_selection_hold {
            if held
                .active
                .is_some_and(|active| Some(active.prompt_id) == prompt_id)
                && self
                    .messages
                    .iter()
                    .any(|message| matches!(message, ChatMessage::Agent(_)))
            {
                held.completed_turn = Some(self.completed_turns.len());
            }
        }
        // Capturing a turn removes its user bubble and renders a prompt header
        // instead. Keep the reading anchor on the same surviving detail.
        {
            let messages = &self.messages;
            let active_index = self.completed_turns.len();
            let remap = |position: &mut ChatReadingPosition| {
                if position.turn_index == active_index {
                    if let Some(index) = position.message_index {
                        position.message_index = messages.get(index).and_then(|message| {
                            (!matches!(message, ChatMessage::User(_))).then(|| {
                                messages[..index]
                                    .iter()
                                    .filter(|message| !matches!(message, ChatMessage::User(_)))
                                    .count()
                            })
                        });
                    }
                }
            };
            if let Some(position) = &mut self.chat_reading_position {
                remap(position);
            }
            if let Some(position) = self
                .markdown_selection_hold
                .as_mut()
                .and_then(|held| held.reading_position.as_mut())
            {
                remap(position);
            }
        }
        let mut details = std::mem::take(&mut self.messages);
        details.retain(|message| !matches!(message, ChatMessage::User(_)));
        details
    }

    pub(crate) fn push_completed_turn(&mut self, turn: CompletedTurn) {
        if let Some(id) = self.promoted_prompt.take() {
            self.completed_turns.push_with_id(turn, id);
        } else {
            self.completed_turns.push(turn);
        }
    }

    pub(crate) fn hide_tool_call(&mut self, id: &str) {
        self.retain_current_messages(
            |message| !matches!(message, ChatMessage::ToolCall { id: message_id, .. } if message_id == id),
        );
    }

    /// Remove active messages without rebinding a reading position to another
    /// message. A deleted target falls forward, or back to the final survivor.
    pub(crate) fn retain_current_messages(&mut self, mut keep: impl FnMut(&ChatMessage) -> bool) {
        let streaming_thought_index = self.streaming_thought_message_index();
        let mut original_index = 0;
        let mut index = 0;
        let mut removed_agent = false;
        self.messages.retain(|message| {
            let remove = !keep(message);
            if remove {
                removed_agent |= matches!(message, ChatMessage::Agent(_));
                if streaming_thought_index == Some(original_index) {
                    self.streaming_thought = None;
                }
                for position in self.chat_reading_position.iter_mut().chain(
                    self.markdown_selection_hold
                        .as_mut()
                        .and_then(|held| held.reading_position.as_mut()),
                ) {
                    if position.turn_index == self.completed_turns.len() {
                        if let Some(anchor_index) = &mut position.message_index {
                            if *anchor_index > index {
                                *anchor_index -= 1;
                            } else if *anchor_index == index {
                                position.row_offset = 0;
                                position.thought_source = None;
                            }
                        }
                    }
                }
            } else {
                index += 1;
            }
            original_index += 1;
            !remove
        });
        if removed_agent {
            self.agent_markdown.get_mut().invalidate_current();
        }
        for position in std::iter::once(&mut self.chat_reading_position).chain(
            self.markdown_selection_hold
                .as_mut()
                .map(|held| &mut held.reading_position),
        ) {
            if self.messages.is_empty()
                && position
                    .is_some_and(|position| position.turn_index == self.completed_turns.len())
            {
                *position = None;
            }
            if let Some(position) = position {
                if position.turn_index == self.completed_turns.len() {
                    position.message_index = position.message_index.and_then(|index| {
                        self.messages
                            .len()
                            .checked_sub(1)
                            .map(|last| index.min(last))
                    });
                }
            }
        }
        if self.active_tool_viewport_anchor.as_ref().is_some_and(|(id, _)| {
            !self.messages.iter().any(
                |message| matches!(message, ChatMessage::ToolCall { id: message_id, .. } if message_id == id),
            )
        }) {
            self.active_tool_viewport_anchor = None;
        }
    }

    pub fn pack_replayed_messages_into_turns(&mut self) {
        self.finish_thought();
        if self.messages.is_empty() {
            return;
        }
        let drained = std::mem::take(&mut self.messages);
        let mut kept: Vec<ChatMessage> = Vec::new();
        let mut current: Option<(String, Vec<ChatMessage>)> = None;
        for message in drained {
            match message {
                ChatMessage::User(text) => {
                    if let Some((prompt, details)) = current.take() {
                        self.completed_turns.push(CompletedTurn {
                            prompt,
                            details: details.into(),
                            expanded: true,
                            trailing_marker: None,
                        });
                    }
                    // A replayed prompt still carries the terminal-agent
                    // template, so the header shows only the request the user
                    // actually typed; the wrapper is never rendered.
                    // Keep the full request. The renderer collapses a turn
                    // header itself (`build_completed_turn_lines`), so storing
                    // a preview here would make the truncation permanent — an
                    // expanded restored turn could never show more than the
                    // first line.
                    current = Some((replay_user_request(&text).to_string(), Vec::new()));
                }
                other => {
                    if let Some((_, details)) = current.as_mut() {
                        match other {
                            ChatMessage::Agent(text) => {
                                if let Ok(recommendations) =
                                    crate::coordinator::parse_recommendation_set(&text)
                                {
                                    details.push(ChatMessage::Agent(
                                        super::format_recommendations_for_chat(
                                            &recommendations,
                                            None,
                                        ),
                                    ));
                                } else {
                                    details.push(ChatMessage::Agent(text));
                                }
                            }
                            other => details.push(other),
                        }
                    } else {
                        kept.push(other);
                    }
                }
            }
        }
        if let Some((prompt, details)) = current.take() {
            self.completed_turns.push(CompletedTurn {
                prompt,
                details: details.into(),
                expanded: true,
                trailing_marker: None,
            });
        }
        self.messages = kept.into();
        self.agent_markdown.get_mut().invalidate_current();
    }

    pub fn select_older_completed_turn(&mut self) {
        let len = self.completed_turns.len();
        if len == 0 {
            self.clear_completed_turn_selection();
            return;
        }
        self.selected_completed_turn_idx = match self.selected_completed_turn_idx {
            None => Some(len - 1),
            Some(0) => None,
            Some(index) => Some(index - 1),
        };
        self.completed_turn_selection_visible_pending = self.selected_completed_turn_idx.is_some();
    }

    pub fn select_newer_completed_turn(&mut self) {
        let len = self.completed_turns.len();
        if len == 0 {
            self.clear_completed_turn_selection();
            return;
        }
        self.selected_completed_turn_idx = match self.selected_completed_turn_idx {
            None => Some(0),
            Some(index) if index + 1 >= len => None,
            Some(index) => Some(index + 1),
        };
        self.completed_turn_selection_visible_pending = self.selected_completed_turn_idx.is_some();
    }

    pub fn clear_completed_turn_selection(&mut self) {
        self.selected_completed_turn_idx = None;
        self.completed_turn_selection_visible_pending = false;
    }

    pub fn select_completed_turn(&mut self, index: usize) -> bool {
        if index >= self.completed_turns.len() {
            return false;
        }
        self.selected_completed_turn_idx = Some(index);
        self.completed_turn_selection_visible_pending = true;
        true
    }

    pub fn toggle_completed_turn(&mut self, index: usize) -> bool {
        let Some(turn) = self.completed_turns.get_mut(index) else {
            return false;
        };
        self.completed_turn_layout.viewport_anchor = self
            .completed_turn_layout
            .visible_anchors
            .iter()
            .copied()
            .find(|anchor| anchor.index == index && anchor.row_offset == 0);
        turn.expanded = !turn.expanded;
        self.completed_turn_layout
            .height_cache
            .get_mut()
            .invalidate(index);
        true
    }

    pub fn toggle_selected_completed_turn(&mut self) {
        let Some(index) = self.selected_completed_turn_idx else {
            return;
        };
        if self.toggle_completed_turn(index) {
            self.completed_turn_selection_visible_pending = true;
        }
    }
}

/// Top-level UI view selector. Toggled with Ctrl+Shift+/.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Chat,
    Agents,
}

impl Default for View {
    fn default() -> Self {
        View::Chat
    }
}

#[derive(Debug, Default, Clone)]
pub struct AgentsViewState {
    pub snapshot: Option<Vec<crate::session_registry::SessionInfo>>,
    pub focused_sid: Option<agent_client_protocol::schema::v1::SessionId>,
    pub search_query: String,
    pub search_focused: bool,
    pub refetch_in_flight: bool,
    pub dirty: bool,
    pub next_request_id: u64,
    pub latest_request_id: Option<u64>,
    pub pending_rescan: bool,
    pub rescan_in_flight: bool,
}
