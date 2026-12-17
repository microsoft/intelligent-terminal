use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::{
    restore_process::{ProcessTree, Provider, CALL_TIMEOUT, MAX_OUTPUT},
    HookRestoreOutcome,
};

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

pub(super) fn restore(path: &Path, provider: &Provider<'_>) -> HookRestoreOutcome {
    restore_with(
        path,
        || provider.run(LIST, &[], None).map(|result| result.stdout),
        || write_user_enablement(path, provider),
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

fn write_user_enablement(path: &Path, provider: &Provider<'_>) -> HookRestoreOutcome {
    use HookRestoreOutcome::*;

    if !provider.active() || user_enabled(path) != Ok(Some(false)) {
        return Unchanged;
    }
    let Some(mut rpc) = ConfigClient::start(provider) else {
        return Unverified;
    };
    if rpc
        .request(
            "initialize",
            json!({"clientInfo":{"name":"wta","version":"1"}}),
            provider,
            false,
        )
        .is_none()
        || !rpc.send(&json!({"method":"initialized"}), provider)
    {
        return Unverified;
    }
    let Some(state) = rpc.request(
        "config/read",
        json!({"includeLayers":true}),
        provider,
        false,
    ) else {
        return Unverified;
    };
    let Some(version) = user_version(&state, path) else {
        return Blocked;
    };
    if !provider.active() || user_enabled(path) != Ok(Some(false)) {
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
        provider,
        true,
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
    _tree: ProcessTree,
    input: mpsc::SyncSender<(String, mpsc::SyncSender<bool>)>,
    output: Receiver<Vec<u8>>,
    id: u64,
}

impl ConfigClient {
    fn start(provider: &Provider<'_>) -> Option<Self> {
        let mut command = Command::new(which::which("codex").ok()?);
        command
            .arg("app-server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut tree = ProcessTree::start(command, &|| provider.authorize())?;
        let mut stdin = tree.child.stdin.take()?;
        let stdout = tree.child.stdout.take()?;
        let (input, writes) = mpsc::sync_channel::<(String, mpsc::SyncSender<bool>)>(1);
        std::thread::Builder::new()
            .name("codex-config-write".into())
            .spawn(move || {
                for (line, done) in writes {
                    let ok = writeln!(stdin, "{line}")
                        .and_then(|()| stdin.flush())
                        .is_ok();
                    if done.send(ok).is_err() || !ok {
                        break;
                    }
                }
            })
            .ok()?;
        let (sender, output) = mpsc::sync_channel(16);
        std::thread::Builder::new()
            .name("codex-config-rpc".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut line = Vec::new();
                    if !matches!((&mut reader).take(MAX_OUTPUT + 1).read_until(b'\n', &mut line),
                        Ok(n) if n > 0 && n as u64 <= MAX_OUTPUT)
                        || sender.send(line).is_err()
                    {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            _tree: tree,
            input,
            output,
            id: 0,
        })
    }

    fn send(&mut self, message: &Value, provider: &Provider<'_>) -> bool {
        let (done, ack) = mpsc::sync_channel(1);
        if !provider.active() || self.input.try_send((message.to_string(), done)).is_err() {
            return false;
        }
        let deadline = Instant::now() + CALL_TIMEOUT;
        while provider.active() && Instant::now() < deadline {
            match ack.recv_timeout(Duration::from_millis(25)) {
                Ok(ok) => return ok,
                Err(mpsc::RecvTimeoutError::Disconnected) => return false,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        self._tree.stop_descendants();
        false
    }

    fn request(
        &mut self,
        method: &str,
        params: Value,
        provider: &Provider<'_>,
        mutation: bool,
    ) -> Option<Value> {
        let _guard = if mutation {
            Some(provider.authorize()?)
        } else {
            None
        };
        let response = self.request_response(method, params, provider);
        if mutation && response.is_none() {
            self._tree.stop_descendants();
        }
        response
    }

    fn request_response(
        &mut self,
        method: &str,
        params: Value,
        provider: &Provider<'_>,
    ) -> Option<Value> {
        self.id += 1;
        let deadline = Instant::now() + CALL_TIMEOUT;
        if !self.send(
            &json!({"id":self.id,"method":method,"params":params}),
            provider,
        ) {
            return None;
        }
        while provider.active() && Instant::now() < deadline {
            match self.output.recv_timeout(Duration::from_millis(100)) {
                Ok(line) => {
                    let Ok(response) = serde_json::from_slice::<Value>(&line) else {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_hooks_installer::{restore_process::commit_lock, tests::unique_dir, CliKind};

    #[test]
    fn codex_restore_keeps_save_blocked_until_the_write_response_and_stops_on_error() {
        let dir = unique_dir("codex-restore-commit");
        let settings = dir.join("settings.json");
        fs::write(&settings, r#"{"agentSessionManagementEnabled":true}"#).unwrap();
        let provider = Provider {
            kind: CliKind::Codex,
            settings: &settings,
            requested: &|| true,
            deadline: Instant::now() + Duration::from_secs(20),
        };
        let outcomes: Vec<_> = [false, true]
            .into_iter()
            .map(|fail| {
                let mut command = Command::new(std::env::var_os("ComSpec").unwrap());
                command
                    .args(["/d", "/c", "ping -n 60 127.0.0.1"])
                    .stdout(Stdio::null());
                let tree = ProcessTree::start(command, &|| Some(())).unwrap();
                let (input, writes) = mpsc::sync_channel::<(String, mpsc::SyncSender<bool>)>(1);
                let (output, responses) = mpsc::sync_channel(1);
                let worker = std::thread::spawn(move || {
                    let (_, written) = writes.recv().unwrap();
                    written.send(true).unwrap();
                    let save_was_blocked = commit_lock(&|| true).is_none();
                    let response = if fail {
                        json!({"id":1,"error":{"code":-32000}})
                    } else {
                        json!({"id":1,"result":{"status":"ok"}})
                    };
                    output.send(response.to_string().into_bytes()).unwrap();
                    save_was_blocked
                });
                let mut client = ConfigClient {
                    _tree: tree,
                    input,
                    output: responses,
                    id: 0,
                };
                let result = client.request("config/value/write", json!({}), &provider, true);
                let stopped = client._tree.child.try_wait().unwrap().is_some();
                (worker.join().unwrap(), result.is_some(), stopped)
            })
            .collect();
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(outcomes, [(true, true, false), (true, false, true)]);
    }
}
