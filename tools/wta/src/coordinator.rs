use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::time::{sleep, Duration};

use crate::app_contracts::AppEvent;
use crate::shell::ShellManager;
use crate::turn_context::TurnContext;

use crate::agent_registry::{self, PromptFlag};

#[derive(Debug, Clone, Serialize)]
pub struct SupportedDelegateAgent {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegateAgentRuntime {
    pub id: String,
    pub name: String,
    pub description: String,
    pub commandline: String,
    pub prompt_delivery: DelegatePromptDelivery,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelegatePromptDelivery {
    LaunchThenSend,
    LaunchWithStartupPrompt,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecommendationSet {
    #[serde(default)]
    pub recommended_choice: Option<usize>,
    pub choices: Vec<RecommendationChoice>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecommendationChoice {
    pub choice: usize,
    pub title: String,
    #[serde(default)]
    pub rationale: String,
    pub actions: Vec<RecommendedAction>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenTarget {
    Tab,
    Panel,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RecommendedAction {
    Send {
        #[serde(default)]
        parent: String,
        input: String,
    },
    OpenAndSend {
        target: OpenTarget,
        #[serde(default)]
        parent: Option<String>,
        input: String,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        title: Option<String>,
        /// Split direction for panel target: "right" | "left" | "up" | "down" | "auto".
        /// Ignored for tab target. None = COM default ("right" historically; the
        /// fixed wtcli passes "automatic" when neither is set).
        #[serde(default)]
        direction: Option<String>,
        #[serde(default)]
        profile: Option<String>,
    },
    Open {
        target: OpenTarget,
        #[serde(default)]
        parent: Option<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        title: Option<String>,
        /// Split direction for panel target: "right" | "left" | "up" | "down" | "auto".
        /// Ignored for tab target.
        #[serde(default)]
        direction: Option<String>,
        #[serde(default)]
        profile: Option<String>,
    },
}

/// Wraps a chosen recommendation with execution options (e.g. insert-only mode).
#[derive(Debug, Clone)]
pub struct ChoiceExecution {
    pub run: Option<crate::telemetry::FixRunIdentity>,
    pub choice: RecommendationChoice,
    /// When true, Send actions paste text without a trailing Enter (insert-only).
    pub insert_only: bool,
    /// Host-owned context associated with the turn that produced this choice.
    pub context: TurnContext,
    /// Owning tab and prompt identity for the helper's action handoff barrier.
    pub completion: Option<(String, u64)>,
}

pub fn default_supported_delegate_agents() -> Vec<SupportedDelegateAgent> {
    agent_registry::supported_delegate_agents()
}

pub fn default_delegate_agent_runtimes(
    delegate_agent_cmd: Option<&str>,
    agent_cmd: Option<&str>,
    delegate_model: Option<&str>,
) -> Vec<DelegateAgentRuntime> {
    let commandline = resolve_delegate_runtime_commandline(delegate_agent_cmd, agent_cmd)
        .unwrap_or_else(|| agent_registry::KNOWN_AGENTS[0].id.to_string());
    let (id, name) = derive_agent_identity(&commandline);
    vec![DelegateAgentRuntime {
        id,
        name,
        description: format!(
            "Launches `{}` directly in a new terminal target with an interactive startup task prompt.",
            commandline.split_whitespace().next().unwrap_or("agent")
        ),
        commandline,
        prompt_delivery: DelegatePromptDelivery::LaunchWithStartupPrompt,
        model: delegate_model.filter(|m| !m.is_empty()).map(str::to_string),
    }]
}

/// Resolve a launch command while preserving the host's canonical provider identity.
pub(crate) fn resolve_delegate_runtime_with_provider(
    delegate_agent_cmd: Option<&str>,
    agent_cmd: Option<&str>,
    delegate_model: Option<&str>,
    provider_id: Option<&str>,
) -> Result<DelegateAgentRuntime> {
    let mut runtimes =
        default_delegate_agent_runtimes(delegate_agent_cmd, agent_cmd, delegate_model);
    let mut runtime = runtimes
        .pop()
        .ok_or_else(|| anyhow::anyhow!("no delegate agent configured"))?;
    if let Some(provider) = provider_id {
        anyhow::ensure!(
            agent_registry::is_known_id(provider)
                || (provider.starts_with("custom:")
                    && provider.len() > 7
                    && provider.trim() == provider
                    && !provider.contains(['\r', '\n', '\t'])),
            "invalid delegate provider identity"
        );
        runtime.id = provider.to_owned();
    } else {
        anyhow::ensure!(
            agent_registry::is_known_id(&runtime.id),
            "custom delegate command requires an explicit provider identity"
        );
    }
    Ok(runtime)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WslDelegateResolution {
    NotApplicable,
    Installed,
    MissingAlias,
}

/// Resolve an adapter-owned PATH alias without changing the caller's launch policy.
pub(crate) async fn resolve_delegate_runtime_for_source(
    runtime: &mut DelegateAgentRuntime,
    source: &crate::agent_source::AgentSource,
) -> Result<WslDelegateResolution> {
    let crate::agent_source::AgentSource::Wsl { distro } = source else {
        return Ok(WslDelegateResolution::NotApplicable);
    };
    let Some(provider) = crate::agent_lifecycle::providers::lookup_exact(&runtime.id) else {
        return Ok(WslDelegateResolution::NotApplicable);
    };
    let mut tokens = split_windows_commandline(&runtime.commandline);
    if !tokens
        .first()
        .is_some_and(|program| provider.is_wsl_delegate_alias(program))
    {
        return Ok(WslDelegateResolution::NotApplicable);
    }

    #[cfg(test)]
    let mock = TEST_WSL_DELEGATE_EXECUTABLE.with(|mock| mock.borrow().clone());
    #[cfg(test)]
    if let Some((started, ready)) = TEST_WSL_DELEGATE_PAUSE.with(|pause| pause.borrow().clone()) {
        started.notify_one();
        ready.notified().await;
    }
    #[cfg(test)]
    let executable = if let Some(executable) = mock {
        executable
    } else {
        provider.find_wsl_cli(distro).await?
    };
    #[cfg(not(test))]
    let executable = provider.find_wsl_cli(distro).await?;
    let Some(executable) = executable else {
        return Ok(WslDelegateResolution::MissingAlias);
    };
    tokens[0] = executable;
    let args: Vec<&str> = tokens.iter().map(String::as_str).collect();
    runtime.commandline = join_windows_commandline(&args);
    Ok(WslDelegateResolution::Installed)
}

#[cfg(test)]
thread_local! {
    static TEST_WSL_DELEGATE_EXECUTABLE: std::cell::RefCell<Option<Option<String>>> = const { std::cell::RefCell::new(None) };
    static TEST_WSL_DELEGATE_PAUSE: std::cell::RefCell<Option<(std::sync::Arc<tokio::sync::Notify>, std::sync::Arc<tokio::sync::Notify>)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn pause_wsl_delegate_lookup(
    started: std::sync::Arc<tokio::sync::Notify>,
    ready: std::sync::Arc<tokio::sync::Notify>,
) -> impl Drop + use<> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_WSL_DELEGATE_PAUSE.with(|pause| pause.replace(None));
        }
    }
    TEST_WSL_DELEGATE_PAUSE.with(|pause| pause.replace(Some((started, ready))));
    Reset
}

#[cfg(test)]
pub(crate) fn mock_wsl_delegate_executable(path: Option<&str>) -> impl Drop + use<> {
    struct Reset(Option<Option<String>>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_WSL_DELEGATE_EXECUTABLE.with(|mock| mock.replace(self.0.take()));
        }
    }
    Reset(TEST_WSL_DELEGATE_EXECUTABLE.with(|mock| mock.replace(Some(path.map(str::to_owned)))))
}

fn wsl_delegate_profile(runtime: &DelegateAgentRuntime) -> &'static agent_registry::AgentProfile {
    let configured = agent_registry::lookup_profile_by_id(&runtime.id);
    if crate::agent_lifecycle::providers::lookup_exact(configured.id)
        .is_some_and(|provider| provider.is_wsl_delegate_alias(configured.cli_executable))
    {
        // A provider-owned lookup can canonicalize a symlink to a different
        // basename. Its CLI grammar still belongs to the configured provider.
        return configured;
    }
    agent_registry::lookup_profile_by_id(agent_registry::resolve_agent_id_from_cmd(
        &runtime.commandline,
    ))
}

/// Derive a (id, display_name) pair from a delegate agent commandline.
fn derive_agent_identity(commandline: &str) -> (String, String) {
    let profile = agent_registry::lookup_profile_by_id(agent_registry::resolve_agent_id_from_cmd(
        commandline,
    ));
    if profile.id != "unknown" {
        return (profile.id.to_string(), profile.display_name.to_string());
    }
    let first_token = split_windows_commandline(commandline)
        .into_iter()
        .next()
        .unwrap_or_else(|| commandline.to_string());
    let unquoted = first_token.trim_matches('"');
    // Unknown agent — use the basename as both id and name.
    let basename = unquoted
        .rsplit(|ch: char| ch == '\\' || ch == '/')
        .next()
        .unwrap_or(unquoted);
    let id = basename
        .strip_suffix(".exe")
        .unwrap_or(basename)
        .to_ascii_lowercase();
    (id.clone(), id)
}

pub fn parse_recommendation_set(text: &str) -> Result<RecommendationSet> {
    let json = extract_json_code_block(text)
        .or_else(|| extract_first_json_object(text))
        .context("no recommendation JSON block found")?;

    let mut parsed: RecommendationSet =
        serde_json::from_str(json).context("failed to parse recommendation JSON")?;
    validate_recommendation_set(&parsed)?;
    parsed.choices.sort_by_key(|c| c.choice);
    Ok(parsed)
}

/// The result of parsing an autofix response.
#[derive(Debug, Clone)]
pub enum AutofixDecision {
    /// AI found a single-command fix.
    Fix(RecommendationSet),
    /// AI cannot auto-fix but has a useful explanation/suggestion. The caller
    /// should surface `explanation` in the agent pane chat history and tell
    /// the bottom bar to show a "Suggestion ready — open agent pane" indicator.
    Explain { title: String, explanation: String },
    /// AI decided no fix is appropriate; caller should silently clear state.
    /// The `explain` action makes this rare — Ignore is now a fail-safe for
    /// malformed responses or empty explanations.
    Ignore,
}

/// Parse a response from the minimal autofix prompt.
///
/// Expected formats:
///   {"action": "fix",     "title": "...", "command": "...",     "rationale": "..."}
///   {"action": "explain", "title": "...", "explanation": "..."}
///   {"action": "ignore"}                            // legacy fallback
///
/// Returns `AutofixDecision::Ignore` for unrecognised JSON or missing required
/// fields (fail-safe: never leave a stale Pending bar).
pub fn parse_autofix_response(text: &str) -> AutofixDecision {
    let json = match extract_json_code_block(text).or_else(|| extract_first_json_object(text)) {
        Some(j) => j,
        None => {
            tracing::warn!(target: "autofix", "no JSON in autofix response, ignoring");
            return AutofixDecision::Ignore;
        }
    };

    let value: serde_json::Value = match serde_json::from_str(json) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(target: "autofix", "failed to parse autofix JSON: {e}, ignoring");
            return AutofixDecision::Ignore;
        }
    };

    match value.get("action").and_then(|v| v.as_str()) {
        Some("fix") => {
            let command = match value.get("command").and_then(|v| v.as_str()) {
                Some(c) if !c.trim().is_empty() => c.to_string(),
                _ => {
                    tracing::warn!(target: "autofix", "fix response missing 'command', ignoring");
                    return AutofixDecision::Ignore;
                }
            };
            let title = value
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Fix")
                .to_string();
            let rationale = value
                .get("rationale")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            AutofixDecision::Fix(RecommendationSet {
                recommended_choice: Some(1),
                choices: vec![RecommendationChoice {
                    choice: 1,
                    title,
                    rationale,
                    actions: vec![RecommendedAction::Send {
                        parent: String::new(),
                        input: command,
                    }],
                }],
            })
        }
        Some("explain") => {
            let explanation = match value.get("explanation").and_then(|v| v.as_str()) {
                Some(e) if !e.trim().is_empty() => e.to_string(),
                _ => {
                    tracing::warn!(target: "autofix", "explain response missing 'explanation', ignoring");
                    return AutofixDecision::Ignore;
                }
            };
            let title = value
                .get("title")
                .and_then(|v| v.as_str())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or("Suggestion")
                .to_string();
            AutofixDecision::Explain { title, explanation }
        }
        Some("ignore") | None => AutofixDecision::Ignore,
        Some(other) => {
            tracing::warn!(target: "autofix", "unknown autofix action {other:?}, ignoring");
            AutofixDecision::Ignore
        }
    }
}

pub fn recommended_choice_index(set: &RecommendationSet) -> usize {
    if let Some(choice_no) = set.recommended_choice {
        if let Some(idx) = set
            .choices
            .iter()
            .position(|choice| choice.choice == choice_no)
        {
            return idx;
        }
    }
    0
}

pub async fn run_recommendation_executor(
    mut rx: mpsc::UnboundedReceiver<ChoiceExecution>,
    event_tx: mpsc::UnboundedSender<AppEvent>,
    shell_mgr: Arc<ShellManager>,
    // Shared so the App can hot-swap the configured delegate agent/model on
    // an `agent_config_changed` settings update without respawning anything.
    // Snapshotted (cloned) under the lock per choice — the table is tiny
    // (one entry) and the lock is never held across an await.
    delegate_agents: Arc<std::sync::Mutex<Vec<DelegateAgentRuntime>>>,
) {
    while let Some(mut exec) = rx.recv().await {
        let delegate_agents = match exec.context.delegate.take() {
            Some(runtime) => vec![*runtime],
            None => delegate_agents.lock().unwrap().clone(),
        };
        if let Some(run) = exec.run {
            // Emit both on the consumer: a successful send can wake this task
            // before the UI finishes finalizing the confirmation.
            crate::telemetry::log_error_fix_accepted(run.offer_id, run.source);
            crate::telemetry::log_error_fix_run_started(run);
        }
        let result =
            match bind_choice_target(&mut exec.choice, exec.context.target_pane_id.as_deref()) {
                Ok(()) => {
                    execute_choice(
                        &exec.choice,
                        exec.insert_only,
                        &shell_mgr,
                        &delegate_agents,
                        &event_tx,
                    )
                    .await
                }
                Err(err) => Err(err),
            };
        let success = result.is_ok();
        if let Some(run) = exec.run {
            crate::telemetry::log_error_fix_run_result(run.offer_id, run.run_id, result.is_ok());
        }
        match result {
            Ok(()) => {}
            Err(err) => {
                let err_str = format!("{:#}", err);
                let _ = event_tx.send(AppEvent::SystemMessage(
                    t!(
                        "system.choice_execution_failed",
                        choice = exec.choice.choice,
                        error = err_str.as_str()
                    )
                    .into_owned(),
                ));
            }
        }
        if let Some((tab_id, prompt_id)) = exec.completion {
            let _ = event_tx.send(AppEvent::RecommendationExecutionSettled {
                tab_id,
                prompt_id,
                success,
            });
        }
    }
}

fn bind_choice_target(
    choice: &mut RecommendationChoice,
    target_pane_id: Option<&str>,
) -> Result<()> {
    for action in &mut choice.actions {
        let requires_target = matches!(action, RecommendedAction::Send { .. })
            || matches!(
                action,
                RecommendedAction::OpenAndSend {
                    target: OpenTarget::Panel,
                    ..
                } | RecommendedAction::Open {
                    target: OpenTarget::Panel,
                    ..
                }
            );
        if requires_target {
            let target = target_pane_id
                .map(str::trim)
                .filter(|target| !target.is_empty())
                .context("the host could not resolve a target pane for this recommendation")?;
            match action {
                RecommendedAction::Send { parent, .. } => *parent = target.to_string(),
                RecommendedAction::OpenAndSend { parent, .. }
                | RecommendedAction::Open { parent, .. } => *parent = Some(target.to_string()),
            }
        } else {
            match action {
                RecommendedAction::OpenAndSend { parent, .. }
                | RecommendedAction::Open { parent, .. } => *parent = None,
                RecommendedAction::Send { .. } => unreachable!(),
            }
        }
    }
    Ok(())
}

async fn execute_choice(
    choice: &RecommendationChoice,
    insert_only: bool,
    shell_mgr: &ShellManager,
    delegate_agents: &[DelegateAgentRuntime],
    event_tx: &mpsc::UnboundedSender<AppEvent>,
) -> Result<()> {
    for action in &choice.actions {
        validate_action(action)?;
        match action {
            RecommendedAction::Send { input, .. }
            | RecommendedAction::OpenAndSend {
                input, agent: None, ..
            } => {
                validate_shell_command_input(input)?;
            }
            _ => {}
        }
    }
    for action in &choice.actions {
        match action {
            RecommendedAction::Send { parent, input } => {
                ensure_non_empty("parent", parent)?;
                ensure_non_empty("input", input)?;
                coordinator_log(&format!(
                    "send begin parent={} insert_only={} input_chars={}",
                    parent,
                    insert_only,
                    input.chars().count(),
                ));
                let action_label = if insert_only { "Inserting" } else { "Sending" };
                let _ = event_tx.send(AppEvent::ExecutionInfo(format!(
                    "{} input to pane {}.",
                    action_label, parent
                )));
                let payload = if insert_only {
                    // TerminalPage::SendProtocolInput replaces \n with \r (Enter).
                    // Trim trailing newlines so insert-only mode doesn't accidentally
                    // execute the command in the target pane.
                    input.trim_end_matches(['\r', '\n']).to_string()
                } else {
                    format!("{input}\r")
                };
                let result = shell_mgr
                    .wt_send_input(parent, &payload)
                    .await
                    .with_context(|| format!("failed to send input to pane {}", parent))?;
                let done_label = if insert_only { "Inserted" } else { "Sent" };
                coordinator_log(&format!(
                    "send success parent={} response={}",
                    parent,
                    summarize_json_for_log(&result)
                ));
                let _ = event_tx.send(AppEvent::ExecutionInfo(format!(
                    "{} input to pane {}.",
                    done_label, parent
                )));
                // Both actions hand control back to the target pane: Run lets
                // the user observe output, while Insert lets them edit or
                // submit the inserted command. Focus is best-effort because
                // the input has already been delivered successfully.
                if let Err(err) = shell_mgr.wt_focus_pane(parent).await {
                    coordinator_log(&format!(
                        "send focus skipped parent={} error={}",
                        parent, err
                    ));
                }
            }
            RecommendedAction::OpenAndSend {
                target,
                parent,
                input,
                agent,
                cwd,
                title,
                direction,
                profile,
            } => {
                // Resolve profile: prefer explicit from LLM, fall back to active pane's profile
                let active_pane = shell_mgr.wt_get_active_pane().await.ok();
                let profile = resolve_agent_profile(profile.as_deref(), active_pane.as_ref());

                ensure_non_empty("input", input)?;
                let runtime = match agent.as_deref() {
                    Some(agent) => Some(lookup_delegate_agent(delegate_agents, agent)?),
                    None => None,
                };
                let runtime_name = runtime.map(|agent| agent.name.as_str());
                let delivery_mode = runtime
                    .map(|agent| agent.prompt_delivery)
                    .unwrap_or(DelegatePromptDelivery::LaunchThenSend);
                let target_label = open_target_label(target);
                coordinator_log(&format!(
                    "open_and_send begin target={} parent={:?} agent={:?} title={:?} direction={:?} delivery_mode={} input_chars={}",
                    target_label,
                    parent,
                    agent,
                    title,
                    direction,
                    delegate_prompt_delivery_label(delivery_mode),
                    input.chars().count(),
                ));
                let _ = event_tx.send(AppEvent::ExecutionInfo(match runtime_name {
                    Some(name) => format!("Opening {} for {}.", target_label, name),
                    None => format!("Opening {}.", target_label),
                }));
                let pinned_session_id = runtime.and_then(|runtime| {
                    pinned_session_id_for_runtime(
                        runtime,
                        delegate_command_launchable(&runtime.commandline),
                    )
                });
                coordinator_log(&format!(
                    "open_and_send pin decision agent={:?} pinned_session_id={:?}",
                    agent, pinned_session_id
                ));
                let commandline = runtime
                    .map(|runtime| {
                        build_delegate_launch_commandline(
                            runtime,
                            Some(input),
                            pinned_session_id.as_deref(),
                        )
                    })
                    .transpose()?;
                let pane_id = match target {
                    OpenTarget::Tab => {
                        // Launch the delegate agent directly as the tab process.
                        let result = shell_mgr
                            .wt_create_tab_with_background(
                                commandline.as_deref(),
                                cwd.as_deref(),
                                title.as_deref().or(runtime_name),
                                profile.as_deref(),
                                false,
                                runtime.map(|runtime| runtime.id.as_str()),
                            )
                            .await
                            .context("failed to create tab")?;
                        coordinator_log(&format!(
                            "open_and_send create_tab response={}",
                            summarize_json_for_log(&result)
                        ));
                        resolve_created_pane_id(&result, "create_tab")?
                    }
                    OpenTarget::Panel => {
                        let parent = required_parent(parent.as_deref(), "open_and_send")?;
                        let result = shell_mgr
                            .wt_split_pane(
                                parent,
                                commandline.as_deref(),
                                cwd.as_deref(),
                                direction.as_deref(),
                                None,
                                profile.as_deref(),
                                runtime.map(|runtime| runtime.id.as_str()),
                            )
                            .await
                            .with_context(|| format!("failed to split pane {}", parent))?;
                        coordinator_log(&format!(
                            "open_and_send split_pane parent={} direction={:?} response={}",
                            parent,
                            direction,
                            summarize_json_for_log(&result)
                        ));
                        resolve_created_pane_id(&result, "split_pane")?
                    }
                };
                coordinator_log(&format!(
                    "open_and_send resolved target={} pane_id={}",
                    target_label, pane_id
                ));
                if runtime.is_some() {
                    crate::telemetry::log_delegate_invoked("Agent");
                }
                let _ = event_tx.send(AppEvent::ExecutionInfo(format!(
                    "Opened {} pane {}.",
                    target_label, pane_id
                )));
                if let (Some(session_id), Some(runtime)) = (pinned_session_id.as_deref(), runtime) {
                    let event = crate::agent_sessions::SessionEvent::SessionStarted {
                        key: session_id.to_string(),
                        cli_source: crate::agent_sessions::CliSource::from(
                            crate::session_registry::SessionHookCliSource::Known(
                                runtime.id.clone(),
                            ),
                        ),
                        pane_session_id: pane_id.clone(),
                        cwd: cwd
                            .as_deref()
                            .map(std::path::PathBuf::from)
                            .unwrap_or_default(),
                        title: String::new(),
                    };
                    coordinator_log(&format!(
                        "open_and_send born-bound registering session_id={} pane={} cli={}",
                        session_id, pane_id, runtime.id
                    ));
                    if event_tx
                        .send(AppEvent::RegisterBornBoundSession { event })
                        .is_err()
                    {
                        tracing::warn!(
                            target: "coordinator",
                            "born-bound registration event queue is unavailable",
                        );
                    }
                }
                if matches!(delivery_mode, DelegatePromptDelivery::LaunchThenSend) {
                    send_input_to_new_pane(shell_mgr, &pane_id, input, event_tx).await?;
                } else {
                    coordinator_log(&format!(
                        "open_and_send startup_prompt_delivery target={} pane_id={}",
                        target_label, pane_id
                    ));
                    // commandline bakes in the user prompt — trace only.
                    tracing::trace!(target: "coordinator.content", commandline = ?commandline, "open_and_send commandline");
                    let _ = event_tx.send(AppEvent::ExecutionInfo(format!(
                        "Passed startup prompt to pane {} on launch.",
                        pane_id
                    )));
                }
            }
            RecommendedAction::Open {
                target,
                parent,
                cwd,
                title,
                direction,
                profile,
            } => {
                // Resolve profile: prefer explicit from LLM, fall back to active pane's profile
                let active_pane = shell_mgr.wt_get_active_pane().await.ok();
                let profile = resolve_agent_profile(profile.as_deref(), active_pane.as_ref());

                let target_label = open_target_label(target);
                coordinator_log(&format!(
                    "open begin target={} parent={:?} title={:?} direction={:?}",
                    target_label, parent, title, direction
                ));
                let _ = event_tx.send(AppEvent::ExecutionInfo(format!(
                    "Opening {}.",
                    target_label
                )));
                let pane_id = match target {
                    OpenTarget::Tab => {
                        let result = shell_mgr
                            .wt_create_tab(
                                None,
                                cwd.as_deref(),
                                title.as_deref(),
                                profile.as_deref(),
                            )
                            .await
                            .context("failed to create tab")?;
                        coordinator_log(&format!(
                            "open create_tab response={}",
                            summarize_json_for_log(&result)
                        ));
                        resolve_created_pane_id(&result, "create_tab")?
                    }
                    OpenTarget::Panel => {
                        let parent = required_parent(parent.as_deref(), "open")?;
                        let result = shell_mgr
                            .wt_split_pane(
                                parent,
                                None,
                                cwd.as_deref(),
                                direction.as_deref(),
                                None,
                                profile.as_deref(),
                                None,
                            )
                            .await
                            .with_context(|| format!("failed to split pane {}", parent))?;
                        coordinator_log(&format!(
                            "open split_pane parent={} direction={:?} response={}",
                            parent,
                            direction,
                            summarize_json_for_log(&result)
                        ));
                        resolve_created_pane_id(&result, "split_pane")?
                    }
                };
                coordinator_log(&format!(
                    "open resolved target={} pane_id={}",
                    target_label, pane_id
                ));
                let _ = event_tx.send(AppEvent::ExecutionInfo(format!(
                    "Opened {} pane {}.",
                    target_label, pane_id
                )));
            }
        }
    }

    Ok(())
}

pub(crate) fn validate_recommendation_set(set: &RecommendationSet) -> Result<()> {
    if !(1..=3).contains(&set.choices.len()) {
        bail!("expected 1 to 3 choices, got {}", set.choices.len());
    }

    let mut seen = BTreeSet::new();
    for choice in &set.choices {
        if !(1..=3).contains(&choice.choice) {
            bail!("choice numbers must be 1..=3");
        }
        if !seen.insert(choice.choice) {
            bail!("duplicate choice number {}", choice.choice);
        }
        ensure_non_empty("title", &choice.title)?;
        if choice.actions.is_empty() {
            bail!("choice {} has no actions", choice.choice);
        }
        for action in &choice.actions {
            validate_action(action)?;
        }
    }

    Ok(())
}

/// Remove choices that would send input back into the helper's own pane.
pub(crate) fn validate_recommendation_set_for_coordinator_target(
    set: &RecommendationSet,
    coordinator_target: Option<&str>,
) -> Result<RecommendationSet> {
    let Some(coordinator_target) = coordinator_target
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return Ok(set.clone());
    };

    let choices: Vec<RecommendationChoice> = set
        .choices
        .iter()
        .filter(|choice| {
            !choice.actions.iter().any(|action| {
                matches!(
                    action,
                    RecommendedAction::Send { parent, .. } if parent == coordinator_target
                )
            })
        })
        .cloned()
        .collect();

    if choices.is_empty() {
        bail!("all choices target the current coordinator pane {coordinator_target}");
    }

    let recommended_choice = set
        .recommended_choice
        .filter(|number| choices.iter().any(|choice| choice.choice == *number));
    Ok(RecommendationSet {
        recommended_choice,
        choices,
    })
}

fn validate_action(action: &RecommendedAction) -> Result<()> {
    match action {
        RecommendedAction::Send { parent: _, input } => {
            // parent may be empty for auto-fix actions (filled in at execution time)
            // Replay shares structural validation; execution checks shell text.
            ensure_non_empty("input", input)?;
        }
        RecommendedAction::OpenAndSend {
            parent,
            input,
            agent,
            direction,
            ..
        } => {
            ensure_non_empty("input", input)?;
            if let Some(parent) = parent.as_deref() {
                ensure_non_empty("parent", parent)?;
            }
            if let Some(agent) = agent.as_deref() {
                ensure_non_empty("agent", agent)?;
            }
            validate_direction(direction.as_deref())?;
        }
        RecommendedAction::Open {
            parent, direction, ..
        } => {
            if let Some(parent) = parent.as_deref() {
                ensure_non_empty("parent", parent)?;
            }
            validate_direction(direction.as_deref())?;
        }
    }

    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShellCommandInputError {
    Empty,
    /// Keep the empty-input diagnostic and the existing line-break classification.
    EmptyWithLineBreak,
    LineBreak,
    AsciiControl,
}

impl std::fmt::Display for ShellCommandInputError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Empty | Self::EmptyWithLineBreak => "field 'input' must not be empty",
            Self::LineBreak => "This command contains a line break. Provide a single-line command, or, if the task needs multiple steps and the tool is available, propose delegating it with `delegate_task_in_new_workspace`.",
            Self::AsciiControl => "shell commands must not contain ASCII control characters (U+0000–U+001F or U+007F)",
        })
    }
}

impl std::error::Error for ShellCommandInputError {}

/// Shell commands are literal single-line text; delegated tasks are separate.
pub(crate) fn validate_shell_command_input(input: &str) -> Result<(), ShellCommandInputError> {
    if input.trim().is_empty() {
        return Err(if input.contains(['\r', '\n']) {
            ShellCommandInputError::EmptyWithLineBreak
        } else {
            ShellCommandInputError::Empty
        });
    }
    if input.contains(['\r', '\n']) {
        return Err(ShellCommandInputError::LineBreak);
    }
    if input.chars().any(|ch| ch.is_ascii_control()) {
        return Err(ShellCommandInputError::AsciiControl);
    }
    Ok(())
}

fn validate_direction(direction: Option<&str>) -> Result<()> {
    let Some(value) = direction else {
        return Ok(());
    };
    if value.is_empty() {
        bail!("field 'direction' must not be empty");
    }
    match value {
        "right" | "left" | "up" | "down" | "auto" | "automatic" => Ok(()),
        other => bail!(
            "invalid direction {:?}; expected right|left|up|down|auto",
            other
        ),
    }
}

fn lookup_delegate_agent<'a>(
    delegate_agents: &'a [DelegateAgentRuntime],
    id: &str,
) -> Result<&'a DelegateAgentRuntime> {
    // Try exact match first, then fall back to the first configured runtime.
    // The ACP agent may request "copilot" but the user configured "codex" —
    // honour the user's delegate setting.
    delegate_agents
        .iter()
        .find(|agent| agent.id == id)
        .or_else(|| delegate_agents.first())
        .ok_or_else(|| anyhow!("no delegate agent configured"))
}

fn pinned_session_id_for_runtime(
    runtime: &DelegateAgentRuntime,
    launchable: bool,
) -> Option<String> {
    if !launchable {
        return None;
    }

    agent_registry::lookup_profile_by_id(agent_registry::resolve_agent_id_from_cmd(
        &runtime.commandline,
    ))
    .new_session_id_flag
    .map(|_| uuid::Uuid::new_v4().to_string())
}

/// Build the delegate launch command line, optionally pinning a session id.
/// When `session_id` is `Some` and the resolved agent advertises
/// `new_session_id_flag`, append `<flag> <session_id>` so WTA controls the id
/// the CLI writes its session under (enables hook-independent binding).
pub fn build_delegate_launch_commandline_with_session(
    runtime: &DelegateAgentRuntime,
    input: Option<&str>,
    session_id: Option<&str>,
) -> Result<String> {
    build_delegate_launch_commandline(runtime, input, session_id)
}

fn ensure_delegate_supported(profile: &agent_registry::AgentProfile) -> Result<()> {
    if agent_registry::is_known_id(profile.id) && !profile.delegate_supported {
        bail!(
            "{} is available through the agent pane, not interactive delegation",
            profile.display_name
        );
    }
    Ok(())
}

pub(crate) fn with_windows_delegate_cwd(commandline: &str, cwd: &str) -> Result<String> {
    anyhow::ensure!(
        std::path::Path::new(cwd).is_absolute(),
        "host split requires an absolute Windows working directory"
    );
    let executable = split_windows_commandline(commandline)
        .into_iter()
        .next()
        .filter(|program| !program.is_empty())
        .ok_or_else(|| anyhow!("delegate command has no executable"))?;
    let quoted = quote_windows_commandline_arg(&executable);
    let always_quoted = format!("\"{executable}\"");
    let arguments = commandline
        .strip_prefix(&always_quoted)
        .or_else(|| commandline.strip_prefix(&quoted))
        .ok_or_else(|| anyhow!("delegate executable quoting is unsupported"))?
        .trim_start();
    // Keep the existing native argument string intact, including cmd /c shim
    // quoting. Encoded script data bypasses WT's environment-string expansion.
    let script = format!(
        "$ErrorActionPreference='Stop';\
         $p=New-Object System.Diagnostics.Process;\
         $p.StartInfo.FileName={};\
         $p.StartInfo.Arguments={};\
         $p.StartInfo.WorkingDirectory={};\
         $p.StartInfo.UseShellExecute=$false;\
         [void]$p.Start();$p.WaitForExit();exit $p.ExitCode",
        ps_single_quote(&executable),
        ps_single_quote(arguments),
        ps_single_quote(cwd),
    );
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    Ok(format!(
        "powershell.exe -NoLogo -NoProfile -EncodedCommand {}",
        crate::osc52::base64_encode(&utf16)
    ))
}

fn delegate_command_tokens(commandline: &str) -> Result<Vec<String>> {
    let commandline = commandline.trim();
    if commandline.is_empty() {
        bail!("delegate agent runtime commandline is empty");
    }
    let tokens = split_windows_commandline(commandline);
    if tokens.first().is_none_or(String::is_empty) {
        bail!("delegate agent runtime commandline has no executable");
    }
    Ok(tokens)
}

fn build_delegate_launch_commandline(
    runtime: &DelegateAgentRuntime,
    input: Option<&str>,
    session_id: Option<&str>,
) -> Result<String> {
    let commandline = runtime.commandline.trim();
    delegate_command_tokens(commandline)?;
    // Resolve bare names (e.g. "claude" → "claude.exe") at launch time so we
    // always see the current PATH, not a stale snapshot from process startup.
    let resolved = resolve_commandline_executable(commandline);

    // Identify the agent profile from the *raw* command line so flag lookups
    // (model, session id) see the real CLI -- not a later `cmd /c` wrapper, and
    // not the PATH-resolved exe (which may be a quoted path containing spaces
    // that a naive whitespace split would mangle into `"C:\Program`).
    // `resolve_agent_id_from_cmd` tokenizes correctly and also recognizes
    // adapter launches (e.g. `npx -y @agentclientprotocol/claude-agent-acp` -> claude).
    // Using the same raw command line that `delegate_with_context` inspects to
    // decide whether to pin a session id keeps that decision and the flag we
    // append here in agreement -- otherwise we could register a born-bound id
    // that the CLI was never actually launched with.
    let profile = agent_registry::lookup_profile_by_id(agent_registry::resolve_agent_id_from_cmd(
        commandline,
    ));
    ensure_delegate_supported(profile)?;

    // If a model is configured, append --model <value> using the agent's model flags.
    let with_model = if let Some(ref model) = runtime.model {
        if let Some(flag) = profile.model_flags.first() {
            format!("{} {} {}", resolved, flag, model)
        } else {
            resolved.clone()
        }
    } else {
        resolved.clone()
    };

    // Pin a caller-chosen session id when the agent supports it, so the launched
    // CLI writes its session under a known id (enables hook-independent binding).
    // Appended here — before any `cmd /c` wrap below — so the flag lands on the
    // agent CLI, not on `cmd`.
    let with_session = match (session_id, profile.new_session_id_flag) {
        (Some(sid), Some(flag)) => format!("{} {} {}", with_model, flag, sid),
        _ => with_model,
    };
    let resolved_ref = with_session.as_str();

    let use_cmd = needs_shell_launch(&resolved);
    let raw = match input {
        // Interactive (no prompt): launch the bare agent CLI regardless of
        // the configured prompt-delivery mode.
        None => resolved_ref.to_string(),
        Some(input) => match runtime.prompt_delivery {
            DelegatePromptDelivery::LaunchThenSend => resolved_ref.to_string(),
            DelegatePromptDelivery::LaunchWithStartupPrompt => {
                ensure_non_empty("input", input)?;
                // Keep the existing multiline PowerShell transport for known
                // agents (#403). Only prompts actually passed to cmd /c need
                // normalization, including context added by direct delegation.
                if use_cmd && input.contains('\n') && is_direct_known_agent_command(commandline) {
                    return Ok(build_shell_multiline_delegate_launch(
                        commandline,
                        profile,
                        runtime.model.as_deref(),
                        session_id,
                        input,
                        pwsh_available(),
                    ));
                }
                build_delegate_startup_prompt_commandline(resolved_ref, input, use_cmd)?
            }
        },
    };
    if use_cmd {
        // When the batch path itself is quoted, CMD consumes the outer pair.
        if raw.starts_with('"')
            && input.is_some()
            && runtime.prompt_delivery == DelegatePromptDelivery::LaunchWithStartupPrompt
        {
            return Ok(format!("cmd /c \"{raw}\""));
        }
        return Ok(format!("cmd /c {}", raw));
    }
    Ok(raw)
}

const CMD_PROMPT_REPLACEMENTS: [char; 10] = [
    '"', '%', '!', '\r', '\n', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}',
];

fn normalize_cmd_delegate_prompt(input: &str) -> Cow<'_, str> {
    if !input.contains(CMD_PROMPT_REPLACEMENTS) {
        return Cow::Borrowed(input);
    }
    Cow::Owned(
        input
            .replace("\r\n", "'")
            .replace(CMD_PROMPT_REPLACEMENTS, "'"),
    )
}

/// Stage the same text that the selected proposal chat displays and Enter dispatches.
pub(crate) fn prepare_delegate_prompts(
    set: &mut RecommendationSet,
    runtime: Option<DelegateAgentRuntime>,
) -> Result<Option<DelegateAgentRuntime>> {
    let Some(mut runtime) = runtime else {
        return Ok(None);
    };
    let mut prompts = set
        .choices
        .iter_mut()
        .flat_map(|choice| &mut choice.actions)
        .filter_map(|action| match action {
            RecommendedAction::OpenAndSend {
                agent: Some(_),
                input,
                ..
            } => Some(input),
            _ => None,
        })
        .peekable();
    if prompts.peek().is_none() {
        return Ok(None);
    }
    runtime.commandline = resolve_commandline_executable(runtime.commandline.trim());
    if runtime.prompt_delivery == DelegatePromptDelivery::LaunchWithStartupPrompt
        && needs_shell_launch(&runtime.commandline)
    {
        // Prepare a single-line proposal before approval. Direct delegation can
        // still use the existing multiline PowerShell transport for known agents.
        for input in prompts {
            if let Cow::Owned(normalized) = normalize_cmd_delegate_prompt(input) {
                *input = normalized;
            }
            // Count the complete command, reserving the launch-time UUID for
            // agents that support it. CMD's limit is in UTF-16 code units.
            let launch = build_delegate_launch_commandline(
                &runtime,
                Some(input),
                Some("00000000-0000-0000-0000-000000000000"),
            )?;
            if launch.encode_utf16().count() > 8191 {
                bail!(
                    "The CMD launch exceeds 8191 characters. Shorten the delegated task and retry."
                );
            }
        }
    }
    Ok(Some(runtime))
}

fn is_direct_known_agent_command(commandline: &str) -> bool {
    split_windows_commandline(commandline)
        .first()
        .map(|command| agent_registry::lookup_profile(command).id != "unknown")
        .unwrap_or(false)
}

/// Split an agent commandline into PowerShell invocation tokens, replacing a
/// batch shim only with its adjacent `.ps1` companion or the known profile id.
fn powershell_invocation_tokens(
    commandline: &str,
    profile: &agent_registry::AgentProfile,
) -> Vec<String> {
    let mut tokens = split_windows_commandline(commandline);
    let Some(first) = tokens.first_mut() else {
        return tokens;
    };
    let path = std::path::Path::new(first);
    let is_batch = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
        })
        .unwrap_or(false);
    if !is_batch {
        return tokens;
    }

    let is_explicit_path = first.contains('\\') || first.contains('/');
    if is_explicit_path {
        let companion = path.with_extension("ps1");
        if companion.is_file() {
            *first = companion.to_string_lossy().into_owned();
            return tokens;
        }
    }

    *first = profile.id.to_string();
    tokens
}

/// Build a delegate launch commandline that runs a `.cmd`/`.bat` shim agent from
/// PowerShell 7 with the prompt delivered as inline base64 (issue #403).
///
/// The prompt is base64-encoded (an inert `[A-Za-z0-9+/=]` payload — no shell
/// syntax characters and no `%`, so it survives WT's
/// `ExpandEnvironmentStringsW` and the commandline transport untouched), decoded
/// inside pwsh into `$p`, then handed to the agent via `& <agent> … $p` — the same
/// PATH-resolved invocation a user would type. pwsh's native-argument passing
/// delivers the multi-line `$p` to the CLI verbatim (unlike Windows PowerShell
/// 5.1). Requires `pwsh` on PATH; callers gate on [`pwsh_available`].
fn build_pwsh_base64_launch(
    commandline: &str,
    profile: &agent_registry::AgentProfile,
    model: Option<&str>,
    session_id: Option<&str>,
    input: &str,
) -> String {
    let b64 = crate::osc52::base64_encode(input.as_bytes());

    // `& <agent tokens> [flags] $p` — every literal token single-quoted for
    // PowerShell; `$p` (the decoded prompt) stays a bare variable reference.
    let mut call = String::from("& ");
    for (i, tok) in powershell_invocation_tokens(commandline, profile)
        .iter()
        .enumerate()
    {
        if i > 0 {
            call.push(' ');
        }
        call.push_str(&ps_single_quote(tok));
    }
    if let (Some(model), Some(flag)) = (model, profile.model_flags.first()) {
        call.push(' ');
        call.push_str(&ps_single_quote(flag));
        call.push(' ');
        call.push_str(&ps_single_quote(model));
    }
    if let (Some(sid), Some(flag)) = (session_id, profile.new_session_id_flag) {
        call.push(' ');
        call.push_str(&ps_single_quote(flag));
        call.push(' ');
        call.push_str(&ps_single_quote(sid));
    }
    if let PromptFlag::Flag(flag) = profile.delegate_prompt_flag {
        call.push(' ');
        call.push_str(&ps_single_quote(flag));
    }
    call.push_str(" $p");

    let script = format!(
        "$p = [System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('{b64}')); {call}; exit $LASTEXITCODE"
    );
    format!(
        "pwsh -NoProfile -Command {}",
        quote_windows_commandline_arg(&script)
    )
}

fn build_shell_multiline_delegate_launch(
    commandline: &str,
    profile: &agent_registry::AgentProfile,
    model: Option<&str>,
    session_id: Option<&str>,
    input: &str,
    has_pwsh: bool,
) -> String {
    if has_pwsh {
        return build_pwsh_base64_launch(commandline, profile, model, session_id, input);
    }
    build_windows_powershell_base64_launch(commandline, profile, model, session_id, input)
}

/// Build the host fallback for a known agent using Windows PowerShell 5.1.
///
/// The original prompt remains base64-encoded until the inline script runs.
/// Before invoking the same bare command a user would type, the script replaces
/// the characters that PowerShell 5.1's legacy native binder cannot preserve
/// with ASCII HTML entities and tells the model to decode them exactly once.
fn build_windows_powershell_base64_launch(
    commandline: &str,
    profile: &agent_registry::AgentProfile,
    model: Option<&str>,
    session_id: Option<&str>,
    input: &str,
) -> String {
    let b64 = crate::osc52::base64_encode(input.as_bytes());
    let mut call = String::from("& ");
    for (i, token) in powershell_invocation_tokens(commandline, profile)
        .iter()
        .enumerate()
    {
        if i > 0 {
            call.push(' ');
        }
        call.push_str(&ps_single_quote(token));
    }
    if let (Some(model), Some(flag)) = (model, profile.model_flags.first()) {
        call.push(' ');
        call.push_str(&ps_single_quote(flag));
        call.push(' ');
        call.push_str(&ps_single_quote(model));
    }
    if let (Some(sid), Some(flag)) = (session_id, profile.new_session_id_flag) {
        call.push(' ');
        call.push_str(&ps_single_quote(flag));
        call.push(' ');
        call.push_str(&ps_single_quote(sid));
    }
    if let PromptFlag::Flag(flag) = profile.delegate_prompt_flag {
        call.push(' ');
        call.push_str(&ps_single_quote(flag));
    }
    call.push_str(" $p");

    let script = format!(
        r#"$p=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{b64}'));$p=$p.Replace('&','&amp;').Replace('"','&quot;');$p=[regex]::Replace($p,'(\\+)\z',{{param($m)'&#92;'*$m.Value.Length}});$p='[WTA transport note: decode HTML entities exactly once before interpreting the task and terminal context.]'+"`n`n"+$p;{call};exit $LASTEXITCODE"#
    );
    format!(
        "powershell.exe -NoProfile -Command {}",
        quote_windows_commandline_arg(&script)
    )
}

/// Quote a string as a PowerShell single-quoted literal (only `'` is special,
/// doubled).
fn ps_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Whether PowerShell 7 (`pwsh.exe`) is available on `PATH`. The host base64
/// delegate launch needs pwsh's correct native-argument passing; Windows
/// PowerShell 5.1 (`powershell.exe`) cannot preserve embedded double quotes or
/// a terminal backslash through a native CLI shim without prompt normalization.
fn pwsh_available() -> bool {
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|dir| dir.join("pwsh.exe").is_file()))
        .unwrap_or(false)
}

/// Resolve the first token (executable) of a commandline using the agent CLI
/// registry's PATH search order.  Returns the commandline with the resolved
/// executable, or the original commandline unchanged.
fn resolve_commandline_executable(commandline: &str) -> String {
    #[cfg(test)]
    if let Some(resolved) = TEST_EXECUTABLE_RESOLVER.with(|resolver| {
        resolver
            .borrow()
            .as_ref()
            .map(|resolve| resolve(commandline))
    }) {
        return resolved;
    }
    let tokens = split_windows_commandline(commandline);
    if let Some(first) = tokens.first().filter(|program| !program.is_empty()) {
        let resolved = agent_registry::resolve_bare_agent_name(first);
        if resolved != *first {
            let mut parts = vec![resolved];
            parts.extend(tokens[1..].iter().cloned());
            let args: Vec<&str> = parts.iter().map(String::as_str).collect();
            return join_windows_commandline(&args);
        }
    }
    commandline.to_string()
}

#[cfg(test)]
thread_local! {
    static TEST_EXECUTABLE_RESOLVER: std::cell::RefCell<Option<Box<dyn Fn(&str) -> String>>> =
        const { std::cell::RefCell::new(None) };
}

/// Only current-thread tests may hold this guard across an await. Mock Terminal
/// requests do not launch providers, so their command resolution must not depend
/// on installed CLIs or mutate the process-wide PATH.
/// Real-provider installation, authentication, and launches belong in E2E tests.
#[cfg(test)]
pub(crate) struct TestExecutableResolver(std::marker::PhantomData<std::rc::Rc<()>>);

#[cfg(test)]
impl Drop for TestExecutableResolver {
    fn drop(&mut self) {
        TEST_EXECUTABLE_RESOLVER.with(|resolver| *resolver.borrow_mut() = None);
    }
}

#[cfg(test)]
pub(crate) fn override_test_executable_resolver(
    resolve: impl Fn(&str) -> String + 'static,
) -> TestExecutableResolver {
    TEST_EXECUTABLE_RESOLVER.with(|resolver| {
        assert!(
            resolver.borrow().is_none(),
            "test resolver cannot be nested"
        );
        *resolver.borrow_mut() = Some(Box::new(resolve));
    });
    TestExecutableResolver(std::marker::PhantomData)
}

#[cfg(test)]
pub(crate) fn mock_native_delegate_executables() -> TestExecutableResolver {
    override_test_executable_resolver(|commandline| {
        let mut tokens = split_windows_commandline(commandline);
        assert!(
            matches!(
                tokens[0].as_str(),
                "copilot"
                    | "claude"
                    | "codex"
                    | "gemini"
                    | "opencode"
                    | "antigravity"
                    | "agy"
                    | "npx"
            ),
            "mock resolver only accepts known bare launch commands"
        );
        // No executable is created or launched: mock Terminal requests only record commands.
        let profile = agent_registry::lookup_profile(&tokens[0]);
        let executable = if agent_registry::is_known_id(profile.id) {
            profile.cli_executable
        } else {
            tokens[0].as_str()
        };
        tokens[0] = format!("C:\\wta-unit-mock\\{executable}.exe");
        let args: Vec<&str> = tokens.iter().map(String::as_str).collect();
        join_windows_commandline(&args)
    })
}

fn resolve_delegate_runtime_commandline(
    delegate_agent_cmd: Option<&str>,
    agent_cmd: Option<&str>,
) -> Option<String> {
    if let Some(commandline) = delegate_agent_cmd
        .map(str::trim)
        .filter(|cmd| !cmd.is_empty())
    {
        // Strip ACP flags if present — the delegate path uses CLI mode, not ACP.
        // This handles cases where the same custom entry is used for both ACP
        // (agent pane) and delegation (? prompt).
        if let Some(stripped) = agent_registry::strip_acp_flags_for_delegate(commandline) {
            return Some(stripped);
        }
        return Some(commandline.to_string());
    }

    // Strip ACP-specific flags from the agent command to get a clean delegate command.
    if let Some(delegate) = agent_registry::strip_acp_flags_for_delegate(agent_cmd?) {
        return Some(delegate);
    }

    // For non-ACP agents, derive the delegate command from the base executable name.
    let tokens = split_windows_commandline(agent_cmd?);
    let command = tokens.first().filter(|program| !program.is_empty())?;
    Some(command.clone())
}

/// Returns true if the command needs a `cmd /c` wrapper to run via CreateProcess.
/// .exe files and shells (cmd, powershell, pwsh) don't need wrapping.
/// Bare names like "codex" need wrapping if they resolve to .cmd/.bat on PATH.
pub(crate) fn needs_cmd_wrapper(command: &str) -> bool {
    let unquoted = command.trim_matches('"');
    let lower = unquoted.to_ascii_lowercase();

    // Already a .exe or a shell — no wrapping needed.
    if lower.ends_with(".exe") || lower.ends_with(".com") {
        return false;
    }
    let basename = lower
        .rsplit(|ch: char| ch == '\\' || ch == '/')
        .next()
        .unwrap_or(&lower);
    if matches!(
        basename,
        "cmd" | "cmd.exe" | "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe"
    ) {
        return false;
    }

    // If it's an absolute/relative path with an extension, check the extension.
    if let Some(ext) = std::path::Path::new(unquoted).extension() {
        let ext = ext.to_ascii_lowercase();
        return ext == "cmd" || ext == "bat";
    }

    // Bare name (e.g. "codex") — check if <name>.exe exists on PATH.
    // If it does, CreateProcess can find it directly; no wrapper needed.
    use std::env;
    if let Ok(path_var) = env::var("PATH") {
        let exe_name = format!("{}.exe", unquoted);
        for dir in env::split_paths(&path_var) {
            if dir.join(&exe_name).is_file() {
                return false;
            }
        }
    }

    // No .exe found on PATH — likely a .cmd/.bat shim, needs wrapping.
    true
}

/// Decode the argument format used by `join_windows_commandline`, not shell syntax.
pub fn split_windows_commandline(commandline: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut chars = commandline.chars().peekable();

    while let Some(&next) = chars.peek() {
        if next.is_whitespace() {
            chars.next();
            continue;
        }

        // Even the first token uses argument rules: it may be a Linux path
        // containing literal quotes, rather than a Windows executable name.
        let mut arg = String::new();
        let mut in_quotes = false;
        while let Some(ch) = chars.next() {
            match ch {
                ch if ch.is_whitespace() && !in_quotes => break,
                '\\' => {
                    let mut count = 1;
                    while chars.next_if_eq(&'\\').is_some() {
                        count += 1;
                    }
                    if chars.peek() == Some(&'"') {
                        arg.extend(std::iter::repeat_n('\\', count / 2));
                        if count % 2 == 1 {
                            chars.next();
                            arg.push('"');
                        }
                    } else {
                        arg.extend(std::iter::repeat_n('\\', count));
                    }
                }
                '"' if in_quotes && chars.next_if_eq(&'"').is_some() => arg.push('"'),
                '"' => in_quotes = !in_quotes,
                _ => arg.push(ch),
            }
        }
        args.push(arg);
    }

    args
}

fn required_parent<'a>(parent: Option<&'a str>, action_type: &str) -> Result<&'a str> {
    let parent = parent.context(format!(
        "field 'parent' is required for {} target panel",
        action_type
    ))?;
    ensure_non_empty("parent", parent)?;
    Ok(parent)
}

async fn send_input_to_new_pane(
    shell_mgr: &ShellManager,
    pane_id: &str,
    input: &str,
    event_tx: &mpsc::UnboundedSender<AppEvent>,
) -> Result<()> {
    ensure_non_empty("session_id", pane_id)?;
    ensure_non_empty("input", input)?;
    coordinator_log(&format!(
        "open_and_send send_input_begin pane_id={} wait_ms=700 input_chars={}",
        pane_id,
        input.chars().count(),
    ));
    let _ = event_tx.send(AppEvent::ExecutionInfo(format!(
        "Sending input to pane {}.",
        pane_id
    )));
    sleep(Duration::from_millis(700)).await;
    let result = shell_mgr
        .wt_send_input(pane_id, &format!("{input}\r"))
        .await
        .with_context(|| format!("failed to send input to pane {}", pane_id))?;
    coordinator_log(&format!(
        "open_and_send send_input_success pane_id={} response={}",
        pane_id,
        summarize_json_for_log(&result)
    ));
    let _ = event_tx.send(AppEvent::ExecutionInfo(format!(
        "Sent input to pane {}.",
        pane_id
    )));
    Ok(())
}

pub fn join_windows_commandline(args: &[&str]) -> String {
    args.iter()
        .map(|arg| quote_windows_commandline_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn build_delegate_startup_prompt_commandline(
    commandline: &str,
    input: &str,
    use_cmd: bool,
) -> Result<String> {
    let tokens = delegate_command_tokens(commandline)?;

    let mut args = Vec::with_capacity(tokens.len() + 2);
    args.extend(tokens.iter().map(String::as_str));

    // Look up the agent's prompt flag from the registry.
    let exe = tokens.first().map(|s| s.trim_matches('"')).unwrap_or("");
    let profile = agent_registry::lookup_profile(exe);
    if let PromptFlag::Flag(flag) = profile.delegate_prompt_flag {
        args.push(flag);
    }
    if use_cmd {
        // A batch path or fixed argument can contain an ampersand without spaces.
        let launcher = args
            .iter()
            .map(|arg| {
                if arg.contains('&') {
                    always_quote_windows_arg(arg)
                } else {
                    quote_windows_commandline_arg(arg)
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let prompt = always_quote_windows_arg(&normalize_cmd_delegate_prompt(input));
        return Ok(format!("{launcher} {prompt}"));
    }
    args.push(input);
    Ok(join_windows_commandline(&args))
}

/// Quote a string for safe use inside `bash -c '...'`.
///
/// Wraps the input in single quotes, preventing ALL shell expansion
/// (variable expansion, command substitution, globbing, etc.).  The only
/// character that cannot appear inside single quotes is a single quote
/// itself, which is escaped using the standard POSIX idiom:
///
///   `'text'\''more text'`
///
/// Safety through `CreateProcessW`: Windows only treats `\"` specially
/// inside double-quoted strings — the `'\''` sequence's `\'` passes
/// through as a literal backslash + single quote, which is exactly what
/// bash expects for the escaped quote.
pub(crate) fn sh_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Build the bash command that launches the delegate agent inside a WSL distro.
///
/// The (possibly multi-line) prompt may contain shell syntax characters and is
/// delivered as an **inline base64 payload**, decoded in-distro into `$prompt`
/// and handed to the agent as a single `"$prompt"` argument. base64's alphabet
/// (`[A-Za-z0-9+/=]`) has no shell syntax characters, whitespace, or `%`, so
/// the payload is immune to every re-parsing layer between here and the inner
/// login bash:
///
/// * WT `ConptyConnection` runs `ExpandEnvironmentStringsW` on the commandline
///   before `CreateProcessW` (see `ConptyConnection.cpp`), so a raw `%VAR%` in
///   the prompt would be Windows-expanded — base64 has no `%`.
/// * the `wsl.exe` interop performs one round of double-quote-context expansion
///   (`$(…)`, backtick, `$…`) — even inside single quotes — before the inner
///   `bash -lc` runs. base64 triggers none of it.
///
/// The agent invocation and the fixed decode wrapper are escaped for that
/// `wsl.exe` expansion pass via [`escape_for_intermediate_shell`], so the inner
/// bash receives the command verbatim and performs the `$(base64 -d …)` /
/// `$prompt` expansion exactly once. Validated md5-exact through an
/// `ExpandEnvironmentStringsW` + `CreateProcessW` probe (issue #404).
///
/// Callers wrap the result with `quote_windows_commandline_arg`, embed in
/// `bash -lc <escaped>`, then `wsl -d <distro> --cd "<cwd>" -- <full>` before
/// `CreateProcessW`.
pub(crate) fn build_wsl_delegate_commandline(
    runtime: &DelegateAgentRuntime,
    input: Option<&str>,
    session_id: Option<&str>,
) -> Result<String> {
    let agent_cmd = runtime.commandline.trim();
    let tokens = delegate_command_tokens(agent_cmd)?;
    let profile = wsl_delegate_profile(runtime);
    ensure_delegate_supported(profile)?;

    // Agent invocation: the CLI tokens plus model / session-id flags, each
    // single-quoted for the inner bash.
    let mut parts: Vec<String> = tokens.iter().map(|token| sh_quote(token)).collect();
    if let Some(ref model) = runtime.model {
        if let Some(flag) = profile.model_flags.first() {
            parts.push(sh_quote(flag));
            parts.push(sh_quote(model));
        }
    }
    if let (Some(sid), Some(flag)) = (session_id, profile.new_session_id_flag) {
        parts.push(sh_quote(flag));
        parts.push(sh_quote(sid));
    }
    let agent_invocation = parts.join(" ");

    // Only bake a startup prompt when the delivery mode asks for one.
    let startup_prompt = match input {
        Some(input)
            if matches!(
                runtime.prompt_delivery,
                DelegatePromptDelivery::LaunchWithStartupPrompt
            ) && !input.is_empty() =>
        {
            Some(input)
        }
        _ => None,
    };

    // `exec` so the agent CLI replaces bash as the pane's process.
    let bash_command = match startup_prompt {
        Some(input) => {
            let b64 = crate::osc52::base64_encode(input.as_bytes());
            let prompt_arg = match profile.delegate_prompt_flag {
                PromptFlag::Flag(flag) => format!("{} \"$prompt\"", sh_quote(flag)),
                PromptFlag::Positional => "\"$prompt\"".to_string(),
            };
            format!("prompt=$(base64 -d <<< '{b64}'); exec {agent_invocation} {prompt_arg}")
        }
        None => format!("exec {agent_invocation}"),
    };

    Ok(transport_wsl_bash_command(&bash_command))
}

fn normalize_delegate_resume_alias(
    commandline: &str,
    profile: &agent_registry::AgentProfile,
) -> String {
    if agent_registry::is_known_id(profile.id) && profile.cli_executable != profile.id {
        let mut tokens = split_windows_commandline(commandline);
        if tokens
            .first()
            .is_some_and(|executable| executable.eq_ignore_ascii_case(profile.id))
        {
            tokens[0] = profile.cli_executable.to_string();
            let args: Vec<&str> = tokens.iter().map(String::as_str).collect();
            return join_windows_commandline(&args);
        }
    }
    commandline.to_string()
}

// Legacy host invocation coverage only. Live host resume is profile-owned in Terminal.
#[cfg(test)]
pub(crate) fn build_delegate_resume_commandline(
    runtime: &DelegateAgentRuntime,
    session_id: &str,
) -> Result<String> {
    let commandline = runtime.commandline.trim();
    delegate_command_tokens(commandline)?;
    let profile = agent_registry::lookup_profile_by_id(agent_registry::resolve_agent_id_from_cmd(
        commandline,
    ));
    ensure_delegate_supported(profile)?;
    if profile.resume_flag.is_empty() {
        bail!("delegate agent does not support resume");
    }
    let resolved =
        resolve_commandline_executable(&normalize_delegate_resume_alias(commandline, profile));
    if needs_shell_launch(&resolved) {
        let mut tokens = delegate_command_tokens(&resolved)?;
        let executable = &tokens[0];
        let path = std::path::Path::new(executable);
        let shim = if path.is_file() {
            Some(path.to_path_buf())
        } else if !executable.contains('\\') && !executable.contains('/') {
            std::env::var_os("PATH").and_then(|path| {
                std::env::split_paths(&path)
                    .map(|directory| directory.join(executable))
                    .find(|candidate| candidate.is_file())
            })
        } else {
            None
        };
        let shim =
            shim.ok_or_else(|| anyhow!("delegate batch resume is unsupported: shim not found"))?;
        let shim = if shim.is_absolute() {
            shim
        } else {
            std::env::current_dir()
                .context("resolve delegate batch resume shim")?
                .join(shim)
        };
        let companion = shim.with_extension("ps1");
        // Never pass a resume id through cmd's parser or fall back to another
        // PATH-resolved provider. Only the exact shim's companion is supported.
        if !companion.is_file() {
            bail!("delegate batch resume is unsupported without an adjacent PowerShell companion");
        }
        tokens[0] = shim.to_string_lossy().into_owned();
        let args: Vec<&str> = tokens.iter().map(String::as_str).collect();
        let mut invocation =
            powershell_invocation_tokens(&join_windows_commandline(&args), profile);
        anyhow::ensure!(
            invocation.first().map(String::as_str) == companion.to_str(),
            "delegate batch resume is unsupported: PowerShell companion changed"
        );
        invocation.push(profile.resume_flag.to_string());
        invocation.push(session_id.to_string());
        let call = invocation
            .iter()
            .map(|token| ps_single_quote(token))
            .collect::<Vec<_>>()
            .join(" ");
        let script = format!("$ErrorActionPreference='Stop'; & {call}; exit $LASTEXITCODE");
        let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        return Ok(format!(
            "powershell.exe -NoLogo -NoProfile -EncodedCommand {}",
            crate::osc52::base64_encode(&utf16)
        ));
    }
    let resume = format!(
        "{} {} {}",
        resolved,
        profile.resume_flag,
        quote_windows_commandline_arg(session_id)
    );
    Ok(resume)
}

pub(crate) fn build_wsl_delegate_resume_commandline(
    runtime: &DelegateAgentRuntime,
    session_id: &str,
) -> Result<String> {
    let agent_cmd = runtime.commandline.trim();
    let profile = wsl_delegate_profile(runtime);
    let commandline = normalize_delegate_resume_alias(agent_cmd, profile);
    let tokens = delegate_command_tokens(&commandline)?;
    ensure_delegate_supported(profile)?;
    if profile.resume_flag.is_empty() {
        bail!("delegate agent does not support resume");
    }

    let mut parts: Vec<String> = tokens.iter().map(|token| sh_quote(token)).collect();
    parts.push(sh_quote(profile.resume_flag));
    parts.push(sh_quote(session_id));
    Ok(transport_wsl_bash_command(&format!(
        "exec {}",
        parts.join(" ")
    )))
}

fn transport_wsl_bash_command(command: &str) -> String {
    if command.contains('%') {
        // ConPTY expands Windows environment strings before WSL receives
        // the command, even inside quotes. Decode the already-quoted Bash
        // script only after crossing that boundary.
        let payload = crate::osc52::base64_encode(command.as_bytes());
        escape_for_intermediate_shell(&format!(
            "wta_script=$(base64 -d <<< '{payload}') && eval \"$wta_script\""
        ))
    } else {
        escape_for_intermediate_shell(command)
    }
}

pub(crate) fn build_wsl_delegate_resume_launch(
    runtime: &DelegateAgentRuntime,
    session_id: &str,
    distro: &str,
    cwd: Option<&str>,
) -> Result<String> {
    let command = build_wsl_delegate_resume_commandline(runtime, session_id)?;
    let cwd_arg = cwd
        .map(|cwd| format!(" --cd {}", quote_windows_commandline_arg(cwd)))
        .unwrap_or_default();
    Ok(format!(
        "wsl.exe -d {}{cwd_arg} -- bash -lc {}",
        quote_windows_commandline_arg(distro),
        quote_windows_commandline_arg(&command),
    ))
}

/// Escape a bash command so it survives the single round of double-quote-context
/// shell expansion the `wsl.exe` interop applies to `bash -lc "<cmd>"` before the
/// inner login bash sees it.
///
/// That pass performs command substitution (`$(…)`, backtick) and parameter
/// expansion (`$…`) — even inside single quotes — plus one level of backslash
/// processing, but not full command parsing. Escaping every `$`, backtick, and
/// `\` with a leading backslash makes the pass a no-op: it consumes exactly one
/// backslash level and hands the inner bash the command verbatim.
fn escape_for_intermediate_shell(cmd: &str) -> String {
    let mut out = String::with_capacity(cmd.len() + 16);
    for ch in cmd.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '$' => out.push_str("\\$"),
            '`' => out.push_str("\\`"),
            _ => out.push(ch),
        }
    }
    out
}

/// Returns true if the command cannot be launched directly via CreateProcess
/// and should be typed into a shell tab instead (e.g. npm .cmd/.bat shims).
pub fn needs_shell_launch(commandline: &str) -> bool {
    let first_token = split_windows_commandline(commandline)
        .into_iter()
        .next()
        .unwrap_or_default();
    needs_cmd_wrapper(&first_token)
}

/// Returns true if the first token of `commandline` can actually be launched —
/// i.e. it resolves to a real program: a shell, an `.exe`/`.cmd`/`.bat`/`.com`
/// found on PATH, or an existing file. Used to detect a misconfigured /
/// nonexistent delegate agent so the delegate can keep that doomed launch out
/// of the prompt-baking path and instead launch it bare, where the failure is
/// clean and stays visible (a shell-wrapped miss prints "not recognized" and
/// exits non-zero; a direct `.exe` miss fails to start — either way WT keeps
/// the pane open). Baking the active pane's output into the launch is fragile:
/// once the command is shell-wrapped, a stray `"`/`&` in that arbitrary text
/// can unbalance the shell's quoting so it exits 0 and the pane closes before
/// the error is readable. Known built-in agents are covered because
/// `resolve_commandline_executable` first resolves them to a concrete path.
pub fn delegate_command_launchable(commandline: &str) -> bool {
    let resolved = resolve_commandline_executable(commandline);
    let token = match split_windows_commandline(&resolved).into_iter().next() {
        Some(t) => t,
        None => return false,
    };
    let unquoted = token.trim_matches('"');
    if unquoted.is_empty() {
        return false;
    }
    let lower = unquoted.to_ascii_lowercase();
    let basename = lower
        .rsplit(|c: char| c == '\\' || c == '/')
        .next()
        .unwrap_or(&lower);
    // Shells are always launchable.
    if matches!(
        basename,
        "cmd" | "cmd.exe" | "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe"
    ) {
        return true;
    }
    let path = std::path::Path::new(unquoted);
    // An explicit path (contains a separator): it must exist as a file — try the
    // common executable extensions when none was given.
    if unquoted.contains('\\') || unquoted.contains('/') {
        if path.is_file() {
            return true;
        }
        if path.extension().is_none() {
            for ext in ["exe", "cmd", "bat", "com"] {
                if path.with_extension(ext).is_file() {
                    return true;
                }
            }
        }
        return false;
    }
    // A bare name: search PATH. With an extension look for it verbatim; otherwise
    // try the common executable extensions.
    let Ok(path_var) = std::env::var("PATH") else {
        return false;
    };
    let has_ext = path.extension().is_some();
    for dir in std::env::split_paths(&path_var) {
        if has_ext {
            if dir.join(unquoted).is_file() {
                return true;
            }
        } else {
            for ext in ["exe", "cmd", "bat", "com"] {
                if dir.join(format!("{unquoted}.{ext}")).is_file() {
                    return true;
                }
            }
        }
    }
    false
}

// Quote arguments using the standard Windows CommandLineToArgvW escaping rules.
pub(crate) fn quote_windows_commandline_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }

    let needs_quotes = arg.chars().any(|ch| ch.is_whitespace() || ch == '"');
    if !needs_quotes {
        return arg.to_string();
    }

    always_quote_windows_arg(arg)
}

fn always_quote_windows_arg(arg: &str) -> String {
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                quoted.push_str(&"\\".repeat(backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                if backslashes > 0 {
                    quoted.push_str(&"\\".repeat(backslashes));
                    backslashes = 0;
                }
                quoted.push(ch);
            }
        }
    }

    if backslashes > 0 {
        quoted.push_str(&"\\".repeat(backslashes * 2));
    }
    quoted.push('"');
    quoted
}

fn ensure_non_empty(field: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() {
        bail!("field '{}' must not be empty", field);
    }
    Ok(())
}

/// Resolve the profile for an agent-created terminal.
///
/// Prefers an explicit, non-empty profile supplied by the LLM; otherwise falls
/// back to the `profile` field of the active pane (the shell the user is
/// working in). An empty profile from either source is treated as "no profile"
/// so downstream callers let Windows Terminal pick the default — this keeps the
/// behavior consistent with `ShellManager::create_terminal_wt`.
pub(crate) fn resolve_agent_profile(
    explicit: Option<&str>,
    active_pane: Option<&serde_json::Value>,
) -> Option<String> {
    match explicit {
        Some(p) if !p.is_empty() => Some(p.to_owned()),
        _ => active_pane
            .and_then(|v| v.get("profile"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_owned()),
    }
}

/// A bare POSIX absolute path (`/home/user`, `/mnt/c/...`) — starts with a
/// single `/`. A `//`-prefixed path is a forward-slash UNC path (e.g.
/// `//wsl.localhost/Ubuntu/...`), which *is* a valid Windows path, so it's not
/// treated as POSIX here.
fn is_posix_absolute_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.first() == Some(&b'/') && bytes.get(1) != Some(&b'/')
}

/// Choose the working directory to hand a **Windows** agent CLI process.
///
/// A WSL pane reports a POSIX cwd (e.g. `/home/user`), which is not a valid
/// working directory for a Windows process — handing it to a Windows agent CLI
/// (Copilot/Claude/Gemini) makes it fail to launch. When the provided cwd is a
/// bare POSIX path we fall back to the Windows home (`%USERPROFILE%`, passed in
/// as `windows_home`) if available; otherwise drop it so Windows Terminal picks
/// a sensible default. Windows paths (drive-letter, UNC) and relative paths pass
/// through unchanged, and a missing/blank cwd stays `None`.
///
/// Running an agent *natively inside WSL* (so it honors the Linux cwd and uses
/// the WSL toolchain) is a separate future feature; this is only a guard so the
/// Windows agent CLI doesn't crash on an unusable cwd.
pub(crate) fn sanitize_windows_agent_cwd(
    cwd: Option<&str>,
    windows_home: Option<&str>,
) -> Option<String> {
    let cwd = cwd.map(str::trim).filter(|c| !c.is_empty())?;
    if is_posix_absolute_path(cwd) {
        windows_home
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(str::to_owned)
    } else {
        Some(cwd.to_owned())
    }
}

fn resolve_created_pane_id(result: &serde_json::Value, action_name: &str) -> Result<String> {
    value_to_string(result.get("session_id"))
        .filter(|pane_id| !pane_id.trim().is_empty())
        .ok_or_else(|| {
            anyhow!(
                "{} response missing pane_id: {}",
                action_name,
                summarize_json_for_log(result)
            )
        })
}

fn value_to_string(value: Option<&serde_json::Value>) -> Option<String> {
    match value {
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn open_target_label(target: &OpenTarget) -> &'static str {
    match target {
        OpenTarget::Tab => "tab",
        OpenTarget::Panel => "panel",
    }
}

fn delegate_prompt_delivery_label(delivery: DelegatePromptDelivery) -> &'static str {
    match delivery {
        DelegatePromptDelivery::LaunchThenSend => "launch_then_send",
        DelegatePromptDelivery::LaunchWithStartupPrompt => "launch_with_startup_prompt",
    }
}

fn summarize_json_for_log(value: &serde_json::Value) -> String {
    let json = serde_json::to_string(value).unwrap_or_else(|_| "<unserializable json>".to_string());
    truncate_for_log(&json, 512)
}

fn truncate_for_log(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}...", truncated)
    } else {
        truncated
    }
}

fn coordinator_log(msg: &str) {
    tracing::debug!(target: "coordinator", "{}", msg);
}

fn extract_json_code_block(text: &str) -> Option<&str> {
    let start = text.find("```json").or_else(|| text.find("```JSON"))?;
    let mut body = &text[start + 7..];
    if let Some(b) = body.strip_prefix('\r') {
        body = b;
    }
    if let Some(b) = body.strip_prefix('\n') {
        body = b;
    }
    extract_balanced_json_object(body)
}

fn extract_first_json_object(text: &str) -> Option<&str> {
    extract_balanced_json_object(text)
}

/// Returns the substring spanning the first balanced JSON object in `text`.
///
/// Walks the input as bytes, tracking string state and brace depth so that
/// braces or fence markers (```) inside JSON string values do not terminate
/// the scan early. Byte indexing is safe because we only land on ASCII
/// characters (`{`, `}`, `"`, `\`).
fn extract_balanced_json_object(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let start = bytes.iter().position(|&b| b == b'{')?;

    let mut depth: i32 = 0;
    let mut in_string = false;
    let mut escape = false;
    for j in start..bytes.len() {
        let c = bytes[j];
        if in_string {
            if escape {
                escape = false;
            } else if c == b'\\' {
                escape = true;
            } else if c == b'"' {
                in_string = false;
            }
        } else {
            match c {
                b'"' => in_string = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(text[start..=j].trim());
                    }
                }
                _ => {}
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{
        bind_choice_target, build_delegate_launch_commandline,
        build_delegate_launch_commandline_with_session, build_delegate_resume_commandline,
        build_pwsh_base64_launch, build_shell_multiline_delegate_launch,
        build_windows_powershell_base64_launch, build_wsl_delegate_commandline,
        build_wsl_delegate_resume_commandline, default_delegate_agent_runtimes,
        escape_for_intermediate_shell, execute_choice, is_direct_known_agent_command,
        parse_autofix_response, parse_recommendation_set, pinned_session_id_for_runtime,
        pwsh_available, resolve_agent_profile, resolve_created_pane_id, sanitize_windows_agent_cwd,
        AutofixDecision, DelegateAgentRuntime, DelegatePromptDelivery, OpenTarget,
        RecommendationChoice, RecommendedAction,
    };
    use crate::shell::wt_channel::WtChannel;
    use crate::shell::ShellManager;
    use serde_json::json;
    use std::os::windows::process::CommandExt;
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc;

    #[test]
    fn windows_commandline_decodes_quotes_without_interpreting_shell_operators() {
        assert_eq!(
            super::split_windows_commandline(
                r#"  agent "" a\\\"b "C:\Program Files\\" raw\path "two ""quotes""" & | "" "#,
            ),
            [
                "agent",
                "",
                r#"a\"b"#,
                r"C:\Program Files\",
                r"raw\path",
                r#"two "quotes""#,
                "&",
                "|",
                "",
            ]
        );
    }

    #[test]
    fn shell_command_input_has_stable_typed_reasons_and_precedence() {
        use super::{validate_shell_command_input, ShellCommandInputError};
        for input in ["", " ", "\t", "\u{b}", "\u{c}", " \t\u{b}\u{c} "] {
            assert_eq!(
                validate_shell_command_input(input),
                Err(ShellCommandInputError::Empty)
            );
        }
        for input in ["\r", "\n", "\r\n", " \r\n\t"] {
            let error = validate_shell_command_input(input).unwrap_err();
            assert_eq!(error, ShellCommandInputError::EmptyWithLineBreak);
            assert_eq!(error.to_string(), "field 'input' must not be empty");
        }
        for code in (0u8..=0x1f).chain([0x7f]) {
            let input = format!("first{}second", char::from(code));
            let expected = if matches!(code, b'\r' | b'\n') {
                ShellCommandInputError::LineBreak
            } else {
                ShellCommandInputError::AsciiControl
            };
            assert_eq!(
                validate_shell_command_input(&input),
                Err(expected),
                "{code}"
            );
        }
        assert_eq!(
            validate_shell_command_input(concat!("first", "\t", "\r\n", "second")),
            Err(ShellCommandInputError::LineBreak),
        );
        for input in [
            "  echo '你好 λ 👩‍💻 e\u{301}'  ",
            "echo a\u{85}b\u{2028}c\u{2029}d",
            r"echo \r literal",
        ] {
            assert_eq!(validate_shell_command_input(input), Ok(()));
        }
    }

    #[derive(Default)]
    struct RecordingWtChannel {
        requests: Mutex<Vec<(String, serde_json::Value)>>,
        fail_send: bool,
    }

    #[async_trait::async_trait]
    impl WtChannel for RecordingWtChannel {
        async fn request(
            &self,
            method: &str,
            params: serde_json::Value,
        ) -> anyhow::Result<serde_json::Value> {
            self.requests
                .lock()
                .unwrap()
                .push((method.to_string(), params));
            if self.fail_send && method == "send_input" {
                anyhow::bail!("test dispatch failure");
            }
            Ok(match method {
                "create_tab" | "split_pane" => json!({"session_id": "created-pane"}),
                _ => json!({}),
            })
        }

        fn is_available(&self) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn live_shell_validation_rejects_later_action_before_any_dispatch() {
        for input in [
            concat!("echo first", "\n", "echo second"),
            concat!("echo", "\t", "value"),
            "git status\r\n",
        ] {
            for insert_only in [false, true] {
                let channel = Arc::new(RecordingWtChannel::default());
                let shell =
                    ShellManager::new().with_wt_channel(channel.clone() as Arc<dyn WtChannel>);
                let (event_tx, _event_rx) = mpsc::unbounded_channel();
                let choice = RecommendationChoice {
                    choice: 1,
                    title: "Command".into(),
                    rationale: String::new(),
                    actions: vec![
                        RecommendedAction::Send {
                            parent: "pane".into(),
                            input: "echo valid".into(),
                        },
                        RecommendedAction::Send {
                            parent: "pane".into(),
                            input: input.into(),
                        },
                    ],
                };
                assert!(execute_choice(&choice, insert_only, &shell, &[], &event_tx)
                    .await
                    .is_err());
                assert!(channel.requests.lock().unwrap().is_empty());
            }
        }
    }

    #[derive(Default)]
    struct GatedActionChannel {
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
        fail: bool,
    }

    #[async_trait::async_trait]
    impl WtChannel for GatedActionChannel {
        async fn request(
            &self,
            method: &str,
            _params: serde_json::Value,
        ) -> anyhow::Result<serde_json::Value> {
            if method == "send_input" {
                self.entered.notify_one();
                self.release.notified().await;
                if self.fail {
                    anyhow::bail!("deterministic action failure");
                }
            }
            Ok(json!({}))
        }

        fn is_available(&self) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn recommendation_action_completion_waits_for_execute_choice_result() {
        for fail in [false, true] {
            let channel = Arc::new(GatedActionChannel {
                fail,
                ..Default::default()
            });
            let shell = Arc::new(
                ShellManager::new().with_wt_channel(channel.clone() as Arc<dyn WtChannel>),
            );
            let (tx, rx) = mpsc::unbounded_channel();
            let (event_tx, mut events) = mpsc::unbounded_channel();
            let task = tokio::spawn(super::run_recommendation_executor(
                rx,
                event_tx,
                shell,
                Arc::new(Mutex::new(Vec::new())),
            ));
            tx.send(super::ChoiceExecution {
                run: None,
                choice: RecommendationChoice {
                    choice: 1,
                    title: "Insert".into(),
                    rationale: String::new(),
                    actions: vec![RecommendedAction::Send {
                        parent: "pane".into(),
                        input: "echo test".into(),
                    }],
                },
                insert_only: true,
                context: crate::turn_context::TurnContext::with_target_pane("pane"),
                completion: Some(("tab".into(), 42)),
            })
            .unwrap();
            drop(tx);
            channel.entered.notified().await;
            while let Ok(event) = events.try_recv() {
                assert!(!matches!(
                    event,
                    crate::app_contracts::AppEvent::RecommendationExecutionSettled { .. }
                ));
            }
            channel.release.notify_one();
            task.await.unwrap();
            let mut settled = Vec::new();
            while let Ok(event) = events.try_recv() {
                if let crate::app_contracts::AppEvent::RecommendationExecutionSettled {
                    tab_id,
                    prompt_id,
                    success,
                } = event
                {
                    settled.push((tab_id, prompt_id, success));
                }
            }
            assert_eq!(settled, vec![("tab".into(), 42, !fail)]);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recommendation_executor_preserves_configured_native_provider_at_creation() {
        use crate::agent_tools::action_proposal::schema::{
            build_recommendation_set, parse_mcp_action_payload, McpActionTool,
        };
        use clap::Parser;

        let _resolver = super::override_test_executable_resolver(|command| {
            let mut tokens = super::split_windows_commandline(command);
            tokens[0] = format!("C:\\wta-unit-mock\\{}.exe", tokens[0]);
            super::join_windows_commandline(&tokens.iter().map(String::as_str).collect::<Vec<_>>())
        });
        for (provider, command) in [
            ("copilot", "copilot"),
            ("claude", "claude"),
            ("codex", "codex"),
            ("gemini", "gemini"),
            ("opencode", "opencode"),
            ("custom:review", "pwsh -File C:\\agents\\review.ps1"),
            ("custom:linux", "wsl.exe -d Ubuntu -- /opt/agents/review"),
        ] {
            for placement in ["new_tab", "new_split"] {
                // Exercise the helper's actual CLI/bootstrap configuration,
                // not a manually assembled runtime with a repaired identity.
                let cli = crate::cli::args::Cli::try_parse_from([
                    "wta",
                    "--agent",
                    "copilot --acp",
                    "--delegate-agent",
                    command,
                    "--delegate-agent-id",
                    provider,
                    "--delegate-model",
                    "configured-model",
                ])
                .unwrap();
                let runtime = crate::helper_config(cli)
                    .resolve_delegate_runtime()
                    .unwrap();
                assert_eq!(runtime.id, provider);
                assert_eq!(runtime.model.as_deref(), Some("configured-model"));
                let payload = json!({
                    "summary": "Investigate tests",
                    "task": "Inspect the repository",
                    "placement": placement,
                    "working_directory": "C:\\repo"
                })
                .to_string();
                let wire = parse_mcp_action_payload(
                    McpActionTool::DelegateTaskInNewWorkspace,
                    payload.as_bytes(),
                    false,
                )
                .unwrap();
                let set = build_recommendation_set(
                    &wire,
                    false,
                    Some(&runtime.id),
                    Some("host-pane"),
                    None,
                )
                .unwrap();
                let channel = Arc::new(RecordingWtChannel::default());
                let shell_mgr = Arc::new(
                    ShellManager::new().with_wt_channel(channel.clone() as Arc<dyn WtChannel>),
                );
                let (tx, rx) = mpsc::unbounded_channel();
                let (event_tx, mut event_rx) = mpsc::unbounded_channel();
                tx.send(super::ChoiceExecution {
                    run: None,
                    choice: set.choices[0].clone(),
                    insert_only: false,
                    context: crate::turn_context::TurnContext::with_target_pane("host-pane"),
                    completion: None,
                })
                .unwrap();
                drop(tx);
                super::run_recommendation_executor(
                    rx,
                    event_tx,
                    shell_mgr,
                    Arc::new(Mutex::new(vec![runtime])),
                )
                .await;
                while let Ok(event) = event_rx.try_recv() {
                    assert!(
                        !matches!(event, crate::app_contracts::AppEvent::SystemMessage(_)),
                        "executor failed"
                    );
                }
                let requests = channel.requests.lock().unwrap();
                let (method, params) = requests
                    .iter()
                    .find(|(method, _)| method == "create_tab" || method == "split_pane")
                    .expect("executor must create a target");
                assert_eq!(
                    method,
                    if placement == "new_tab" {
                        "create_tab"
                    } else {
                        "split_pane"
                    }
                );
                assert_eq!(params["native_agent_provider_id"], provider);
                assert_eq!(params["cwd"], "C:\\repo");
                if placement == "new_split" {
                    assert_eq!(params["session_id"], "host-pane");
                } else {
                    assert_eq!(params["title"], "Investigate tests");
                }
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recommendation_executor_keeps_ordinary_workspaces_unclassified() {
        for target in [OpenTarget::Tab, OpenTarget::Panel] {
            let channel = Arc::new(RecordingWtChannel::default());
            let shell_mgr = Arc::new(
                ShellManager::new().with_wt_channel(channel.clone() as Arc<dyn WtChannel>),
            );
            let (tx, rx) = mpsc::unbounded_channel();
            let (event_tx, _event_rx) = mpsc::unbounded_channel();
            tx.send(super::ChoiceExecution {
                run: None,
                choice: RecommendationChoice {
                    choice: 1,
                    title: "Ordinary shell".into(),
                    rationale: String::new(),
                    actions: vec![
                        RecommendedAction::Open {
                            target: target.clone(),
                            parent: None,
                            cwd: None,
                            title: Some("copilot".into()),
                            direction: None,
                            profile: None,
                        },
                        RecommendedAction::OpenAndSend {
                            target,
                            parent: None,
                            cwd: None,
                            title: None,
                            direction: None,
                            profile: None,
                            agent: None,
                            input: "echo hello".into(),
                        },
                    ],
                },
                insert_only: false,
                context: crate::turn_context::TurnContext::with_target_pane("host-pane"),
                completion: None,
            })
            .unwrap();
            drop(tx);
            super::run_recommendation_executor(
                rx,
                event_tx,
                shell_mgr,
                Arc::new(Mutex::new(Vec::new())),
            )
            .await;
            let requests = channel.requests.lock().unwrap();
            let creates: Vec<_> = requests
                .iter()
                .filter(|(method, _)| method == "create_tab" || method == "split_pane")
                .collect();
            assert_eq!(creates.len(), 2);
            for (_, params) in creates {
                assert!(params.get("native_agent_provider_id").is_none());
            }
        }
    }

    #[test]
    fn host_target_overrides_model_generated_pane_targets() {
        let mut choice = RecommendationChoice {
            choice: 1,
            title: "Check port".to_string(),
            rationale: String::new(),
            actions: vec![
                RecommendedAction::Send {
                    parent: "10".to_string(),
                    input: "Get-NetTCPConnection -LocalPort 8000".to_string(),
                },
                RecommendedAction::Open {
                    target: OpenTarget::Panel,
                    parent: Some("invented-pane".to_string()),
                    cwd: None,
                    title: None,
                    direction: None,
                    profile: None,
                },
            ],
        };

        bind_choice_target(&mut choice, Some("real-pane-guid")).unwrap();

        assert!(matches!(
            &choice.actions[0],
            RecommendedAction::Send { parent, .. } if parent == "real-pane-guid"
        ));
        assert!(matches!(
            &choice.actions[1],
            RecommendedAction::Open { parent: Some(parent), .. } if parent == "real-pane-guid"
        ));
    }

    #[test]
    fn target_requiring_action_fails_when_host_has_no_target() {
        let mut choice = RecommendationChoice {
            choice: 1,
            title: "Check port".to_string(),
            rationale: String::new(),
            actions: vec![RecommendedAction::Send {
                parent: "10".to_string(),
                input: "Get-NetTCPConnection -LocalPort 8000".to_string(),
            }],
        };

        let err = bind_choice_target(&mut choice, None).unwrap_err();

        assert!(format!("{err:#}").contains("host could not resolve a target pane"));
    }

    #[test]
    fn tab_target_actions_discard_model_provided_parent_even_with_host_target() {
        // Tab-targeted open/open_and_send actions don't need a parent pane at
        // all (they create a brand new tab), so any model-invented parent
        // must be wiped rather than bound to the host's resolved pane.
        let mut choice = RecommendationChoice {
            choice: 1,
            title: "Delegate to a new tab".to_string(),
            rationale: String::new(),
            actions: vec![
                RecommendedAction::OpenAndSend {
                    target: OpenTarget::Tab,
                    parent: Some("model-invented-tab-parent".to_string()),
                    input: "Inspect the repo".to_string(),
                    agent: Some("copilot".to_string()),
                    cwd: None,
                    title: None,
                    direction: None,
                    profile: None,
                },
                RecommendedAction::Open {
                    target: OpenTarget::Tab,
                    parent: Some("another-model-invented-parent".to_string()),
                    cwd: None,
                    title: None,
                    direction: None,
                    profile: None,
                },
            ],
        };

        // Even though the host resolved a real target pane, tab actions must
        // never inherit it (or retain the model's guess) since they open a
        // brand new tab rather than routing into an existing pane.
        bind_choice_target(&mut choice, Some("real-pane-guid")).unwrap();

        assert!(matches!(
            &choice.actions[0],
            RecommendedAction::OpenAndSend { parent: None, .. }
        ));
        assert!(matches!(
            &choice.actions[1],
            RecommendedAction::Open { parent: None, .. }
        ));
    }

    #[tokio::test]
    async fn insert_into_terminal_focuses_target_pane_after_sending_input() {
        let channel = Arc::new(RecordingWtChannel::default());
        let shell_mgr = ShellManager::new().with_wt_channel(channel.clone() as Arc<dyn WtChannel>);
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let choice = RecommendationChoice {
            choice: 1,
            title: "Insert command".to_string(),
            rationale: String::new(),
            actions: vec![RecommendedAction::Send {
                parent: "target-pane".to_string(),
                input: "git status".to_string(),
            }],
        };

        execute_choice(&choice, true, &shell_mgr, &[], &event_tx)
            .await
            .expect("insert should succeed");

        let requests = channel.requests.lock().unwrap();
        assert_eq!(
            requests.as_slice(),
            [
                (
                    "send_input".to_string(),
                    json!({ "session_id": "target-pane", "text": "git status" }),
                ),
                (
                    "focus_pane".to_string(),
                    json!({ "session_id": "target-pane" }),
                ),
            ]
        );
    }

    #[tokio::test]
    async fn run_telemetry_preserves_dispatch_and_never_claims_execution_success() {
        use super::{run_recommendation_executor, AppEvent, ChoiceExecution, TurnContext};
        use crate::telemetry::capture::{take, Event};

        for (insert_only, observed, fail_send, source) in [
            (false, true, false, "Manual"),
            (false, true, false, "Detection"),
            (false, true, false, "Unknown"),
            (false, true, true, "Manual"),
            (true, false, false, "Manual"),
            (false, false, false, "Manual"),
        ] {
            take();
            let channel = Arc::new(RecordingWtChannel {
                fail_send,
                ..Default::default()
            });
            let shell = Arc::new(
                ShellManager::new().with_wt_channel(channel.clone() as Arc<dyn WtChannel>),
            );
            let (tx, rx) = mpsc::unbounded_channel();
            let (event_tx, mut event_rx) = mpsc::unbounded_channel();
            let run = crate::telemetry::FixRunIdentity {
                offer_id: uuid::Uuid::new_v4(),
                run_id: uuid::Uuid::new_v4(),
                source,
            };
            let input = "cmd /c exit 17; cmd /c exit 0";
            tx.send(ChoiceExecution {
                run: observed.then_some(run),
                choice: RecommendationChoice {
                    choice: 1,
                    title: "Run".into(),
                    rationale: String::new(),
                    actions: vec![RecommendedAction::Send {
                        parent: "model-target".into(),
                        input: input.into(),
                    }],
                },
                insert_only,
                context: TurnContext::with_target_pane("target-pane"),
                completion: None,
            })
            .unwrap();
            drop(tx);
            // Drain the queued request without any producer-side continuation.
            // Acceptance must already be carried by the request, not emitted
            // after send by a separately scheduled UI task.
            assert!(take().is_empty());
            run_recommendation_executor(rx, event_tx, shell, Arc::new(Mutex::new(Vec::new())))
                .await;

            let payload = if insert_only {
                input.to_string()
            } else {
                format!("{input}\r")
            };
            let mut expected = vec![(
                "send_input".to_string(),
                json!({"session_id": "target-pane", "text": payload}),
            )];
            if !fail_send {
                expected.push(("focus_pane".into(), json!({"session_id": "target-pane"})));
            }
            assert_eq!(*channel.requests.lock().unwrap(), expected);
            let expected_events = if observed {
                vec![
                    Event::ErrorFixAccepted(run.offer_id, run.source),
                    Event::ErrorFixRunStarted(run.offer_id, run.run_id),
                    Event::ErrorFixRunResult(
                        run.offer_id,
                        run.run_id,
                        if fail_send {
                            "dispatchFailed"
                        } else {
                            "unobservable"
                        },
                    ),
                ]
            } else {
                Vec::new()
            };
            assert_eq!(take(), expected_events);
            let mut errors = 0;
            while let Ok(event) = event_rx.try_recv() {
                if matches!(event, AppEvent::SystemMessage(_)) {
                    errors += 1;
                }
            }
            assert_eq!(errors, usize::from(fail_send));
        }
    }

    #[test]
    fn default_delegate_runtime_uses_cli_default_model() {
        let runtime = default_delegate_agent_runtimes(None, None, None)
            .into_iter()
            .find(|runtime| runtime.id == "copilot")
            .expect("copilot runtime should exist");

        assert_eq!(runtime.commandline, "copilot");
        assert_eq!(
            runtime.prompt_delivery,
            DelegatePromptDelivery::LaunchWithStartupPrompt
        );
    }

    #[test]
    fn delegate_launch_commandline_omits_model_when_not_configured() {
        let _resolver = super::mock_native_delegate_executables();
        let runtime = default_delegate_agent_runtimes(None, None, None)
            .into_iter()
            .find(|runtime| runtime.id == "copilot")
            .expect("copilot runtime should exist");

        let commandline = build_delegate_launch_commandline(
            &runtime,
            Some("Fix the build and report back"),
            None,
        )
        .unwrap();

        assert!(!commandline.contains("--model"));
        assert_eq!(
            commandline,
            r#"C:\wta-unit-mock\copilot.exe -i "Fix the build and report back""#
        );
    }

    #[test]
    fn delegate_runtime_inherits_model_from_agent_command() {
        let runtime = default_delegate_agent_runtimes(
            None,
            Some("copilot --acp --stdio --model claude-haiku-4.5"),
            None,
        )
        .into_iter()
        .find(|runtime| runtime.id == "copilot")
        .expect("copilot runtime should exist");

        assert_eq!(runtime.commandline, "copilot --model claude-haiku-4.5");
    }

    #[test]
    fn delegate_runtime_preserves_explicit_copilot_exe_path() {
        let runtime = default_delegate_agent_runtimes(None, Some(
            "\"C:\\Users\\kaitao\\AppData\\Local\\Microsoft\\WinGet\\Links\\copilot.exe\" --acp --stdio --model=claude-haiku-4.5",
        ), None)
        .into_iter()
        .find(|runtime| runtime.id == "copilot")
        .expect("copilot runtime should exist");

        assert_eq!(
            runtime.commandline,
            "C:\\Users\\kaitao\\AppData\\Local\\Microsoft\\WinGet\\Links\\copilot.exe --model claude-haiku-4.5"
        );
    }

    #[test]
    fn delegate_runtime_identifies_quoted_agent_path_with_spaces() {
        let runtime =
            default_delegate_agent_runtimes(Some(r#""C:\npm tools\codex.cmd""#), None, None)
                .into_iter()
                .next()
                .expect("delegate runtime");

        assert_eq!(runtime.id, "codex");
        assert_eq!(runtime.name, "Codex");
    }

    #[test]
    fn delegate_runtime_prefers_explicit_delegate_command() {
        let runtime = default_delegate_agent_runtimes(
            Some("copilot --model claude-haiku-4.5"),
            Some("copilot --acp --stdio --model gpt-5.2"),
            None,
        )
        .into_iter()
        .find(|runtime| runtime.id == "copilot")
        .expect("copilot runtime should exist");

        assert_eq!(runtime.commandline, "copilot --model claude-haiku-4.5");
    }

    #[test]
    fn delegate_launch_commandline_appends_startup_prompt_and_model() {
        let _resolver = super::mock_native_delegate_executables();
        let runtime = default_delegate_agent_runtimes(
            Some("copilot --model claude-haiku-4.5"),
            Some("copilot --acp --stdio --model gpt-5.2"),
            None,
        )
        .into_iter()
        .find(|runtime| runtime.id == "copilot")
        .expect("copilot runtime should exist");

        let commandline = build_delegate_launch_commandline(
            &runtime,
            Some("Fix the Rust build error and run cargo build"),
            None,
        )
        .unwrap();

        assert_eq!(
            commandline,
            r#"C:\wta-unit-mock\copilot.exe --model claude-haiku-4.5 -i "Fix the Rust build error and run cargo build""#
        );
    }

    #[test]
    fn delegate_interactive_commandline_omits_startup_prompt() {
        let _resolver = super::mock_native_delegate_executables();
        let runtime = default_delegate_agent_runtimes(
            Some("copilot --model claude-haiku-4.5"),
            Some("copilot --acp --stdio --model gpt-5.2"),
            None,
        )
        .into_iter()
        .find(|runtime| runtime.id == "copilot")
        .expect("copilot runtime should exist");

        let commandline =
            build_delegate_launch_commandline_with_session(&runtime, None, None).unwrap();

        assert_eq!(
            commandline,
            r"C:\wta-unit-mock\copilot.exe --model claude-haiku-4.5"
        );
    }

    #[test]
    fn delegate_command_launchable_detects_missing_agent() {
        assert!(super::delegate_command_launchable("cmd"));
        assert!(super::delegate_command_launchable("cmd.exe /c echo hi"));
        let missing = std::env::current_dir()
            .expect("working directory")
            .join(format!("wta-missing-provider-{}", uuid::Uuid::new_v4()))
            .join("copilot.exe");
        assert!(!missing.exists());
        let _resolver = super::override_test_executable_resolver(move |commandline| {
            let mut tokens = super::split_windows_commandline(commandline);
            assert_eq!(tokens[0], "copilot");
            tokens[0] = missing.to_str().unwrap().to_string();
            let args: Vec<&str> = tokens.iter().map(String::as_str).collect();
            super::join_windows_commandline(&args)
        });
        assert!(
            !super::delegate_command_launchable("copilot"),
            "a missing resolved provider must be reported as not launchable"
        );
        assert!(
            !super::delegate_command_launchable("copilot -i \"hi\""),
            "extra args must not make a missing agent look launchable"
        );
    }

    #[test]
    fn delegate_commandline_appends_pinned_session_id_for_copilot() {
        let _resolver = super::mock_native_delegate_executables();
        let runtime = DelegateAgentRuntime {
            id: "copilot".to_string(),
            name: "Copilot".to_string(),
            description: "Launches copilot as a delegate agent.".to_string(),
            commandline: "copilot".to_string(),
            prompt_delivery: DelegatePromptDelivery::LaunchWithStartupPrompt,
            model: None,
        };

        let commandline = build_delegate_launch_commandline_with_session(
            &runtime,
            Some("hi"),
            Some("11111111-2222-3333-4444-555555555555"),
        )
        .unwrap();

        assert!(commandline.contains("--session-id 11111111-2222-3333-4444-555555555555"));
    }

    #[test]
    fn delegate_text_context_echo_is_not_a_session_title() {
        use crate::session_registry::{title_is_displayable, TERMINAL_CONTEXT_TITLE_MARKER};

        let prompt = format!("Check status\n\n{TERMINAL_CONTEXT_TITLE_MARKER}1)\n```\nReady\n```");
        for exe in ["custom.exe", "custom.cmd"] {
            let launch = build_delegate_launch_commandline_with_session(
                &base64_runtime(exe),
                Some(&prompt),
                None,
            )
            .unwrap();
            let args = super::split_windows_commandline(&launch);
            assert!(!title_is_displayable(None, args.last().unwrap()), "{exe}");
        }
        assert!(title_is_displayable(
            None,
            "Check Terminal Context for pane 1"
        ));
    }

    #[test]
    fn delegate_text_normalizes_only_cmd_startup_prompts() {
        let plain = "检查  版本２, cafe\u{301} Ⅲ. What's next? (A&B) 🙂 src/main.rs";
        assert!(matches!(
            super::normalize_cmd_delegate_prompt(plain),
            std::borrow::Cow::Borrowed(text) if std::ptr::eq(text, plain)
        ));
        for executable in ["copilot.exe", "copilot.cmd", "copilot.bat"] {
            let runtime = base64_runtime(executable);
            for (prompt, expected) in [
                (plain, plain),
                (
                    "Today's notes: “你好” 🙂\tDone!",
                    "Today's notes: “你好” 🙂\tDone'",
                ),
                ("R&D(版本_1-2)", "R&D(版本_1-2)"),
                ("50%!", "50''"),
            ] {
                let launch =
                    build_delegate_launch_commandline_with_session(&runtime, Some(prompt), None)
                        .unwrap();
                if executable == "copilot.exe" {
                    assert!(launch.ends_with(&super::quote_windows_commandline_arg(prompt)));
                } else {
                    assert!(launch.ends_with(&format!("\"{expected}\"")), "{launch}");
                }
            }
        }
        let multiline = "1\r\n2\r3\n4\u{85}5\u{2028}6\u{2029}7";
        for (exe, expected) in [("custom.cmd", "1'2'3'4'5'6'7"), ("custom.exe", multiline)] {
            let launch = build_delegate_launch_commandline_with_session(
                &base64_runtime(exe),
                Some(multiline),
                None,
            )
            .unwrap();
            assert_eq!(
                super::split_windows_commandline(&launch).last().unwrap(),
                expected
            );
        }
    }

    #[test]
    fn delegate_text_batch_forwards_one_literal_argument() {
        let dir = std::env::temp_dir().join(format!("delegate text {}", uuid::Uuid::new_v4()));
        let batch_dir = dir.join("R&D");
        std::fs::create_dir_all(&batch_dir).unwrap();
        let shim = batch_dir.join("custom.cmd");
        std::fs::write(
            &shim,
            "@powershell.exe -NoProfile -File \"%~dp0record.ps1\" %*\r\n",
        )
        .unwrap();
        std::fs::write(
            batch_dir.join("record.ps1"),
            "[IO.File]::WriteAllText((Join-Path $PSScriptRoot 'args.json'), (ConvertTo-Json -InputObject @($args) -Compress))",
        )
        .unwrap();
        let absolute = format!("\"{}\"", shim.display());
        for (launcher, prompt, expected) in [
            (
                r".\R&D\custom.cmd",
                r"C:\资料\R&D(v1)\",
                r"C:\资料\R&D(v1)\",
            ),
            (
                absolute.as_str(),
                "Check \"draft\" 50%!\r\nRelease_1-2",
                "Check 'draft' 50'''Release_1-2",
            ),
        ] {
            let runtime = base64_runtime(&format!("{launcher} --team R&D"));
            let launch =
                build_delegate_launch_commandline_with_session(&runtime, Some(prompt), None)
                    .unwrap();
            let output = std::process::Command::new("cmd.exe")
                .current_dir(&dir)
                .arg("/d")
                .raw_arg(launch.strip_prefix("cmd ").unwrap())
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let args: Vec<String> =
                serde_json::from_slice(&std::fs::read(batch_dir.join("args.json")).unwrap())
                    .unwrap();
            assert_eq!(args, ["--team", "R&D", "-i", expected]);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pinned_session_id_follows_agent_not_cmd_wrapper() {
        let mut runtime = DelegateAgentRuntime {
            id: "copilot".to_string(),
            name: "Copilot".to_string(),
            description: "Launches copilot as a delegate agent.".to_string(),
            commandline: "copilot".to_string(),
            prompt_delivery: DelegatePromptDelivery::LaunchWithStartupPrompt,
            model: None,
        };

        for executable in ["copilot.exe", "copilot.cmd", "copilot.bat"] {
            runtime.commandline = executable.to_string();
            let commandline = build_delegate_launch_commandline_with_session(
                &runtime,
                Some("hi"),
                Some("11111111-2222-3333-4444-555555555555"),
            )
            .unwrap();
            assert_eq!(
                commandline.starts_with("cmd /c "),
                executable != "copilot.exe"
            );
            assert!(
                commandline.contains("--session-id 11111111-2222-3333-4444-555555555555"),
                "pinned --session-id flag missing"
            );
            let agent_pos = commandline.find(executable).expect("agent name present");
            let flag_pos = commandline.find("--session-id").unwrap();
            assert!(
                flag_pos > agent_pos,
                "--session-id must follow the agent, not attach to a cmd wrapper"
            );
        }
    }

    #[test]
    fn pinned_session_id_appended_for_adapter_launch_command() {
        let _resolver = super::mock_native_delegate_executables();
        // Regression for the agent-identification bug behind PR review: an
        // adapter-style launch ("npx -y @agentclientprotocol/claude-agent-acp@0.65.0" ->
        // claude) must still be recognized as a pinnable agent. The old
        // `split_whitespace().next()` + lookup_profile saw "npx" ->
        // DEFAULT_PROFILE -> no --session-id; `resolve_agent_id_from_cmd`
        // resolves the adapter command to claude, which advertises the flag.
        let runtime = DelegateAgentRuntime {
            id: "claude".to_string(),
            name: "Claude".to_string(),
            description: "Launches claude as a delegate agent.".to_string(),
            commandline: "npx -y @agentclientprotocol/claude-agent-acp@0.65.0".to_string(),
            prompt_delivery: DelegatePromptDelivery::LaunchWithStartupPrompt,
            model: None,
        };

        let commandline = build_delegate_launch_commandline_with_session(
            &runtime,
            Some("hi"),
            Some("11111111-2222-3333-4444-555555555555"),
        )
        .unwrap();

        assert!(
            commandline.contains("--session-id 11111111-2222-3333-4444-555555555555"),
            "adapter launch must be identified as a pinnable agent"
        );
    }

    #[test]
    fn delegate_commandline_omits_session_id_when_unset() {
        let _resolver = super::mock_native_delegate_executables();
        let runtime = DelegateAgentRuntime {
            id: "copilot".to_string(),
            name: "Copilot".to_string(),
            description: "Launches copilot as a delegate agent.".to_string(),
            commandline: "copilot".to_string(),
            prompt_delivery: DelegatePromptDelivery::LaunchWithStartupPrompt,
            model: None,
        };

        let commandline =
            build_delegate_launch_commandline_with_session(&runtime, Some("hi"), None).unwrap();

        assert!(!commandline.contains("--session-id"));
    }

    #[test]
    fn recommendation_launch_generates_session_id_for_copilot() {
        let runtime = DelegateAgentRuntime {
            id: "copilot".to_string(),
            name: "Copilot".to_string(),
            description: String::new(),
            commandline: "copilot".to_string(),
            prompt_delivery: DelegatePromptDelivery::LaunchWithStartupPrompt,
            model: None,
        };

        let session_id =
            pinned_session_id_for_runtime(&runtime, true).expect("copilot should support pinning");
        assert!(uuid::Uuid::parse_str(&session_id).is_ok());
    }

    #[test]
    fn recommendation_launch_skips_session_id_for_codex() {
        let runtime = DelegateAgentRuntime {
            id: "codex".to_string(),
            name: "Codex".to_string(),
            description: String::new(),
            commandline: "codex".to_string(),
            prompt_delivery: DelegatePromptDelivery::LaunchWithStartupPrompt,
            model: None,
        };

        assert!(pinned_session_id_for_runtime(&runtime, true).is_none());
    }

    #[test]
    fn recommendation_launch_resolves_adapter_before_pinning() {
        let runtime = DelegateAgentRuntime {
            id: "claude".to_string(),
            name: "Claude".to_string(),
            description: String::new(),
            commandline: "npx -y @agentclientprotocol/claude-agent-acp".to_string(),
            prompt_delivery: DelegatePromptDelivery::LaunchWithStartupPrompt,
            model: None,
        };

        assert!(pinned_session_id_for_runtime(&runtime, true).is_some());
    }

    #[test]
    fn recommendation_launch_skips_session_id_when_agent_is_unavailable() {
        let runtime = DelegateAgentRuntime {
            id: "copilot".to_string(),
            name: "Copilot".to_string(),
            description: String::new(),
            commandline: "copilot".to_string(),
            prompt_delivery: DelegatePromptDelivery::LaunchWithStartupPrompt,
            model: None,
        };

        assert!(pinned_session_id_for_runtime(&runtime, false).is_none());
    }

    #[test]
    fn delegate_launch_commandline_preserves_explicit_exe_path_with_startup_prompt() {
        let runtime = default_delegate_agent_runtimes(
            Some(
                "\"C:\\Users\\kaitao\\AppData\\Local\\Microsoft\\WinGet\\Links\\copilot.exe\" --model claude-haiku-4.5",
            ),
            None,
            None,
        )
        .into_iter()
        .find(|runtime| runtime.id == "copilot")
        .expect("copilot runtime should exist");

        let commandline = build_delegate_launch_commandline(
            &runtime,
            Some("Inspect the repo and summarize"),
            None,
        )
        .unwrap();

        assert_eq!(
            commandline,
            "C:\\Users\\kaitao\\AppData\\Local\\Microsoft\\WinGet\\Links\\copilot.exe --model claude-haiku-4.5 -i \"Inspect the repo and summarize\""
        );
    }

    #[test]
    fn parse_recommendations_accepts_open_and_send_tab_actions_without_parent() {
        let text = r#"```json
{
  "recommended_choice": 1,
  "choices": [
    {
      "choice": 1,
      "title": "Open a shell tab",
      "actions": [
        {
          "type": "open_and_send",
          "target": "tab",
          "input": "pwd",
          "cwd": "C:\\repo",
          "title": "Repo shell"
        }
      ]
    },
    {
      "choice": 2,
      "title": "Delegate in a new tab",
      "actions": [
        {
          "type": "open_and_send",
          "target": "tab",
          "input": "Inspect the repo",
          "agent": "copilot",
          "cwd": "C:\\repo",
          "title": "Copilot delegate"
        }
      ]
    },
    {
      "choice": 3,
      "title": "Run locally",
      "actions": [
        {
          "type": "send",
          "parent": "1",
          "input": "pwd"
        }
      ]
    }
  ]
}
```"#;

        let parsed = parse_recommendation_set(text).expect("recommendation set should parse");

        assert!(matches!(
            parsed.choices[0].actions[0],
            RecommendedAction::OpenAndSend {
                target: OpenTarget::Tab,
                ..
            }
        ));
        assert!(matches!(
            parsed.choices[1].actions[0],
            RecommendedAction::OpenAndSend {
                target: OpenTarget::Tab,
                ..
            }
        ));
    }

    #[test]
    fn parses_open_action_without_input() {
        let text = r#"```json
{
  "recommended_choice": 1,
  "choices": [
    {
      "choice": 1,
      "title": "Open an empty tab",
      "actions": [
        {
          "type": "open",
          "target": "tab",
          "cwd": "C:\\repo"
        }
      ]
    },
    {
      "choice": 2,
      "title": "Split a panel here",
      "actions": [
        {
          "type": "open",
          "target": "panel",
          "parent": "12"
        }
      ]
    }
  ]
}
```"#;

        let parsed = parse_recommendation_set(text).expect("open recommendation should parse");
        assert!(matches!(
            parsed.choices[0].actions[0],
            RecommendedAction::Open {
                target: OpenTarget::Tab,
                ..
            }
        ));
        assert!(matches!(
            parsed.choices[1].actions[0],
            RecommendedAction::Open {
                target: OpenTarget::Panel,
                ..
            }
        ));
    }

    #[test]
    fn parses_open_panel_with_direction() {
        let text = r#"```json
{
  "recommended_choice": 1,
  "choices": [
    {
      "choice": 1,
      "title": "Split right",
      "actions": [
        {
          "type": "open",
          "target": "panel",
          "parent": "12",
          "direction": "right"
        }
      ]
    }
  ]
}
```"#;

        let parsed = parse_recommendation_set(text).expect("open with direction should parse");
        match &parsed.choices[0].actions[0] {
            RecommendedAction::Open { direction, .. } => {
                assert_eq!(direction.as_deref(), Some("right"));
            }
            other => panic!("expected Open, got {other:?}"),
        }
    }

    // ── profile inheritance (PR #366) ──────────────────────────────────────

    #[test]
    fn open_action_defaults_profile_to_none_when_absent() {
        // The `profile` field is optional; an LLM emitting the pre-#366 schema
        // (no `profile` key) must still parse, with profile == None.
        let text = r#"```json
{
  "recommended_choice": 1,
  "choices": [
    {
      "choice": 1,
      "title": "Open a tab",
      "actions": [ { "type": "open", "target": "tab" } ]
    }
  ]
}
```"#;
        let parsed = parse_recommendation_set(text).expect("open without profile should parse");
        match &parsed.choices[0].actions[0] {
            RecommendedAction::Open { profile, .. } => assert_eq!(profile.as_deref(), None),
            other => panic!("expected Open, got {other:?}"),
        }
    }

    #[test]
    fn open_action_parses_explicit_profile() {
        let text = r#"```json
{
  "recommended_choice": 1,
  "choices": [
    {
      "choice": 1,
      "title": "Open Ubuntu tab",
      "actions": [ { "type": "open", "target": "tab", "profile": "Ubuntu" } ]
    }
  ]
}
```"#;
        let parsed = parse_recommendation_set(text).expect("open with profile should parse");
        match &parsed.choices[0].actions[0] {
            RecommendedAction::Open { profile, .. } => {
                assert_eq!(profile.as_deref(), Some("Ubuntu"));
            }
            other => panic!("expected Open, got {other:?}"),
        }
    }

    #[test]
    fn open_and_send_parses_explicit_profile() {
        let text = r#"```json
{
  "recommended_choice": 1,
  "choices": [
    {
      "choice": 1,
      "title": "Open Ubuntu tab and run",
      "actions": [
        {
          "type": "open_and_send",
          "target": "tab",
          "input": "ls -la",
          "profile": "Ubuntu"
        }
      ]
    }
  ]
}
```"#;
        let parsed = parse_recommendation_set(text).expect("open_and_send should parse");
        match &parsed.choices[0].actions[0] {
            RecommendedAction::OpenAndSend { profile, input, .. } => {
                assert_eq!(profile.as_deref(), Some("Ubuntu"));
                assert_eq!(input, "ls -la");
            }
            other => panic!("expected OpenAndSend, got {other:?}"),
        }
    }

    #[test]
    fn resolve_profile_prefers_explicit_over_active_pane() {
        let active = json!({ "profile": "PowerShell" });
        assert_eq!(
            resolve_agent_profile(Some("Ubuntu"), Some(&active)),
            Some("Ubuntu".to_string())
        );
    }

    #[test]
    fn resolve_profile_falls_back_to_active_pane_when_explicit_missing() {
        let active = json!({ "profile": "Ubuntu" });
        assert_eq!(
            resolve_agent_profile(None, Some(&active)),
            Some("Ubuntu".to_string())
        );
    }

    #[test]
    fn resolve_profile_falls_back_when_explicit_empty() {
        // An empty explicit profile is treated as "unspecified" and must not
        // shadow the active pane's profile.
        let active = json!({ "profile": "Ubuntu" });
        assert_eq!(
            resolve_agent_profile(Some(""), Some(&active)),
            Some("Ubuntu".to_string())
        );
    }

    #[test]
    fn resolve_profile_none_when_active_pane_profile_empty() {
        // An empty active-pane profile must resolve to None (not Some("")), so
        // downstream lets Windows Terminal pick the default. This mirrors
        // ShellManager::create_terminal_wt's non-empty guard.
        let active = json!({ "profile": "" });
        assert_eq!(resolve_agent_profile(None, Some(&active)), None);
    }

    #[test]
    fn resolve_profile_none_when_active_pane_has_no_profile_field() {
        let active = json!({ "session_id": "abc" });
        assert_eq!(resolve_agent_profile(None, Some(&active)), None);
    }

    #[test]
    fn resolve_profile_none_when_active_pane_unavailable() {
        // wt_get_active_pane() failing (COM error) yields None; with no explicit
        // profile the result is None (default profile downstream).
        assert_eq!(resolve_agent_profile(None, None), None);
    }

    #[test]
    fn resolve_profile_uses_explicit_when_active_pane_unavailable() {
        assert_eq!(
            resolve_agent_profile(Some("Ubuntu"), None),
            Some("Ubuntu".to_string())
        );
    }

    #[test]
    fn resolve_profile_ignores_non_string_active_pane_profile() {
        let active = json!({ "profile": 42 });
        assert_eq!(resolve_agent_profile(None, Some(&active)), None);
    }

    // ── Windows agent CLI cwd sanitize (WSL POSIX cwd guard) ───────────────

    #[test]
    fn sanitize_cwd_passes_through_windows_drive_path() {
        assert_eq!(
            sanitize_windows_agent_cwd(Some(r"C:\repo"), Some(r"C:\Users\me")),
            Some(r"C:\repo".to_string())
        );
    }

    #[test]
    fn sanitize_cwd_falls_back_for_posix_path() {
        // A WSL pane's "/home/user" is unusable for a Windows agent CLI → home.
        assert_eq!(
            sanitize_windows_agent_cwd(Some("/home/user"), Some(r"C:\Users\me")),
            Some(r"C:\Users\me".to_string())
        );
    }

    #[test]
    fn sanitize_cwd_falls_back_for_mnt_path() {
        assert_eq!(
            sanitize_windows_agent_cwd(Some("/mnt/c/repo"), Some(r"C:\Users\me")),
            Some(r"C:\Users\me".to_string())
        );
    }

    #[test]
    fn sanitize_cwd_root_posix_falls_back() {
        assert_eq!(
            sanitize_windows_agent_cwd(Some("/"), Some(r"C:\Users\me")),
            Some(r"C:\Users\me".to_string())
        );
    }

    #[test]
    fn sanitize_cwd_posix_without_home_is_dropped() {
        // No Windows home available → drop the unusable cwd (None), letting WT
        // pick a default rather than crashing the agent CLI on a POSIX path.
        assert_eq!(sanitize_windows_agent_cwd(Some("/home/user"), None), None);
        assert_eq!(
            sanitize_windows_agent_cwd(Some("/home/user"), Some("   ")),
            None
        );
    }

    #[test]
    fn sanitize_cwd_keeps_unc_path() {
        // Forward-slash and backslash UNC paths are valid Windows paths — keep.
        assert_eq!(
            sanitize_windows_agent_cwd(
                Some("//wsl.localhost/Ubuntu/home/user"),
                Some(r"C:\Users\me")
            ),
            Some("//wsl.localhost/Ubuntu/home/user".to_string())
        );
        assert_eq!(
            sanitize_windows_agent_cwd(
                Some(r"\\wsl.localhost\Ubuntu\home\user"),
                Some(r"C:\Users\me")
            ),
            Some(r"\\wsl.localhost\Ubuntu\home\user".to_string())
        );
    }

    #[test]
    fn sanitize_cwd_none_and_blank_stay_none() {
        assert_eq!(sanitize_windows_agent_cwd(None, Some(r"C:\Users\me")), None);
        assert_eq!(
            sanitize_windows_agent_cwd(Some("   "), Some(r"C:\Users\me")),
            None
        );
    }

    #[test]
    fn sanitize_cwd_keeps_relative_path() {
        assert_eq!(
            sanitize_windows_agent_cwd(Some("subdir"), Some(r"C:\Users\me")),
            Some("subdir".to_string())
        );
    }

    #[test]
    fn rejects_open_with_invalid_direction() {
        let text = r#"```json
{
  "recommended_choice": 1,
  "choices": [
    {
      "choice": 1,
      "title": "Split sideways",
      "actions": [
        {
          "type": "open",
          "target": "panel",
          "parent": "12",
          "direction": "sideways"
        }
      ]
    }
  ]
}
```"#;

        assert!(parse_recommendation_set(text).is_err());
    }

    #[test]
    fn accepts_open_tab_with_direction() {
        let text = r#"```json
{
  "recommended_choice": 1,
  "choices": [
    {
      "choice": 1,
      "title": "Open tab right?",
      "actions": [
        {
          "type": "open",
          "target": "tab",
          "direction": "right"
        }
      ]
    }
  ]
}
```"#;

        assert!(parse_recommendation_set(text).is_ok());
    }

    #[test]
    fn accepts_open_panel_without_model_owned_parent() {
        let text = r#"```json
{
  "recommended_choice": 1,
  "choices": [
    {
      "choice": 1,
      "title": "Open a panel",
      "actions": [
        {
          "type": "open",
          "target": "panel"
        }
      ]
    }
  ]
}
```"#;

        assert!(parse_recommendation_set(text).is_ok());
    }

    #[test]
    fn accepts_open_and_send_panel_without_model_owned_parent() {
        let text = r#"```json
{
  "recommended_choice": 1,
  "choices": [
    {
      "choice": 1,
      "title": "Split a panel",
      "actions": [
        {
          "type": "open_and_send",
          "target": "panel",
          "input": "pwd"
        }
      ]
    },
    {
      "choice": 2,
      "title": "Run locally",
      "actions": [
        {
          "type": "send",
          "parent": "1",
          "input": "pwd"
        }
      ]
    },
    {
      "choice": 3,
      "title": "Open a tab",
      "actions": [
        {
          "type": "open_and_send",
          "target": "tab",
          "input": "pwd"
        }
      ]
    }
  ]
}
```"#;

        assert!(parse_recommendation_set(text).is_ok());
    }

    #[test]
    fn parse_recommendations_accepts_single_choice() {
        let text = r#"```json
{
  "recommended_choice": 1,
  "choices": [
    {
      "choice": 1,
      "title": "Run locally",
      "actions": [
        {
          "type": "send",
          "parent": "1",
          "input": "pwd"
        }
      ]
    }
  ]
}
```"#;

        let parsed =
            parse_recommendation_set(text).expect("single-choice recommendation should parse");
        assert_eq!(parsed.choices.len(), 1);
        assert_eq!(parsed.choices[0].choice, 1);
    }

    #[test]
    fn parse_recommendations_handles_backticks_inside_string_values() {
        // Regression: a JSON string value that contains a triple-backtick fence
        // marker (e.g. an `input` prompt asking another agent to emit a
        // ```mermaid block) used to terminate the ```json fence early, leaving
        // the JSON truncated and unparseable.
        let text = r#"Sure, here's the plan.

```json
{
  "recommended_choice": 1,
  "choices": [
    {
      "choice": 1,
      "title": "Delegate to Copilot",
      "actions": [
        {
          "type": "open_and_send",
          "target": "tab",
          "agent": "copilot",
          "cwd": "C:\\repo",
          "input": "Produce a Mermaid flowchart (```mermaid) showing the main flow.",
          "title": "Explore project"
        }
      ]
    }
  ]
}
```"#;

        let parsed = parse_recommendation_set(text)
            .expect("recommendation with backticks in string should parse");
        assert_eq!(parsed.choices.len(), 1);
        match &parsed.choices[0].actions[0] {
            RecommendedAction::OpenAndSend { input, .. } => {
                assert!(input.contains("```mermaid"));
            }
            other => panic!("expected OpenAndSend, got {other:?}"),
        }
    }

    #[test]
    fn parse_recommendations_rejects_four_choices() {
        let text = r#"```json
{
  "recommended_choice": 1,
  "choices": [
    {
      "choice": 1,
      "title": "One",
      "actions": [
        {
          "type": "send",
          "parent": "1",
          "input": "pwd"
        }
      ]
    },
    {
      "choice": 2,
      "title": "Two",
      "actions": [
        {
          "type": "send",
          "parent": "1",
          "input": "pwd"
        }
      ]
    },
    {
      "choice": 3,
      "title": "Three",
      "actions": [
        {
          "type": "send",
          "parent": "1",
          "input": "pwd"
        }
      ]
    },
    {
      "choice": 4,
      "title": "Four",
      "actions": [
        {
          "type": "send",
          "parent": "1",
          "input": "pwd"
        }
      ]
    }
  ]
}
```"#;

        let err =
            parse_recommendation_set(text).expect_err("four-choice recommendation should fail");
        assert!(format!("{err:#}").contains("expected 1 to 3 choices"));
    }

    #[test]
    fn resolve_created_pane_id_accepts_numeric_ids() {
        let result = json!({ "session_id": 42 });

        let pane_id = resolve_created_pane_id(&result, "create_tab").unwrap();

        assert_eq!(pane_id, "42");
    }

    #[test]
    fn resolve_created_pane_id_rejects_missing_pane_id() {
        let result = json!({ "tab_id": "7" });

        let err = resolve_created_pane_id(&result, "create_tab")
            .expect_err("missing pane_id should fail");

        assert!(format!("{err:#}").contains("create_tab response missing pane_id"));
    }

    #[test]
    fn parse_autofix_explain_with_title_and_explanation() {
        let text = r#"```json
{"action": "explain", "title": "claude is not installed",
 "explanation": "The `claude` command isn't on PATH.\n\nInstall with `npm install -g @anthropic-ai/claude-code`."}
```"#;
        match parse_autofix_response(text) {
            AutofixDecision::Explain { title, explanation } => {
                assert_eq!(title, "claude is not installed");
                assert!(explanation.contains("npm install"));
            }
            other => panic!("expected Explain, got {other:?}"),
        }
    }

    #[test]
    fn parse_autofix_explain_falls_back_to_ignore_when_explanation_empty() {
        let text = r#"```json
{"action": "explain", "title": "Something", "explanation": "   "}
```"#;
        assert!(matches!(
            parse_autofix_response(text),
            AutofixDecision::Ignore
        ));
    }

    #[test]
    fn parse_autofix_explain_uses_default_title_when_missing() {
        let text = r#"```json
{"action": "explain", "explanation": "Some useful suggestion goes here."}
```"#;
        match parse_autofix_response(text) {
            AutofixDecision::Explain { title, .. } => assert_eq!(title, "Suggestion"),
            other => panic!("expected Explain with default title, got {other:?}"),
        }
    }

    #[test]
    fn parse_autofix_legacy_ignore_still_supported() {
        let text = r#"```json
{"action": "ignore"}
```"#;
        assert!(matches!(
            parse_autofix_response(text),
            AutofixDecision::Ignore
        ));
    }

    // ── #404: WSL delegate inline base64 ─────────────────────────────────

    fn base64_runtime(commandline: &str) -> DelegateAgentRuntime {
        DelegateAgentRuntime {
            id: commandline.to_string(),
            name: commandline.to_string(),
            description: String::new(),
            commandline: commandline.to_string(),
            prompt_delivery: DelegatePromptDelivery::LaunchWithStartupPrompt,
            model: None,
        }
    }

    #[test]
    fn wsl_delegate_delivers_prompt_as_inline_base64() {
        let runtime = base64_runtime("claude"); // positional prompt flag
        let prompt = "fix it\n\n## Terminal Context\n```\n$(whoami) `id` %TEMP% \"q\"\n```";
        let cmd = build_wsl_delegate_commandline(&runtime, Some(prompt), None).expect("cmd");

        // The whole command is a single line — no raw newline rides the commandline.
        assert!(
            !cmd.contains('\n'),
            "commandline must be single-line: {cmd}"
        );
        // The raw prompt and its shell syntax characters never appear literally.
        assert!(!cmd.contains("$(whoami)"));
        assert!(!cmd.contains("%TEMP%"));
        // The base64 of the prompt is present, decoded via a here-string.
        let b64 = crate::osc52::base64_encode(prompt.as_bytes());
        assert!(cmd.contains(&b64), "base64 payload missing: {cmd}");
        assert!(cmd.contains("base64 -d <<<"));
        // The decode wrapper is escaped for the wsl.exe expansion pass.
        assert!(cmd.contains("\\$(base64 -d"), "escaped $() missing: {cmd}");
        assert!(
            cmd.contains("exec 'claude' \"\\$prompt\""),
            "exec form: {cmd}"
        );
    }

    #[test]
    fn wsl_delegate_uses_prompt_flag_for_flag_agents() {
        let runtime = base64_runtime("copilot"); // -i flag agent
        let cmd = build_wsl_delegate_commandline(&runtime, Some("hi\nthere"), None).expect("cmd");
        assert!(
            cmd.contains("'-i' \"\\$prompt\""),
            "flag prompt form: {cmd}"
        );
    }

    #[test]
    fn opencode_delegate_uses_interactive_prompt_flag() {
        let mut runtime = base64_runtime("opencode");
        runtime.model = Some("anthropic/claude-sonnet-4-5".to_string());
        let cmd = build_wsl_delegate_commandline(&runtime, Some("hi\nthere"), None).expect("cmd");
        assert!(
            cmd.contains(
                "'opencode' '--model' 'anthropic/claude-sonnet-4-5' '--prompt' \"\\$prompt\""
            ),
            "OpenCode delegate form: {cmd}"
        );

        let profile = crate::agent_registry::lookup_profile_by_id("opencode");
        let cmd = build_pwsh_base64_launch(
            "opencode",
            profile,
            Some("anthropic/claude-sonnet-4-5"),
            None,
            "hi\nthere",
        );
        assert!(
            cmd.contains(
                "& 'opencode' '--model' 'anthropic/claude-sonnet-4-5' '--prompt' $p; exit $LASTEXITCODE"
            ),
            "OpenCode PowerShell delegate form: {cmd}"
        );

        let cmd = build_windows_powershell_base64_launch(
            "opencode",
            profile,
            Some("anthropic/claude-sonnet-4-5"),
            None,
            "hi\nthere",
        );
        assert!(
            cmd.contains(
                "& 'opencode' '--model' 'anthropic/claude-sonnet-4-5' '--prompt' $p;exit $LASTEXITCODE"
            ),
            "OpenCode Windows PowerShell delegate form: {cmd}"
        );

        runtime.commandline = r"C:\tools\opencode.exe".to_string();
        let cmd = build_delegate_launch_commandline(&runtime, Some("hi there"), None)
            .expect("OpenCode direct command");
        assert_eq!(
            cmd,
            r#"C:\tools\opencode.exe --model anthropic/claude-sonnet-4-5 --prompt "hi there""#
        );
    }

    #[test]
    fn antigravity_delegate_uses_interactive_cli_in_each_shell() {
        let mut runtime = default_delegate_agent_runtimes(
            Some("antigravity"),
            None,
            Some("gemini-3.7-flash-high"),
        )
        .remove(0);
        let prompt = "hi\nthere";
        let cmd = build_wsl_delegate_commandline(&runtime, Some(prompt), None).unwrap();
        let b64 = crate::osc52::base64_encode(prompt.as_bytes());
        assert_eq!(
            cmd,
            format!(
                "prompt=\\$(base64 -d <<< '{b64}'); exec 'agy' '--model' 'gemini-3.7-flash-high' '-i' \"\\$prompt\""
            )
        );

        let profile = crate::agent_registry::lookup_profile_by_id("antigravity");
        let cmd = build_pwsh_base64_launch("agy", profile, runtime.model.as_deref(), None, prompt);
        assert!(
            cmd.contains("& 'agy' '--model' 'gemini-3.7-flash-high' '-i' $p; exit $LASTEXITCODE")
        );
        let cmd = build_windows_powershell_base64_launch(
            "agy",
            profile,
            runtime.model.as_deref(),
            None,
            prompt,
        );
        assert!(
            cmd.contains("& 'agy' '--model' 'gemini-3.7-flash-high' '-i' $p;exit $LASTEXITCODE")
        );

        runtime.commandline = r#""C:\Agent Tools\agy.exe""#.to_string();
        assert_eq!(
            build_delegate_launch_commandline(&runtime, Some("hi there"), None).unwrap(),
            r#""C:\Agent Tools\agy.exe" --model gemini-3.7-flash-high -i "hi there""#
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wsl_delegate_resolution_shares_the_native_executable_with_resume() {
        use super::{
            mock_wsl_delegate_executable, resolve_delegate_runtime_for_source,
            WslDelegateResolution::{Installed, MissingAlias, NotApplicable},
        };
        use crate::agent_source::AgentSource;

        let distro = "Ubuntu";
        let source = AgentSource::Wsl {
            distro: distro.into(),
        };
        let executable = "/home/u/Agent Tools/antigravity-cli";
        let _lookup = mock_wsl_delegate_executable(Some(executable));
        let mut runtime =
            default_delegate_agent_runtimes(Some("antigravity --model cli-model"), None, None)
                .remove(0);
        assert_eq!(
            resolve_delegate_runtime_for_source(&mut runtime, &AgentSource::Host).await.unwrap(),
            NotApplicable
        );
        {
            let _missing = mock_wsl_delegate_executable(None);
            let original_command = runtime.commandline.clone();
            assert_eq!(
                resolve_delegate_runtime_for_source(&mut runtime, &source).await.unwrap(),
                MissingAlias
            );
            assert_eq!(runtime.commandline, original_command);
        }
        assert_eq!(
            resolve_delegate_runtime_for_source(&mut runtime, &source).await.unwrap(),
            Installed
        );
        assert_eq!(
            build_wsl_delegate_commandline(&runtime, None, None).unwrap(),
            format!("exec '{executable}' '--model' 'cli-model'")
        );
        assert_eq!(
            build_wsl_delegate_resume_commandline(&runtime, "history-id").unwrap(),
            format!("exec '{executable}' '--model' 'cli-model' '--conversation' 'history-id'")
        );

        let mut custom = super::resolve_delegate_runtime_with_provider(
            Some("agy"),
            None,
            None,
            Some("custom:local-antigravity"),
        )
        .unwrap();
        assert_eq!(resolve_delegate_runtime_for_source(&mut custom, &source).await.unwrap(), NotApplicable);
        assert_eq!(custom.commandline, "agy");
        let mut explicit =
            default_delegate_agent_runtimes(Some("/opt/agy/bin/antigravity acp"), None, None)
                .remove(0);
        assert_eq!(resolve_delegate_runtime_for_source(&mut explicit, &source).await.unwrap(), NotApplicable);
        assert_eq!(explicit.commandline, "/opt/agy/bin/antigravity");
        let mut other = default_delegate_agent_runtimes(Some("claude"), None, None).remove(0);
        assert_eq!(resolve_delegate_runtime_for_source(&mut other, &source).await.unwrap(), NotApplicable);
        assert_eq!(other.commandline, "claude");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wsl_delegate_and_resume_transport_literal_windows_environment_syntax() {
        use super::{mock_wsl_delegate_executable, resolve_delegate_runtime_for_source};
        use crate::agent_source::AgentSource;

        let executable = "/home/u/Agent %USERNAME%'s Tools/antigravity";
        let _lookup = mock_wsl_delegate_executable(Some(executable));
        let source = AgentSource::Wsl {
            distro: "Ubuntu".into(),
        };
        let mut runtime =
            default_delegate_agent_runtimes(Some("antigravity"), None, None).remove(0);
        assert_eq!(
            resolve_delegate_runtime_for_source(&mut runtime, &source).await.unwrap(),
            super::WslDelegateResolution::Installed
        );
        let invocation = r"exec '/home/u/Agent %USERNAME%'\''s Tools/antigravity'";
        let launch = build_wsl_delegate_commandline(&runtime, None, None).unwrap();
        let resume =
            super::build_wsl_delegate_resume_launch(&runtime, "history-id", "Ubuntu", None)
                .unwrap();
        for (command, script) in [
            (launch, invocation.to_string()),
            (
                resume,
                format!("{invocation} '--conversation' 'history-id'"),
            ),
        ] {
            assert!(!command.contains('%'), "{command}");
            let payload = crate::osc52::base64_encode(script.as_bytes());
            assert!(command.contains(&payload), "{command}");
        }
    }

    #[test]
    fn windows_commandline_delegate_launch_rejects_commandline_without_executable() {
        let mut runtime = base64_runtime("opencode");
        for commandline in [r#""""#, r#""" copilot.exe --label """#] {
            runtime.commandline = commandline.to_string();
            for result in [
                build_delegate_launch_commandline(&runtime, Some("hi"), None),
                build_delegate_launch_commandline(&runtime, None, None),
                super::with_windows_delegate_cwd(commandline, r"C:\workspace"),
                build_delegate_resume_commandline(&runtime, "session"),
                build_wsl_delegate_commandline(&runtime, Some("hi"), None),
                build_wsl_delegate_resume_commandline(&runtime, "session"),
            ] {
                let error = result.expect_err("an empty first token is not an executable");
                assert!(
                    error.to_string().contains("has no executable"),
                    "{commandline:?}: {error:#}"
                );
            }
            assert!(!super::delegate_command_launchable(commandline));
        }
    }

    #[test]
    fn wsl_delegate_interactive_has_no_base64() {
        let runtime = base64_runtime("claude");
        let cmd = build_wsl_delegate_commandline(&runtime, None, None).expect("cmd");
        assert_eq!(cmd, "exec 'claude'");
    }

    #[test]
    fn delegate_resume_commandline_uses_registered_resume_syntax() {
        let claude = base64_runtime("claude.exe");
        assert_eq!(
            build_delegate_resume_commandline(&claude, "session id").expect("cmd"),
            "claude.exe --resume \"session id\""
        );

        let codex = base64_runtime("codex.exe");
        assert_eq!(
            build_delegate_resume_commandline(&codex, "abc").expect("cmd"),
            "codex.exe resume abc"
        );

        let _resolver = super::mock_native_delegate_executables();
        for commandline in ["antigravity --model cli-model", "agy --model cli-model"] {
            let runtime = base64_runtime(commandline);
            assert_eq!(
                super::resolve_commandline_executable(commandline),
                r"C:\wta-unit-mock\agy.exe --model cli-model"
            );
            assert_eq!(
                build_delegate_resume_commandline(&runtime, "session id").expect("native resume"),
                r#"C:\wta-unit-mock\agy.exe --model cli-model --conversation "session id""#
            );
            assert_eq!(
                build_wsl_delegate_resume_commandline(&runtime, "session's id")
                    .expect("WSL resume"),
                r"exec 'agy' '--model' 'cli-model' '--conversation' 'session'\\''s id'"
            );
        }
    }

    #[test]
    fn delegate_resume_rejects_batch_shims_without_companion() {
        let root = std::env::current_dir()
            .expect("working directory")
            .join(format!("wta-resume-probe-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("create temp directory");
        let shim = root.join("claude.cmd");
        std::fs::write(&shim, "@echo off").expect("write shim");

        let quoted_shim = super::quote_windows_commandline_arg(&shim.to_string_lossy());
        let runtime = base64_runtime(&quoted_shim);
        for sid in ["abc", "session&whoami", "%PATH%"] {
            let error = build_delegate_resume_commandline(&runtime, sid).expect_err("unsupported");
            assert!(error.to_string().contains("unsupported"), "{error:#}");
        }

        std::fs::remove_dir_all(root).expect("remove fixture");
    }

    #[test]
    fn delegate_resume_batch_companion_preserves_literal_arguments() {
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let fixture = Fixture(
            std::env::current_dir()
                .expect("working directory")
                .join(format!("wta resume probe {}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir_all(&fixture.0).expect("create fixture");
        let record = fixture.0.join("arguments.json");
        let sentinel = fixture.0.join("injected.txt");
        let sid = format!(
            "session&echo injected>\"{}\" &whoami \"quotes\" %PATH% !bang! (paren) apostrophe's 雪",
            sentinel.display()
        );
        for extension in ["cmd", "bat"] {
            let shim = fixture.0.join(format!("codex.{extension}"));
            std::fs::write(&shim, "@exit /b 99\r\n").expect("write batch");
            std::fs::write(
                shim.with_extension("ps1"),
                format!(
                    "[IO.File]::WriteAllText({}, (ConvertTo-Json -InputObject @($args) -Compress)); exit 7",
                    super::ps_single_quote(record.to_str().expect("UTF-8 record path"))
                ),
            )
            .expect("write companion");
            let commandline = format!(
                "{} --search \"prior & %PATH% ' 雪\"",
                super::quote_windows_commandline_arg(shim.to_str().expect("UTF-8 shim path"))
            );
            let runtime = base64_runtime(&commandline);
            let launch = build_delegate_resume_commandline(&runtime, &sid).expect("safe launch");
            assert!(launch.starts_with("powershell.exe -NoLogo -NoProfile -EncodedCommand "));
            assert!(!launch.contains(&sid));
            let mut child = std::process::Command::new("powershell.exe")
                .raw_arg(launch.strip_prefix("powershell.exe ").expect("PowerShell"))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("launch companion");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let status = loop {
                if let Some(status) = child.try_wait().expect("poll companion") {
                    break status;
                }
                if std::time::Instant::now() >= deadline {
                    let _ = std::process::Command::new("taskkill.exe")
                        .args(["/PID", &child.id().to_string(), "/T", "/F"])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("resume companion exceeded 10 seconds");
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            };
            assert_eq!(status.code(), Some(7), "companion exit code");
            let recorded: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&record).expect("recorded arguments"))
                    .expect("JSON arguments");
            assert_eq!(
                recorded,
                json!(["--search", "prior & %PATH% ' 雪", "resume", sid])
            );
            assert!(!sentinel.exists(), "session id must not execute a command");
        }
    }

    #[test]
    fn delegate_resume_native_exe_keeps_windows_quoting() {
        let runtime = base64_runtime("codex.exe --search");
        let sid = "session&whoami \"quote\" %PATH%";
        assert_eq!(
            build_delegate_resume_commandline(&runtime, sid).expect("native launch"),
            format!(
                "codex.exe --search resume {}",
                super::quote_windows_commandline_arg(sid)
            )
        );
    }

    #[test]
    fn wsl_antigravity_resume_quotes_cwd_without_an_outer_command_shell() {
        let runtime = default_delegate_agent_runtimes(Some("antigravity"), None, None).remove(0);
        for (cwd, argument) in [
            ("/home/u/%CD%", "/home/u/%CD%"),
            (
                "/home/u/project with spaces",
                r#""/home/u/project with spaces""#,
            ),
            (r#"/home/u/a"b\"#, r#""/home/u/a\"b\\""#),
        ] {
            assert_eq!(
                super::build_wsl_delegate_resume_launch(&runtime, "history-id", "Ubuntu", Some(cwd))
                    .unwrap(),
                format!(
                    "wsl.exe -d Ubuntu --cd {argument} -- bash -lc \"exec 'agy' '--conversation' 'history-id'\""
                )
            );
        }
    }

    #[test]
    fn wsl_delegate_resume_commandline_is_shell_quoted() {
        let runtime = base64_runtime("claude");
        let cmd =
            build_wsl_delegate_resume_commandline(&runtime, "session's id").expect("resume cmd");
        assert_eq!(cmd, r"exec 'claude' '--resume' 'session'\\''s id'");
    }

    #[test]
    fn escape_for_intermediate_shell_escapes_expansion_chars() {
        assert_eq!(escape_for_intermediate_shell("a$b`c\\d"), "a\\$b\\`c\\\\d");
        assert_eq!(escape_for_intermediate_shell("plain text"), "plain text");
    }

    // ── #403: host pwsh + inline base64 (avoids cmd /c truncation) ───────

    #[test]
    fn pwsh_base64_launch_uses_bare_name_and_base64() {
        let profile = crate::agent_registry::lookup_profile_by_id("codex"); // positional
        let prompt = "l1\nl2 \"q\" %TEMP%";
        let cmd = build_pwsh_base64_launch("codex", profile, None, None, prompt);

        assert!(cmd.starts_with("pwsh -NoProfile -Command "));
        // launched like a user: bare name, no .cmd / underlying exe resolution.
        assert!(cmd.contains("& 'codex'"));
        assert!(!cmd.contains(".cmd"));
        assert!(!cmd.contains("node "));
        // prompt delivered as base64, decoded to $p inside pwsh (never raw).
        let b64 = crate::osc52::base64_encode(prompt.as_bytes());
        assert!(cmd.contains(&b64), "base64 payload missing: {cmd}");
        assert!(cmd.contains("FromBase64String"));
        assert!(
            cmd.trim_end().ends_with("$p; exit $LASTEXITCODE\""),
            "propagates the agent exit code: {cmd}"
        );
        assert!(!cmd.contains("l1\nl2"), "no raw multi-line prompt: {cmd:?}");
    }

    #[test]
    fn pwsh_base64_launch_appends_prompt_flag_for_flag_agents() {
        let profile = crate::agent_registry::lookup_profile_by_id("copilot"); // -i flag
        let cmd = build_pwsh_base64_launch("copilot", profile, None, None, "a\nb");
        assert!(
            cmd.contains("& 'copilot' '-i' $p; exit $LASTEXITCODE"),
            "flag prompt form: {cmd}"
        );
    }

    fn powershell_base64_launches(
        commandline: &str,
        profile: &crate::agent_registry::AgentProfile,
    ) -> [String; 2] {
        [
            build_pwsh_base64_launch(commandline, profile, None, None, "prompt"),
            build_windows_powershell_base64_launch(commandline, profile, None, None, "prompt"),
        ]
    }

    #[test]
    fn powershell_base64_launches_use_sibling_ps1_for_quoted_batch_path() {
        let root =
            std::env::temp_dir().join(format!("wta PowerShell companion {}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("create test directory");
        let cmd_path = root.join("codex.cmd");
        let ps1_path = root.join("codex.ps1");
        std::fs::write(&cmd_path, "@exit /b 0\r\n").expect("write batch shim");
        std::fs::write(&ps1_path, "exit 0\r\n").expect("write PowerShell companion");
        let commandline = format!(
            "{} --search --full-auto",
            super::quote_windows_commandline_arg(
                cmd_path.to_str().expect("test shim path is UTF-8")
            )
        );
        let profile = crate::agent_registry::lookup_profile_by_id("codex");

        for launch in powershell_base64_launches(&commandline, profile) {
            assert!(
                launch.contains(&format!(
                    "& {} '--search' '--full-auto' $p",
                    super::ps_single_quote(
                        ps1_path.to_str().expect("test companion path is UTF-8")
                    )
                )),
                "PowerShell companion and flags missing: {launch}"
            );
            assert!(
                !launch.contains(".cmd"),
                "batch shim should not be invoked: {launch}"
            );
        }

        std::fs::remove_dir_all(&root).expect("remove test directory");
    }

    #[test]
    fn powershell_base64_launches_fall_back_to_profile_for_batch_without_companion() {
        let root = std::env::temp_dir().join(format!(
            "wta-missing-powershell-companion-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("create test directory");
        let cmd_path = root.join("codex.cmd");
        std::fs::write(&cmd_path, "@exit /b 0\r\n").expect("write batch shim");
        let commandline = format!(
            "{} --search",
            super::quote_windows_commandline_arg(
                cmd_path.to_str().expect("test shim path is UTF-8")
            )
        );
        let profile = crate::agent_registry::lookup_profile_by_id("codex");

        for launch in powershell_base64_launches(&commandline, profile) {
            assert!(
                launch.contains("& 'codex' '--search' $p"),
                "profile fallback and flags missing: {launch}"
            );
            assert!(
                !launch.contains(".cmd"),
                "missing companion path should not be invoked: {launch}"
            );
        }

        std::fs::remove_dir_all(&root).expect("remove test directory");
    }

    #[test]
    fn powershell_base64_launches_fall_back_to_profile_for_bare_batch_name() {
        let profile = crate::agent_registry::lookup_profile_by_id("codex");

        for commandline in [
            "codex.cmd --search",
            "codex.CMD --search",
            "codex.BaT --search",
        ] {
            for launch in powershell_base64_launches(commandline, profile) {
                assert!(
                    launch.contains("& 'codex' '--search' $p"),
                    "bare batch fallback and flags missing: {launch}"
                );
                assert!(
                    !launch.contains("codex.cmd")
                        && !launch.contains("codex.CMD")
                        && !launch.contains("codex.BaT"),
                    "bare batch shim should not be invoked: {launch}"
                );
            }
        }
    }

    #[test]
    fn powershell_base64_launches_preserve_non_batch_first_tokens() {
        let profile = crate::agent_registry::lookup_profile_by_id("codex");

        for commandline in ["codex.ps1 --search", "codex.exe --search"] {
            let first = super::split_windows_commandline(commandline)
                .into_iter()
                .next()
                .expect("first commandline token");
            for launch in powershell_base64_launches(commandline, profile) {
                assert!(
                    launch.contains(&format!("& '{}' '--search' $p", first)),
                    "non-batch token or flags changed: {launch}"
                );
            }
        }
    }

    #[test]
    fn delegate_host_split_cwd_wrapper_rejects_missing_or_posix_cwd() {
        assert!(super::with_windows_delegate_cwd("copilot", "").is_err());
        assert!(super::with_windows_delegate_cwd("copilot", "/home/project").is_err());
        assert!(super::with_windows_delegate_cwd("", "C:\\project").is_err());
    }

    #[test]
    fn delegate_host_split_cwd_wrapper_launches_in_exact_special_character_directory() {
        fn poll_exit(
            child: &mut std::process::Child,
        ) -> std::io::Result<Option<std::process::ExitStatus>> {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if let Some(status) = child.try_wait()? {
                    return Ok(Some(status));
                }
                if std::time::Instant::now() >= deadline {
                    return Ok(None);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }

        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir(&self.0);
            }
        }
        let root = Fixture(
            std::env::current_dir()
                .expect("working directory")
                .join(format!(
                    "wta split cwd ' & ; %WTA_TEST_UNUSED% ! [x] {}",
                    uuid::Uuid::new_v4()
                )),
        );
        std::fs::create_dir(&root.0).expect("create cwd test directory");
        let cwd = root.0.to_str().expect("test cwd is UTF-8");
        let system_root =
            std::path::PathBuf::from(std::env::var_os("SystemRoot").expect("Windows system root"));
        let powershell = system_root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let cmd = system_root.join(r"System32\cmd.exe");
        // cmd's built-in `cd` reports the native process cwd without PowerShell's
        // provider/startup-directory behavior or requiring any agent CLI on PATH.
        let launch = super::with_windows_delegate_cwd(
            &format!(
                "{} /d /c \"cd & exit /b 7\"",
                super::quote_windows_commandline_arg(cmd.to_str().expect("UTF-8 cmd path"))
            ),
            cwd,
        )
        .expect("build cwd wrapper");
        assert!(
            !launch.contains('%'),
            "cwd must bypass WT environment expansion"
        );
        let mut child = std::process::Command::new(powershell)
            .raw_arg(
                launch
                    .strip_prefix("powershell.exe ")
                    .expect("wrapper prefix"),
            )
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("execute OS shell cwd fixture");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if child.try_wait().expect("poll cwd wrapper").is_some() {
                break;
            }
            if std::time::Instant::now() >= deadline {
                let mut cleanup = Vec::new();
                match std::process::Command::new(system_root.join(r"System32\taskkill.exe"))
                    .args(["/PID", &child.id().to_string(), "/T", "/F"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                {
                    Ok(mut killer) => match poll_exit(&mut killer) {
                        Ok(Some(status)) => {
                            cleanup.push(format!("taskkill PID {} exited {status}", killer.id()));
                        }
                        outcome => {
                            cleanup.push(format!(
                                "taskkill PID {} did not finish: {outcome:?}",
                                killer.id()
                            ));
                            cleanup.push(format!("kill taskkill: {:?}", killer.kill()));
                            cleanup.push(format!(
                                "bounded taskkill reap: {:?}",
                                poll_exit(&mut killer)
                            ));
                        }
                    },
                    Err(error) => cleanup.push(format!("spawn taskkill failed: {error}")),
                }
                match child.try_wait() {
                    Ok(Some(status)) => cleanup.push(format!("cwd wrapper exited {status}")),
                    outcome => {
                        cleanup.push(format!("cwd wrapper still needs cleanup: {outcome:?}"));
                        cleanup.push(format!("kill cwd wrapper: {:?}", child.kill()));
                        cleanup.push(format!("bounded wrapper reap: {:?}", poll_exit(&mut child)));
                    }
                }
                panic!("cwd wrapper exceeded 10 seconds; {}", cleanup.join("; "));
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let output = child.wait_with_output().expect("read cwd wrapper output");
        assert_eq!(
            output.status.code(),
            Some(7),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), cwd);
    }

    #[test]
    fn pwsh_base64_launch_propagates_agent_exit_code() {
        if !pwsh_available() {
            eprintln!("skipping pwsh exit-code test: pwsh.exe is not on PATH");
            return;
        }
        let root =
            std::env::temp_dir().join(format!("wta-pwsh-exit-code-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("create test directory");
        let shim = root.join("agent.ps1");
        std::fs::write(&shim, "exit 7\r\n").expect("write PowerShell shim");
        let profile = crate::agent_registry::lookup_profile_by_id("codex");
        let commandline =
            super::quote_windows_commandline_arg(shim.to_str().expect("test shim path is UTF-8"));
        let launch = build_pwsh_base64_launch(&commandline, profile, None, None, "prompt");
        let raw_args = launch
            .strip_prefix("pwsh ")
            .expect("PowerShell executable prefix");
        let status = std::process::Command::new("pwsh")
            .raw_arg(raw_args)
            .status()
            .expect("launch PowerShell agent");

        std::fs::remove_dir_all(&root).expect("remove test directory");
        assert_eq!(status.code(), Some(7));
    }

    #[test]
    fn windows_powershell_base64_launch_normalizes_prompt_for_black_box_agent() {
        let profile = crate::agent_registry::lookup_profile_by_id("codex");
        let prompt = concat!(
            "line1",
            "\n",
            "line2 \"quoted\" & literal &quot; trailing\\"
        );

        let cmd =
            build_windows_powershell_base64_launch("codex --search", profile, None, None, prompt);

        assert!(cmd.starts_with("powershell.exe -NoProfile -Command "));
        assert!(!cmd.contains(prompt), "raw prompt leaked: {cmd:?}");
        assert!(
            cmd.contains("& 'codex' '--search' $p"),
            "bare call missing: {cmd}"
        );
        let prompt_b64 = crate::osc52::base64_encode(prompt.as_bytes());
        assert!(cmd.contains(&prompt_b64), "prompt payload missing: {cmd}");
        assert!(
            cmd.contains(r#".Replace('&','&amp;').Replace('\"','&quot;')"#),
            "HTML entity normalization missing: {cmd}"
        );
        assert!(
            cmd.contains("'&#92;'*$m.Value.Length"),
            "terminal slash normalization missing: {cmd}"
        );
        assert!(
            cmd.contains("decode HTML entities exactly once"),
            "transport note missing: {cmd}"
        );
    }

    #[test]
    fn windows_powershell_base64_launch_stays_below_windows_commandline_limit() {
        let profile = crate::agent_registry::lookup_profile_by_id("codex");
        let prompt = "\"".repeat(12 * 1024);

        let cmd = build_windows_powershell_base64_launch("codex", profile, None, None, &prompt);

        assert!(
            cmd.encode_utf16().count() < 32_767,
            "fallback commandline has {} UTF-16 code units",
            cmd.encode_utf16().count()
        );
    }

    fn capture_windows_powershell_fallback(prompt: &str) -> String {
        let root =
            std::env::temp_dir().join(format!("wta-powershell-black-box-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("create test directory");
        let capture = root.join("capture.js");
        let shim = root.join("agent.ps1");
        std::fs::write(&capture, "WScript.StdOut.Write(WScript.Arguments.Item(0));")
            .expect("write native argument capture");
        std::fs::write(
            &shim,
            "& cscript.exe //nologo \"$PSScriptRoot\\capture.js\" $args\r\nexit $LASTEXITCODE\r\n",
        )
        .expect("write PowerShell shim");
        let profile = crate::agent_registry::lookup_profile_by_id("codex");
        let commandline =
            super::quote_windows_commandline_arg(shim.to_str().expect("test shim path is UTF-8"));
        let launch =
            build_windows_powershell_base64_launch(&commandline, profile, None, None, prompt);
        let raw_args = launch
            .strip_prefix("powershell.exe ")
            .expect("fallback executable prefix");
        let output = std::process::Command::new("powershell.exe")
            .raw_arg(raw_args)
            .output()
            .expect("launch Windows PowerShell fallback");

        std::fs::remove_dir_all(&root).expect("remove test directory");
        assert!(
            output.status.success(),
            "fallback failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("capture is UTF-8")
    }

    #[test]
    fn windows_powershell_fallback_reaches_native_black_box_with_safe_prompt() {
        assert_eq!(
            capture_windows_powershell_fallback(concat!(
                "line1",
                "\n",
                "line2 \"quoted\" & literal &quot; trailing\\"
            )),
            concat!(
                "[WTA transport note: decode HTML entities exactly once before ",
                "interpreting the task and terminal context.]\n\n",
                "line1",
                "\n",
                "line2 &quot;quoted&quot; &amp; literal &amp;quot; trailing&#92;"
            )
        );
    }

    #[test]
    fn windows_powershell_fallback_does_not_escape_slash_before_final_newline() {
        assert_eq!(
            capture_windows_powershell_fallback("line1\\\n"),
            concat!(
                "[WTA transport note: decode HTML entities exactly once before ",
                "interpreting the task and terminal context.]\n\n",
                "line1\\\n"
            )
        );
    }

    #[test]
    fn mixed_case_known_batch_delegate_with_multiline_prompt_uses_powershell() {
        for commandline in ["codex.CMD", "codex.BaT"] {
            let runtime = base64_runtime(commandline);
            let launch = build_delegate_launch_commandline(
                &runtime,
                Some(concat!(
                    "fix it",
                    "\n\n",
                    "## Terminal Context",
                    "\n",
                    "command output"
                )),
                None,
            )
            .expect("delegate launch commandline");

            assert!(
                launch.starts_with("pwsh ") || launch.starts_with("powershell.exe "),
                "mixed-case known batch command must use a PowerShell builder"
            );
            assert!(
                !launch.starts_with("cmd /c "),
                "multiline prompt must not use cmd /c"
            );
        }
    }

    #[test]
    fn windows_powershell_fallback_only_handles_direct_known_agents() {
        assert!(is_direct_known_agent_command("codex"));
        assert!(is_direct_known_agent_command(
            r#""C:\npm tools\codex.cmd" --search"#
        ));
        assert!(!is_direct_known_agent_command(
            "npx -y @agentclientprotocol/codex-acp@1.1.13"
        ));
    }

    #[test]
    fn windows_powershell_is_used_when_pwsh_is_unavailable() {
        let profile = crate::agent_registry::lookup_profile_by_id("codex");

        let cmd = build_shell_multiline_delegate_launch(
            "codex",
            profile,
            None,
            None,
            concat!("line1", "\n", "line2"),
            false,
        );

        assert!(
            cmd.starts_with("powershell.exe "),
            "must not fall back to cmd: {cmd}"
        );
    }
}
