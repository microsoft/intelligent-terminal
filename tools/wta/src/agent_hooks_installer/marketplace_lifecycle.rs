// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! One-shot hook lifecycle. Only an owned, dependent-free marketplace may
//! be unregistered; restoring it requires a confirmed cleanup receipt.

use std::{
    collections::BTreeMap,
    fs, io,
    io::Read,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::AsyncReadExt,
    process::Command,
    time::{timeout_at, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, FILETIME, INVALID_HANDLE_VALUE,
        WAIT_OBJECT_0,
    },
    Storage::Packaging::Appx::GetPackageFamilyName,
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        },
        Threading::{
            GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};

use super::{
    copilot_package::{local_app_data, CopilotPackage},
    copilot_servicing, paths_equivalent, provider_marketplaces, try_hook_mutation_mutex, CliKind,
    MARKETPLACE_NAME, PLUGIN_NAME,
};
use crate::{cli::args::HookLifecycleAction, protocol::acp::process::ProcessJob};

const KINDS: [CliKind; 3] = [CliKind::Copilot, CliKind::Claude, CliKind::Codex];
const OFFICIAL: &str = "Microsoft.IntelligentTerminal_8wekyb3d8bbwe";
const DEV: &str = "IntelligentTerminal_rd9vj3e6a2mbr";
const LIMIT: u64 = 4 * 1024 * 1024;
const BUDGET: Duration = Duration::from_secs(12);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Owner {
    pid: u32,
    start: u64,
    family: String,
    image: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Receipt {
    profile: PathBuf,
    source: PathBuf,
    // Missing until the provider confirms cleanup; an interrupted or
    // inconclusive mutation is never evidence to re-enable anything.
    after: Option<Snapshot>,
    #[serde(default)]
    plugin_removal_pending: bool,
    #[serde(default)]
    unregister_pending: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Snapshot {
    preference: Option<bool>,
    registered: bool,
}

#[derive(Debug, Deserialize, Serialize)]
struct OwnerIntent {
    owner: Owner,
    launched: u64,
    shutdown: bool,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct State {
    owners: BTreeMap<u32, OwnerIntent>,
    pending: BTreeMap<String, Receipt>,
}

fn accepted_family(family: &str) -> bool {
    family.eq_ignore_ascii_case(OFFICIAL) || family.eq_ignore_ascii_case(DEV)
}

fn invalid() -> io::Error {
    io::Error::other("uncertain hook lifecycle state")
}

fn state_path() -> Option<PathBuf> {
    Some(local_app_data()?.join(r"IntelligentTerminal\HookLifecycle\state-v2.json"))
}

fn try_lease(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .share_mode(0)
        .open(path.with_extension("lock"))
}

fn bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut out)?;
    if out.len() as u64 > LIMIT {
        return Err(invalid());
    }
    Ok(Some(out))
}

fn load(path: &Path) -> io::Result<State> {
    match bytes(path)? {
        Some(raw) => serde_json::from_slice(&raw).map_err(Into::into),
        None => Ok(State::default()),
    }
}

fn save(path: &Path, state: &State) -> io::Result<()> {
    let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        serde_json::to_writer(&mut file, state)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn is_allowed(kind: CliKind, allowed: &[String]) -> bool {
    host_allows(kind, allowed) && crate::cli::native_agent::hooks_allowed(kind.name())
}

fn host_allows(kind: CliKind, allowed: &[String]) -> bool {
    allowed.is_empty()
        || allowed
            .iter()
            .any(|id| id.trim().eq_ignore_ascii_case(kind.name()))
}

pub(crate) fn run(
    action: HookLifecycleAction,
    pid: u32,
    start: u64,
    allowed: &[String],
    sessions_off: bool,
) {
    crate::protocol::acp::process::configure_child_error_reporting();
    if let Err(error) = run_inner(action, pid, start, allowed, sessions_off) {
        tracing::debug!(target: "agent_hooks", reason = ?error.kind(), "hook lifecycle skipped or incomplete");
    }
}

fn run_inner(
    action: HookLifecycleAction,
    pid: u32,
    start: u64,
    allowed: &[String],
    sessions_off: bool,
) -> io::Result<()> {
    let deadline = Instant::now() + BUDGET;
    // A cross-session file lease protects the ledger. Take the normal WTA
    // mutation lock as well before touching any provider.
    let state_path = state_path().ok_or_else(invalid)?;
    fs::create_dir_all(state_path.parent().ok_or_else(invalid)?)?;
    let mut guard;
    let mut lease;
    loop {
        guard = try_hook_mutation_mutex();
        lease = if guard.is_some() {
            try_lease(&state_path).ok()
        } else {
            None
        };
        if lease.is_some() {
            break;
        }
        drop(guard.take());
        if Instant::now() >= deadline {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let mut state = load(&state_path)?;
    let worker = std::env::current_exe()?;
    let (identity, launched) = validate_owner(&state, &worker, pid, start)?;
    let shutting_down = matches!(action, HookLifecycleAction::Shutdown);
    if !accept_intent(&mut state, identity.clone(), launched, shutting_down) {
        return Ok(());
    }
    save(&state_path, &state)?;
    if sessions_off || (shutting_down && other_host_exists(&identity)) {
        return Ok(());
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        for kind in KINDS.into_iter().filter(|kind| is_allowed(*kind, allowed)) {
            if !shutting_down && !has_pending_for_active_profile(&state, kind) {
                super::reconcile_detached_provider_locked(kind, deadline.into_std(), || {
                    is_allowed(kind, allowed)
                });
                continue;
            }
            let result = timeout_at(deadline, change_provider(
                &state_path, &mut state, &identity, kind, shutting_down,
            )).await;
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::debug!(target: "agent_hooks", cli = kind.name(), reason = ?error.kind(), "provider lifecycle not completed"),
                Err(_) => break,
            }
        }
    });
    Ok(())
}

fn accept_intent(state: &mut State, owner: Owner, launched: u64, shutdown: bool) -> bool {
    if state.owners.get(&owner.pid).is_some_and(|entry| {
        entry.owner.start > owner.start
            || (entry.owner.start == owner.start && (entry.shutdown || launched <= entry.launched))
    }) {
        return false;
    }
    state.owners.insert(
        owner.pid,
        OwnerIntent {
            owner,
            launched,
            shutdown,
        },
    );
    if state.owners.len() > 64 {
        if let Some(pid) = state
            .owners
            .iter()
            .min_by_key(|(_, entry)| entry.launched)
            .map(|(&pid, _)| pid)
        {
            state.owners.remove(&pid);
        }
    }
    true
}

fn has_pending_for_active_profile(state: &State, kind: CliKind) -> bool {
    state.pending.get(kind.name()).is_some_and(|receipt| {
        active_profile(kind).is_none_or(|profile| paths_equivalent(&profile, &receipt.profile))
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Installed {
    Enabled,
    Disabled,
    Missing,
}

const PLUGIN: &str = "wt-agent-hooks@wt-local";

fn active_profile(kind: CliKind) -> Option<PathBuf> {
    if kind == CliKind::Copilot {
        crate::runtime_paths::copilot_profile(None)
    } else {
        provider_marketplaces::profile_for(kind, super::home_dir().as_deref())
    }
}

struct Provider {
    kind: CliKind,
    exe: PathBuf,
    profile: PathBuf,
    source: PathBuf,
    #[cfg(test)]
    fixture_env: Option<BTreeMap<std::ffi::OsString, std::ffi::OsString>>,
}

impl Provider {
    async fn call(&self, args: &[&str]) -> io::Result<Vec<u8>> {
        let mut cmd = Command::new(&self.exe);
        #[cfg(test)]
        if let Some(env) = &self.fixture_env {
            cmd.env_clear().envs(env);
        }
        cmd.current_dir(&self.source)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        match self.kind {
            CliKind::Copilot => {
                cmd.env("COPILOT_HOME", &self.profile).args([
                    "--no-auto-update",
                    "--no-auto-login",
                    "--disable-client-telemetry",
                ]);
            }
            CliKind::Claude => {
                cmd.env("CLAUDE_CONFIG_DIR", &self.profile)
                    .env("DISABLE_AUTOUPDATER", "1")
                    .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
            }
            CliKind::Codex => {
                cmd.env("CODEX_HOME", &self.profile);
            }
            _ => return Err(invalid()),
        }
        cmd.args(args);
        let (mut child, _job) = ProcessJob::spawn(&mut cmd).map_err(|_| invalid())?;
        let mut out = Vec::new();
        child
            .stdout
            .take()
            .ok_or_else(invalid)?
            .take(LIMIT + 1)
            .read_to_end(&mut out)
            .await?;
        if out.len() as u64 > LIMIT || !child.wait().await?.success() {
            return Err(invalid());
        }
        Ok(out)
    }

    fn snapshot(&self) -> io::Result<Snapshot> {
        let catalog_path = self.source.join(match self.kind {
            CliKind::Copilot => r".github\plugin\marketplace.json",
            CliKind::Claude => r".claude-plugin\marketplace.json",
            CliKind::Codex => r".agents\plugins\marketplace.json",
            _ => return Err(invalid()),
        });
        let manifest = bytes(&catalog_path)?.ok_or_else(invalid)?;
        let catalog: Value = serde_json::from_slice(&manifest)?;
        if catalog["name"] != MARKETPLACE_NAME
            || !matches!(catalog["plugins"].as_array().map(Vec::as_slice), Some([plugin]) if plugin["name"] == PLUGIN_NAME)
        {
            return Err(invalid());
        }
        let (source, preference) = self.registration()?;
        if source
            .as_deref()
            .is_some_and(|source| !paths_equivalent(source, &self.source))
        {
            return Err(invalid());
        }
        Ok(Snapshot {
            preference,
            registered: source.is_some(),
        })
    }

    /// Settings-only readback for validating a stale registration before
    /// source repair. In particular it never reads the old catalog's files.
    fn registration(&self) -> io::Result<(Option<PathBuf>, Option<bool>)> {
        let filenames = match self.kind {
            CliKind::Copilot => ["settings.json", "config.json"],
            CliKind::Claude => ["settings.json", r"plugins\known_marketplaces.json"],
            CliKind::Codex => ["config.toml", ""],
            _ => return Err(invalid()),
        };
        let mut contents = Vec::new();
        for name in filenames.into_iter().filter(|name| !name.is_empty()) {
            let path = self.profile.join(name);
            contents.push(bytes(&path)?);
        }
        let raw = contents[0]
            .as_deref()
            .unwrap_or(if self.kind == CliKind::Codex {
                b""
            } else {
                b"{}"
            });
        let (source, preference) = if self.kind == CliKind::Codex {
            let config: toml::Value =
                toml::from_str(std::str::from_utf8(raw).map_err(|_| invalid())?)
                    .map_err(|_| invalid())?;
            let source = config
                .get("marketplaces")
                .and_then(|v| v.get(MARKETPLACE_NAME))
                .map(|entry| {
                    if entry.get("source_type").and_then(toml::Value::as_str) != Some("local") {
                        return Err(invalid());
                    }
                    entry
                        .get("source")
                        .and_then(toml::Value::as_str)
                        .map(PathBuf::from)
                        .ok_or_else(invalid)
                })
                .transpose()?;
            let flag = config
                .get("plugins")
                .and_then(|v| v.get(PLUGIN))
                .and_then(|v| v.get("enabled"))
                .map(|v| v.as_bool().ok_or_else(invalid))
                .transpose()?;
            (source, flag)
        } else {
            let settings: Value = serde_json::from_slice(raw)?;
            let entry = settings["extraKnownMarketplaces"]
                .get(MARKETPLACE_NAME)
                .map(|row| &row["source"]);
            let source = entry
                .map(|entry| {
                    if entry["source"] != "directory" {
                        return Err(invalid());
                    }
                    entry["path"]
                        .as_str()
                        .map(PathBuf::from)
                        .ok_or_else(invalid)
                })
                .transpose()?;
            if self.kind == CliKind::Claude {
                let registry: Value =
                    serde_json::from_slice(contents[1].as_deref().unwrap_or(b"{}"))?;
                if registry.get(MARKETPLACE_NAME).map(|row| &row["source"]) != entry {
                    return Err(invalid());
                }
            }
            let flag = settings["enabledPlugins"]
                .get(PLUGIN)
                .map(|v| v.as_bool().ok_or_else(invalid))
                .transpose()?;
            if self.kind == CliKind::Copilot {
                if let Some(data) = contents[1].as_deref() {
                    let text = std::str::from_utf8(data).map_err(|_| invalid())?;
                    let config: Value =
                        serde_json::from_str(&super::strip_jsonc_line_comments(text))?;
                    if config["installedPlugins"].as_array().is_some_and(|rows| {
                        rows.iter().any(|row| {
                            row["name"] == PLUGIN_NAME
                                && row["marketplace"] == MARKETPLACE_NAME
                                && row["enabled"] != true
                        })
                    }) {
                        return Err(invalid());
                    }
                }
            }
            (source, flag)
        };
        Ok((source, preference))
    }

    async fn plugin(&self) -> io::Result<Installed> {
        let args: &[&str] = if self.kind == CliKind::Codex {
            &[
                "plugin",
                "list",
                "--marketplace",
                MARKETPLACE_NAME,
                "--json",
            ]
        } else {
            &["plugin", "list", "--json"]
        };
        let result: Value = serde_json::from_slice(&self.call(args).await?)?;
        let rows = if self.kind == CliKind::Codex {
            &result["installed"]
        } else {
            &result
        };
        let rows = rows.as_array().ok_or_else(invalid)?;
        let from_catalog = |row: &Value| match self.kind {
            CliKind::Copilot => row["marketplace"] == MARKETPLACE_NAME,
            CliKind::Claude => row["id"]
                .as_str()
                .is_some_and(|id| id.ends_with("@wt-local")),
            CliKind::Codex => row["marketplaceName"] == MARKETPLACE_NAME,
            _ => false,
        };
        let is_ours = |row: &Value| match self.kind {
            CliKind::Copilot => {
                row["name"] == PLUGIN_NAME && row["marketplace"] == MARKETPLACE_NAME
            }
            CliKind::Claude => row["id"] == PLUGIN,
            CliKind::Codex => row["pluginId"] == PLUGIN,
            _ => false,
        };
        if rows.iter().any(|row| from_catalog(row) && !is_ours(row)) {
            return Err(invalid());
        }
        let mut matches = rows.iter().filter(|row| is_ours(row));
        let Some(row) = matches.next() else {
            return Ok(Installed::Missing);
        };
        if matches.next().is_some() || (self.kind == CliKind::Claude && row["scope"] != "user") {
            return Err(invalid());
        }
        if self.kind == CliKind::Copilot
            && (row["source"] != "live"
                || !row["installedFrom"]
                    .as_str()
                    .is_some_and(|path| paths_equivalent(Path::new(path), &self.source)))
        {
            return Err(invalid());
        }
        Ok(if row["enabled"].as_bool().ok_or_else(invalid)? {
            Installed::Enabled
        } else {
            Installed::Disabled
        })
    }

    async fn effective_source_present(&self) -> io::Result<bool> {
        let args: &[&str] = if self.kind == CliKind::Codex {
            &["plugin", "marketplace", "list"]
        } else {
            &["plugin", "marketplace", "list", "--json"]
        };
        let out = self.call(args).await?;
        let path = if self.kind == CliKind::Codex {
            let (registered, path) = super::parse_codex_marketplace_list(
                std::str::from_utf8(&out).map_err(|_| invalid())?,
            );
            if !registered {
                return Ok(false);
            }
            path.ok_or_else(invalid)?
        } else {
            let list: Vec<Value> = serde_json::from_slice(&out)?;
            let mut rows = list.iter().filter(|row| row["name"] == MARKETPLACE_NAME);
            let Some(row) = rows.next() else {
                return Ok(false);
            };
            if rows.next().is_some() || row["managed"].as_bool() == Some(true) {
                return Err(invalid());
            }
            // Copilot versions use either a path field or an object source.
            row["path"]
                .as_str()
                .or_else(|| row["source"]["path"].as_str())
                .or_else(|| {
                    row["source"]
                        .as_str()
                        .and_then(|text| text.strip_prefix("Local: "))
                })
                .ok_or_else(invalid)?
                .to_owned()
        };
        if paths_equivalent(Path::new(&path), &self.source) {
            Ok(true)
        } else {
            Err(invalid())
        }
    }

    async fn assert_source(&self, snapshot: &Snapshot) -> io::Result<()> {
        if self.effective_source_present().await? != snapshot.registered {
            return Err(invalid());
        }
        Ok(())
    }

    async fn unregister(&self, before: &Snapshot) -> io::Result<Snapshot> {
        let args: &[&str] = if self.kind == CliKind::Claude {
            &[
                "plugin",
                "marketplace",
                "remove",
                MARKETPLACE_NAME,
                "--scope",
                "user",
            ]
        } else {
            &["plugin", "marketplace", "remove", MARKETPLACE_NAME]
        };
        self.call(args).await?;
        let after = self.snapshot()?;
        self.assert_source(&after).await?;
        if !after.registered && after.preference == before.preference {
            Ok(after)
        } else {
            Err(invalid())
        }
    }

    async fn register(&self, before: &Snapshot) -> io::Result<Snapshot> {
        let source = self.source.to_str().ok_or_else(invalid)?;
        let args: &[&str] = if self.kind == CliKind::Claude {
            &["plugin", "marketplace", "add", source, "--scope", "user"]
        } else {
            &["plugin", "marketplace", "add", source]
        };
        self.call(args).await?;
        let after = self.snapshot()?;
        self.assert_source(&after).await?;
        if after.registered && after.preference == before.preference {
            Ok(after)
        } else {
            Err(invalid())
        }
    }
}

async fn change_provider(
    path: &Path,
    state: &mut State,
    owner: &Owner,
    kind: CliKind,
    shutdown: bool,
) -> io::Result<()> {
    let key = kind.name();
    if shutdown && state.pending.contains_key(key) {
        return Ok(());
    }
    let profile = active_profile(kind).ok_or_else(invalid)?;
    let root = owner.image.parent().ok_or_else(invalid)?;
    let source = root.join("wt-agent-hooks").join(kind.dir_name());
    // Only the canonical bundle shipped with the verified host may be
    // changed. A manually selected or staged catalog is not this bundle.
    if !super::bundle_manifest_path(kind, &source).is_file() {
        return Ok(());
    }
    let mut provider = Provider {
        kind,
        exe: which::which(kind.name()).map_err(|_| invalid())?,
        profile,
        source: source.clone(),
        #[cfg(test)]
        fixture_env: None,
    };
    if !provider
        .exe
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["exe", "cmd", "bat"]
                .iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        })
    {
        return Ok(());
    }
    if !shutdown {
        if let Some(receipt) = state
            .pending
            .get(key)
            .filter(|receipt| paths_equivalent(&provider.profile, &receipt.profile))
        {
            let (registered, preference) = provider.registration()?;
            if pending_registered_source_needs_refresh(
                kind,
                receipt,
                registered.as_deref(),
                preference,
                &source,
            ) && verified_package_transition(kind, &source, &receipt.source)
            {
                let receipt_allows = |old: &Path| {
                    paths_equivalent(old, &receipt.source)
                        && active_profile(kind)
                            .is_some_and(|profile| paths_equivalent(&profile, &provider.profile))
                        && provider
                            .registration()
                            .is_ok_and(|(_, seen)| seen == preference)
                };
                match kind {
                    CliKind::Copilot => copilot_servicing::repair_locked(receipt_allows).await?,
                    CliKind::Claude | CliKind::Codex => {
                        provider_marketplaces::refresh_locked(kind, receipt_allows).await?
                    }
                    _ => return Err(invalid()),
                };
            }
        }
    }
    let staging = || {
        local_app_data().map(|local| {
            local
                .join("Packages")
                .join(&owner.family)
                .join(r"LocalCache\Local\IntelligentTerminal")
                .join(super::STAGING_SUBDIR)
                .join(kind.dir_name())
        })
    };
    let before = match provider.snapshot() {
        Err(_) if kind == CliKind::Claude => {
            // Existing normal Claude setup may register this exact
            // package-private cache. Never create it here or use an override.
            provider.source = staging().ok_or_else(invalid)?;
            if !super::bundle_manifest_path(kind, &provider.source).is_file() {
                return Ok(());
            }
            provider.snapshot()?
        }
        result => result?,
    };
    provider.assert_source(&before).await?;
    let installed = provider.plugin().await?;
    if shutdown {
        if state.pending.contains_key(key)
            || installed != Installed::Enabled
            || before.preference != Some(true)
            || other_host_exists(owner)
            || provider.snapshot()? != before
        {
            return Ok(());
        }
        state.pending.insert(
            key.to_owned(),
            Receipt {
                profile: provider.profile.clone(),
                source: provider.source.clone(),
                after: None,
                plugin_removal_pending: true,
                unregister_pending: false,
            },
        );
        save(path, state)?;
        if !crate::cli::native_agent::hooks_allowed(kind.name())
            || other_host_exists(owner)
            || provider.snapshot()? != before
        {
            state.pending.remove(key);
            return save(path, state);
        }
        let args: &[&str] = match kind {
            CliKind::Copilot => &["plugin", "uninstall", PLUGIN],
            CliKind::Claude => &["plugin", "uninstall", PLUGIN, "--scope", "user"],
            CliKind::Codex => &["plugin", "remove", PLUGIN],
            _ => return Err(invalid()),
        };
        provider.call(args).await?;
        let after = provider.snapshot()?;
        let expected = if kind == CliKind::Copilot {
            provider.plugin().await? == Installed::Disabled && after.preference == Some(false)
        } else {
            provider.plugin().await? == Installed::Missing && after.preference.is_none()
        };
        if !expected || !after.registered || provider.snapshot()? != after {
            return Err(invalid());
        }
        let receipt = state.pending.get_mut(key).ok_or_else(invalid)?;
        receipt.after = Some(after.clone());
        receipt.plugin_removal_pending = false;
        save(path, state)?;
        // A readback of `plugin()` above rejects any other installed member
        // of this catalog, including user-disabled dependents.
        provider.assert_source(&after).await?;
        if other_host_exists(owner)
            || !crate::cli::native_agent::hooks_allowed(kind.name())
            || provider.snapshot()? != after
        {
            return Ok(());
        }
        state
            .pending
            .get_mut(key)
            .ok_or_else(invalid)?
            .unregister_pending = true;
        save(path, state)?;
        if other_host_exists(owner) || !provider.snapshot().is_ok_and(|seen| seen == after) {
            state
                .pending
                .get_mut(key)
                .ok_or_else(invalid)?
                .unregister_pending = false;
            return save(path, state);
        }
        let absent = provider.unregister(&after).await?;
        let receipt = state.pending.get_mut(key).ok_or_else(invalid)?;
        receipt.after = Some(absent);
        receipt.unregister_pending = false;
        return save(path, state);
    }
    if let Some(receipt) = state
        .pending
        .get(key)
        .filter(|receipt| paths_equivalent(&provider.profile, &receipt.profile))
    {
        if installed == Installed::Enabled && before.registered {
            // A previously interrupted cleanup is settled by affirmative
            // provider readback, not by guessing whether a write happened.
            state.pending.remove(key);
            return save(path, state);
        }
        let same_source = paths_equivalent(&provider.source, &receipt.source);
        let migrated = !same_source
            && before.registered
            && native_post_removal(kind, before.preference, installed)
            && verified_package_transition(kind, &provider.source, &receipt.source);
        if !may_restore(receipt, &before, installed, same_source, migrated)
            && !interrupted_plugin_removal_completed(kind, receipt, &before, installed, same_source)
            && !(receipt.after.is_none()
                && same_source
                && before.registered
                && before.preference == Some(true)
                && installed == Installed::Missing)
        {
            return Ok(());
        }
    } else {
        return Ok(());
    }
    if !crate::cli::native_agent::hooks_allowed(kind.name()) || provider.snapshot()? != before {
        return Ok(());
    }
    if kind == CliKind::Claude {
        provider.source = prepare_claude_receipt_payload(
            &provider.profile,
            &source,
            &provider.source,
            before.registered,
            staging(),
        )?;
        if provider.snapshot()? != before {
            return Ok(());
        }
    }
    let before_install = if before.registered {
        before
    } else {
        if provider.snapshot()? != before {
            return Ok(());
        }
        let registered = provider.register(&before).await?;
        if let Some(receipt) = state
            .pending
            .get_mut(key)
            .filter(|receipt| paths_equivalent(&provider.profile, &receipt.profile))
        {
            receipt.source = provider.source.clone();
            receipt.after = Some(registered.clone());
            receipt.unregister_pending = false;
            save(path, state)?;
        }
        registered
    };
    if !crate::cli::native_agent::hooks_allowed(kind.name())
        || provider.snapshot()? != before_install
    {
        return Ok(());
    }
    let installed = provider.plugin().await?;
    let args: &[&str] = match kind {
        CliKind::Copilot if installed == Installed::Disabled => &["plugin", "enable", PLUGIN],
        CliKind::Copilot => &["plugin", "install", PLUGIN],
        CliKind::Claude => &["plugin", "install", PLUGIN, "--scope", "user"],
        CliKind::Codex => &["plugin", "add", PLUGIN],
        _ => return Err(invalid()),
    };
    if provider.snapshot()? != before_install {
        return Ok(());
    }
    provider.call(args).await?;
    if provider.plugin().await? != Installed::Enabled {
        return Err(invalid());
    }
    if state
        .pending
        .get(key)
        .is_some_and(|receipt| paths_equivalent(&provider.profile, &receipt.profile))
    {
        state.pending.remove(key);
    }
    save(path, state)
}

fn pending_registered_source_needs_refresh(
    kind: CliKind,
    receipt: &Receipt,
    observed_source: Option<&Path>,
    preference: Option<bool>,
    current: &Path,
) -> bool {
    !paths_equivalent(&receipt.source, current)
        && observed_source.is_some_and(|old| paths_equivalent(old, &receipt.source))
        && receipt
            .after
            .as_ref()
            .is_some_and(|after| after.registered && after.preference == preference)
        && match kind {
            CliKind::Copilot => preference == Some(false),
            CliKind::Claude | CliKind::Codex => preference.is_none(),
            _ => false,
        }
}

fn native_post_removal(kind: CliKind, preference: Option<bool>, installed: Installed) -> bool {
    match kind {
        CliKind::Copilot => {
            preference == Some(false)
                && matches!(installed, Installed::Disabled | Installed::Missing)
        }
        CliKind::Claude | CliKind::Codex => preference.is_none() && installed == Installed::Missing,
        _ => false,
    }
}

fn verified_package_transition(kind: CliKind, current: &Path, old: &Path) -> bool {
    let Some(package) = CopilotPackage::registered() else {
        return false;
    };
    let current_package_path = if kind == CliKind::Copilot {
        package.catalog()
    } else {
        package.catalog_for(kind)
    };
    std::env::current_exe().is_ok_and(|image| package.contains_worker(&image))
        && current_package_path
            .as_deref()
            .is_some_and(|path| paths_equivalent(path, current))
        && package.owns_recoverable_catalog(kind, old)
}

fn prepare_claude_receipt_payload(
    profile: &Path,
    current_bundle: &Path,
    verified_source: &Path,
    registered: bool,
    current_stage: Option<PathBuf>,
) -> io::Result<PathBuf> {
    // Keep an already-verified registered source. For an absent catalog,
    // use this package's normal protected-source workaround instead of
    // trusting the previous receipt's payload or an environment override.
    let stage = if registered {
        current_stage.filter(|stage| paths_equivalent(stage, verified_source))
    } else if super::is_under_windows_apps(current_bundle) {
        Some(current_stage.ok_or_else(invalid)?)
    } else {
        None
    };
    super::prepare_claude_payload(profile, current_bundle, stage.as_deref())
        .map(|(target, _)| target.to_path_buf())
}

fn interrupted_plugin_removal_completed(
    kind: CliKind,
    receipt: &Receipt,
    observed: &Snapshot,
    installed: Installed,
    same_source: bool,
) -> bool {
    // A write-ahead intent from a verified enabled install is useful only
    // when the provider now reports its exact native post-removal state.
    // Require the same still-registered source, since unregister cannot
    // start until plugin removal has been confirmed.
    receipt.after.is_none()
        && receipt.plugin_removal_pending
        && same_source
        && observed.registered
        && match kind {
            // Copilot leaves false on uninstall. Without completion readback
            // that is indistinguishable from a newer explicit user opt-out.
            CliKind::Claude | CliKind::Codex => {
                observed.preference.is_none() && installed == Installed::Missing
            }
            _ => false,
        }
}

fn may_restore(
    receipt: &Receipt,
    observed: &Snapshot,
    installed: Installed,
    same_source: bool,
    verified_migration: bool,
) -> bool {
    if installed == Installed::Enabled {
        return false;
    }
    let Some(after) = &receipt.after else {
        return false;
    };
    // A verified absent registration can bind to the current trusted package,
    // including across Dev/Store and version transitions. A present entry
    // can also resume when it now names the verified package catalog and
    // the receipt confirms that plugin cleanup left the old entry registered.
    after.preference == observed.preference
        && (if observed.registered {
            same_source || (after.registered && verified_migration)
        } else {
            !after.registered || receipt.unregister_pending
        })
}

fn process(pid: u32) -> io::Result<Option<Owner>> {
    // SYNCHRONIZE plus QUERY_LIMITED_INFORMATION; never inherit this handle.
    let handle = unsafe { OpenProcess(0x0010_0000 | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    // SAFETY: the successful call transfers one handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let raw = handle.as_raw_handle();
    if unsafe { WaitForSingleObject(raw, 0) } == WAIT_OBJECT_0 {
        return Ok(None);
    }
    let (mut created, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    if unsafe { GetProcessTimes(raw, &mut created, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut family = [0; 256];
    let mut size = family.len() as u32;
    let code = unsafe { GetPackageFamilyName(raw, &mut size, family.as_mut_ptr()) };
    let family = match code {
        0 => String::from_utf16(
            family
                .get(..size.saturating_sub(1) as usize)
                .ok_or_else(invalid)?,
        )
        .map_err(|_| invalid())?,
        15700 => String::new(), // APPMODEL_ERROR_NO_PACKAGE
        ERROR_INSUFFICIENT_BUFFER => return Err(invalid()),
        _ => return Err(io::Error::from_raw_os_error(code as i32)),
    };
    let mut image = vec![0; 32768];
    let mut len = image.len() as u32;
    if unsafe { QueryFullProcessImageNameW(raw, 0, image.as_mut_ptr(), &mut len) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Some(Owner {
        pid,
        start: u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime),
        family,
        image: std::ffi::OsString::from_wide(&image[..len as usize]).into(),
    }))
}

fn processes() -> io::Result<Vec<PROCESSENTRY32W>> {
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(handle.as_raw_handle(), &mut entry) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut rows = vec![entry];
    while unsafe { Process32NextW(handle.as_raw_handle(), &mut entry) } != 0 {
        rows.push(entry);
    }
    Ok(rows)
}

fn other_host_exists(owner: &Owner) -> bool {
    processes().map_or(true, |rows| {
        rows.into_iter().any(|row| {
            let name = String::from_utf16_lossy(&row.szExeFile);
            name.trim_matches('\0')
                .eq_ignore_ascii_case("WindowsTerminal.exe")
                && process(row.th32ProcessID).map_or(true, |p| {
                    p.is_some_and(|p| {
                        (p.pid != owner.pid || p.start != owner.start) && accepted_family(&p.family)
                    })
                })
        })
    })
}

fn validate_owner(state: &State, worker: &Path, pid: u32, start: u64) -> io::Result<(Owner, u64)> {
    let self_pid = std::process::id();
    let parent_matches = processes()?
        .iter()
        .any(|row| row.th32ProcessID == self_pid && row.th32ParentProcessID == pid);
    if !parent_matches {
        return Err(invalid());
    }
    let this = process(self_pid)?.ok_or_else(invalid)?;
    if !accepted_family(&this.family) || start >= this.start {
        return Err(invalid());
    }
    let expected = worker
        .parent()
        .ok_or_else(invalid)?
        .join("WindowsTerminal.exe");
    resolve_owner(state, &this, &expected, pid, start, process(pid)?)
        .map(|owner| (owner, this.start))
}

fn resolve_owner(
    state: &State,
    this: &Owner,
    expected: &Path,
    pid: u32,
    start: u64,
    live: Option<Owner>,
) -> io::Result<Owner> {
    let owner = match live {
        Some(owner) if owner.start == start => owner,
        Some(owner) if owner.start < this.start => return Err(invalid()),
        _ => state
            .owners
            .get(&pid)
            .map(|entry| &entry.owner)
            .filter(|owner| owner.start == start)
            .cloned()
            .unwrap_or_else(|| {
                // The kernel still identifies the launching PID after exit. The
                // packaged child supplies the family and sibling image boundary.
                Owner {
                    pid,
                    start,
                    family: this.family.clone(),
                    image: expected.to_path_buf(),
                }
            }),
    };
    if owner.family.eq_ignore_ascii_case(&this.family) && paths_equivalent(&owner.image, expected) {
        Ok(owner)
    } else {
        Err(invalid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_receipt_recreates_retained_stage_with_current_bundle_and_rejects_legacy_hooks() {
        let root =
            std::env::temp_dir().join(format!("wta-claude-receipt-{}", uuid::Uuid::new_v4()));
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let profile = root.join("profile");
        let staged = root.join("stage");
        let latest = root.join(r"WindowsApps\current-B\wt-agent-hooks\claude");
        let manifest = r"wt-agent-hooks\.claude-plugin\plugin.json";
        for (dir, version) in [(&staged, "1.0.0"), (&latest, "2.0.0")] {
            let file = dir.join(manifest);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(
                file,
                serde_json::json!({"name":PLUGIN_NAME,"version":version}).to_string(),
            )
            .unwrap();
        }
        let receipt = Receipt {
            profile: profile.clone(),
            source: staged.clone(),
            after: Some(Snapshot {
                preference: None,
                registered: false,
            }),
            plugin_removal_pending: false,
            unregister_pending: false,
        };
        let before = receipt.after.as_ref().unwrap();
        assert!(may_restore(
            &receipt,
            before,
            Installed::Missing,
            true,
            false
        ));

        fs::create_dir_all(&profile).unwrap();
        let settings_path = profile.join("settings.json");
        let legacy = serde_json::json!({"hooks":{"SessionStart":[{"hooks":[{"command":"send-event.ps1"}]}]}});
        fs::write(&settings_path, legacy.to_string()).unwrap();
        assert!(prepare_claude_receipt_payload(
            &profile,
            &latest,
            &staged,
            false,
            Some(staged.clone())
        )
        .is_err());
        assert_eq!(
            super::super::copilot_package::read_value(&staged.join(manifest)).unwrap()["version"],
            "1.0.0"
        );
        assert_eq!(
            super::super::copilot_package::read_value(&settings_path),
            Some(legacy)
        );

        fs::remove_file(settings_path).unwrap();
        assert_eq!(
            prepare_claude_receipt_payload(&profile, &latest, &staged, false, Some(staged.clone()))
                .unwrap(),
            staged
        );
        assert_eq!(
            super::super::copilot_package::read_value(&staged.join(manifest)).unwrap()["version"],
            "2.0.0"
        );
    }

    fn owner(pid: u32, start: u64) -> Owner {
        Owner {
            pid,
            start,
            family: OFFICIAL.into(),
            image: r"Q:\WindowsApps\WindowsTerminal.exe".into(),
        }
    }

    #[test]
    fn last_normal_exit_uses_launch_order_not_terminal_creation_order() {
        let mut state = State::default();
        assert!(accept_intent(&mut state, owner(10, 100), 110, false));
        assert!(accept_intent(&mut state, owner(11, 120), 130, false));
        assert!(accept_intent(&mut state, owner(11, 120), 140, true));
        assert!(accept_intent(&mut state, owner(10, 100), 150, true));
        assert!(accept_intent(&mut state, owner(12, 160), 170, false));
        assert!(!accept_intent(&mut state, owner(10, 100), 150, true));
        assert!(!accept_intent(&mut state, owner(11, 120), 180, false));
        assert_eq!(state.owners[&12].launched, 170);
    }

    #[test]
    fn skipped_shutdown_for_a_does_not_discard_delayed_startup_for_b() {
        let mut state = State::default();
        assert!(accept_intent(&mut state, owner(10, 100), 110, false));
        // A's close worker runs first, sees B alive, and does no cleanup.
        assert!(accept_intent(&mut state, owner(10, 100), 150, true));
        assert!(accept_intent(&mut state, owner(11, 120), 130, false));
        assert!(!accept_intent(&mut state, owner(10, 100), 160, false));
        assert!(accept_intent(&mut state, owner(11, 120), 170, true));
        // A reused PID is a new owner; an old worker cannot replace its record.
        assert!(accept_intent(&mut state, owner(10, 180), 190, false));
        assert!(!accept_intent(&mut state, owner(10, 100), 200, true));
    }

    #[test]
    fn verified_parent_does_not_need_to_still_be_alive() {
        let worker = owner(20, 200);
        let expected = worker.image.clone();
        let state = State::default();
        assert_eq!(
            resolve_owner(&state, &worker, &expected, 10, 100, None).unwrap(),
            owner(10, 100)
        );
        assert_eq!(
            resolve_owner(&state, &worker, &expected, 10, 100, Some(owner(10, 100))).unwrap(),
            owner(10, 100)
        );
        assert!(resolve_owner(&state, &worker, &expected, 10, 100, Some(owner(10, 150))).is_err());
        assert_eq!(
            resolve_owner(&state, &worker, &expected, 10, 100, Some(owner(10, 210))).unwrap(),
            owner(10, 100)
        );
    }

    #[test]
    fn host_contract_distinguishes_omitted_and_empty_allowlist() {
        use crate::cli::args::{Cli, Command, HooksAction};
        use clap::Parser;
        let parse = |mode: &str, extra: &[&str]| {
            let mut args = vec![
                "wta",
                "hooks",
                "lifecycle",
                "--action",
                mode,
                "--owner-pid",
                "42",
                "--owner-start",
                "133000000000000000",
            ];
            args.extend_from_slice(extra);
            let cli = Cli::try_parse_from(args).unwrap();
            let Some(Command::Hooks {
                action:
                    HooksAction::Lifecycle {
                        action,
                        owner_pid: 42,
                        owner_start: 133000000000000000,
                        allowed_agent_ids,
                        no_session_management,
                    },
            }) = cli.command
            else {
                panic!("unexpected lifecycle parse")
            };
            assert!(matches!(
                (mode, action),
                ("startup", HookLifecycleAction::Startup)
                    | ("shutdown", HookLifecycleAction::Shutdown)
            ));
            (allowed_agent_ids, no_session_management)
        };
        assert!(host_allows(CliKind::Copilot, &parse("startup", &[]).0));
        let (none, sessions_off) = parse(
            "shutdown",
            &["--allowed-agent-ids=", "--no-session-management"],
        );
        assert!(sessions_off);
        assert!(!host_allows(CliKind::Copilot, &none));
        let (some, sessions_off) = parse("startup", &["--allowed-agent-ids=copilot,codex"]);
        assert!(!sessions_off);
        assert!(host_allows(CliKind::Copilot, &some));
        assert!(host_allows(CliKind::Codex, &some));
        assert!(!host_allows(CliKind::Claude, &some));
    }

    #[test]
    fn ledger_survives_reopen_and_never_promotes_an_interrupted_cleanup() {
        let root =
            std::env::temp_dir().join(format!("wta-lifecycle-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let path = root.join("state-v1.json");
        let mut state = State::default();
        assert!(accept_intent(&mut state, owner(10, 100), 110, true));
        state.pending.insert(
            "claude".into(),
            Receipt {
                profile: "profile".into(),
                source: "source".into(),
                after: None,
                plugin_removal_pending: false,
                unregister_pending: false,
            },
        );
        save(&path, &state).unwrap();
        let mut state = load(&path).unwrap();
        assert!(accept_intent(&mut state, owner(11, 120), 130, false));
        let missing = Snapshot {
            preference: None,
            registered: false,
        };
        assert!(!may_restore(
            &state.pending["claude"],
            &missing,
            Installed::Missing,
            true,
            false
        ));
        state.pending.get_mut("claude").unwrap().after = Some(missing.clone());
        save(&path, &state).unwrap();
        assert!(may_restore(
            &load(&path).unwrap().pending["claude"],
            &missing,
            Installed::Missing,
            false,
            false
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn newer_opt_out_and_interrupted_cleanup_never_restore() {
        let mut receipt = Receipt {
            profile: "profile".into(),
            source: "source".into(),
            after: None,
            plugin_removal_pending: true,
            unregister_pending: false,
        };
        let absent = Snapshot {
            preference: None,
            registered: false,
        };
        let removed = Snapshot {
            preference: None,
            registered: true,
        };
        assert!(interrupted_plugin_removal_completed(
            CliKind::Claude,
            &receipt,
            &removed,
            Installed::Missing,
            true
        ));
        assert!(!interrupted_plugin_removal_completed(
            CliKind::Claude,
            &receipt,
            &removed,
            Installed::Missing,
            false
        ));
        let opted_out = Snapshot {
            preference: Some(false),
            registered: true,
        };
        assert!(!interrupted_plugin_removal_completed(
            CliKind::Copilot,
            &receipt,
            &opted_out,
            Installed::Disabled,
            true
        ));
        assert!(!may_restore(
            &receipt,
            &absent,
            Installed::Missing,
            true,
            false
        ));
        receipt.after = Some(absent.clone());
        assert!(may_restore(
            &receipt,
            &absent,
            Installed::Missing,
            false,
            false
        ));
        assert!(!may_restore(
            &receipt,
            &absent,
            Installed::Enabled,
            true,
            false
        ));
        let opted_out = Snapshot {
            preference: Some(false),
            registered: true,
        };
        assert!(!may_restore(
            &receipt,
            &opted_out,
            Installed::Disabled,
            true,
            false
        ));
        receipt.after = Some(Snapshot {
            preference: None,
            registered: true,
        });
        assert!(!may_restore(
            &receipt,
            &absent,
            Installed::Missing,
            false,
            false
        ));
        receipt.unregister_pending = true;
        assert!(may_restore(
            &receipt,
            &absent,
            Installed::Missing,
            false,
            false
        ));
        assert!(!may_restore(
            &receipt,
            &opted_out,
            Installed::Disabled,
            false,
            false
        ));
    }

    #[tokio::test]
    #[ignore = "requires installed native Copilot at WTA_FIXTURE_COPILOT_EXE"]
    async fn real_provider_removes_catalog_and_restores_it_from_confirmed_absence() {
        let exe = PathBuf::from(std::env::var_os("WTA_FIXTURE_COPILOT_EXE").unwrap());
        assert!(exe.is_absolute() && exe.is_file());
        let root =
            std::env::temp_dir().join(format!("wta-lifecycle-provider-{}", uuid::Uuid::new_v4()));
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let mut env = BTreeMap::new();
        for key in ["SystemRoot", "WINDIR", "ComSpec", "PATH"] {
            if let Some(value) = std::env::var_os(key) {
                env.insert(key.into(), value);
            }
        }
        for key in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "COPILOT_HOME",
            "COPILOT_CACHE_HOME",
            "TEMP",
            "TMP",
        ] {
            let path = root.join(key);
            fs::create_dir_all(&path).unwrap();
            env.insert(key.into(), path.into_os_string());
        }
        for key in ["HTTP_PROXY", "HTTPS_PROXY"] {
            env.insert(key.into(), "http://127.0.0.1:1".into());
        }
        let make_catalog = |dir: &str, name: &str| {
            let source = root.join(dir);
            fs::create_dir_all(source.join(".github/plugin")).unwrap();
            fs::create_dir_all(source.join(PLUGIN_NAME)).unwrap();
            fs::write(source.join(".github/plugin/marketplace.json"), serde_json::json!({
                "name":name, "owner":{"name":"Fixture"}, "plugins":[{"name":PLUGIN_NAME,"source":"./wt-agent-hooks","description":"No hooks"}]
            }).to_string()).unwrap();
            fs::write(
                source.join(PLUGIN_NAME).join("plugin.json"),
                serde_json::json!({"name":PLUGIN_NAME,"version":"1.0.0","description":"No hooks"})
                    .to_string(),
            )
            .unwrap();
            source
        };
        let provider = Provider {
            kind: CliKind::Copilot,
            exe,
            profile: root.join("COPILOT_HOME"),
            source: make_catalog("owned", MARKETPLACE_NAME),
            fixture_env: Some(env),
        };
        let sibling = make_catalog("sibling", "fixture-sibling");
        tokio::time::timeout(Duration::from_secs(60), async {
            provider
                .call(&["plugin", "marketplace", "add", sibling.to_str().unwrap()])
                .await
                .unwrap();
            let initially_absent = provider.snapshot().unwrap();
            assert!(!initially_absent.registered);
            let registered = provider.register(&initially_absent).await.unwrap();
            assert!(registered.registered);
            provider.call(&["plugin", "install", PLUGIN]).await.unwrap();
            assert!(provider.plugin().await.unwrap() == Installed::Enabled);
            provider
                .call(&["plugin", "uninstall", PLUGIN])
                .await
                .unwrap();
            let disabled = provider.snapshot().unwrap();
            assert_eq!(disabled.preference, Some(false));
            let absent = provider.unregister(&disabled).await.unwrap();
            assert!(!absent.registered);
            assert!(!provider.effective_source_present().await.unwrap());
            assert_eq!(absent.preference, Some(false));
            let receipt = Receipt {
                profile: provider.profile.clone(),
                source: provider.source.clone(),
                after: Some(absent.clone()),
                plugin_removal_pending: false,
                unregister_pending: false,
            };
            let extra = make_catalog("new-sibling", "fixture-new-sibling");
            provider
                .call(&["plugin", "marketplace", "add", extra.to_str().unwrap()])
                .await
                .unwrap();
            let upgraded = Provider {
                source: make_catalog("upgraded", MARKETPLACE_NAME),
                ..provider
            };
            assert!(may_restore(
                &receipt,
                &upgraded.snapshot().unwrap(),
                Installed::Missing,
                false,
                false,
            ));
            upgraded
                .register(&upgraded.snapshot().unwrap())
                .await
                .unwrap();
            upgraded.call(&["plugin", "enable", PLUGIN]).await.unwrap();
            assert!(upgraded.plugin().await.unwrap() == Installed::Enabled);

            // Partial cleanup: uninstall confirmed, but A is still registered
            // when the app upgrade has already deleted its payload.
            upgraded
                .call(&["plugin", "uninstall", PLUGIN])
                .await
                .unwrap();
            let after = upgraded.snapshot().unwrap();
            assert!(after.registered);
            assert_eq!(after.preference, Some(false));
            let receipt = Receipt {
                profile: upgraded.profile.clone(),
                source: upgraded.source.clone(),
                after: Some(after),
                plugin_removal_pending: false,
                unregister_pending: false,
            };
            fs::remove_dir_all(&upgraded.source).unwrap();
            let upgraded = Provider {
                source: make_catalog("new-current", MARKETPLACE_NAME),
                ..upgraded
            };
            assert!(upgraded.snapshot().is_err());
            let (registered, preference) = upgraded.registration().unwrap();
            let needs_refresh = |source, preference| {
                pending_registered_source_needs_refresh(
                    CliKind::Copilot,
                    &receipt,
                    source,
                    preference,
                    &upgraded.source,
                )
            };
            assert!(needs_refresh(registered.as_deref(), preference));
            assert!(!needs_refresh(Some(&sibling), preference));
            assert!(!needs_refresh(registered.as_deref(), None));
            let settings = upgraded.profile.join("settings.json");
            let raw = super::super::copilot_package::read_value(&settings).unwrap();
            let initial = raw["extraKnownMarketplaces"].as_object().unwrap();
            let mut command = Command::new(&upgraded.exe);
            command
                .env_clear()
                .envs(upgraded.fixture_env.as_ref().unwrap())
                .current_dir(&upgraded.source);
            assert!(copilot_servicing::repair_with_provider(
                command,
                &settings,
                &upgraded.source,
                initial,
                |old| paths_equivalent(old, &receipt.source),
                || true,
            )
            .await
            .unwrap());
            let observed = upgraded.snapshot().unwrap();
            upgraded.assert_source(&observed).await.unwrap();
            let installed = upgraded.plugin().await.unwrap();
            assert!(native_post_removal(
                CliKind::Copilot,
                observed.preference,
                installed
            ));
            assert!(!may_restore(&receipt, &observed, installed, false, false));
            assert!(may_restore(&receipt, &observed, installed, false, true));
            assert!(!may_restore(
                &receipt,
                &Snapshot {
                    preference: None,
                    registered: true
                },
                installed,
                false,
                true,
            ));
            upgraded.call(&["plugin", "enable", PLUGIN]).await.unwrap();
            assert!(upgraded.plugin().await.unwrap() == Installed::Enabled);
            let listings = upgraded
                .call(&["plugin", "marketplace", "list", "--json"])
                .await
                .unwrap();
            assert!(String::from_utf8_lossy(&listings).contains("fixture-sibling"));
            assert!(String::from_utf8_lossy(&listings).contains("fixture-new-sibling"));
        })
        .await
        .unwrap();
    }
}
