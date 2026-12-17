use std::io::{BufRead, BufReader};
use std::ops::Range;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

use super::{opencode, opencode_plugins_dir, opencode_support_dir, HookRestoreOutcome};
use std::{
    fs,
    path::{Path, PathBuf},
};

const ID: &str = "wt-agent-hooks";
const DISABLED: &str = "-wt-agent-hooks";
const CONFIGS: [&str; 2] = ["opencode.json", "opencode.jsonc"];
const MAX_CONFIG: usize = 1024 * 1024;
const MAX_RESPONSE: usize = 4 * MAX_CONFIG;
const PROBE_WINDOW: Duration = Duration::from_secs(8);

fn plugin_target(value: &Value) -> Option<&str> {
    value.as_str().or_else(|| value.get("package")?.as_str())
}

fn relevant(value: &Value) -> bool {
    plugin_target(value).is_some_and(|target| {
        let target = target.strip_prefix('-').unwrap_or(target);
        matches!(target, ID | "*")
            || target
                .split(['/', '\\'])
                .any(|segment| segment.eq_ignore_ascii_case(ID))
    })
}

fn config(text: &str) -> Result<(Vec<Value>, Option<Range<usize>>), ()> {
    // Mask JSONC trivia without moving any byte offsets used for the single-token edit.
    let bytes = text.as_bytes();
    let mut json = bytes.to_vec();
    let mut start = 0;
    if bytes.starts_with(b"\xef\xbb\xbf") {
        json[..3].fill(b' ');
        start = 3;
    }
    let mut tokens = Vec::new();
    while start < bytes.len() {
        let mut end = start + 1;
        match bytes[start] {
            b' ' | b'\r' | b'\n' | b'\t' => {}
            b'/' if bytes.get(end) == Some(&b'/') => {
                while end < bytes.len() && !matches!(bytes[end], b'\r' | b'\n') {
                    end += 1;
                }
                json[start..end].fill(b' ');
            }
            b'/' if bytes.get(end) == Some(&b'*') => {
                let close = bytes[end + 1..]
                    .windows(2)
                    .position(|pair| pair == b"*/")
                    .ok_or(())?;
                end += close + 3;
                json[start..end].fill(b' ');
            }
            b'"' => {
                loop {
                    match *bytes.get(end).ok_or(())? {
                        b'\\' => end += 2,
                        b'"' => {
                            end += 1;
                            break;
                        }
                        _ => end += 1,
                    }
                }
                tokens.push(start..end);
            }
            _ => tokens.push(start..end),
        }
        start = end;
    }
    for pair in tokens.windows(2) {
        if bytes[pair[0].start] == b',' && matches!(bytes[pair[1].start], b']' | b'}') {
            json[pair[0].start] = b' ';
        }
    }
    let value: Value = serde_json::from_slice(&json).map_err(|_| ())?;
    let object = value.as_object().ok_or(())?;
    let Some(plugins) = object.get("plugins") else {
        return Ok((Vec::new(), None));
    };
    let entries = plugins.as_array().ok_or(())?;
    let mut depth = 0;
    let mut plugins_depth = None;
    let mut found = false;
    let mut rule = None;
    for (index, token) in tokens.iter().enumerate() {
        match bytes[token.start] {
            b'"' if depth == 1
                && tokens
                    .get(index + 1)
                    .is_some_and(|t| bytes[t.start] == b':')
                && serde_json::from_str::<String>(&text[token.clone()])
                    .ok()
                    .as_deref()
                    == Some("plugins") =>
            {
                if found {
                    return Err(());
                }
                found = true;
                plugins_depth = Some(depth + 1);
            }
            b'"' if plugins_depth == Some(depth)
                && serde_json::from_str::<String>(&text[token.clone()])
                    .ok()
                    .as_deref()
                    == Some(DISABLED) =>
            {
                rule = Some(token.clone());
            }
            b'[' | b'{' => depth += 1,
            b']' | b'}' => {
                if plugins_depth == Some(depth) {
                    plugins_depth = None;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    Ok((entries.clone(), rule))
}

pub(super) fn protects_text(text: &str) -> bool {
    config(text).map_or(true, |(entries, _)| {
        entries
            .iter()
            .any(|entry| matches!(entry.as_str(), Some(DISABLED | "-*")))
    })
}

pub(super) fn restored_text(text: &str) -> Option<String> {
    let (entries, rule) = config(text).ok()?;
    if entries.iter().filter(|entry| relevant(entry)).count() != 1 {
        return None;
    }
    let mut replacement = text.to_owned();
    replacement.replace_range(rule?, "\"wt-agent-hooks\"");
    Some(replacement)
}

fn read_config(path: &Path) -> Result<Option<String>, ()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_CONFIG as u64 => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        _ => return Err(()),
    }
    fs::read_to_string(path).map(Some).map_err(|_| ())
}

fn config_override() -> Option<PathBuf> {
    std::env::var_os("OPENCODE_CONFIG_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

pub(super) fn protects(home: &Path) -> bool {
    let paths = opencode_plugins_dir(home);
    let Some(root) = paths.parent() else {
        return true;
    };
    let default = home.join(".config").join("opencode");
    let configured = config_override();
    let protected = [Some(root), Some(default.as_path()), configured.as_deref()]
        .into_iter()
        .flatten()
        .flat_map(|root| CONFIGS.map(|name| root.join(name)))
        .any(|path| {
            read_config(&path).map_or(true, |text| text.is_some_and(|text| protects_text(&text)))
        });
    protected
}

fn same_path(left: &Path, right: &Path) -> bool {
    left == right
        || fs::canonicalize(left)
            .is_ok_and(|left| fs::canonicalize(right).is_ok_and(|right| left == right))
}

pub(super) fn native_state(response: &Value, managed: &Path) -> Option<bool> {
    let data = response.get("data")?.as_array()?;
    if !data.iter().any(|row| {
        row.pointer("/source/type").and_then(Value::as_str) == Some("builtin")
            && row.pointer("/state/status").and_then(Value::as_str) == Some("active")
    }) {
        return None;
    }
    let mut active = false;
    for row in data {
        let exact_local = row.pointer("/source/type").and_then(Value::as_str) == Some("local")
            && row
                .pointer("/source/path")
                .and_then(Value::as_str)
                .is_some_and(|path| same_path(Path::new(path), managed));
        let exact_id = row.get("id").and_then(Value::as_str) == Some(ID);
        if exact_id || exact_local {
            if active
                || !exact_id
                || !exact_local
                || row.pointer("/features/server").and_then(Value::as_bool) != Some(true)
                || row.pointer("/state/status").and_then(Value::as_str) != Some("active")
            {
                return None;
            }
            active = true;
        }
    }
    Some(active)
}

fn native_user_layer(response: &Value, selected: &Path, rule: &str) -> bool {
    let Some(layers) = response.as_array() else {
        return false;
    };
    let mut exact = false;
    for layer in layers {
        let selected_layer = layer
            .get("path")
            .and_then(Value::as_str)
            .is_some_and(|path| same_path(Path::new(path), selected));
        let entries = layer.pointer("/info/plugins").and_then(Value::as_array);
        let mut targets = entries
            .into_iter()
            .flatten()
            .filter(|entry| relevant(entry));
        if selected_layer {
            if exact
                || layer.get("type").and_then(Value::as_str) != Some("document")
                || targets.next().and_then(Value::as_str) != Some(rule)
                || targets.next().is_some()
            {
                return false;
            }
            exact = true;
        } else if targets.next().is_some() {
            return false;
        }
    }
    exact
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Option<Self> {
        let root =
            crate::runtime_paths::intelligent_terminal_local_root()?.join("opencode-restore");
        fs::create_dir_all(&root).ok()?;
        let dir = root.join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).ok()?;
        Some(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Probe {
    job: Option<opencode::ProbeJob>,
    child: Child,
    _scratch: Scratch,
}

impl Drop for Probe {
    fn drop(&mut self) {
        drop(self.job.take());
        let _ = self.child.wait();
    }
}

impl Probe {
    fn start(
        executable: &str,
        root: &Path,
        password: &str,
    ) -> Option<(Self, std::sync::mpsc::Receiver<String>)> {
        let scratch = Scratch::new()?;
        let job = opencode::ProbeJob::new().ok()?;
        let mut child = Command::new(executable)
            .args(["serve", "--stdio", "--hostname", "127.0.0.1", "--port", "0"])
            .current_dir(root)
            .env("OPENCODE_CONFIG_DIR", root)
            .env("OPENCODE_CONFIG_PROJECT_DISABLE", "1")
            .env("OPENCODE_DB", ":memory:")
            .env("OPENCODE_DISABLE_MODELS_FETCH", "1")
            .env("OPENCODE_PASSWORD", password)
            .env_remove("OPENCODE_PTY_HANDOFF")
            .env_remove("OPENCODE_CONFIG")
            .env_remove("OPENCODE_CONFIG_CONTENT")
            .env("XDG_DATA_HOME", scratch.0.join("data"))
            .env("XDG_CACHE_HOME", scratch.0.join("cache"))
            .env("XDG_STATE_HOME", scratch.0.join("state"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .spawn()
            .ok()?;
        if job.assign(&child).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        let mut probe = Self {
            job: Some(job),
            child,
            _scratch: scratch,
        };
        opencode::resume_probe_child(probe.child.id()).ok()?;
        let stdout = probe.child.stdout.take()?;
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("opencode-restore-url".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut url = String::new();
                if reader.by_ref().take(4096).read_line(&mut url).is_ok() {
                    let _ = sender.send(url);
                }
                let _ = std::io::copy(&mut reader, &mut std::io::sink());
            })
            .ok()?;
        Some((probe, receiver))
    }
}

use std::io::Read as _;

struct Native<'a> {
    client: reqwest::Client,
    url: reqwest::Url,
    password: &'a str,
    root: &'a Path,
}

impl Native<'_> {
    async fn get(&self, route: &str) -> Option<Value> {
        let mut response = self
            .client
            .get(self.url.join(route).ok()?)
            .basic_auth("opencode", Some(self.password))
            .query(&[("location[directory]", self.root.to_str()?)])
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > MAX_RESPONSE {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).ok()
    }

    async fn confirms(
        &self,
        file: &Path,
        managed: &Path,
        enabled: bool,
        active: &impl Fn() -> bool,
    ) -> bool {
        let deadline = Instant::now() + PROBE_WINDOW;
        while active() && Instant::now() < deadline {
            if self
                .get("/api/plugin")
                .await
                .and_then(|value| native_state(&value, managed))
                == Some(enabled)
                && self.get("/api/config").await.is_some_and(|value| {
                    native_user_layer(&value, file, if enabled { ID } else { DISABLED })
                })
            {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }
}

async fn restore_native(
    executable: &str,
    file: &Path,
    managed: &Path,
    original: &str,
    replacement: &str,
    active: &impl Fn() -> bool,
) -> HookRestoreOutcome {
    use HookRestoreOutcome::*;
    let Some(root) = file.parent().filter(|_| active()) else {
        return Unchanged;
    };
    let password = uuid::Uuid::new_v4().to_string();
    let Some((_probe, url)) = Probe::start(executable, root, &password) else {
        return Unverified;
    };
    let deadline = Instant::now() + PROBE_WINDOW;
    let url = loop {
        if !active() {
            return Unchanged;
        }
        if Instant::now() >= deadline {
            return Unverified;
        }
        match url.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                let Some(url) = serde_json::from_str::<Value>(&line)
                    .ok()
                    .and_then(|value| reqwest::Url::parse(value.get("url")?.as_str()?).ok())
                    .filter(|url| {
                        url.scheme() == "http"
                            && url.host_str() == Some("127.0.0.1")
                            && url.port().is_some()
                            && url.username().is_empty()
                            && url.password().is_none()
                            && url.path() == "/"
                            && url.query().is_none()
                            && url.fragment().is_none()
                    })
                else {
                    return Unverified;
                };
                break url;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return Unverified,
        }
    };
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(1))
        .build()
    else {
        return Unverified;
    };
    let native = Native {
        client,
        url,
        password: &password,
        root,
    };
    if !native.confirms(file, managed, false, active).await {
        return if active() { Unverified } else { Unchanged };
    }
    let still_original =
        || active() && read_config(file).ok().flatten().as_deref() == Some(original);
    if !still_original() {
        return Unchanged;
    }
    if opencode::replace_payload_if(file, replacement.as_bytes(), still_original).is_err() {
        return if still_original() { Failed } else { Unchanged };
    }
    let still_replacement = || read_config(file).ok().flatten().as_deref() == Some(replacement);
    if native.confirms(file, managed, true, active).await && active() && still_replacement() {
        return ReEnabled;
    }
    if still_replacement() {
        let _ = opencode::replace_payload_if(file, original.as_bytes(), still_replacement);
    }
    Unverified
}

pub(super) fn restore(home: &Path, active: &(impl Fn() -> bool + Sync)) -> HookRestoreOutcome {
    use HookRestoreOutcome::*;
    let plugins = opencode_plugins_dir(home);
    let Some(root) = plugins.parent().filter(|path| path.is_absolute()) else {
        return Unverified;
    };
    if config_override().is_some_and(|dir| !same_path(&dir, root))
        || ["OPENCODE_CONFIG", "OPENCODE_CONFIG_CONTENT"]
            .iter()
            .any(|name| std::env::var_os(name).is_some())
    {
        return Blocked;
    }
    let mut selected = None;
    for path in CONFIGS.map(|name| root.join(name)) {
        match read_config(&path) {
            Ok(Some(text)) if protects_text(&text) => {
                if selected.is_some() {
                    return Blocked;
                }
                let Some(replacement) = restored_text(&text) else {
                    return Blocked;
                };
                selected = Some((path, text, replacement));
            }
            Ok(_) => {}
            Err(()) => return Unverified,
        }
    }
    let Some((file, original, replacement)) = selected.filter(|_| active()) else {
        return Unchanged;
    };
    let Some(executable) = opencode::native_restore_executable(home) else {
        return Blocked;
    };
    let managed = opencode_support_dir(home);
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return Unverified;
                };
                runtime.block_on(restore_native(
                    &executable,
                    &file,
                    &managed,
                    &original,
                    &replacement,
                    active,
                ))
            })
            .join()
            .unwrap_or(Unverified)
    })
}
