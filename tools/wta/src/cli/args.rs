use clap::{Parser, Subcommand};

use crate::{
    agent_hooks_installer, agent_registry, agent_sessions, agent_tools::command_resolution,
};

#[derive(Parser, Debug)]
#[command(
    name = "wta",
    about = "Windows Terminal Agent — ACP TUI client / tmux-like CLI"
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Option<Command>,

    /// Initial prompt to send to the agent (ACP mode only)
    #[arg(value_name = "PROMPT")]
    pub(crate) prompt: Option<String>,

    /// Agent CLI command (e.g. "copilot --acp --stdio")
    #[arg(long, default_value = agent_registry::DEFAULT_ACP_COMMAND)]
    pub(crate) agent: String,

    /// Canonical agent identifier (`copilot` / `claude` / `codex` / `gemini`
    /// / `opencode` / `antigravity` / `custom:<name>`). When the host (Windows Terminal) launches wta it
    /// already knows which entry the user picked in settings, so it passes
    /// the original `acpAgent` value through here. wta uses this id as the
    /// authoritative identity for `current_agent_id` — driving the session-
    /// management view's CLI filter, the preflight check, etc.
    ///
    /// When omitted (manual `wta` runs, older host builds, tests) wta falls
    /// back to inferring the id by parsing the `--agent` command line via
    /// `agent_registry::resolve_agent_id_from_cmd`. That fallback works for
    /// bare names but is fragile for adapter-style launches (`npx … claude-
    /// code-acp`) and full-path launches, so the host should always pass
    /// `--agent-id` explicitly.
    #[arg(long)]
    pub(crate) agent_id: Option<String>,

    /// Per-tab ACP execution source (`host` or `wsl`). Hidden because
    /// TerminalPage owns source compatibility checks.
    #[arg(long, hide = true, value_parser = ["host", "wsl"])]
    pub(crate) agent_source: Option<String>,

    /// WSL distro paired with `--agent-source wsl`.
    #[arg(long, hide = true)]
    pub(crate) agent_wsl_distro: Option<String>,

    /// Working-pane cwd captured when this helper was created.
    #[arg(long, hide = true)]
    pub(crate) agent_source_cwd: Option<String>,

    /// Master-only allowlist of agent ids a helper may request over the
    /// pipe (the GPO-filtered set; built by TerminalPage::
    /// _BuildSharedWtaExtraArgs from `FilteredAcpAgents()`). The master
    /// reconstructs a helper's requested agent command from its declared
    /// `agent_id` ONLY when that id is in this set — never executing a
    /// command string sent over the pipe. An id outside the set (or a
    /// custom/unknown id) falls back to `--agent` / `--agent-id`. An *absent*
    /// flag means "no host allowlist" (manual runs, older hosts): the master
    /// accepts any *known* agent id. A *present* flag is honored fail-closed —
    /// even when it filters down to nothing, every helper-selected id is then
    /// blocked (all panes fall back to the default) rather than widening back
    /// to accept-any. Helpers use the same list only to filter `/agent`;
    /// the master remains the authoritative enforcement point.
    #[arg(long, hide = true, value_name = "IDS", value_delimiter = ',')]
    pub(crate) allowed_agent_ids: Vec<String>,

    #[arg(long, hide = true)]
    pub(crate) detached_hook_lifecycle: bool,

    /// Boot-time hint from Windows Terminal: start directly on the auth screen
    /// for the given agent instead of attempting the initial ACP session.
    /// Retained for explicit host-driven auth entry; normal deferred installs
    /// now reconnect through preflight. Hidden — only Windows Terminal should
    /// pass it.
    #[arg(long, hide = true, value_name = "AGENT_ID")]
    pub(crate) initial_auth_agent: Option<String>,

    /// Model override for the ACP agent. Sent via ACP setSessionModel after
    /// handshake. Used by adapter-style launches (claude, codex via npx)
    /// where the model can't be passed on the command line; native ACP
    /// agents may use their own --model flag in `agent`.
    #[arg(long)]
    pub(crate) acp_model: Option<String>,

    /// This helper inherits the matching global agent's model, independently
    /// of its agent selection. TerminalPage owns this initial scope and may
    /// refresh it through a targeted settings update or agent rebind.
    #[arg(long, hide = true)]
    pub(crate) follows_global_acp_model: bool,

    /// Model configured through an Intelligent Terminal custom provider.
    /// Bounded helper bootstrap metadata; provider credentials remain
    /// master-only and the full catalog arrives over the protocol.
    #[arg(long, hide = true)]
    pub(crate) custom_model_selection: Option<String>,

    /// Legacy compatibility flag for old hosts that placed the full
    /// credential-free custom-provider catalog on argv. New hosts deliver it
    /// after helper connection over `agent_config_changed`.
    #[arg(long, hide = true)]
    pub(crate) custom_models: Option<String>,

    /// Legacy compatibility flag for old hosts that placed the cloud/native
    /// model catalog on argv. New hosts deliver it after helper connection.
    #[arg(long, hide = true)]
    pub(crate) cloud_models: Option<String>,

    /// Delegate agent CLI command (e.g. "codex")
    #[arg(long)]
    pub(crate) delegate_agent: Option<String>,

    /// Canonical delegate provider identity, separate from its launch command.
    #[arg(long)]
    pub(crate) delegate_agent_id: Option<String>,

    /// Model override for the delegate agent
    #[arg(long)]
    pub(crate) delegate_model: Option<String>,

    /// Disable auto-fix on command failure
    #[arg(long)]
    pub(crate) no_autofix: bool,

    /// Keep agent replies and history as raw text after streaming stops
    #[arg(long)]
    pub(crate) no_agent_markdown: bool,

    /// Host-resolved AllowAutoFix policy for telemetry, not an enforcement flag.
    #[arg(long, hide = true, value_parser = ["notConfigured", "enabled", "disabled", "unknown"])]
    pub(crate) autofix_policy_state: Option<String>,

    /// Disable automatic agent hook reconciliation at master startup.
    #[arg(long, hide = true)]
    pub(crate) no_session_management: bool,

    /// Ask supported providers to enable their advertised ACP session Yolo mode.
    /// Hidden because Terminal owns this setting.
    #[arg(long, hide = true)]
    pub(crate) yolo_mode: bool,

    /// Refuse provider-native Yolo changes when organization policy blocks
    /// them. Hidden because Terminal supplies the policy result.
    #[arg(long, hide = true)]
    pub(crate) yolo_policy_blocked: bool,

    /// Enter diagnostic setup mode with the given reason instead of connecting directly.
    /// Values: agent-missing, agent-error
    #[arg(long)]
    pub(crate) setup: Option<String>,

    /// Initial TUI view to show on startup. `chat` (default) starts in the
    /// chat view; `sessions` starts in the Agents (session list) view —
    /// equivalent to the user pressing Ctrl+Shift+/ right after the pane opens.
    /// Wired to WT's Ctrl+Shift+/ binding via TerminalPage.
    #[arg(long, value_enum, default_value_t = InitialView::Chat)]
    pub(crate) initial_view: InitialView,

    /// Initial per-tab agent pane position restored by Windows Terminal.
    #[arg(long, hide = true, value_parser = ["left", "right", "top", "up", "bottom"])]
    pub(crate) initial_pane_position: Option<String>,

    /// UI language override, passed by Windows Terminal from the
    /// `settings.json` `Language` field. When present, wta uses this
    /// directly for i18n instead of detecting the OS locale — ensuring
    /// the agent pane displays the same language as the Terminal chrome.
    /// When absent, wta falls back to `sys_locale` (automatic detection).
    #[arg(long)]
    pub(crate) language: Option<String>,

    /// Stable GUID of the WT tab that owns this wta process. Passed in by
    /// TerminalPage when spawning the agent pane (both _OpenOrReuseAgentPane
    /// and _AutoCreateHiddenAgentPane). Seeded into app_state.tab_id before
    /// ACP init, so the first AgentConnected binds the session under the
    /// real tab GUID instead of falling back to the implicit DEFAULT_TAB_ID
    /// placeholder. Hidden because nothing outside WT should be setting it.
    #[arg(long, hide = true)]
    pub(crate) owner_tab_id: Option<String>,

    /// Window ID of the WT window that owns this helper. Passed alongside
    /// `--owner-tab-id` because PID-based pane discovery is best-effort and
    /// may not find a newly spawned ConPTY helper before `/agent` is used.
    #[arg(long, hide = true)]
    pub(crate) owner_window_id: Option<String>,

    /// Boot-time hint: instead of letting the helper create a fresh ACP
    /// session via `session/new`, immediately resume the given session id
    /// via `session/load`. Used by the "Enter on Historical/Ended row in
    /// session manager" path: C++ spawns a new helper for the new
    /// agent pane and bundles the resume request via these flags so the
    /// resume is atomic — no separate `load_session` VT broadcast that
    /// could race the helper's pipe-attach.
    ///
    /// Pair with `--initial-load-cwd`. Hidden — only Windows Terminal
    /// should pass it. No-op outside `--connect-master` (only the helper
    /// boot path consumes it).
    #[arg(long, hide = true, value_name = "SESSION_ID")]
    pub(crate) initial_load_session_id: Option<String>,

    /// Working directory associated with `--initial-load-session-id`.
    /// Passed to the agent CLI via the ACP `session/load` request so the
    /// resumed conversation runs against the right repo root. Hidden.
    #[arg(long, hide = true, value_name = "PATH")]
    pub(crate) initial_load_cwd: Option<String>,

    /// Saved Yolo ownership provenance paired with an initial loaded session.
    #[arg(
        long,
        hide = true,
        value_parser = ["automatic", "manual", "provider-restored"]
    )]
    pub(crate) initial_yolo_control_owner: Option<String>,

    /// Pre-warm mode: the helper is being spawned for a tab whose agent
    /// pane is *already stashed* on the C++ side (see TerminalPage::
    /// _AutoCreateHiddenAgentPaneShared autoStash path). Without this
    /// flag, the helper's `--owner-tab-id` startup branch seeds
    /// `tab.pane_open = true` and echoes back `agent_state_changed
    /// { pane_open: true }`, which C++ interprets as "user opened the
    /// pane" and unstashes it — defeating pre-warm. With this flag the
    /// helper seeds `tab.pane_open = false`, matching the C++ stash
    /// state. Hidden because only WT's pre-warm path should set it.
    #[arg(long, hide = true)]
    pub(crate) start_stashed: bool,

    // Legacy flags (hidden, backward compat)
    #[arg(long, hide = true)]
    pub(crate) info: bool,
    #[arg(long, hide = true)]
    pub(crate) test_pipe: bool,

    /// Output raw JSON instead of human-readable format
    #[arg(long, global = true)]
    pub(crate) json: bool,

    /// Run as the wta-master singleton (Z architecture). Listens on
    /// the named pipe whose name is passed here for wta-helper
    /// connections; owns the single ACP connection to the agent CLI
    /// subprocess; multiplexes per-helper ACP sessions onto it. Used
    /// by `SharedWta::AcquirePane` on the C++ side. Hidden — only
    /// Windows Terminal should spawn it.
    ///
    /// Pipe name is typically `\\.\pipe\wta-master-<GUID>`.
    #[arg(long, hide = true, value_name = "PIPE_NAME")]
    pub(crate) master: Option<String>,

    /// Connect to a wta-master singleton over the named pipe whose
    /// path is passed here, rather than spawning our own agent CLI
    /// subprocess. Used when this wta is acting as a per-pane helper
    /// in the helper+master architecture (see
    /// doc/specs/Multi-window-agent-pane.md). Hidden — only the C++
    /// side should pass it.
    ///
    /// Logically mutually exclusive with `--master`: a process can be
    /// either the master or a helper, never both. Enforced by clap so
    /// a misconfigured invocation fails fast instead of silently
    /// preferring `--master` (the previous behavior).
    #[arg(long, hide = true, value_name = "PIPE_NAME", conflicts_with = "master")]
    pub(crate) connect_master: Option<String>,
}

#[derive(Subcommand, Debug)]
pub(crate) enum Command {
    /// Show Windows Terminal protocol connection info
    Info,
    /// Test protocol connection to Windows Terminal
    TestPipe,
    /// List all Windows Terminal windows
    #[command(alias = "lsw")]
    ListWindows,
    /// List tabs in a window
    #[command(alias = "lst")]
    ListTabs {
        /// Window ID (defaults to first window)
        #[arg(short = 'w', long)]
        window_id: Option<String>,
    },
    /// List panes in a tab
    #[command(alias = "lsp")]
    ListPanes {
        /// Tab ID (defaults to first tab in the selected or first-listed window)
        #[arg(short = 't', long)]
        tab_id: Option<String>,
        /// Window ID (limits the query; explicit tab IDs without it span windows)
        #[arg(short = 'w', long)]
        window_id: Option<String>,
    },
    /// Identify a command using sources applicable to the active shell
    ResolveCommand {
        /// Command name to identify (without arguments or a path)
        #[arg(value_parser = command_resolution::parse_non_empty)]
        token: String,
        /// Active shell identity; PowerShell hosts also load their user profile
        #[arg(long, default_value = "pwsh.exe", value_parser = command_resolution::parse_non_empty)]
        shell: String,
        /// Working directory to inspect
        #[arg(long)]
        cwd: Option<std::path::PathBuf>,
    },
    /// Create a new tab
    #[command(alias = "neww")]
    NewTab {
        /// Command to run in the new tab
        #[arg(short = 'c', long)]
        command: Option<String>,
        /// Working directory
        #[arg(short = 'd', long)]
        cwd: Option<String>,
        /// Tab title
        #[arg(short = 'n', long)]
        title: Option<String>,
    },
    /// Split the current pane
    #[command(alias = "splitw")]
    SplitPane {
        /// Target pane ID
        #[arg(short = 't', long)]
        target: Option<String>,
        /// Split horizontally (panes side by side)
        #[arg(short = 'H', long)]
        horizontal: bool,
        /// Split vertically (panes stacked)
        #[arg(short = 'v', long)]
        vertical: bool,
        /// Size as fraction (0.0-1.0)
        #[arg(short = 's', long)]
        size: Option<f64>,
        /// Command to run in the new pane
        #[arg(short = 'c', long)]
        command: Option<String>,
    },
    /// Capture pane output (like tmux capture-pane -p)
    #[command(alias = "capturep")]
    CapturePane {
        /// Target pane ID (defaults to active pane)
        #[arg(short = 't', long)]
        target: Option<String>,
        /// Maximum lines to capture
        #[arg(short = 'l', long)]
        max_lines: Option<u32>,
        /// Only return the most recent completed shell prompt
        /// (command + output). Requires OSC 133 shell integration.
        #[arg(long)]
        last_prompt: bool,
    },
    /// Close/kill a pane
    #[command(alias = "killp")]
    KillPane {
        /// Target pane ID (defaults to active pane)
        #[arg(short = 't', long)]
        target: Option<String>,
    },
    /// Show the currently active pane
    ActivePane,
    /// Show process status of a pane
    PaneStatus {
        /// Target pane ID (defaults to active pane)
        #[arg(short = 't', long)]
        target: Option<String>,
    },
    /// Wait for a pane's process to exit (delegates to `wtcli wait-for`)
    WaitFor {
        /// Target pane ID
        #[arg(short = 't', long)]
        target: String,
        /// Poll interval in milliseconds
        #[arg(long, default_value = "500")]
        interval: u64,
        /// Timeout in seconds (0 = wait forever)
        #[arg(long, default_value = "0")]
        timeout: u64,
    },
    /// Discover and print the WT COM CLSID used for protocol routing
    PipeId,
    /// Print shell commands to set WT_COM_CLSID
    #[command(alias = "setenv")]
    SetEnv {
        /// Shell syntax: bash (default), powershell, cmd
        #[arg(short = 's', long, default_value = "bash")]
        shell: String,
    },
    /// Listen for events from Windows Terminal (VT sequences, connection state changes)
    #[command(alias = "mon")]
    Listen {
        /// Filter by pane ID (show events from all panes if omitted)
        #[arg(short = 't', long)]
        target: Option<String>,
    },
    /// Open a configured delegate agent in a new tab (fire-and-forget). With a
    /// PROMPT, the prompt is baked into the agent's launch; omit PROMPT to open
    /// the agent interactively with no startup prompt.
    Delegate {
        /// Owning Terminal's master pipe. Required for exact session splits and
        /// live session registration; never inferred from another instance.
        #[arg(long, value_name = "PIPE_NAME")]
        master: Option<String>,
        /// The prompt to send to the delegate agent. Omit to open the agent
        /// interactively in a new tab with no startup prompt.
        #[arg(value_name = "PROMPT")]
        prompt: Option<String>,
        /// Agent CLI command (used to derive delegate agent commandline)
        #[arg(long, default_value = agent_registry::DEFAULT_ACP_COMMAND)]
        agent: String,
        /// Delegate agent CLI command (e.g. "codex")
        #[arg(long)]
        delegate_agent: Option<String>,
        /// Canonical configured provider identity, independent of the CLI command
        #[arg(long)]
        delegate_agent_id: Option<String>,
        /// Model override for the delegate agent
        #[arg(long)]
        delegate_model: Option<String>,
        /// Exact execution source (host or wsl). Defaults to host when
        /// omitted; never inferred from the active pane's shell/distro
        #[arg(long)]
        delegate_source: Option<String>,
        /// WSL distro for an explicit --delegate-source wsl selection
        #[arg(long)]
        delegate_wsl_distro: Option<String>,
        /// Working directory for the delegate agent tab
        #[arg(long)]
        cwd: Option<String>,
        /// Keep the current sidebar page when selecting the new delegate tab
        #[arg(long)]
        preserve_sidebar_view: bool,
        /// Launch a fresh delegate in a split of this exact pane
        #[arg(long, requires = "split_session")]
        split_pane: Option<String>,
        /// Current session identity used only to validate the split target
        #[arg(long, requires = "split_pane")]
        split_session: Option<String>,
        #[arg(long, default_value = "auto", value_parser = ["auto", "right", "left", "up", "down"])]
        split_direction: String,
        #[arg(long, default_value_t = 0.5)]
        split_size: f64,
    },
    /// Manage the wt-agent-hooks bridge for supported CLI agents
    /// (Copilot / Claude / Gemini). See `agent_hooks_installer` for
    /// what each action does.
    Hooks {
        #[command(subcommand)]
        action: HooksAction,
    },
    /// Inspect sessions known to the shared wta-master.
    Sessions {
        #[command(subcommand)]
        action: SessionsAction,
    },
    /// Prepare a built-in agent's separately distributed ACP dependency.
    /// Existing complete user installations are preserved without an update.
    InstallAcp {
        /// Built-in agent whose separate ACP dependency should be prepared.
        #[arg(long)]
        agent_id: String,
        /// Install only in this explicitly selected distro's default-user source.
        #[arg(long)]
        wsl_distro: Option<String>,
        /// Explicit user retry after a previous startup check failed.
        #[arg(long)]
        retry_startup: bool,
    },
    /// Prepare the selected ACP dependency and verify one initialize round trip.
    VerifyAcp {
        #[arg(long)]
        agent: String,
        #[arg(long)]
        agent_id: String,
        #[arg(long)]
        wsl_distro: Option<String>,
        #[arg(long)]
        retry_startup: bool,
    },
    /// One-shot ACP handshake to read an agent's advertised model list.
    /// Spawned by the Settings UI when the user picks a new ACP agent so
    /// the model dropdown can populate before any real agent pane is
    /// rebuilt. Prints a single JSON object to stdout:
    ///
    ///   {"available_models":[{"id":"...","name":"...","description":"..."}],
    ///    "current_model_id":"..."}
    ///
    /// On error: non-zero exit, message on stderr.
    ProbeModels {
        /// Full agent cmdline, same shape as `--agent` (e.g.
        /// "copilot --acp --stdio" or "npx -y @agentclientprotocol/claude-agent-acp").
        #[arg(long)]
        agent: String,
        /// Authoritative built-in/custom identity supplied by the Settings caller.
        #[arg(long)]
        agent_id: Option<String>,
        /// Explicitly retry this target after its previous startup attempt finishes.
        #[arg(long)]
        retry_startup: bool,
    },
    /// List built-in ACP agents installed inside one WSL distro.
    /// Used by the per-profile Settings picker.
    #[command(hide = true)]
    ProbeAgentSources {
        #[arg(long)]
        wsl_distro: String,
    },
    /// List built-in ACP agents that WTA can launch on the Windows host.
    /// Used by FRE, Settings, and automatic agent selection so those surfaces
    /// share WTA's executable resolution with the actual ACP spawn path.
    #[command(hide = true)]
    ProbeHostAgents,
    /// Discover installed Windows interactive agent CLIs (not ACP adapters).
    ProbeProfileAgents,
    /// Run a built-in agent's native interactive CLI in the current console.
    LaunchAgent {
        #[arg(long)]
        agent_id: String,
        /// Native model identifier. Omit to preserve the CLI default.
        #[arg(long)]
        model: Option<String>,
        /// Provider-native permission mode. Omit to preserve the CLI default.
        #[arg(long)]
        permission_mode: Option<String>,
        /// Additional supported native arguments, after --.
        #[arg(last = true, allow_hyphen_values = true)]
        additional_args: Vec<String>,
    },
    /// Diagnostic: spawn an agent CLI, ACP `initialize`, then call
    /// `session/list` (`list_sessions`) and print what it returns.
    /// Used to evaluate whether ACP session enumeration can replace
    /// reading on-disk transcripts. Prints a pretty JSON object to
    /// stdout; on error: non-zero exit, message on stderr.
    ProbeSessions {
        /// Full agent cmdline, same shape as `--agent` (e.g.
        /// "copilot --acp --stdio" or "npx -y @agentclientprotocol/claude-agent-acp").
        #[arg(long)]
        agent: String,
        /// Start a new bounded retry cycle unless cleanup is quarantined.
        #[arg(long)]
        retry_startup: bool,
    },
    /// Diagnostic: spawn an agent CLI, call ACP `session/list`, filter
    /// agent-pane-origin rows, and print the host history rows WTA would
    /// seed from the already-running master agent.
    ProbeHostSessions {
        /// Full agent cmdline, same shape as `--agent` (e.g.
        /// "copilot --acp --stdio" or "npx -y @agentclientprotocol/claude-agent-acp").
        #[arg(long)]
        agent: String,
        /// Start a new bounded retry cycle unless cleanup is quarantined.
        #[arg(long)]
        retry_startup: bool,
    },
    /// Submit a typed terminal-action proposal directly to the Helper that
    /// owns the current turn. Intended to be run by an agent session using
    /// the exact canonical command injected into its prompt.
    #[command(hide = true)]
    ProposeTerminalActions {
        /// Opaque per-turn channel from the Helper's runtime instruction.
        #[arg(long)]
        channel: String,
        /// Compact versioned proposal JSON. stdin and payload files are
        /// intentionally unsupported so permission matching has one form.
        #[arg(long)]
        payload_json: String,
    },
}

/// Subcommands for `wta sessions`.
#[derive(Subcommand, Debug)]
pub(crate) enum SessionsAction {
    /// List sessions in the master registry.
    List {
        /// Owning wta-master named pipe path.
        #[arg(long, value_name = "PIPE_NAME")]
        master: String,
        /// Restrict the list to a session origin. `all` (default) shows
        /// every row — that matches the historical debug behavior.
        /// `shell` shows only user-started shell-pane sessions (the
        /// MVP sessions default). `agent-pane` shows only sessions that
        /// WTA spawned for an Intelligent Terminal agent pane.
        #[arg(long, value_enum, default_value_t = SessionsOriginArg::All)]
        origin: SessionsOriginArg,
        /// With --json, return a snapshot object including history loading status
        /// instead of one session per line.
        #[arg(long, requires = "json")]
        include_status: bool,
    },
    /// Request background host-agent discovery and return the current session snapshot.
    Refresh {
        /// Owning wta-master named pipe path.
        #[arg(long, value_name = "PIPE_NAME")]
        master: String,
        /// Reopen history recovery paused after repeated failed query cycles.
        #[arg(long)]
        retry_history: bool,
    },
    /// Activate one exact session row from the Sidebar History projection.
    #[command(hide = true)]
    Activate {
        /// The same owning master used to obtain the session snapshot.
        #[arg(long, value_name = "PIPE_NAME")]
        master: String,
        #[arg(long)]
        session_id: String,
        #[arg(long)]
        provider: String,
        #[arg(long, value_parser = ["host", "wsl"])]
        location: String,
        #[arg(long)]
        wsl_distro: Option<String>,
        #[arg(long)]
        universe: Option<String>,
        #[arg(long)]
        window_id: u64,
        #[arg(long)]
        activation_id: String,
        /// Read the existing activation outcome without focusing or restoring again.
        #[arg(long)]
        status_only: bool,
    },
}

/// CLI value for `wta sessions list --origin`. Mirrors
/// [`agent_sessions::OriginFilter`] but lives in `cli::args` so the
/// clap derive can attach `ValueEnum` without polluting runtime modules
/// with clap types.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionsOriginArg {
    /// Shell-pane sessions only (Class B). Matches the MVP sessions picker.
    Shell,
    /// Agent-pane sessions only (Class A). Hidden from the MVP sessions
    /// picker; surfaced here for debugging.
    AgentPane,
    /// Every row in the registry — historical debug default.
    All,
}

impl SessionsOriginArg {
    pub(crate) fn to_filter(self) -> agent_sessions::OriginFilter {
        match self {
            SessionsOriginArg::Shell => agent_sessions::OriginFilter::ShellOnly,
            SessionsOriginArg::AgentPane => agent_sessions::OriginFilter::AgentPaneOnly,
            SessionsOriginArg::All => agent_sessions::OriginFilter::All,
        }
    }
}

/// Subcommands for `wta hooks`.
#[derive(Subcommand, Debug)]
pub(crate) enum HooksAction {
    #[command(hide = true)]
    Lifecycle {
        #[arg(long, value_enum)]
        action: HookLifecycleAction,
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        owner_pid: u32,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        owner_start: u64,
        #[arg(long, value_delimiter = ',')]
        allowed_agent_ids: Vec<String>,
        #[arg(long)]
        no_session_management: bool,
        #[arg(long)]
        settings_path: Option<std::path::PathBuf>,
        #[arg(
            long,
            alias = "startup-settings-path",
            conflicts_with = "settings_path"
        )]
        host_settings_path: Option<std::path::PathBuf>,
        #[arg(long)]
        servicing_event: Option<String>,
    },
    #[command(hide = true)]
    RefreshMarketplaces,
    /// Ensure the wt-agent-hooks bridge is installed and current. Reconciles
    /// all supported CLIs by default, or a single CLI with `--cli`. Use
    /// `--force` to bypass version checks, while still respecting disabled hooks. With
    /// `--json` returns a structured per-CLI outcome report.
    Install {
        /// Which CLI to install for. Default: `all`.
        #[arg(long, value_enum, default_value_t = HooksCliFilter::All)]
        cli: HooksCliFilter,
        /// Rerun the first-install flow even when hooks already appear
        /// installed. Intended as a manual recovery path when status cannot
        /// observe the underlying problem.
        #[arg(long)]
        force: bool,
    },
    #[command(hide = true)]
    RestoreSessions {
        #[arg(long)]
        allow_claude: bool,
        #[arg(long)]
        allow_copilot: bool,
        #[arg(long)]
        allow_antigravity: bool,
        #[arg(long)]
        allow_gemini: bool,
        #[arg(long)]
        allow_codex: bool,
        #[arg(long)]
        allow_opencode: bool,
        #[arg(long)]
        cancel_event: String,
        #[arg(long)]
        settings_path: std::path::PathBuf,
    },
    /// Print per-CLI install state. Returns JSON with `--json`,
    /// or a human-readable table by default.
    Status,
    /// Uninstall the bridge for one or all CLIs. Best-effort: missing
    /// CLIs are skipped at info level. With `--json` returns a structured
    /// per-CLI result report.
    Uninstall {
        /// Which CLI(s) to uninstall for. Default: `all`.
        #[arg(long, value_enum, default_value_t = HooksCliFilter::All)]
        cli: HooksCliFilter,
    },
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub(crate) enum HookLifecycleAction {
    Startup,
    Shutdown,
    PrepareServicing,
}

/// `--cli` filter for `wta hooks uninstall`.
#[derive(Copy, Clone, Debug, clap::ValueEnum)]
pub(crate) enum HooksCliFilter {
    All,
    Copilot,
    Claude,
    Gemini,
    Codex,
    #[value(name = "opencode")]
    OpenCode,
    Antigravity,
}

impl HooksCliFilter {
    pub(crate) fn into_scope(self) -> agent_hooks_installer::CliScope {
        use agent_hooks_installer::{CliKind, CliScope};
        match self {
            HooksCliFilter::All => CliScope::All,
            HooksCliFilter::Copilot => CliScope::One(CliKind::Copilot),
            HooksCliFilter::Claude => CliScope::One(CliKind::Claude),
            HooksCliFilter::Gemini => CliScope::One(CliKind::Gemini),
            HooksCliFilter::Codex => CliScope::One(CliKind::Codex),
            HooksCliFilter::OpenCode => CliScope::One(CliKind::OpenCode),
            HooksCliFilter::Antigravity => CliScope::One(CliKind::Antigravity),
        }
    }
}

/// `--initial-view` selector. Drives whether the TUI starts in the chat
/// view (default) or jumps straight to the Agents (session list) view.
#[derive(Copy, Clone, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum InitialView {
    Chat,
    Sessions,
}
