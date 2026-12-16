use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::{run_plugin_cli_capture, HookRestoreOutcome};

const ID: &str = "wt-agent-hooks@wt-local";
const LIST: &[&str] = &["plugin", "list", "--marketplace", "wt-local", "--json"];

pub(super) fn config_path(home: &Path) -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .filter(|path| !path.is_empty())
        .map_or_else(|| home.join(".codex"), PathBuf::from)
        .join("config.toml")
}

pub(super) fn user_enabled(path: &Path) -> Result<Option<bool>, ()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        _ => return Err(()),
    }
    let text = fs::read_to_string(path).map_err(|_| ())?;
    let config: toml::Value = toml::from_str(&text).map_err(|_| ())?;
    config
        .get("plugins")
        .and_then(|plugins| plugins.get(ID))
        .and_then(|plugin| plugin.get("enabled"))
        .map(|enabled| enabled.as_bool().ok_or(()))
        .transpose()
}

pub(super) fn user_version<'a>(response: &'a Value, path: &Path) -> Option<&'a str> {
    let mut version = None;
    for layer in response.get("layers")?.as_array()? {
        let name = layer.get("name")?;
        let config = layer.get("config")?;
        let plugin = config.get("plugins").and_then(|plugins| plugins.get(ID));
        if name.get("type").and_then(Value::as_str) == Some("user") {
            if version.is_some()
                || name.get("file").and_then(Value::as_str).map(Path::new) != Some(path)
                || name
                    .get("profile")
                    .is_some_and(|profile| !profile.is_null())
                || plugin?.get("enabled")?.as_bool() != Some(false)
            {
                return None;
            }
            version = Some(layer.get("version")?.as_str()?);
        } else if plugin.is_some() {
            return None;
        }
    }
    version.filter(|version| !version.is_empty())
}

pub(super) fn restore(path: &Path, active: impl Fn() -> bool) -> HookRestoreOutcome {
    restore_with(
        path,
        || {
            active()
                .then(|| run_plugin_cli_capture("codex", LIST).ok())
                .flatten()
                .filter(|result| result.success)
                .map(|result| result.stdout)
        },
        || write_user_enablement(path, &active),
    )
}

pub(super) fn restore_with(
    path: &Path,
    mut list: impl FnMut() -> Option<String>,
    write: impl FnOnce() -> HookRestoreOutcome,
) -> HookRestoreOutcome {
    use HookRestoreOutcome::*;

    let explicitly_disabled = || match user_enabled(path) {
        Ok(setting) => Ok(setting == Some(false)),
        Err(()) => Err(Unverified),
    };
    match explicitly_disabled() {
        Ok(true) => {}
        Ok(false) => return Unchanged,
        Err(outcome) => return outcome,
    }
    let listed = |stdout: &str| {
        let doc: Value = serde_json::from_str(stdout).map_err(|_| ())?;
        let mut matches = doc
            .get("installed")
            .and_then(Value::as_array)
            .ok_or(())?
            .iter()
            .filter(|row| row.get("pluginId").and_then(Value::as_str) == Some(ID));
        let row = matches.next();
        if matches.next().is_some() {
            return Err(());
        }
        row.filter(|row| {
            row.get("installed").and_then(Value::as_bool) == Some(true)
                && row.pointer("/source/source").and_then(Value::as_str) == Some("local")
                && row.get("installPolicy").and_then(Value::as_str) == Some("AVAILABLE")
        })
        .map(|row| row.get("enabled").and_then(Value::as_bool).ok_or(()))
        .transpose()
    };
    match list().map(|stdout| listed(&stdout)) {
        Some(Ok(Some(false))) => {}
        Some(Ok(_)) => return Blocked,
        _ => return Unverified,
    }
    let outcome = write();
    if outcome != ReEnabled {
        return outcome;
    }
    if user_enabled(path) == Ok(Some(true))
        && list().is_some_and(|stdout| listed(&stdout) == Ok(Some(true)))
    {
        ReEnabled
    } else {
        Unverified
    }
}

fn write_user_enablement(path: &Path, active: impl Fn() -> bool) -> HookRestoreOutcome {
    use HookRestoreOutcome::*;

    if !active() || user_enabled(path) != Ok(Some(false)) {
        return Unchanged;
    }
    let Some(mut rpc) = ConfigClient::start() else {
        return Unverified;
    };
    if rpc
        .request(
            "initialize",
            json!({"clientInfo":{"name":"wta","version":"1"}}),
            &active,
        )
        .is_none()
        || !rpc.send(&json!({"method":"initialized"}))
    {
        return Unverified;
    }
    let Some(state) = rpc.request("config/read", json!({"includeLayers":true}), &active) else {
        return Unverified;
    };
    let Some(version) = user_version(&state, path) else {
        return Blocked;
    };
    if !active() || user_enabled(path) != Ok(Some(false)) {
        return Unchanged;
    }
    match rpc.request(
        "config/value/write",
        json!({
            "keyPath":format!("plugins.{ID}.enabled"),
            "value":true,
            "mergeStrategy":"replace",
            "expectedVersion":version,
            "filePath":path,
        }),
        &active,
    ) {
        Some(result)
            if result.get("status").and_then(Value::as_str) == Some("ok")
                && result
                    .get("filePath")
                    .and_then(Value::as_str)
                    .map(Path::new)
                    == Some(path)
                && result.get("overriddenMetadata").is_none_or(Value::is_null) =>
        {
            ReEnabled
        }
        Some(_) => Unverified,
        None => Failed,
    }
}

struct ConfigClient {
    child: Child,
    input: ChildStdin,
    output: Receiver<String>,
    id: u64,
}

impl ConfigClient {
    fn start() -> Option<Self> {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        let mut child = Command::new(which::which("codex").ok()?)
            .arg("app-server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .ok()?;
        let input = child.stdin.take().expect("piped Codex stdin");
        let stdout = child.stdout.take().expect("piped Codex stdout");
        let (sender, output) = mpsc::sync_channel(16);
        if std::thread::Builder::new()
            .name("codex-config-rpc".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            })
            .is_err()
        {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        Some(Self {
            child,
            input,
            output,
            id: 0,
        })
    }

    fn send(&mut self, message: &Value) -> bool {
        writeln!(self.input, "{message}")
            .and_then(|()| self.input.flush())
            .is_ok()
    }

    fn request(&mut self, method: &str, params: Value, active: impl Fn() -> bool) -> Option<Value> {
        self.id += 1;
        if !active() || !self.send(&json!({"id":self.id,"method":method,"params":params})) {
            return None;
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        while active() && Instant::now() < deadline {
            match self.output.recv_timeout(Duration::from_millis(100)) {
                Ok(line) => {
                    let Ok(response) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if response.get("id").and_then(Value::as_u64) == Some(self.id) {
                        return response.get("result").cloned();
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        None
    }
}

impl Drop for ConfigClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
