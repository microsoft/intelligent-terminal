//! Shared agent-process spawn logic for the ACP layer.
//!
//! Both [`crate::master`] (spawning the shared agent CLI) and
//! [`super::probe::probe_models`] share command parsing, executable
//! resolution, stdio, and lifecycle setup. They choose different explicit
//! child-environment policies: normal master startup may apply the shared
//! provider, while cloud model discovery removes every provider override.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use tokio::io::{AsyncBufReadExt, BufReader};

const STARTUP_STDERR_MAX_LINES: usize = 32;
const STARTUP_STDERR_MAX_CHARS_PER_LINE: usize = 1024;
const STARTUP_STDERR_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Provider configuration inherited by an ACP child.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildEnvironmentPolicy {
    /// Normal agent startup: scrub WTA-only metadata, then inject a complete
    /// shared provider configuration when the authoritative agent supports it.
    ApplySharedProvider,
    /// Cloud catalog discovery: remove both shared and agent-native provider
    /// overrides so the probe cannot rediscover the selected shared provider.
    CleanCloudDiscovery,
}

#[derive(Clone, Copy)]
pub(crate) enum SharedProviderSelection<'a> {
    /// Backward-compatible behavior for callers that do not declare whether
    /// they follow Terminal's current provider selection.
    Inherit,
    /// The helper authoritatively selected the agent's native provider.
    Disabled,
    /// Apply the master-resolved Terminal custom-provider configuration.
    Custom(&'a crate::custom_model_provider::Config),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StderrPhase {
    Startup,
    Running,
    Failed,
}

#[derive(Debug)]
struct AgentStderrLogInner {
    phase: StderrPhase,
    startup_lines: VecDeque<String>,
    auth_browser: Option<(uuid::Uuid, tokio::sync::mpsc::Sender<String>)>,
}

/// Keeps routine agent stderr at debug level while preserving startup failures
/// in release logs. Only the bounded pre-initialize buffer is promoted.
#[derive(Clone)]
pub(crate) struct AgentStderrLog {
    agent: Arc<str>,
    inner: Arc<Mutex<AgentStderrLogInner>>,
}

pub(crate) struct AuthBrowserProgressGuard {
    log: AgentStderrLog,
    subscription_id: uuid::Uuid,
}

impl Drop for AuthBrowserProgressGuard {
    fn drop(&mut self) {
        let mut inner = self
            .log
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner
            .auth_browser
            .as_ref()
            .is_some_and(|(id, _)| *id == self.subscription_id)
        {
            inner.auth_browser = None;
        }
    }
}

impl AgentStderrLog {
    pub(crate) fn new(agent: impl Into<Arc<str>>) -> Self {
        Self {
            agent: agent.into(),
            inner: Arc::new(Mutex::new(AgentStderrLogInner {
                phase: StderrPhase::Startup,
                startup_lines: VecDeque::with_capacity(STARTUP_STDERR_MAX_LINES),
                auth_browser: None,
            })),
        }
    }

    pub(crate) fn subscribe_auth_browser(
        &self,
    ) -> (
        AuthBrowserProgressGuard,
        tokio::sync::mpsc::Receiver<String>,
    ) {
        let subscription_id = uuid::Uuid::new_v4();
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .auth_browser = Some((subscription_id, tx));
        (
            AuthBrowserProgressGuard {
                log: self.clone(),
                subscription_id,
            },
            rx,
        )
    }

    pub(crate) fn drain(&self, stderr: tokio::process::ChildStderr) -> tokio::task::JoinHandle<()> {
        let log = self.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            loop {
                let mut line = Vec::new();
                match reader.read_until(b'\n', &mut line).await {
                    Ok(0) => break,
                    Ok(_) => {
                        log.log_line(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']))
                    }
                    Err(error) => {
                        log.log_line(&format!("failed to read agent stderr: {error}"));
                        break;
                    }
                }
            }
        })
    }

    /// Kill the child, drain its stderr, and return the captured startup lines
    /// so the caller can surface them.
    ///
    /// The lines are the only description of *why* the agent died. Without
    /// them the user sees the transport symptom — "response to `initialize`
    /// never received: oneshot canceled" — while the actual cause (a missing
    /// CLI, a broken sandbox, an auth prompt) reaches the log only.
    pub(crate) async fn finish_failed_startup(
        &self,
        child: &mut super::process::AgentProcess,
        stderr_task: Option<tokio::task::JoinHandle<()>>,
    ) -> Result<Vec<String>> {
        let cleanup = child.terminate().await;
        let lines = self.finish_failed_stderr(stderr_task).await;
        cleanup
            .context("failed to reclaim the ACP process tree")
            .map_err(|error| crate::agent_lifecycle::StartupDetails::attach(error, &lines))?;
        Ok(lines)
    }

    pub(crate) async fn finish_failed_stderr(
        &self,
        stderr_task: Option<tokio::task::JoinHandle<()>>,
    ) -> Vec<String> {
        if let Some(mut stderr_task) = stderr_task {
            if tokio::time::timeout(STARTUP_STDERR_DRAIN_TIMEOUT, &mut stderr_task)
                .await
                .is_err()
            {
                stderr_task.abort();
                let _ = stderr_task.await;
            }
        }
        self.mark_failed()
    }

    pub(crate) fn mark_initialized(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.phase = StderrPhase::Running;
        inner.startup_lines.clear();
    }

    /// Promote the captured startup stderr to the log and return it.
    ///
    /// Returns empty when the phase already advanced (a second call, or the
    /// agent had already initialized), so a caller can't double-report.
    pub(crate) fn mark_failed(&self) -> Vec<String> {
        let startup_lines = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if inner.phase != StderrPhase::Startup {
                return Vec::new();
            }
            inner.phase = StderrPhase::Failed;
            inner.startup_lines.drain(..).collect::<Vec<_>>()
        };

        if !startup_lines.is_empty() {
            tracing::warn!(
                target: "agent_stderr",
                agent = %self.agent,
                phase = "startup_failure",
                captured_lines = startup_lines.len(),
                "agent startup failed; promoting captured stderr"
            );
        }
        for line in &startup_lines {
            tracing::warn!(
                target: "agent_stderr",
                agent = %self.agent,
                phase = "startup_failure",
                "{line}"
            );
        }
        startup_lines
    }

    pub(crate) fn log_line(&self, line: &str) {
        // The WSL host-lifetime guardian uses blank stderr heartbeats.
        if line.trim().is_empty() {
            return;
        }
        let redacted = super::authentication::redact_auth_stderr(line);
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((_, sender)) = &inner.auth_browser {
                if sender.is_closed() {
                    inner.auth_browser = None;
                } else if let Some(url) = super::authentication::browser_url_from_stderr(line) {
                    // A single bounded ephemeral URL; never back-pressure stderr.
                    let _ = sender.try_send(url);
                }
            }
            match inner.phase {
                StderrPhase::Startup => {
                    if inner.startup_lines.len() == STARTUP_STDERR_MAX_LINES {
                        inner.startup_lines.pop_front();
                    }
                    inner
                        .startup_lines
                        .push_back(truncate_stderr_line(redacted));
                }
                StderrPhase::Running | StderrPhase::Failed => {}
            }
        }

        tracing::debug!(target: "agent_stderr", agent = %self.agent, "{redacted}");
    }
}

fn truncate_stderr_line(line: &str) -> String {
    const ELLIPSIS: &str = "...";

    if line.chars().count() <= STARTUP_STDERR_MAX_CHARS_PER_LINE {
        return line.to_string();
    }

    let mut truncated = line
        .chars()
        .take(STARTUP_STDERR_MAX_CHARS_PER_LINE - ELLIPSIS.chars().count())
        .collect::<String>();
    truncated.push_str(ELLIPSIS);
    truncated
}

pub(crate) struct AgentSpawn {
    pub child: super::process::AgentProcess,
    /// Original first token of `agent_cmd`, before path resolution.
    pub raw_program: String,
    /// Resolved program path after host executable or shim lookup.
    pub resolved_program: String,
    /// For npx launches, the first `@`-prefixed arg (the adapter
    /// package id, e.g. `@zed-industries/claude-code-acp`).
    pub adapter_package: Option<String>,
}

impl AgentSpawn {
    /// Human-readable agent label for error messages. Prefers the npx
    /// adapter package id when present.
    pub fn label(&self) -> &str {
        self.adapter_package.as_deref().unwrap_or(&self.raw_program)
    }
}

/// Spawn the ACP agent process.
///
/// `cwd` pins the child's working directory to the user's active pane cwd so
/// the agent's `execute_command` tool — which inherits the agent process cwd
/// when its shell wrapper doesn't explicitly set one — starts in the user's
/// project. None preserves the parent's cwd (probe path, where it doesn't
/// matter). `agent_id` is authoritative when supplied by the master, so a
/// custom command whose executable happens to match a built-in agent cannot
/// inherit that built-in's BYOK configuration.
pub(crate) fn spawn_agent_process_with_provider(
    agent_cmd: &str,
    cwd: Option<&Path>,
    agent_id: Option<&str>,
    environment_policy: ChildEnvironmentPolicy,
    provider_selection: SharedProviderSelection<'_>,
) -> Result<AgentSpawn> {
    spawn_host_agent_process(
        agent_cmd,
        cwd,
        agent_id,
        environment_policy,
        provider_selection,
    )
}

fn spawn_host_agent_process(
    agent_cmd: &str,
    cwd: Option<&Path>,
    agent_id: Option<&str>,
    environment_policy: ChildEnvironmentPolicy,
    provider_selection: SharedProviderSelection<'_>,
) -> Result<AgentSpawn> {
    let profile = resolve_spawn_profile(agent_cmd, agent_id);
    let parts = if crate::agent_registry::is_known_id(profile.id) {
        crate::coordinator::split_windows_commandline(agent_cmd)
    } else {
        split_custom_host_command(agent_cmd)?
    };
    let (raw_program, args) = parts
        .split_first()
        .filter(|(program, _)| !program.is_empty())
        .ok_or_else(|| anyhow!("empty agent command"))?;
    let base_path = crate::agent_check::spawn_path()
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"));
    let resolution_cwd =
        std::env::current_dir().context("failed to capture agent resolution directory")?;
    let label = agent_id.unwrap_or(raw_program);
    let (mut cmd, resolved_program) = host_agent_command(
        raw_program,
        profile,
        base_path.as_deref().unwrap_or_default(),
        &resolution_cwd,
    )
    .with_context(|| format!("failed to resolve agent '{label}'"))?;

    let is_npx = raw_program.eq_ignore_ascii_case("npx")
        || raw_program.eq_ignore_ascii_case("npx.cmd")
        || raw_program.eq_ignore_ascii_case("npx.exe");
    let adapter_package = if is_npx {
        args.iter()
            .find(|a| a.starts_with('@'))
            .map(|s| s.to_string())
    } else {
        None
    };

    // The claude-code-acp adapter refuses to start when its recursion-
    // guard env var is set — that guard exists to block recursive
    // `claude` shells from sharing runtime, but doesn't apply to an
    // ACP host. Scrub unconditionally; other agents don't care.
    cmd.env_remove("CLAUDECODE");
    configure_child_environment(
        &mut cmd,
        agent_cmd,
        agent_id,
        environment_policy,
        provider_selection,
    )?;
    if is_npx && should_omit_optional_dependencies(agent_cmd, agent_id) {
        cmd.arg("--omit=optional");
    }

    // Give the agent CLI a fresh PATH and make this package's `wta.exe`
    // App Execution Alias the first match. The package-specific alias directory
    // avoids collisions when Dev, Preview, and Store builds are installed
    // together. Unpackaged builds prepend the running binary's directory.
    //
    // The agent's tool shells inherit this environment, so prompt contracts can
    // invoke short `wta.exe` while still selecting this exact WTA installation.
    if let Some(base_path) = base_path.as_ref() {
        cmd.env("PATH", base_path);
    }
    match wta_cli_directory().and_then(|directory| {
        prepend_directory_to_path(&directory, base_path.as_deref().unwrap_or_default())
    }) {
        Ok(path) => {
            cmd.env("PATH", path);
        }
        Err(error) => {
            tracing::warn!(
                target: "acp.spawn",
                %error,
                "wta_cli_alias_path_unavailable"
            );
        }
    }
    cmd.env("WTA_CLI_PATH", wta_cli_directory()?.join("wta.exe"));

    // Keep the log path available to pre-0.1.5 hook bundles while startup
    // auto-upgrade replaces their PowerShell bridge with `wtcli agent-hook`.
    // The only reader is the deleted `send-event.ps1`, which can still be
    // cached on disk for one agent lifetime after an IT upgrade.
    //
    // RETIREMENT (#620): delete once no supported upgrade path can leave a
    // pre-0.1.5 `wt-agent-hooks` bundle installed.
    cmd.env("WTA_HOOK_LOG_DIR", crate::logging::log_dir());

    // Forward the user's locale to the agent process via standard POSIX
    // environment variables. Many agent CLIs (and the large language models
    // they speak to) honor `LANG` / `LC_ALL` to choose their response
    // language. We keep the ACP wire format itself untouched — this is
    // purely a hint for the agent's response language. Format:
    // `<lang>_<REGION>.UTF-8` (BCP-47 with dashes converted to underscores;
    // language lowercase, 2-letter region uppercase, plus UTF-8 codeset).
    //
    // Don't override the user's own locale env vars: if the user has
    // intentionally pinned `LANG` or `LC_ALL` in their shell (e.g. to
    // get an English-only Copilot response while running a zh-CN UI),
    // respect that. Only set what's missing.
    //
    // Pseudo-locales (`qps-ploc*`) are UI-only and not real BCP-47 tags;
    // forwarding them verbatim would make agent CLIs warn or fall back.
    // Map them to en_US.UTF-8 so the agent gets a real locale.
    {
        let current_locale = rust_i18n::locale().to_string();
        if !current_locale.is_empty() {
            let posix_locale = if current_locale.starts_with("qps-") {
                "en_US.UTF-8".to_string()
            } else {
                canonicalize_posix_locale(&current_locale)
            };
            if std::env::var_os("LANG").is_none() {
                cmd.env("LANG", &posix_locale);
            }
            if std::env::var_os("LC_ALL").is_none() {
                cmd.env("LC_ALL", &posix_locale);
            }
        }
    }
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    cmd.args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = super::process::AgentProcess::spawn(&mut cmd, None)
        .with_context(|| format!("failed to spawn agent '{label}'"))?;

    Ok(AgentSpawn {
        child,
        raw_program: raw_program.to_string(),
        resolved_program,
        adapter_package,
    })
}

fn split_custom_host_command(command: &str) -> Result<Vec<String>> {
    use windows_sys::Win32::{
        Foundation::LocalFree, Globalization::lstrlenW, UI::Shell::CommandLineToArgvW,
    };

    // An empty string asks CommandLineToArgvW for the current executable.
    let command = command.trim_start_matches([' ', '\t']);
    anyhow::ensure!(!command.is_empty(), "empty agent command");
    anyhow::ensure!(!command.contains('\0'), "invalid agent command");
    let wide: Vec<u16> = command.encode_utf16().chain([0]).collect();
    let mut count = 0;
    // SAFETY: wide is NUL-terminated and count is writable. The returned block
    // contains count NUL-terminated strings, copied before freeing it once.
    unsafe {
        let argv = CommandLineToArgvW(wide.as_ptr(), &mut count);
        if argv.is_null() {
            return Err(std::io::Error::last_os_error()).context("failed to parse agent command");
        }
        let args = std::slice::from_raw_parts(argv, count as usize)
            .iter()
            .map(|&arg| String::from_utf16(std::slice::from_raw_parts(arg, lstrlenW(arg) as usize)))
            .collect::<Result<Vec<_>, _>>();
        LocalFree(argv.cast());
        args.context("invalid agent command encoding")
    }
}

fn custom_program_extensions(explicit: bool, pathext: &str) -> Vec<&'static str> {
    // The registry probes bare names before falling back to cmd's extension order.
    let mut extensions = if explicit {
        vec!["exe"]
    } else {
        vec!["exe", "cmd"]
    };
    for suffix in pathext.split(';') {
        let suffix = suffix.trim().trim_start_matches('.');
        if let Some(ext) = ["com", "bat", "cmd"]
            .into_iter()
            .find(|ext| suffix.eq_ignore_ascii_case(ext))
        {
            if !extensions.contains(&ext) {
                extensions.push(ext);
            }
        }
    }
    extensions
}

fn resolve_custom_host_program(
    program: &str,
    path: &std::ffi::OsStr,
    cwd: &Path,
) -> Result<PathBuf> {
    // Expand only the executable token, before inspecting its extension.
    let expanded = if program.contains('%') {
        crate::agent_check::expand_env_vars(program)
    } else {
        None
    };
    let program = Path::new(expanded.as_deref().unwrap_or(program));
    let explicit = program.parent().is_some_and(|p| !p.as_os_str().is_empty());
    let extensions = match program.extension() {
        None => custom_program_extensions(
            explicit,
            &std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned()),
        ),
        Some(ext) if ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat") => vec![""],
        Some(_) => return Ok(program.to_owned()),
    };
    // Keep the registry's .exe then .cmd preference for bare names, but pin the match on
    // the effective PATH before switching to the pane's working directory.
    for ext in extensions {
        let name = if ext.is_empty() {
            program.to_owned()
        } else {
            program.with_extension(ext)
        };
        if explicit {
            let candidate = std::path::absolute(cwd.join(name))?;
            if ext.is_empty() || candidate.is_file() {
                return Ok(candidate);
            }
        } else {
            for dir in std::env::split_paths(path).filter(|dir| !dir.as_os_str().is_empty()) {
                let candidate = cwd.join(dir).join(&name);
                if candidate.is_file() {
                    return Ok(std::path::absolute(candidate)?);
                }
            }
        }
    }
    if program.extension().is_some() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Custom agent script not found. Use its absolute path or add its directory to PATH.",
        )
        .into());
    }
    Ok(program.to_owned())
}

fn host_agent_command(
    raw_program: &str,
    profile: &crate::agent_registry::AgentProfile,
    path: &std::ffi::OsStr,
    cwd: &Path,
) -> Result<(tokio::process::Command, String)> {
    if !crate::agent_registry::is_known_id(profile.id) {
        let program = resolve_custom_host_program(raw_program, path, cwd)?;
        // Rust's batch launcher quotes both the shim path and its arguments.
        return Ok((
            tokio::process::Command::new(&program),
            if raw_program.contains('%') {
                raw_program.to_owned()
            } else {
                program.to_string_lossy().into_owned()
            },
        ));
    }
    let pinned_opencode = profile.id == crate::agent_registry::OPENCODE_AGENT_ID
        && raw_program.eq_ignore_ascii_case("opencode");
    let resolved_program = if pinned_opencode {
        crate::agent_check::find_opencode_in_path(path, cwd, |candidate| Ok(candidate.is_file()))?
            .context("OpenCode executable is unavailable on the effective PATH")?
            .to_string_lossy()
            .into_owned()
    } else if profile.id == crate::agent_registry::ANTIGRAVITY_AGENT_ID
        && raw_program.eq_ignore_ascii_case("agy_acp_server.exe")
    {
        crate::agent_check::find_acp_exe(crate::agent_registry::ANTIGRAVITY_AGENT_ID)
            .context("Antigravity ACP is not ready after dependency preparation")?
    } else {
        crate::agent_registry::resolve_bare_agent_name(raw_program)
    };
    // Rust's Windows batch launcher quotes a pinned .cmd path and its argv.
    // Do not feed an already-tokenized full path to a command-line parser.
    let command = if !pinned_opencode && crate::coordinator::needs_cmd_wrapper(&resolved_program) {
        let mut command = tokio::process::Command::new("cmd");
        command.arg("/c").arg(&resolved_program);
        command
    } else {
        tokio::process::Command::new(&resolved_program)
    };
    Ok((command, resolved_program))
}

pub(crate) fn wta_cli_directory() -> Result<PathBuf> {
    let package_family = crate::runtime_paths::current_package_family_name();
    let local_app_data = std::env::var_os("LOCALAPPDATA");
    let current_exe =
        std::env::current_exe().context("failed to resolve the running wta executable")?;
    wta_cli_directory_for(
        package_family.as_deref(),
        local_app_data.as_deref(),
        &current_exe,
    )
}

fn wta_cli_directory_for(
    package_family: Option<&std::ffi::OsStr>,
    local_app_data: Option<&std::ffi::OsStr>,
    current_exe: &Path,
) -> Result<PathBuf> {
    if let Some(package_family) = package_family {
        let local_app_data = local_app_data
            .context("LOCALAPPDATA is required to resolve the packaged wta execution alias")?;
        return Ok(PathBuf::from(local_app_data)
            .join("Microsoft")
            .join("WindowsApps")
            .join(package_family));
    }

    current_exe
        .parent()
        .map(Path::to_path_buf)
        .context("running wta executable has no parent directory")
}

fn prepend_directory_to_path(
    directory: &Path,
    base_path: &std::ffi::OsStr,
) -> Result<std::ffi::OsString> {
    std::env::join_paths(
        std::iter::once(directory.to_path_buf()).chain(std::env::split_paths(base_path)),
    )
    .context("failed to prepend the wta CLI directory to the agent PATH")
}

fn resolve_spawn_profile(
    agent_cmd: &str,
    agent_id: Option<&str>,
) -> &'static crate::agent_registry::AgentProfile {
    let agent_id =
        agent_id.unwrap_or_else(|| crate::agent_registry::resolve_agent_id_from_cmd(agent_cmd));
    crate::agent_registry::lookup_profile_by_id(agent_id)
}

fn configure_child_environment(
    command: &mut tokio::process::Command,
    agent_cmd: &str,
    agent_id: Option<&str>,
    environment_policy: ChildEnvironmentPolicy,
    provider_selection: SharedProviderSelection<'_>,
) -> Result<Option<crate::agent_registry::ByokMode>> {
    let profile = resolve_spawn_profile(agent_cmd, agent_id);
    let configured_provider = match environment_policy {
        ChildEnvironmentPolicy::ApplySharedProvider => match provider_selection {
            SharedProviderSelection::Inherit => {
                crate::custom_model_provider::configure_child(command, profile.byok_mode)
            }
            SharedProviderSelection::Disabled => {
                crate::custom_model_provider::scrub_child_for_cloud_discovery(command);
                Ok(None)
            }
            SharedProviderSelection::Custom(config) => {
                crate::custom_model_provider::configure_child_with_config(
                    command,
                    profile.byok_mode,
                    config,
                )
            }
        },
        ChildEnvironmentPolicy::CleanCloudDiscovery => {
            crate::custom_model_provider::scrub_child_for_cloud_discovery(command);
            Ok(None)
        }
    }?;
    configure_adapter_executable_environment(command, profile, crate::agent_check::find_exe)?;
    Ok(configured_provider)
}

fn configure_adapter_executable_environment(
    command: &mut tokio::process::Command,
    profile: &crate::agent_registry::AgentProfile,
    find_executable: impl FnOnce(&str) -> Option<String>,
) -> Result<()> {
    let (variable, missing_message) = match profile.id {
        crate::agent_registry::CLAUDE_AGENT_ID => (
            "CLAUDE_CODE_EXECUTABLE",
            "Claude native binary not found. Reinstall Claude Code or set \
             CLAUDE_CODE_EXECUTABLE to the full path of claude.exe",
        ),
        crate::agent_registry::CODEX_AGENT_ID => (
            "CODEX_PATH",
            "Codex executable not found. Reinstall Codex or set CODEX_PATH to its full path",
        ),
        _ => return Ok(()),
    };
    let executable = find_executable(profile.id).ok_or_else(|| anyhow!(missing_message))?;
    command.env(variable, executable);
    Ok(())
}

fn should_omit_optional_dependencies(agent_cmd: &str, agent_id: Option<&str>) -> bool {
    matches!(
        resolve_spawn_profile(agent_cmd, agent_id).id,
        crate::agent_registry::CLAUDE_AGENT_ID | crate::agent_registry::CODEX_AGENT_ID
    )
}

/// Spawn an ACP agent in the selected per-tab execution source.
pub(crate) fn spawn_agent_process_for_source_with_provider(
    agent_cmd: &str,
    cwd: Option<&Path>,
    agent_id: Option<&str>,
    source: &crate::agent_source::AgentSource,
    environment_policy: ChildEnvironmentPolicy,
    provider_selection: SharedProviderSelection<'_>,
) -> Result<AgentSpawn> {
    match source {
        crate::agent_source::AgentSource::Host => spawn_agent_process_with_provider(
            agent_cmd,
            cwd,
            agent_id,
            environment_policy,
            provider_selection,
        ),
        crate::agent_source::AgentSource::Wsl { distro } => {
            spawn_wsl_agent_process(agent_cmd, distro, agent_id, environment_policy)
        }
    }
}

pub(crate) fn spawn_history_agent_process(
    agent_cmd: &str,
    agent_id: &str,
    source: &crate::agent_source::AgentSource,
    provider_selection: SharedProviderSelection<'_>,
) -> Result<AgentSpawn> {
    spawn_agent_process_for_source_with_provider(
        agent_cmd,
        None,
        Some(agent_id),
        source,
        ChildEnvironmentPolicy::ApplySharedProvider,
        provider_selection,
    )
}

fn spawn_wsl_agent_process(
    agent_cmd: &str,
    distro: &str,
    agent_id: Option<&str>,
    environment_policy: ChildEnvironmentPolicy,
) -> Result<AgentSpawn> {
    let parts = crate::coordinator::split_windows_commandline(agent_cmd);
    let raw_program = parts
        .first()
        .cloned()
        .ok_or_else(|| anyhow!("empty agent command"))?;
    let is_npx = ["npx", "npx.cmd", "npx.exe"]
        .iter()
        .any(|name| raw_program.eq_ignore_ascii_case(name));
    let adapter_package = is_npx
        .then(|| parts.iter().find(|arg| arg.starts_with('@')).cloned())
        .flatten();
    let mut script = wsl_agent_launch_script(&parts, environment_policy);
    if resolve_spawn_profile(agent_cmd, agent_id).id == crate::agent_registry::ANTIGRAVITY_AGENT_ID
        && raw_program == "agy_acp_server.par"
    {
        script = antigravity_wsl_launch_script(&parts, environment_policy);
    }
    let marker = format!("wta-acp-{}", uuid::Uuid::new_v4());
    script = super::process::wsl_process_script(&script, &marker);

    let mut command = wsl_agent_command(distro, &script);
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // Shared-provider configuration is Host-only. Remove any Windows-side
    // provider variables (including preexisting WSLENV forwarding) while
    // leaving the distro's own environment untouched for normal launches.
    // Clean probes additionally unset provider keys inside the Linux shell via
    // `wsl_agent_launch_script`.
    crate::custom_model_provider::scrub_child_for_cloud_discovery(&mut command);
    scrub_provider_environment_from_wslenv(&mut command);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);

    let child =
        super::process::AgentProcess::spawn(&mut command, Some((distro.to_string(), marker)))
            .with_context(|| {
                format!("failed to spawn agent '{agent_cmd}' in WSL distro '{distro}'")
            })?;

    Ok(AgentSpawn {
        child,
        raw_program,
        resolved_program: format!("wsl.exe -d {distro}"),
        adapter_package,
    })
}

fn wsl_agent_command(distro: &str, script: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("wsl.exe");
    command
        .arg("-d")
        .arg(distro)
        .arg("--exec")
        .arg("bash")
        .arg("--noprofile")
        .arg("--norc")
        .arg("-c")
        .arg(script);
    command
}

fn scrub_provider_environment_from_wslenv(command: &mut tokio::process::Command) {
    let wslenv = remove_wslenv_names(
        &std::env::var("WSLENV").unwrap_or_default(),
        crate::custom_model_provider::cloud_discovery_environment_keys(),
    );
    command.env("WSLENV", wslenv);
}

fn remove_wslenv_names(current: &str, names: &[&str]) -> String {
    wslenv_entries(current)
        .into_iter()
        .filter(|entry| {
            !names
                .iter()
                .any(|name| wslenv_name(entry).eq_ignore_ascii_case(name))
        })
        .collect::<Vec<_>>()
        .join(":")
}

fn wslenv_entries(current: &str) -> Vec<String> {
    current
        .split(':')
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect()
}

fn wslenv_name(entry: &str) -> &str {
    entry.split('/').next().unwrap_or(entry)
}

fn wsl_agent_launch_script(parts: &[String], environment_policy: ChildEnvironmentPolicy) -> String {
    let invocation = parts
        .iter()
        .map(|part| crate::coordinator::sh_quote(part))
        .collect::<Vec<_>>()
        .join(" ");
    wsl_login_script(&format!("exec {invocation}"), environment_policy)
}

fn antigravity_wsl_launch_script(
    parts: &[String],
    environment_policy: ChildEnvironmentPolicy,
) -> String {
    let args = parts[1..]
        .iter()
        .map(|part| crate::coordinator::sh_quote(part))
        .collect::<Vec<_>>()
        .join(" ");
    let invocation = format!(
        "{}; if [ -z \"$resolved\" ]; then \
         printf '%s\\n' 'Antigravity ACP installation is incomplete.' >&2; exit 127; fi; \
         exec \"$resolved\" {args}",
        crate::antigravity_acp::wsl_server_resolution_script()
    );
    wsl_login_script(&invocation, environment_policy)
}

fn wsl_login_script(invocation: &str, environment_policy: ChildEnvironmentPolicy) -> String {
    let mut unset_names = vec!["CLAUDECODE"];
    if environment_policy == ChildEnvironmentPolicy::CleanCloudDiscovery {
        unset_names
            .extend_from_slice(crate::custom_model_provider::cloud_discovery_environment_keys());
    }
    let inner = format!(
        "exec 1>&3 3>&-; unset {}; {invocation}",
        unset_names.join(" ")
    );
    format!(
        "bash -lc {} 3>&1 >/dev/null",
        crate::coordinator::sh_quote(&inner)
    )
}

/// Convert a BCP-47 locale tag (e.g. `zh-CN`, `gd-gb`) to the POSIX
/// `LANG`/`LC_ALL` form (e.g. `zh_CN.UTF-8`, `gd_GB.UTF-8`).
///
/// POSIX runtimes expect language lowercase + region uppercase (e.g.
/// `gd_GB.UTF-8`, not `gd_gb.UTF-8`). Our locale folder names are
/// canonical BCP-47 except for a few inconsistencies like `gd-gb` —
/// canonicalize defensively rather than depending on every locale file
/// being named correctly.
///
/// Rules:
/// - Split on `-`. First segment is always the language, lowercased.
/// - Two-letter segments after the first are treated as ISO 3166-1
///   region codes and converted to uppercase.
/// - Four-letter segments are treated as ISO 15924 script codes and
///   title-cased (e.g. `Latn`, `Cyrl`).
/// - Anything else (numeric region, variant) is left as-is.
/// - Joined with `_` per POSIX convention; UTF-8 codeset appended.
fn canonicalize_posix_locale(tag: &str) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(3);
    for (i, seg) in tag.split('-').enumerate() {
        if i == 0 {
            parts.push(seg.to_lowercase());
        } else if seg.len() == 2 && seg.chars().all(|c| c.is_ascii_alphabetic()) {
            parts.push(seg.to_uppercase());
        } else if seg.len() == 4 && seg.chars().all(|c| c.is_ascii_alphabetic()) {
            let mut chars = seg.chars();
            let first = chars.next().unwrap().to_ascii_uppercase();
            let rest: String = chars.map(|c| c.to_ascii_lowercase()).collect();
            parts.push(format!("{}{}", first, rest));
        } else {
            parts.push(seg.to_string());
        }
    }
    format!("{}.UTF-8", parts.join("_"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_host_argv_fixture() {
        let mut args = std::env::args().skip_while(|arg| arg != "--");
        if args.next().is_some() {
            assert_eq!(
                args.collect::<Vec<_>>(),
                ["", r#"say "hello world""#, r"C:\two words\", "%SystemRoot%"]
            );
            println!("CUSTOM_ARGV_OK");
        }
    }

    #[test]
    fn custom_host_preserves_leading_nonbreaking_space_in_executable() {
        assert_eq!(
            split_custom_host_command(" \t\u{a0}agent.exe --acp").unwrap(),
            ["\u{a0}agent.exe", "--acp"]
        );
    }

    #[tokio::test]
    async fn custom_host_preserves_windows_argv_in_child() {
        use tokio::io::AsyncReadExt;
        let command = format!(
            r#"  "{}" --exact protocol::acp::spawn::tests::custom_host_argv_fixture --nocapture -- "" "say \"hello world\"" "C:\two words\\" %SystemRoot%"#,
            std::env::current_exe().unwrap().display()
        );
        let mut spawned = spawn_history_agent_process(
            &command,
            "custom:argv",
            &crate::agent_source::AgentSource::Host,
            SharedProviderSelection::Disabled,
        )
        .unwrap();
        let mut stdout = spawned.child.take_stdout().await.unwrap();
        let mut output = String::new();
        tokio::time::timeout(Duration::from_secs(10), async {
            stdout.read_to_string(&mut output).await.unwrap();
            assert!(spawned.child.wait().await.unwrap().success(), "{output}");
        })
        .await
        .unwrap();
        assert!(output.contains("CUSTOM_ARGV_OK"), "{output}");
    }

    #[test]
    fn custom_program_path_expands_before_resolving_against_cwd() {
        let root = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let resolved = resolve_custom_host_program(
            r"%SystemRoot%\fixture.cmd",
            std::ffi::OsStr::new(""),
            &std::env::current_dir().unwrap(),
        )
        .unwrap();
        assert_eq!(resolved, root.join("fixture.cmd"));
        for program in [
            r"%SystemRoot%\System32\cmd",
            r"%SystemRoot%\System32\cmd.exe",
        ] {
            let resolved = resolve_custom_host_program(
                program,
                std::ffi::OsStr::new(""),
                &std::env::current_dir().unwrap(),
            )
            .unwrap();
            assert_eq!(resolved, root.join(r"System32\cmd.exe"));
        }
    }

    #[test]
    fn custom_missing_batch_script_reports_path_guidance_in_startup_details() {
        for script in ["missing.cmd", "missing.bat"] {
            let error = resolve_custom_host_program(
                script,
                std::ffi::OsStr::new(""),
                &std::env::current_dir().unwrap(),
            )
            .unwrap_err();
            let failure =
                crate::agent_lifecycle::StartupFailure::from_error(&error, 1, None, false);
            let details = failure.details.unwrap();
            assert!(details.contains("absolute path") && details.contains("PATH"));
        }
    }

    #[test]
    fn custom_batch_order_respects_pathext_after_registry_lookup() {
        let order = ".COM;.EXE;.BAT;.CMD";
        assert_eq!(
            custom_program_extensions(true, order),
            ["exe", "com", "bat", "cmd"]
        );
        assert_eq!(
            custom_program_extensions(false, order),
            ["exe", "cmd", "com", "bat"]
        );
        assert_eq!(
            custom_program_extensions(true, ".cmd;.bat"),
            ["exe", "cmd", "bat"]
        );
    }

    #[test]
    fn custom_host_resolves_bare_com_program_on_path() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let _cleanup = Fixture(dir.clone());
        let program = dir.join("agent.com");
        std::fs::write(&program, []).unwrap();
        let path = std::env::join_paths([&dir]).unwrap();
        assert_eq!(
            resolve_custom_host_program("agent", &path, &std::env::current_dir().unwrap()).unwrap(),
            program
        );
        let shim = dir.join("agent.cmd");
        std::fs::write(&shim, []).unwrap();
        assert_eq!(
            resolve_custom_host_program("agent", &path, &std::env::current_dir().unwrap()).unwrap(),
            shim
        );
    }

    #[tokio::test]
    async fn custom_host_pins_batch_shims_and_preserves_spaced_arguments() {
        let root = std::env::current_dir().unwrap();
        let dir = root.join(format!("custom shim {}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let _cleanup = Fixture(dir.clone());
        let path = std::env::join_paths([&dir]).unwrap();
        for ext in ["cmd", "bat"] {
            let name = format!("agent.{ext}");
            let shim = dir.join(&name);
            std::fs::write(&shim, "@echo off\r\necho [%~1][%~2]\r\n").unwrap();
            let relative = shim.strip_prefix(&root).unwrap();
            for program in [
                shim.to_str().unwrap(),
                relative.to_str().unwrap(),
                &name,
                "agent",
            ] {
                let (mut command, resolved) = host_agent_command(
                    program,
                    resolve_spawn_profile(program, Some("custom:shim")),
                    &path,
                    &root,
                )
                .unwrap();
                let output = command.args(["two words", "tail"]).output().await.unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert_eq!(
                    String::from_utf8_lossy(&output.stdout).trim(),
                    "[two words][tail]"
                );
                assert_eq!(Path::new(&resolved), shim);
            }
            std::fs::remove_file(shim).unwrap();
        }
    }

    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn opencode_host_command_fixture() {
        if std::env::var_os("WTA_OPENCODE_SPAWN_FIXTURE_EXE").is_none() {
            return;
        }
        println!(
            "OPENCODE_SPAWN_FIXTURE:{}",
            serde_json::json!({
                "argv": std::env::args()
                    .skip_while(|arg| arg != "--")
                    .skip(1)
                    .collect::<Vec<_>>(),
                "cwd": std::env::current_dir().unwrap(),
            })
        );
    }

    #[tokio::test]
    async fn opencode_host_command_runs_the_pinned_shim_with_atomic_arguments() {
        let fixture = Fixture(std::env::temp_dir().join(format!(
            "wta-opencode-spawn-\u{65e5}\u{672c}\u{8a9e}-{}",
            uuid::Uuid::new_v4()
        )));
        let early = fixture.0.join("early & npm");
        let late = fixture.0.join("old exe");
        let child_cwd = fixture.0.join("pane & work");
        for directory in [&early, &late, &child_cwd] {
            std::fs::create_dir_all(directory).unwrap();
        }
        let shim = early.join("opencode.cmd");
        std::fs::write(
            &shim,
            "@echo off\r\n\"%WTA_OPENCODE_SPAWN_FIXTURE_EXE%\" --exact protocol::acp::spawn::tests::opencode_host_command_fixture --nocapture -- \"%~f0\" %*\r\n",
        )
        .unwrap();
        std::fs::write(late.join("opencode.exe"), "not the selected executable").unwrap();
        let path = std::env::join_paths([&early, &late]).unwrap();
        let (mut command, resolved) = host_agent_command(
            "OpEnCoDe",
            resolve_spawn_profile("OpEnCoDe acp", Some("opencode")),
            &path,
            &fixture.0,
        )
        .unwrap();
        assert_eq!(Path::new(&resolved), shim);
        let output = tokio::time::timeout(
            Duration::from_secs(10),
            command
                .args(["acp", "literal & value", "\u{4e2d}\u{6587}"])
                .env(
                    "WTA_OPENCODE_SPAWN_FIXTURE_EXE",
                    std::env::current_exe().unwrap(),
                )
                .current_dir(&child_cwd)
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let payload = stdout
            .lines()
            .find_map(|line| line.strip_prefix("OPENCODE_SPAWN_FIXTURE:"))
            .unwrap_or_else(|| panic!("missing fixture output: {stdout}"));
        let value: serde_json::Value = serde_json::from_str(payload).unwrap();
        assert_eq!(
            value["argv"],
            serde_json::json!([shim, "acp", "literal & value", "\u{4e2d}\u{6587}"])
        );
        assert_eq!(value["cwd"], serde_json::json!(child_cwd));
        std::fs::write(early.join("opencode.exe"), "same-directory native exe").unwrap();
        let (command, resolved) = host_agent_command(
            "opencode",
            resolve_spawn_profile("opencode acp", Some("opencode")),
            &path,
            &fixture.0,
        )
        .unwrap();
        assert_eq!(Path::new(&resolved), early.join("opencode.exe"));
        assert_eq!(
            command.as_std().get_program(),
            std::ffi::OsStr::new(&resolved)
        );
    }

    #[test]
    fn opencode_host_command_has_no_bare_fallback_or_custom_command_override() {
        let profile = resolve_spawn_profile("opencode acp", Some("opencode"));
        let cwd = Path::new(r"C:\Terminal");
        assert!(host_agent_command("opencode", profile, std::ffi::OsStr::new(";;"), cwd).is_err());
        for (program, agent_id) in [
            ("opencode", "custom:opencode"),
            ("opencode.exe", "opencode"),
            (r"C:\Explicit\opencode.cmd", "opencode"),
        ] {
            let (_, resolved) = host_agent_command(
                program,
                resolve_spawn_profile(program, Some(agent_id)),
                std::ffi::OsStr::new(""),
                cwd,
            )
            .unwrap();
            assert_eq!(resolved, program);
        }
    }

    #[tokio::test]
    async fn failed_acp_startup_reclaims_the_owned_descendant_before_returning() {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
            JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE,
        };

        let command = r#"pwsh.exe -NoLogo -NoProfile -NonInteractive -Command $null=[Console]::ReadLine();$child=Start-Process pwsh.exe -ArgumentList '-NoProfile','-NonInteractive','-Command','Start-Sleep -Seconds 120' -WindowStyle Hidden -PassThru;[Console]::Error.WriteLine($child.Id);Start-Sleep -Seconds 120"#;
        let mut spawned = spawn_agent_process_with_provider(
            command,
            None,
            Some("custom:startup-cleanup-regression"),
            ChildEnvironmentPolicy::CleanCloudDiscovery,
            SharedProviderSelection::Inherit,
        )
        .expect("spawn the real ACP launcher fixture");

        // The fixture waits for stdin before spawning, so this independent
        // test job contains every descendant even when the RED assertion fails.
        let safety_job = unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            assert!(!handle.is_null());
            let job = OwnedHandle::from_raw_handle(handle);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            assert_ne!(
                SetInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    std::ptr::addr_of!(limits).cast(),
                    std::mem::size_of_val(&limits) as u32,
                ),
                0
            );
            assert_ne!(
                AssignProcessToJobObject(job.as_raw_handle(), spawned.child.raw_handle().unwrap()),
                0
            );
            job
        };
        spawned
            .child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"start\n")
            .await
            .unwrap();
        let mut stderr = tokio::io::BufReader::new(spawned.child.stderr.take().unwrap());
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(30), stderr.read_line(&mut line))
            .await
            .expect("fixture must report its descendant")
            .unwrap();
        let descendant_pid = line
            .trim()
            .parse::<u32>()
            .expect("fixture reports a native descendant PID");
        // A live handle and job-membership proof prevent PID reuse or another
        // process from being mistaken for the fixture's descendant.
        let descendant = unsafe {
            let handle = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                descendant_pid,
            );
            assert!(!handle.is_null());
            let process = OwnedHandle::from_raw_handle(handle);
            let mut in_job = 0;
            assert_ne!(
                IsProcessInJob(
                    process.as_raw_handle(),
                    safety_job.as_raw_handle(),
                    &mut in_job
                ),
                0
            );
            assert_ne!(in_job, 0);
            assert_eq!(
                WaitForSingleObject(process.as_raw_handle(), 0),
                WAIT_TIMEOUT
            );
            process
        };

        AgentStderrLog::new("startup-cleanup-regression")
            .finish_failed_startup(&mut spawned.child, None)
            .await
            .expect("failed startup must confirm descendant cleanup");
        let gone_when_cleanup_returned =
            unsafe { WaitForSingleObject(descendant.as_raw_handle(), 0) == WAIT_OBJECT_0 };

        unsafe {
            assert_ne!(TerminateJobObject(safety_job.as_raw_handle(), 1), 0);
            assert_eq!(
                WaitForSingleObject(descendant.as_raw_handle(), 5_000),
                WAIT_OBJECT_0,
                "the test safety job must reclaim its fixture even on RED"
            );
        }
        tokio::time::timeout(Duration::from_secs(5), spawned.child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(
            gone_when_cleanup_returned,
            "failed ACP startup returned while its owned descendant was still running"
        );
    }

    #[test]
    fn explicit_agent_id_overrides_command_inference() {
        assert_eq!(
            resolve_spawn_profile("copilot --acp --stdio", None).byok_mode,
            crate::agent_registry::ByokMode::CopilotProviderEnvironment
        );
        assert_eq!(
            resolve_spawn_profile("copilot --acp --stdio", Some("custom:test-agent")).byok_mode,
            crate::agent_registry::ByokMode::Unsupported
        );
    }

    #[test]
    fn normal_wsl_launch_preserves_only_the_distros_provider_environment() {
        let script = wsl_agent_launch_script(
            &["copilot".to_string(), "--acp".to_string()],
            ChildEnvironmentPolicy::ApplySharedProvider,
        );

        assert!(script.contains("unset CLAUDECODE"));
        for key in crate::custom_model_provider::cloud_discovery_environment_keys() {
            assert!(
                !script.contains(key),
                "normal WSL launch must preserve the distro's own {key}: {script}"
            );
        }
    }

    #[test]
    fn wsl_acp_command_executes_bash_directly_without_default_shell_expansion() {
        let script = antigravity_wsl_launch_script(
            &["agy_acp_server.par".into(), "--uid=".into()],
            ChildEnvironmentPolicy::ApplySharedProvider,
        );
        for history_only in [false, true] {
            let script = if history_only {
                super::super::process::wsl_process_script(&script, "wta-history-test")
            } else {
                script.clone()
            };
            let command = wsl_agent_command("Debian", &script);
            assert_eq!(command.as_std().get_program(), "wsl.exe");
            assert_eq!(
                command
                    .as_std()
                    .get_args()
                    .map(|arg| arg.to_str().unwrap())
                    .collect::<Vec<_>>(),
                [
                    "-d",
                    "Debian",
                    "--exec",
                    "bash",
                    "--noprofile",
                    "--norc",
                    "-c",
                    &script,
                ],
                "an extra default shell must not expand ACP cache variables or quotes"
            );
        }
    }

    #[test]
    fn antigravity_wsl_managed_launch_preserves_uid_and_cloud_environment_policy() {
        let parts = vec!["agy_acp_server.par".into(), "--uid=".into()];
        for policy in [
            ChildEnvironmentPolicy::ApplySharedProvider,
            ChildEnvironmentPolicy::CleanCloudDiscovery,
        ] {
            let script = antigravity_wsl_launch_script(&parts, policy);
            assert!(script.contains("--uid="));
            assert!(script.contains("localharness_external"));
            assert!(script.contains("readlink -f"));
            assert!(script.contains(".intelligent-terminal-acp.json"));
            assert!(script.contains("unset CLAUDECODE"));
            for key in crate::custom_model_provider::cloud_discovery_environment_keys() {
                assert_eq!(
                    script.contains(key),
                    policy == ChildEnvironmentPolicy::CleanCloudDiscovery,
                    "wrong WSL provider environment policy for {key}"
                );
            }
        }
    }

    #[test]
    fn clean_cloud_policy_scrubs_builtin_provider_environment() {
        let mut command = tokio::process::Command::new("cloud-probe");
        for key in crate::custom_model_provider::cloud_discovery_environment_keys() {
            command.env(key, "must-not-leak");
        }

        let applied = configure_child_environment(
            &mut command,
            "copilot --acp --stdio",
            Some("copilot"),
            ChildEnvironmentPolicy::CleanCloudDiscovery,
            SharedProviderSelection::Inherit,
        )
        .expect("clean cloud policy should not require shared configuration");

        assert_eq!(applied, None);
        let configured_env: std::collections::HashMap<_, _> = command.as_std().get_envs().collect();
        for key in crate::custom_model_provider::cloud_discovery_environment_keys() {
            assert_eq!(
                configured_env.get(std::ffi::OsStr::new(key)),
                Some(&None),
                "cloud policy must scrub {key}"
            );
        }
    }

    #[test]
    fn native_provider_selection_scrubs_inherited_byok_environment() {
        let mut command = tokio::process::Command::new("copilot");
        for key in crate::custom_model_provider::cloud_discovery_environment_keys() {
            command.env(key, "stale-provider-value");
        }

        let applied = configure_child_environment(
            &mut command,
            "copilot --acp --stdio",
            Some("copilot"),
            ChildEnvironmentPolicy::ApplySharedProvider,
            SharedProviderSelection::Disabled,
        )
        .expect("native provider selection should not require BYOK configuration");

        assert_eq!(applied, None);
        let configured_env: std::collections::HashMap<_, _> = command.as_std().get_envs().collect();
        for key in crate::custom_model_provider::cloud_discovery_environment_keys() {
            assert_eq!(
                configured_env.get(std::ffi::OsStr::new(key)),
                Some(&None),
                "native provider selection must scrub stale {key}"
            );
        }
    }

    #[test]
    fn custom_spawn_failure_keeps_identity_and_os_error_but_not_arguments() {
        let error = spawn_host_agent_process(
            r#""C:\Missing ACP Fixture\missing.exe" --option "private argument""#,
            None,
            Some("custom:missing"),
            ChildEnvironmentPolicy::ApplySharedProvider,
            SharedProviderSelection::Disabled,
        )
        .err()
        .expect("missing executable must fail");
        let diagnostic = format!("{error:#}");
        assert!(diagnostic.contains("custom:missing"));
        assert!(!diagnostic.contains("private argument"));
        assert!(error.downcast_ref::<std::io::Error>().is_some());
    }

    #[test]
    fn adapter_spawns_use_the_same_executables_as_preflight() {
        for (agent_id, variable, executable) in [
            ("claude", "CLAUDE_CODE_EXECUTABLE", r"C:\Claude\claude.exe"),
            ("codex", "CODEX_PATH", r"C:\Codex\codex.exe"),
        ] {
            let mut command = tokio::process::Command::new("npx");
            let profile = crate::agent_registry::lookup_profile_by_id(agent_id);
            configure_adapter_executable_environment(&mut command, profile, |requested_id| {
                assert_eq!(requested_id, agent_id);
                Some(executable.to_string())
            })
            .unwrap();
            let configured_env: std::collections::HashMap<_, _> =
                command.as_std().get_envs().collect();
            assert_eq!(
                configured_env.get(std::ffi::OsStr::new(variable)),
                Some(&Some(std::ffi::OsStr::new(executable)))
            );
        }
    }

    #[test]
    fn adapter_spawns_fail_before_launch_when_preflight_executable_is_missing() {
        for agent_id in ["claude", "codex"] {
            let mut command = tokio::process::Command::new("npx");
            let profile = crate::agent_registry::lookup_profile_by_id(agent_id);
            let error = configure_adapter_executable_environment(&mut command, profile, |_| None)
                .unwrap_err();
            assert!(error.to_string().contains("not found"));
        }
    }

    #[test]
    fn only_builtin_host_adapters_omit_optional_npm_dependencies() {
        assert!(should_omit_optional_dependencies(
            "npx -y @agentclientprotocol/claude-agent-acp@0.65.0",
            Some("claude")
        ));
        assert!(should_omit_optional_dependencies(
            "npx -y @agentclientprotocol/codex-acp@1.1.13",
            Some("codex")
        ));
        assert!(!should_omit_optional_dependencies(
            "npx -y @example/custom-agent",
            Some("custom:test")
        ));
        assert!(!should_omit_optional_dependencies(
            "copilot --acp --stdio",
            Some("copilot")
        ));
    }

    #[test]
    fn packaged_wta_cli_uses_package_specific_execution_alias() {
        let directory = wta_cli_directory_for(
            Some(std::ffi::OsStr::new("IntelligentTerminal_test")),
            Some(std::ffi::OsStr::new(r"C:\Users\test\AppData\Local")),
            Path::new(r"C:\Program Files\WindowsApps\package\wta.exe"),
        )
        .unwrap();

        assert_eq!(
            directory,
            PathBuf::from(
                r"C:\Users\test\AppData\Local\Microsoft\WindowsApps\IntelligentTerminal_test"
            )
        );
    }

    #[test]
    fn unpackaged_wta_cli_uses_running_executable_directory() {
        let current_exe = Path::new(r"C:\src\wta\target\debug\wta.exe");
        let directory = wta_cli_directory_for(None, None, current_exe).unwrap();

        assert_eq!(directory, PathBuf::from(r"C:\src\wta\target\debug"));
    }

    #[test]
    fn wta_cli_directory_is_first_on_agent_path() {
        let directory = Path::new(r"C:\package-alias");
        let path = prepend_directory_to_path(
            directory,
            std::ffi::OsStr::new(r"C:\Windows\System32;C:\Tools"),
        )
        .unwrap();
        let entries = std::env::split_paths(&path).collect::<Vec<_>>();

        assert_eq!(entries[0], directory);
        assert_eq!(entries[1], Path::new(r"C:\Windows\System32"));
        assert_eq!(entries[2], Path::new(r"C:\Tools"));
    }

    #[test]
    fn wsl_launch_script_quotes_every_agent_argument() {
        let parts = vec![
            "copilot".to_string(),
            "--model".to_string(),
            "model; touch /tmp/nope".to_string(),
        ];
        assert_eq!(
            wsl_agent_launch_script(&parts, ChildEnvironmentPolicy::ApplySharedProvider),
            "bash -lc 'exec 1>&3 3>&-; unset CLAUDECODE; exec '\\''copilot'\\'' \
             '\\''--model'\\'' '\\''model; touch /tmp/nope'\\''' 3>&1 >/dev/null"
        );
    }

    #[test]
    fn wsl_forwarding_names_match_each_shared_provider_mode() {
        use crate::agent_registry::ByokMode;

        let cases = [
            (
                ByokMode::CopilotProviderEnvironment,
                vec![
                    "COPILOT_PROVIDER_BASE_URL",
                    "COPILOT_PROVIDER_API_KEY",
                    "COPILOT_PROVIDER_TYPE",
                    "COPILOT_MODEL",
                    "COPILOT_OFFLINE",
                ],
            ),
            (
                ByokMode::OpenCodeConfigContent,
                vec![
                    "OPENCODE_CONFIG_CONTENT",
                    "INTELLIGENT_TERMINAL_MODEL_API_KEY",
                ],
            ),
            (ByokMode::Unsupported, Vec::new()),
        ];

        for (mode, expected) in cases {
            assert_eq!(
                crate::custom_model_provider::shared_provider_environment_keys(mode),
                expected
            );
        }
    }

    #[test]
    fn wslenv_host_isolation_removes_shared_provider_forwarding() {
        let current = "PATH/p:copilot_provider_base_url:\
                       INTELLIGENT_TERMINAL_MODEL_API_KEY:KEEP/u";
        let isolated = remove_wslenv_names(
            current,
            crate::custom_model_provider::cloud_discovery_environment_keys(),
        );

        assert_eq!(isolated, "PATH/p:KEEP/u");
    }

    #[test]
    fn wslenv_clean_cloud_discovery_removes_all_provider_forwarding() {
        let current = "PATH/p:WTA_CUSTOM_MODEL_BASE_URL:\
                       COPILOT_PROVIDER_API_KEY:OPENCODE_CONFIG_CONTENT:KEEP/u";
        let cleaned = remove_wslenv_names(
            current,
            crate::custom_model_provider::cloud_discovery_environment_keys(),
        );

        assert_eq!(cleaned, "PATH/p:KEEP/u");
    }

    #[test]
    fn clean_cloud_wsl_script_unsets_provider_configuration() {
        let script = wsl_agent_launch_script(
            &["copilot".to_string(), "--acp".to_string()],
            ChildEnvironmentPolicy::CleanCloudDiscovery,
        );

        for key in crate::custom_model_provider::cloud_discovery_environment_keys() {
            assert!(
                script.contains(key),
                "clean WSL probe must unset {key}: {script}"
            );
        }
        assert!(script.contains("unset CLAUDECODE"));
    }

    #[test]
    fn auth_bridge_stderr_progress_is_transient_and_guard_owned() {
        const URL: &str = "https://accounts.google.com/o/oauth2/v2/auth?redirect_uri=http%3A%2F%2Flocalhost%3A8181%2Fcallback&code=fixture";
        for phase in [
            StderrPhase::Startup,
            StderrPhase::Running,
            StderrPhase::Failed,
        ] {
            let log = AgentStderrLog::new("test-agent");
            log.inner.lock().unwrap().phase = phase;
            let (guard, mut receiver) = log.subscribe_auth_browser();
            log.log_line(&format!("Open {URL}"));
            assert_eq!(receiver.try_recv().unwrap(), URL);
            assert!(log
                .inner
                .lock()
                .unwrap()
                .startup_lines
                .iter()
                .all(|line| !line.contains(URL)));
            drop(guard);
            assert!(log.inner.lock().unwrap().auth_browser.is_none());
            log.log_line(&format!("Open {URL}"));
            assert!(receiver.try_recv().is_err());
        }
    }

    #[test]
    fn auth_bridge_old_guard_cannot_clear_new_subscriber_and_closed_receiver_retires() {
        let log = AgentStderrLog::new("test-agent");
        let (old_guard, _) = log.subscribe_auth_browser();
        let (new_guard, receiver) = log.subscribe_auth_browser();
        drop(old_guard);
        assert!(log.inner.lock().unwrap().auth_browser.is_some());
        drop(receiver);
        log.log_line("ordinary stderr");
        assert!(log.inner.lock().unwrap().auth_browser.is_none());
        drop(new_guard);
    }

    #[test]
    fn auth_bridge_stderr_never_retains_oauth_urls() {
        let log = AgentStderrLog::new("test-agent");
        log.log_line("Open https://accounts.google.com/o/oauth2/v2/auth?state=private-marker&redirect_uri=http%3A%2F%2Flocalhost%3A8181%2Fcallback");
        let captured = log.mark_failed().join("\n");
        assert!(!captured.contains("accounts.google.com"));
        assert!(!captured.contains("private-marker"));
        assert!(captured.contains("redacted"));
    }

    #[test]
    fn stderr_heartbeats_do_not_displace_startup_diagnostics() {
        let log = AgentStderrLog::new("heartbeat-fixture");
        log.log_line("native failure detail");
        for _ in 0..STARTUP_STDERR_MAX_LINES + 1 {
            log.log_line("");
            log.log_line("\r");
        }
        assert_eq!(log.mark_failed(), vec!["native failure detail"]);
    }

    #[tokio::test]
    async fn stderr_reader_keeps_draining_after_non_utf8_bytes() {
        let mut command = tokio::process::Command::new("pwsh.exe");
        command
            .args([
                "-NoProfile",
                "-Command",
                "$e=[Console]::OpenStandardError();$e.Write([byte[]](255,10,111,107,10),0,5);$e.Flush()",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = super::super::process::AgentProcess::spawn(&mut command, None).unwrap();
        let log = AgentStderrLog::new("lossy-stderr-fixture");
        let drain = log.drain(child.stderr.take().unwrap());
        tokio::time::timeout(Duration::from_secs(20), drain)
            .await
            .unwrap()
            .unwrap();
        child.terminate().await.unwrap();
        assert_eq!(
            log.mark_failed(),
            vec![char::REPLACEMENT_CHARACTER.to_string(), "ok".to_string()]
        );
    }

    #[test]
    fn stderr_log_promotes_only_failed_startup_lines() {
        let log = AgentStderrLog::new("test-agent");
        let clone = log.clone();

        for index in 0..STARTUP_STDERR_MAX_LINES + 1 {
            log.log_line(&format!("startup line {index}"));
        }
        {
            let inner = log
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            assert_eq!(inner.phase, StderrPhase::Startup);
            assert_eq!(inner.startup_lines.len(), STARTUP_STDERR_MAX_LINES);
            assert_eq!(inner.startup_lines.front().unwrap(), "startup line 1");
        }

        clone.mark_failed();
        log.log_line("late failure detail");
        let inner = log
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(inner.phase, StderrPhase::Failed);
        assert!(inner.startup_lines.is_empty());
    }

    /// `mark_failed` must hand the captured lines back, not just log them —
    /// they are what turns a pane's "oneshot canceled" into an actionable
    /// message. The second call returns empty so a caller can't double-report.
    #[test]
    fn mark_failed_returns_the_captured_lines_once() {
        let log = AgentStderrLog::new("test-agent");
        log.log_line("cannot preserve mount namespace");
        log.log_line("unexpected eof from helper process");

        let promoted = log.mark_failed();
        assert_eq!(
            promoted,
            vec![
                "cannot preserve mount namespace".to_string(),
                "unexpected eof from helper process".to_string(),
            ]
        );
        assert!(log.mark_failed().is_empty(), "second call must be empty");
    }

    /// An agent that initialized successfully has nothing to promote, so a
    /// later failure path can't resurrect stale startup noise.
    #[test]
    fn mark_failed_returns_nothing_after_initialize() {
        let log = AgentStderrLog::new("test-agent");
        log.log_line("startup detail");
        log.mark_initialized();
        assert!(log.mark_failed().is_empty());
    }

    #[test]
    fn stderr_log_discards_buffer_after_initialize() {
        let log = AgentStderrLog::new("test-agent");
        log.log_line("startup detail");
        log.mark_initialized();

        let inner = log
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(inner.phase, StderrPhase::Running);
        assert!(inner.startup_lines.is_empty());
    }

    #[test]
    fn stderr_line_at_limit_is_unchanged() {
        let line = "a".repeat(STARTUP_STDERR_MAX_CHARS_PER_LINE);

        assert_eq!(truncate_stderr_line(&line), line);
    }

    #[test]
    fn stderr_line_over_limit_includes_ellipsis_within_limit() {
        let line = "a".repeat(STARTUP_STDERR_MAX_CHARS_PER_LINE + 1);
        let truncated = truncate_stderr_line(&line);

        assert_eq!(truncated.chars().count(), STARTUP_STDERR_MAX_CHARS_PER_LINE);
        assert!(truncated.ends_with("..."));
        assert_eq!(
            truncated,
            format!("{}...", "a".repeat(STARTUP_STDERR_MAX_CHARS_PER_LINE - 3))
        );
    }

    #[test]
    fn stderr_line_truncation_preserves_unicode_characters() {
        let line = "界".repeat(STARTUP_STDERR_MAX_CHARS_PER_LINE + 1);
        let truncated = truncate_stderr_line(&line);

        assert_eq!(truncated.chars().count(), STARTUP_STDERR_MAX_CHARS_PER_LINE);
        assert_eq!(
            truncated,
            format!("{}...", "界".repeat(STARTUP_STDERR_MAX_CHARS_PER_LINE - 3))
        );
    }

    #[test]
    fn canonicalizes_simple_lang_region() {
        assert_eq!(canonicalize_posix_locale("zh-CN"), "zh_CN.UTF-8");
        assert_eq!(canonicalize_posix_locale("en-US"), "en_US.UTF-8");
        // Lowercase region in source folder names gets normalized.
        assert_eq!(canonicalize_posix_locale("gd-gb"), "gd_GB.UTF-8");
        // Already-uppercase region preserved (idempotent).
        assert_eq!(canonicalize_posix_locale("de-DE"), "de_DE.UTF-8");
    }

    #[test]
    fn canonicalizes_script_code() {
        // 4-letter script code (ISO 15924) → title case, region preserved.
        assert_eq!(canonicalize_posix_locale("sr-Cyrl-RS"), "sr_Cyrl_RS.UTF-8");
        assert_eq!(canonicalize_posix_locale("zh-Hans-CN"), "zh_Hans_CN.UTF-8");
        assert_eq!(canonicalize_posix_locale("az-Latn-AZ"), "az_Latn_AZ.UTF-8");
    }

    #[test]
    fn canonicalizes_language_only() {
        assert_eq!(canonicalize_posix_locale("en"), "en.UTF-8");
    }
}
