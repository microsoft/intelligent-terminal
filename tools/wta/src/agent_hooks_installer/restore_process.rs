use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::{opencode, CliKind, CliRunOutcome, HookMutationMutex};

pub(super) const CALL_TIMEOUT: Duration = Duration::from_secs(8);
pub(super) const MAX_OUTPUT: u64 = 4 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(75);
const COMMIT_MUTEX: &str = "Local\\Microsoft.WindowsTerminal.SessionHooksSettingsCommit";

pub(crate) fn sessions_enabled(path: &Path) -> bool {
    read_sessions_enabled(path, false)
}

pub(super) fn reconciliation_sessions_enabled(path: &Path) -> bool {
    read_sessions_enabled(path, true)
}

fn read_sessions_enabled(path: &Path, default: bool) -> bool {
    let text = std::fs::File::open(path)
        .and_then(|file| {
            let mut text = String::new();
            file.take(MAX_OUTPUT + 1).read_to_string(&mut text)?;
            Ok(text)
        })
        .ok();
    text.is_some_and(|text| {
        text.len() as u64 <= MAX_OUTPUT && parse_sessions_enabled(&text, default)
    })
}

fn parse_sessions_enabled(text: &str, default: bool) -> bool {
    super::opencode_restore::strip_jsonc(text.trim_start_matches('\u{feff}'))
        .ok()
        .and_then(|text| serde_json::from_slice::<serde_json::Value>(&text).ok())
        .and_then(|value| {
            value
                .as_object()?
                .get("agentSessionManagementEnabled")
                .map_or(Some(default), serde_json::Value::as_bool)
        })
        == Some(true)
}

#[cfg(test)]
#[test]
fn reconciliation_honors_disabled_settings_and_defaults_only_valid_objects() {
    assert!(!parse_sessions_enabled(
        r#"{"agentSessionManagementEnabled":false}"#,
        true
    ));
    assert!(parse_sessions_enabled(
        r#"{"agentSessionManagementEnabled":true}"#,
        false
    ));
    assert!(parse_sessions_enabled("{ // absent means enabled\n}", true));
    assert!(!parse_sessions_enabled("{}", false));
    assert!(!parse_sessions_enabled("{", true));
    assert!(!parse_sessions_enabled("[]", true));
}

pub(super) fn commit_lock(active: &impl Fn() -> bool) -> Option<HookMutationMutex> {
    super::wait_for_hook_mutex(COMMIT_MUTEX, Duration::from_secs(1), active).ok()
}

pub(super) struct Provider<'a> {
    pub(super) kind: CliKind,
    pub(super) settings: &'a Path,
    pub(super) requested: &'a dyn Fn() -> bool,
    pub(super) deadline: Instant,
}

impl Provider<'_> {
    pub(super) fn active(&self) -> bool {
        Instant::now() < self.deadline
            && (self.requested)()
            && crate::cli::native_agent::hooks_allowed(self.kind.name())
    }

    pub(super) fn authorize(&self) -> Option<HookMutationMutex> {
        let lock = commit_lock(&|| self.active())?;
        (self.active() && sessions_enabled(self.settings)).then_some(lock)
    }

    pub(super) fn run(
        &self,
        args: &[&str],
        env: &[(&str, &str)],
        cwd: Option<&Path>,
    ) -> Option<CliRunOutcome> {
        let mut command = Command::new(which::which(self.kind.executable()).ok()?);
        command.args(args).envs(env.iter().copied());
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        let active = || self.active();
        let authorize = || self.authorize();
        let timeout = if self.kind == CliKind::Gemini {
            Duration::from_secs(14)
        } else {
            CALL_TIMEOUT
        };
        let read_only = matches!(args, ["plugin" | "extensions", "list", ..]);
        let result = capture_with_timeout(command, &active, &authorize, timeout, !read_only);
        if !result.as_ref().is_some_and(|result| result.success) {
            tracing::debug!(target: "agent_hooks", cli = self.kind.name(),
                action = args.get(1).copied().unwrap_or_default(),
                status = result.as_ref().and_then(|result| result.status_code),
                "native hook restore command did not complete successfully");
        }
        result.filter(|result| result.success)
    }
}

pub(super) struct ProcessTree {
    job: Option<opencode::ProbeJob>,
    pub(super) child: Child,
}

impl ProcessTree {
    pub(super) fn start<G>(command: Command, authorize: &impl Fn() -> Option<G>) -> Option<Self> {
        Self::start_guarded(command, authorize).map(|(_, tree)| tree)
    }

    fn start_guarded<G>(
        mut command: Command,
        authorize: &impl Fn() -> Option<G>,
    ) -> Option<(G, Self)> {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

        let job = opencode::ProbeJob::new().ok()?;
        let mut child = command
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .spawn()
            .ok()?;
        if job.assign(&child).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        let tree = Self {
            job: Some(job),
            child,
        };
        let guard = authorize()?;
        if opencode::resume_probe_child(tree.child.id()).is_err() {
            drop(tree);
            return None;
        }
        Some((guard, tree))
    }

    pub(super) fn stop_descendants(&mut self) {
        if let Some(job) = self.job.take() {
            if let Err(error) = job.terminate_and_wait() {
                tracing::warn!(target: "agent_hooks", %error, "could not confirm hook restore job exit");
            }
            drop(job);
            let _ = self.child.wait();
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        self.stop_descendants();
    }
}

fn read_bounded(
    pipe: impl Read + Send + 'static,
) -> Option<std::thread::JoinHandle<Option<String>>> {
    std::thread::Builder::new()
        .spawn(move || {
            let mut bytes = Vec::new();
            let mut pipe = pipe.take(MAX_OUTPUT + 1);
            pipe.read_to_end(&mut bytes).ok()?;
            if bytes.len() as u64 > MAX_OUTPUT {
                return None;
            }
            Some(String::from_utf8_lossy(&bytes).into_owned())
        })
        .ok()
}

#[cfg(test)]
pub(super) fn capture<G>(
    command: Command,
    active: &impl Fn() -> bool,
    authorize: &impl Fn() -> Option<G>,
) -> Option<CliRunOutcome> {
    capture_with_timeout(command, active, authorize, CALL_TIMEOUT, true)
}

pub(super) fn capture_with_timeout<G>(
    mut command: Command,
    active: &impl Fn() -> bool,
    authorize: &impl Fn() -> Option<G>,
    timeout: Duration,
    mutating: bool,
) -> Option<CliRunOutcome> {
    if !active() {
        return None;
    }
    let deadline = Instant::now() + timeout;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Drop the tree before the guard on every exit, including a failed pipe setup.
    let (guard, mut tree) = ProcessTree::start_guarded(command, authorize)?;
    if !mutating {
        drop(guard);
    }
    let stdout = read_bounded(tree.child.stdout.take()?)?;
    let stderr = read_bounded(tree.child.stderr.take()?)?;
    let status = loop {
        if !active() || Instant::now() >= deadline {
            break None;
        }
        if let Some(status) = tree.child.try_wait().ok()? {
            break Some(status);
        }
        std::thread::sleep(POLL);
    };
    tree.stop_descendants();
    let stdout = stdout.join().ok().flatten()?;
    let stderr = stderr.join().ok().flatten()?;
    let status = status?;
    Some(CliRunOutcome {
        success: status.success(),
        status_code: status.code(),
        stdout,
        stderr,
    })
}
