// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Provider-owned repair of a registered marketplace. This never updates or
//! copies a plugin payload; a catalog move is not a plugin installation.

use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::watch,
    time::{timeout_at, Instant},
};

use crate::protocol::acp::process::ProcessJob;

use super::{
    bundle_manifest_path,
    copilot_package::{read_value, CopilotPackage},
    copilot_servicing::until_cancelled,
    home_dir, legacy_staging_dirs, parse_codex_marketplace_list, paths_equivalent,
    try_hook_mutation_mutex, CliKind, Version, MARKETPLACE_NAME, PLUGIN_NAME,
};

const LIMIT: u64 = 4 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(8);

pub(super) fn refresh(kind: CliKind, cancel: Option<watch::Receiver<()>>) {
    let result = refresh_registered(kind, cancel);
    match result {
        Ok(true) => {
            tracing::info!(target: "agent_hooks", cli = kind.name(), "refreshed the packaged marketplace source")
        }
        Ok(false) => {}
        Err(error) => {
            tracing::debug!(target: "agent_hooks", cli = kind.name(), reason = ?error.kind(), "marketplace servicing did not complete")
        }
    }
}

fn refresh_registered(kind: CliKind, cancel: Option<watch::Receiver<()>>) -> io::Result<bool> {
    let Some(_guard) = try_hook_mutation_mutex() else {
        return Ok(false);
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(until_cancelled(cancel, refresh_locked(kind, |_| true)))
}

/// Caller owns the WTA mutation mutex. Keep receipt-specific constraints
/// in addition to the ordinary update-only ownership and policy checks.
pub(super) async fn refresh_locked(
    kind: CliKind,
    receipt_allows: impl Fn(&Path) -> bool,
) -> io::Result<bool> {
    let permitted = || crate::cli::native_agent::hooks_allowed(kind.name());
    if !permitted() {
        return Ok(false);
    }
    let Some(package) = CopilotPackage::registered() else {
        return Ok(false);
    };
    if !package.contains_worker(&std::env::current_exe()?) {
        return Ok(false);
    }
    let Some(destination) = package.catalog_for(kind) else {
        return Ok(false);
    };
    let Some(profile) = profile(kind) else {
        return Ok(false);
    };
    let Some(source) = read_source(kind, &profile) else {
        return Ok(false);
    };
    let staged = legacy_staging_dirs(kind);
    let eligible = || {
        is_stale(&source, &destination, |source| {
            receipt_allows(source)
                && (package.owns_recoverable_catalog(kind, source)
                    || retired_source(kind, source, &staged, &destination))
        })
    };
    if !eligible() {
        return Ok(false);
    }
    let Ok(exe) = which::which(kind.name()) else {
        return Ok(false);
    };
    let current =
        || CopilotPackage::registered().as_ref() == Some(&package) && permitted() && eligible();
    let endpoint = Endpoint {
        exe: &exe,
        cwd: &destination,
        profile: &profile,
        kind,
        #[cfg(test)]
        fixture: None,
    };
    let deadline = Instant::now() + DEADLINE;
    timeout_at(deadline, async {
        match kind {
            CliKind::Claude => {
                refresh_claude(&endpoint, &destination, &source, current, eligible).await
            }
            CliKind::Codex => refresh_codex(&endpoint, &destination, &source, current).await,
            _ => Ok(false),
        }
    })
    .await
    .map_err(|_| io::ErrorKind::TimedOut)?
}

fn profile(kind: CliKind) -> Option<PathBuf> {
    profile_for(kind, home_dir().as_deref())
}

pub(super) fn profile_for(kind: CliKind, home: Option<&Path>) -> Option<PathBuf> {
    let (key, name) = match kind {
        CliKind::Claude => ("CLAUDE_CONFIG_DIR", ".claude"),
        CliKind::Codex => ("CODEX_HOME", ".codex"),
        _ => return None,
    };
    selected_profile(std::env::var_os(key).as_deref(), home, name)
}

fn selected_profile(
    configured: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
    name: &str,
) -> Option<PathBuf> {
    let path = match configured {
        Some(path) => PathBuf::from(path),
        None => home?.join(name),
    };
    path.is_absolute().then_some(path)
}

fn is_stale(source: &Path, destination: &Path, owns: impl FnOnce(&Path) -> bool) -> bool {
    source.is_absolute() && !paths_equivalent(source, destination) && owns(source)
}

const CLAUDE_MARKETPLACE: &str = r".claude-plugin\marketplace.json";

fn claude_catalog_version(root: &Path) -> Option<Version> {
    let catalog = read_value(&root.join(CLAUDE_MARKETPLACE))?;
    let [entry] = catalog["plugins"].as_array()?.as_slice() else {
        return None;
    };
    let plugin = read_value(&bundle_manifest_path(CliKind::Claude, root))?;
    let text = plugin["version"].as_str()?;
    let version = text.parse::<Version>().ok()?;
    (catalog["name"] == MARKETPLACE_NAME
        && entry["name"] == PLUGIN_NAME
        && entry["source"] == "./wt-agent-hooks"
        && plugin["name"] == PLUGIN_NAME
        && entry["version"] == text
        && version.to_string() == text)
        .then_some(version)
}

fn retired_source(kind: CliKind, source: &Path, staged: &[PathBuf], destination: &Path) -> bool {
    if !staged.iter().any(|root| paths_equivalent(root, source)) {
        return false;
    }
    if kind != CliKind::Claude {
        return true;
    }
    let Some(current) = claude_catalog_version(destination) else {
        return false;
    };
    match source.join(CLAUDE_MARKETPLACE).try_exists() {
        Ok(false) => true,
        Ok(true) => claude_catalog_version(source).is_some_and(|old| old < current),
        Err(_) => false,
    }
}

fn read_source(kind: CliKind, profile: &Path) -> Option<PathBuf> {
    match kind {
        CliKind::Claude => {
            let settings = read_value(&profile.join("settings.json"))?;
            let declaration = settings["extraKnownMarketplaces"][MARKETPLACE_NAME].as_object()?;
            let source = declaration.get("source")?.as_object()?;
            // CLI add replaces the declaration; don't discard any custom fields.
            if declaration.len() != 1
                || source.len() != 2
                || source.get("source")?.as_str()? != "directory"
            {
                return None;
            }
            Some(PathBuf::from(source.get("path")?.as_str()?))
        }
        CliKind::Codex => {
            let config = read_codex_config(&profile.join("config.toml"))?;
            let entry = config.get("marketplaces")?.get(MARKETPLACE_NAME)?;
            (entry.get("source_type")?.as_str()? == "local")
                .then(|| entry.get("source")?.as_str().map(PathBuf::from))
                .flatten()
        }
        _ => None,
    }
}

fn read_codex_config(path: &Path) -> Option<toml::Value> {
    let mut data = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(LIMIT + 1)
        .read_to_string(&mut data)
        .ok()?;
    (data.len() as u64 <= LIMIT)
        .then(|| toml::from_str(&data).ok())
        .flatten()
}

pub(super) fn claude_setup_source_is_safe(profile: &Path, destination: &Path) -> bool {
    let settings = profile.join("settings.json");
    let installed = profile.join(r"plugins\known_marketplaces.json");
    let check = |path: &Path, user: bool| match path.try_exists() {
        Ok(false) => true,
        Ok(true) => read_value(path)
            .filter(Value::is_object)
            .is_some_and(|settings| {
                let map = if user {
                    settings.get("extraKnownMarketplaces")
                } else {
                    Some(&settings)
                };
                map.is_none_or(|map| {
                    map.is_object()
                        && map.get(MARKETPLACE_NAME).is_none_or(|entry| {
                            entry["source"]["source"] == "directory"
                                && entry["source"]["path"].as_str().is_some_and(|old| {
                                    paths_equivalent(Path::new(old), destination)
                                })
                        })
                })
            }),
        Err(_) => false,
    };
    check(&settings, true) && check(&installed, false)
}

pub(super) fn codex_setup_source_is_safe(destination: &Path) -> bool {
    let Some(profile) = profile(CliKind::Codex) else {
        return false;
    };
    let file = profile.join("config.toml");
    match file.try_exists() {
        Ok(false) => true,
        Ok(true) => read_codex_config(&file).is_some_and(|config| {
            config.get("marketplaces").is_none_or(|map| {
                map.is_table()
                    && map.get(MARKETPLACE_NAME).is_none_or(|row| {
                        row.get("source_type").and_then(toml::Value::as_str) == Some("local")
                            && row
                                .get("source")
                                .and_then(toml::Value::as_str)
                                .is_some_and(|old| paths_equivalent(Path::new(old), destination))
                    })
            })
        }),
        Err(_) => false,
    }
}

pub(super) fn codex_upgrade_ready(destination: &Path) -> bool {
    let Some(profile) = profile(CliKind::Codex) else {
        return false;
    };
    let id = format!("{}@{}", super::PLUGIN_NAME, MARKETPLACE_NAME);
    read_source(CliKind::Codex, &profile)
        .is_some_and(|source| paths_equivalent(&source, destination))
        && read_codex_config(&profile.join("config.toml")).is_some_and(|config| {
            config
                .get("plugins")
                .and_then(|plugins| plugins.get(&id))
                .and_then(|plugin| plugin.get("enabled"))
                .and_then(toml::Value::as_bool)
                == Some(true)
        })
}

struct Endpoint<'a> {
    exe: &'a Path,
    cwd: &'a Path,
    profile: &'a Path,
    kind: CliKind,
    #[cfg(test)]
    fixture: Option<&'a Path>,
}

impl Endpoint<'_> {
    fn command(&self) -> Command {
        let mut command = Command::new(self.exe);
        command
            .current_dir(self.cwd)
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(test)]
        if let Some(root) = self.fixture {
            command.env_clear();
            for key in ["SystemRoot", "ComSpec", "PATH"] {
                if let Some(value) = std::env::var_os(key) {
                    command.env(key, value);
                }
            }
            for key in [
                "HOME",
                "USERPROFILE",
                "APPDATA",
                "LOCALAPPDATA",
                "TEMP",
                "TMP",
            ] {
                command.env(key, root.join(key));
            }
            command
                .env("HTTP_PROXY", "http://127.0.0.1:1")
                .env("HTTPS_PROXY", "http://127.0.0.1:1");
        }
        match self.kind {
            CliKind::Claude => {
                command
                    .env("CLAUDE_CONFIG_DIR", self.profile)
                    .env("DISABLE_AUTOUPDATER", "1")
                    .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
            }

            CliKind::Codex => {
                command.env("CODEX_HOME", self.profile);
            }
            _ => {}
        }
        command
    }
}

fn uncertain() -> io::Error {
    io::Error::other("uncertain marketplace state")
}

#[cfg(test)]
#[path = "provider_marketplaces_tests.rs"]
mod tests;

async fn run(endpoint: &Endpoint<'_>, args: &[&str]) -> io::Result<Vec<u8>> {
    let mut command = endpoint.command();
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    let (mut child, _job) = ProcessJob::spawn(&mut command).map_err(|_| uncertain())?;
    let mut output = Vec::new();
    child
        .stdout
        .take()
        .ok_or_else(uncertain)?
        .take(LIMIT + 1)
        .read_to_end(&mut output)
        .await?;
    if output.len() as u64 > LIMIT || !child.wait().await?.success() {
        return Err(uncertain());
    }
    Ok(output)
}

async fn claude_source(run: &impl AsyncFn(&[&str]) -> io::Result<Vec<u8>>) -> io::Result<PathBuf> {
    let rows: Vec<Value> =
        serde_json::from_slice(&run(&["plugin", "marketplace", "list", "--json"]).await?)?;
    let mut matching = rows.iter().filter(|row| row["name"] == MARKETPLACE_NAME);
    let row = matching.next().ok_or_else(uncertain)?;
    if matching.next().is_some() || row["source"] != "directory" {
        return Err(uncertain());
    }
    let path = PathBuf::from(row["path"].as_str().ok_or_else(uncertain)?);
    if !row["installLocation"]
        .as_str()
        .is_some_and(|location| paths_equivalent(&path, Path::new(location)))
    {
        return Err(uncertain());
    }
    Ok(path)
}

async fn refresh_claude(
    endpoint: &Endpoint<'_>,
    destination: &Path,
    prior: &Path,
    current: impl Fn() -> bool,
    eligible: impl FnOnce() -> bool,
) -> io::Result<bool> {
    refresh_claude_with(
        endpoint.profile,
        destination,
        prior,
        current,
        eligible,
        async |args| run(endpoint, args).await,
    )
    .await
}

pub(super) async fn refresh_claude_with(
    profile: &Path,
    destination: &Path,
    prior: &Path,
    current: impl Fn() -> bool,
    eligible: impl FnOnce() -> bool,
    run: impl AsyncFn(&[&str]) -> io::Result<Vec<u8>>,
) -> io::Result<bool> {
    let settings_path = profile.join("settings.json");
    let installed_path = profile.join(r"plugins\installed_plugins.json");
    let registry_path = profile.join(r"plugins\known_marketplaces.json");
    let Some(mut settings) = read_value(&settings_path) else {
        return Ok(false);
    };
    let Some(registry) = read_value(&registry_path) else {
        return Ok(false);
    };
    let source = &registry[MARKETPLACE_NAME]["source"];
    if source["source"] != "directory"
        || !source["path"]
            .as_str()
            .is_some_and(|p| paths_equivalent(Path::new(p), prior))
    {
        return Ok(false);
    }
    let installed = read_value(&installed_path);
    if !paths_equivalent(&claude_source(&run).await?, prior)
        || !current()
        || read_source(CliKind::Claude, profile).as_deref() != Some(prior)
        || read_value(&registry_path).as_ref() != Some(&registry)
        || read_value(&settings_path).as_ref() != Some(&settings)
        || !eligible()
    {
        return Ok(false);
    }
    let target = destination.to_str().ok_or_else(uncertain)?;
    // Claude's documented user-scope add updates the declaration. No remove,
    // plugin update, or staging. The CLI has no atomic expected-source option.
    run(&["plugin", "marketplace", "add", target, "--scope", "user"]).await?;
    settings["extraKnownMarketplaces"][MARKETPLACE_NAME]["source"]["path"] = json!(target);
    if !paths_equivalent(&claude_source(&run).await?, destination)
        || read_value(&settings_path).as_ref() != Some(&settings)
        || read_value(&installed_path) != installed
        || !current()
    {
        return Err(uncertain());
    }
    Ok(true)
}

struct CodexRpc<I, O> {
    input: I,
    output: BufReader<O>,
    id: u32,
}

impl CodexRpc<ChildStdin, ChildStdout> {
    fn spawn(endpoint: &Endpoint<'_>) -> io::Result<(Self, ProcessJob, Child)> {
        let mut command = endpoint.command();
        command
            .args(["app-server", "--listen", "stdio://"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let (mut child, job) = ProcessJob::spawn(&mut command).map_err(|_| uncertain())?;
        let input = child.stdin.take().ok_or_else(uncertain)?;
        let output = child.stdout.take().ok_or_else(uncertain)?;
        Ok((Self::new(input, output), job, child))
    }
}

impl<I: AsyncWrite + Unpin, O: AsyncRead + Unpin> CodexRpc<I, O> {
    fn new(input: I, output: O) -> Self {
        Self {
            input,
            output: BufReader::new(output),
            id: 0,
        }
    }

    async fn initialize(&mut self, profile: &Path) -> io::Result<()> {
        let initialized = self
            .call(
                "initialize",
                json!({"clientInfo":{"name":"wta","version":"0.1.0"}}),
            )
            .await?;
        if !initialized["codexHome"]
            .as_str()
            .is_some_and(|home| paths_equivalent(Path::new(home), profile))
        {
            return Err(uncertain());
        }
        self.send(json!({"method":"initialized"})).await
    }

    async fn send(&mut self, value: Value) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(&value)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        self.input.flush().await
    }

    async fn call(&mut self, method: &str, params: Value) -> io::Result<Value> {
        self.id += 1;
        self.send(json!({"method":method,"id":self.id,"params":params}))
            .await?;
        for _ in 0..16 {
            let mut line = Vec::new();
            (&mut self.output)
                .take(LIMIT + 1)
                .read_until(b'\n', &mut line)
                .await?;
            if line.len() as u64 > LIMIT || !line.ends_with(b"\n") {
                return Err(uncertain());
            }
            let reply: Value = serde_json::from_slice(&line)?;
            if reply["id"].as_u64() == Some(u64::from(self.id)) {
                return reply.get("result").cloned().ok_or_else(uncertain);
            }
            if reply.get("id").is_some() || !reply["method"].is_string() {
                return Err(uncertain());
            }
        }
        Err(uncertain())
    }
}

fn codex_user_layer<'a>(response: &'a Value, file: &Path) -> Option<&'a Value> {
    let layers = response["layers"].as_array()?;
    let mut user = None;
    for layer in layers {
        let name = &layer["name"];
        if name["type"] == "user" {
            if user.is_some()
                || !name["profile"].is_null()
                || !name["file"]
                    .as_str()
                    .is_some_and(|path| paths_equivalent(Path::new(path), file))
                || !layer["disabledReason"].is_null()
            {
                return None;
            }
            user = Some(layer);
        } else if layer["config"]["marketplaces"]
            .get(MARKETPLACE_NAME)
            .is_some()
            || !matches!(name["type"].as_str(), Some("packagedDefaults" | "system"))
        {
            return None;
        }
    }
    user
}

async fn refresh_codex(
    endpoint: &Endpoint<'_>,
    destination: &Path,
    prior: &Path,
    current: impl Fn() -> bool,
) -> io::Result<bool> {
    let (mut rpc, job, child) = CodexRpc::spawn(endpoint)?;
    let _process = (job, child);
    refresh_codex_with(
        endpoint.profile,
        destination,
        prior,
        current,
        &mut rpc,
        async |args| run(endpoint, args).await,
    )
    .await
}

async fn refresh_codex_with(
    profile: &Path,
    destination: &Path,
    prior: &Path,
    current: impl Fn() -> bool,
    rpc: &mut CodexRpc<impl AsyncWrite + Unpin, impl AsyncRead + Unpin>,
    run: impl AsyncFn(&[&str]) -> io::Result<Vec<u8>>,
) -> io::Result<bool> {
    let file = profile.join("config.toml");
    rpc.initialize(profile).await?;
    let response = rpc
        .call("config/read", json!({"includeLayers": true}))
        .await?;
    let Some(layer) = codex_user_layer(&response, &file) else {
        return Ok(false);
    };
    let Some(version) = layer["version"]
        .as_str()
        .filter(|version| !version.is_empty())
    else {
        return Ok(false);
    };
    let mut expected = layer["config"].clone();
    let source = &expected["marketplaces"][MARKETPLACE_NAME];
    if source["source_type"] != "local"
        || !source["source"]
            .as_str()
            .is_some_and(|path| paths_equivalent(Path::new(path), prior))
    {
        return Ok(false);
    }
    // Codex needs the manifest file here, not the bundle directory. Confirm
    // the provider can read the protected catalog before changing its source.
    let plugin = rpc
        .call(
            "plugin/read",
            json!({
                "marketplacePath": destination.join(r".agents\plugins\marketplace.json"),
                "pluginName": super::PLUGIN_NAME,
            }),
        )
        .await?;
    if !plugin["plugin"].is_object() || !current() {
        return Ok(false);
    }
    let target = destination.to_str().ok_or_else(uncertain)?;
    let wrote = rpc
        .call(
            "config/value/write",
            json!({
                "keyPath":"marketplaces.wt-local.source","value":target,
                "mergeStrategy":"replace","expectedVersion":version,
            }),
        )
        .await?;
    if wrote["status"] != "ok"
        || !wrote["overriddenMetadata"].is_null()
        || !wrote["filePath"]
            .as_str()
            .is_some_and(|path| paths_equivalent(Path::new(path), &file))
    {
        return Err(uncertain());
    }
    expected["marketplaces"][MARKETPLACE_NAME]["source"] = json!(target);
    let after = rpc
        .call("config/read", json!({"includeLayers": true}))
        .await?;
    let listing = run(&["plugin", "marketplace", "list"]).await?;
    let (registered, path) =
        parse_codex_marketplace_list(std::str::from_utf8(&listing).map_err(|_| uncertain())?);
    if registered
        && path
            .as_deref()
            .is_some_and(|path| paths_equivalent(Path::new(path), destination))
        && codex_user_layer(&after, &file).is_some_and(|layer| layer["config"] == expected)
        && current()
    {
        Ok(true)
    } else {
        Err(uncertain())
    }
}
