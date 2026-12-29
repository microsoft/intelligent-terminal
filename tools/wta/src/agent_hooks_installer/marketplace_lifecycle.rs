// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! One-shot hook lifecycle. Only an owned, dependent-free marketplace may
//! be unregistered; restoring it requires a confirmed cleanup receipt.

use std::{
    collections::BTreeMap,
    fs, io,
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
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Globalization::{CompareStringOrdinal, CSTR_EQUAL},
    Security::{EqualSid, IsValidSid, PSID},
    Storage::Packaging::Appx::GetPackageFamilyName,
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        },
        Threading::{
            GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        },
    },
};

use super::{
    copilot_package::{local_app_data, read_bounded, read_copilot_settings, CopilotPackage},
    copilot_servicing, normalized_path_components, paths_equivalent, provider_marketplaces,
    try_hook_mutation_mutex, CliKind, HookMutationMutex, MARKETPLACE_NAME, PLUGIN_NAME,
};
use crate::{cli::args::HookLifecycleAction, protocol::acp::process::ProcessJob};

mod servicing;
pub(crate) use servicing::prepare_servicing;

const KINDS: [CliKind; 3] = [CliKind::Copilot, CliKind::Claude, CliKind::Codex];
const OFFICIAL: &str = "Microsoft.IntelligentTerminal_8wekyb3d8bbwe";
const DEV: &str = "IntelligentTerminal_rd9vj3e6a2mbr";
const HOST_FAMILIES: [&str; 2] = [OFFICIAL, DEV];
const LIMIT: u64 = 4 * 1024 * 1024;
const BUDGET: Duration = Duration::from_secs(12);
const LOCK_RETRY: Duration = Duration::from_millis(30);
const HOST_EXIT_RETRY: Duration = Duration::from_millis(150);

async fn acquire_for_lifecycle<T>(
    action: HookLifecycleAction,
    started: Instant,
    mut try_acquire: impl FnMut() -> Option<T>,
) -> Option<(T, Instant)> {
    // Shutdown keeps its original total cap. Startup can wait through one
    // cleanup plus scheduling slack without spending its own repair budget.
    let wait_until = match action {
        HookLifecycleAction::Startup => started + BUDGET + Duration::from_secs(1),
        HookLifecycleAction::Shutdown => started + BUDGET,
    };
    while Instant::now() < wait_until {
        if let Some(locks) = try_acquire() {
            let deadline = match action {
                HookLifecycleAction::Startup => Instant::now() + BUDGET,
                HookLifecycleAction::Shutdown => wait_until,
            };
            return Some((locks, deadline));
        }
        tokio::time::sleep_until(wait_until.min(Instant::now() + LOCK_RETRY)).await;
    }
    None
}

async fn acquire_initial_locks<T>(
    action: HookLifecycleAction,
    started: Instant,
    try_acquire: impl FnMut() -> Option<T>,
    sessions_enabled: impl FnOnce() -> bool,
) -> Option<(T, Instant, bool)> {
    let (locks, deadline) = acquire_for_lifecycle(action, started, try_acquire).await?;
    // The startup snapshot may predate a settings commit while we waited.
    let startup_sessions_off =
        matches!(action, HookLifecycleAction::Startup) && !sessions_enabled();
    Some((locks, deadline, startup_sessions_off))
}

async fn wait_for_last_exit<T>(
    started: Instant,
    mut locks: T,
    mut try_acquire: impl FnMut() -> Option<T>,
    sessions_enabled: impl Fn() -> bool,
    mut recheck: impl FnMut() -> io::Result<Option<bool>>,
) -> io::Result<Option<(T, Instant)>> {
    let deadline = started + BUDGET;
    while Instant::now() < deadline && sessions_enabled() {
        match recheck()? {
            Some(false) => return Ok(Some((locks, deadline))),
            None => return Ok(None), // This shutdown intent no longer owns the work.
            Some(true) => {}
        }
        drop(locks);
        tokio::time::sleep_until(deadline.min(Instant::now() + HOST_EXIT_RETRY)).await;
        let Some((reacquired, _)) =
            acquire_for_lifecycle(HookLifecycleAction::Shutdown, started, &mut try_acquire).await
        else {
            return Ok(None);
        };
        locks = reacquired;
    }
    Ok(None)
}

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

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
struct Snapshot {
    preference: Option<bool>,
    registered: bool,
    #[serde(default)]
    copilot_copied_opt_out: bool,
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
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    servicing: BTreeMap<String, servicing::Attempt>,
}

fn receipt_key(kind: CliKind, profile: &Path) -> String {
    format!(
        "{}:{}",
        kind.name(),
        normalized_path_components(profile).join(r"\")
    )
}

impl State {
    fn receipt_key(&self, kind: CliKind, profile: &Path) -> String {
        // Older ledgers stored one receipt under the bare provider name.
        let legacy = kind.name();
        if self
            .pending
            .get(legacy)
            .is_some_and(|r| paths_equivalent(&r.profile, profile))
        {
            legacy.to_owned()
        } else {
            receipt_key(kind, profile)
        }
    }
}

fn accepted_family(family: &str) -> bool {
    HOST_FAMILIES
        .iter()
        .any(|accepted| family.eq_ignore_ascii_case(accepted))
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

fn try_lifecycle_locks(path: &Path) -> Option<(HookMutationMutex, fs::File)> {
    let mutex = try_hook_mutation_mutex()?;
    let lease = try_lease(path).ok()?;
    Some((mutex, lease))
}

fn load(path: &Path) -> io::Result<State> {
    match read_bounded(path)? {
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
    settings_path: Option<&Path>,
    host_settings_path: Option<&Path>,
) -> Option<u64> {
    crate::protocol::acp::process::configure_child_error_reporting();
    match run_inner(
        action,
        pid,
        start,
        allowed,
        sessions_off,
        settings_path,
        host_settings_path,
    ) {
        Ok(launched) => launched,
        Err(error) => {
            tracing::debug!(target: "agent_hooks", reason = ?error.kind(), "hook lifecycle skipped or incomplete");
            None
        }
    }
}

fn run_inner(
    action: HookLifecycleAction,
    pid: u32,
    start: u64,
    allowed: &[String],
    sessions_off: bool,
    settings_path: Option<&Path>,
    host_settings_path: Option<&Path>,
) -> io::Result<Option<u64>> {
    let started = Instant::now();
    let shutting_down = matches!(action, HookLifecycleAction::Shutdown);
    if settings_path.is_some_and(|path| shutting_down || sessions_off || !path.is_absolute())
        || host_settings_path.is_some_and(|path| !path.is_absolute())
    {
        return Err(invalid());
    }
    let enabling_sessions = settings_path.is_some();
    let cleanup_allowed = || shutdown_sessions_enabled(sessions_off, host_settings_path);
    let sessions_enabled =
        || startup_sessions_enabled(sessions_off, host_settings_path.or(settings_path));
    let startup_active = || !enabling_sessions || sessions_enabled();
    let normal_startup_enabled = || enabling_sessions || sessions_enabled();
    // A cross-session file lease protects the ledger. Take the normal WTA
    // mutation lock as well before touching any provider.
    let state_path = state_path().ok_or_else(invalid)?;
    fs::create_dir_all(state_path.parent().ok_or_else(invalid)?)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let try_acquire = || try_lifecycle_locks(&state_path);
    let Some((locks, deadline, startup_sessions_off)) = runtime.block_on(acquire_initial_locks(
        action,
        started,
        try_acquire,
        normal_startup_enabled,
    )) else {
        return Ok(None);
    };
    let mut state = load(&state_path)?;
    let worker = std::env::current_exe()?;
    let (identity, launched) = validate_owner(&state, &worker, pid, start)?;
    if !startup_active() {
        return Ok(None);
    }
    if !accept_intent(&mut state, identity.clone(), launched, shutting_down) {
        // A newer startup (for example, another window enabling Sessions)
        // may already have completed recovery under these same locks.
        return Ok((!shutting_down
            && sessions_enabled()
            && has_live_startup_intent(&state, pid, start, launched))
        .then_some(launched));
    }
    save(&state_path, &state)?;
    let (_locks, deadline) = if shutting_down {
        // Concurrent hosts may both still be in teardown. Release both
        // locks while waiting so another worker can record its intent.
        let Some(ready) = runtime.block_on(wait_for_last_exit(
            started,
            locks,
            try_acquire,
            cleanup_allowed,
            || {
                state = load(&state_path)?;
                if !state.owners.get(&identity.pid).is_some_and(|entry| {
                    entry.owner == identity && entry.launched == launched && entry.shutdown
                }) {
                    return Ok(None);
                }
                Ok(Some(other_host_exists(&identity)))
            },
        ))?
        else {
            return Ok(None);
        };
        ready
    } else {
        (locks, deadline)
    };
    runtime.block_on(async {
        if !shutting_down && is_allowed(CliKind::Copilot, allowed) {
            if !timeout_at(
                deadline,
                servicing::reconcile(&state_path, &mut state, &identity),
            )
            .await
            .is_ok_and(|result| result.is_ok())
            {
                // An incomplete receipt adoption is not permission to
                // restore. Continue ordinary startup from the durable state.
                if let Ok(saved) = load(&state_path) {
                    state = saved;
                } else {
                    return;
                }
            }
        }
        let work = if shutting_down {
            KINDS
                .into_iter()
                .map(|kind| (kind, Work::Change(Change::Cleanup)))
                .collect()
        } else {
            startup_work(startup_sessions_off, enabling_sessions, |kind| {
                has_pending_for_active_profile(&state, kind)
            })
        };
        run_work(
            work,
            deadline,
            || {
                if shutting_down {
                    cleanup_allowed()
                } else {
                    startup_active()
                }
            },
            normal_startup_enabled,
            |kind| is_allowed(kind, allowed),
            async |kind, work| {
                let permitted = || {
                    is_allowed(kind, allowed)
                        && (!shutting_down || cleanup_allowed())
                        && (!(enabling_sessions || work.requires_sessions()) || sessions_enabled())
                };
                match work {
                    Work::Change(change) => {
                        change_provider(&state_path, &mut state, &identity, kind, change, permitted)
                            .await
                    }
                    Work::Repair => repair_existing_source(kind, |_| permitted())
                        .await
                        .map(|_| ()),
                    Work::Setup => {
                        super::reconcile_detached_provider_locked(
                            kind,
                            deadline.into_std(),
                            permitted,
                        );
                        Ok(())
                    }
                }
            },
        )
        .await;
    });
    Ok((!shutting_down && sessions_enabled()).then_some(launched))
}

fn has_live_startup_intent(state: &State, pid: u32, start: u64, not_before: u64) -> bool {
    state.owners.get(&pid).is_some_and(|intent| {
        intent.owner.start == start && intent.launched >= not_before && !intent.shutdown
    })
}

fn startup_sessions_enabled(sessions_off: bool, settings_path: Option<&Path>) -> bool {
    !sessions_off
        && settings_path.is_none_or(super::restore_process::reconciliation_sessions_enabled)
}

fn shutdown_sessions_enabled(sessions_off: bool, settings_path: Option<&Path>) -> bool {
    // The teardown snapshot can be stale when another host has saved Sessions off.
    !sessions_off
        && settings_path.is_some_and(super::restore_process::reconciliation_sessions_enabled)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Work {
    Change(Change),
    Repair,
    Setup,
}

impl Work {
    fn requires_sessions(self) -> bool {
        matches!(self, Self::Change(Change::Restore) | Self::Setup)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Change {
    Cleanup,
    Restore,
    RepairReceipt,
}

fn startup_work(
    sessions_off: bool,
    enabling_sessions: bool,
    has_receipt: impl Fn(CliKind) -> bool,
) -> Vec<(CliKind, Work)> {
    let kinds: &[CliKind] = if enabling_sessions {
        CliKind::ALL
    } else {
        &KINDS
    };
    let (receipts, ordinary): (Vec<_>, Vec<_>) = kinds
        .iter()
        .copied()
        .partition(|kind| KINDS.contains(kind) && has_receipt(*kind));
    let mut work = Vec::new();
    // Give receipts the first opportunity to use the shared deadline.
    let change = if sessions_off {
        Change::RepairReceipt
    } else {
        Change::Restore
    };
    work.extend(
        receipts
            .into_iter()
            .map(|kind| (kind, Work::Change(change))),
    );
    if !enabling_sessions {
        // Normal startup must service existing sources even with Sessions off:
        // the master's nonblocking repair may have lost the mutation lock.
        work.extend(ordinary.iter().copied().map(|kind| (kind, Work::Repair)));
    }
    if !sessions_off {
        for kind in ordinary {
            if enabling_sessions && KINDS.contains(&kind) {
                work.push((kind, Work::Repair));
            }
            work.push((kind, Work::Setup));
        }
    }
    work
}

async fn run_work(
    work: Vec<(CliKind, Work)>,
    deadline: Instant,
    active: impl Fn() -> bool,
    normal_startup_enabled: impl Fn() -> bool,
    allowed: impl Fn(CliKind) -> bool,
    mut perform: impl std::ops::AsyncFnMut(CliKind, Work) -> io::Result<()>,
) {
    for (kind, work) in work.into_iter().filter(|(kind, _)| allowed(*kind)) {
        if Instant::now() >= deadline || !active() {
            break;
        }
        let work = if work.requires_sessions() && !normal_startup_enabled() {
            match work {
                Work::Change(Change::Restore) => Work::Change(Change::RepairReceipt),
                _ => continue,
            }
        } else {
            work
        };
        match timeout_at(deadline, perform(kind, work)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::debug!(target: "agent_hooks", cli = kind.name(), ?work, reason = ?error.kind(), "provider lifecycle not completed")
            }
            Err(_) => break,
        }
    }
}

async fn repair_existing_source(
    kind: CliKind,
    allowed: impl Fn(&Path) -> bool,
) -> io::Result<bool> {
    match kind {
        CliKind::Copilot => copilot_servicing::repair_locked(allowed).await,
        CliKind::Claude | CliKind::Codex => {
            provider_marketplaces::refresh_locked(kind, allowed).await
        }
        _ => Err(invalid()),
    }
}

pub(super) fn refresh_standalone(kind: CliKind, cancel: Option<tokio::sync::watch::Receiver<()>>) {
    match refresh_standalone_inner(kind, cancel) {
        Ok(true) => {
            tracing::info!(target: "agent_hooks", cli = kind.name(), "refreshed the packaged marketplace source")
        }
        Ok(false) => {}
        Err(error) => {
            tracing::debug!(target: "agent_hooks", cli = kind.name(), reason = ?error.kind(), "marketplace servicing did not complete")
        }
    }
}

fn refresh_standalone_inner(
    kind: CliKind,
    cancel: Option<tokio::sync::watch::Receiver<()>>,
) -> io::Result<bool> {
    let Some(package) = CopilotPackage::registered() else {
        return Ok(false);
    };
    if !package.contains_worker(&std::env::current_exe()?) {
        return Ok(false);
    }
    let (Some(profile), Some(source)) = (active_profile(kind), package_catalog(&package, kind))
    else {
        return Ok(false);
    };
    // Standalone repair never waits or falls back to a provider write without
    // the receipt ledger.
    let path = state_path().ok_or_else(invalid)?;
    fs::create_dir_all(path.parent().ok_or_else(invalid)?)?;
    let Some(_locks) = try_lifecycle_locks(&path) else {
        return Ok(false);
    };
    let mut state = load(&path)?;
    let Ok(exe) = which::which(kind.name()) else {
        return Ok(false);
    };
    let provider = Provider {
        kind,
        exe,
        profile,
        source,
        #[cfg(test)]
        fixture_env: None,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(copilot_servicing::until_cancelled(
        cancel,
        repair_standalone_source(
            &path,
            &mut state,
            &provider,
            || {
                is_allowed(kind, &[])
                    && active_profile(kind)
                        .is_some_and(|profile| paths_equivalent(&profile, &provider.profile))
            },
            |old| verified_package_transition(kind, &provider.source, old),
            async |allowed| repair_existing_source(kind, allowed).await,
        ),
    ))
}

async fn repair_standalone_source(
    path: &Path,
    state: &mut State,
    provider: &Provider,
    permitted: impl Fn() -> bool,
    verified_transition: impl FnOnce(&Path) -> bool,
    repair: impl AsyncFnOnce(&dyn Fn(&Path) -> bool) -> io::Result<bool>,
) -> io::Result<bool> {
    let key = state.receipt_key(provider.kind, &provider.profile);
    if state.pending.contains_key(&key) {
        repair_receipted_source(
            path,
            state,
            &key,
            provider,
            permitted,
            verified_transition,
            repair,
        )
        .await
    } else {
        repair(&|_| permitted()).await
    }
}

fn accept_intent(state: &mut State, owner: Owner, launched: u64, shutdown: bool) -> bool {
    if state.owners.get(&owner.pid).is_some_and(|entry| {
        // A Sessions-enable callback can launch after teardown has dispatched
        // its worker. Shutdown still ends this host generation.
        entry.owner.start > owner.start
            || (entry.owner.start == owner.start
                && (entry.shutdown || (!shutdown && launched <= entry.launched)))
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
    match active_profile(kind) {
        Some(profile) => state
            .pending
            .contains_key(&state.receipt_key(kind, &profile)),
        None => state.pending.keys().any(|key| {
            key.split_once(':')
                .map_or(key.as_str(), |(provider, _)| provider)
                == kind.name()
        }),
    }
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

fn codex_has_sibling(config: &toml::Table) -> io::Result<bool> {
    let Some(plugins) = config.get("plugins") else {
        return Ok(false);
    };
    let plugins = plugins.as_table().ok_or_else(invalid)?;
    Ok(plugins.keys().any(|id| {
        id != PLUGIN
            && id
                .rsplit_once('@')
                .is_some_and(|(_, marketplace)| marketplace == MARKETPLACE_NAME)
    }))
}

fn copilot_force_inventory_is_safe(settings: &Value, legacy: &Value) -> bool {
    fn belongs_to_local(id: &str) -> bool {
        id.rsplit_once('@')
            .is_some_and(|(_, marketplace)| marketplace.eq_ignore_ascii_case(MARKETPLACE_NAME))
    }

    // With no catalog, the CLI cannot enumerate live dependents. Force can
    // erase enabled siblings, so even a disabled or ambiguous sibling blocks
    // removal. A legacy registration or copied install is not ours to remove.
    [settings, legacy].into_iter().all(|config| {
        config.is_object()
            && config.get("enabledPlugins").is_none_or(|entries| {
                entries.as_object().is_some_and(|entries| {
                    entries
                        .keys()
                        .all(|id| id == PLUGIN || !belongs_to_local(id))
                })
            })
            && config.get("installedPlugins").is_none_or(|rows| {
                rows.as_array().is_some_and(|rows| {
                    rows.iter().all(|row| {
                        row["marketplace"]
                            .as_str()
                            .is_some_and(|name| !name.eq_ignore_ascii_case(MARKETPLACE_NAME))
                    })
                })
            })
    }) && legacy
        .get("enabledPlugins")
        .is_none_or(|entries| entries.get(PLUGIN).is_none())
        && legacy.get("extraKnownMarketplaces").is_none_or(|entries| {
            entries.as_object().is_some_and(|entries| {
                entries
                    .keys()
                    .all(|name| !name.eq_ignore_ascii_case(MARKETPLACE_NAME))
            })
        })
        && settings["extraKnownMarketplaces"]
            .as_object()
            .is_some_and(|entries| {
                entries.keys().all(|name| {
                    name == MARKETPLACE_NAME || !name.eq_ignore_ascii_case(MARKETPLACE_NAME)
                })
            })
}

fn copilot_force_expected(mut settings: Value, enabled: bool) -> io::Result<Value> {
    settings["extraKnownMarketplaces"]
        .as_object_mut()
        .ok_or_else(invalid)?
        .remove(MARKETPLACE_NAME);
    if enabled {
        settings["enabledPlugins"]
            .as_object_mut()
            .ok_or_else(invalid)?
            .remove(PLUGIN);
    }
    Ok(settings)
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
        self.call_from(&self.source, args).await
    }

    async fn call_from(&self, cwd: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
        let mut cmd = Command::new(&self.exe);
        #[cfg(test)]
        if let Some(env) = &self.fixture_env {
            cmd.env_clear().envs(env);
        }
        cmd.current_dir(cwd)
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
        self.snapshot_with_dependency_check(false)
    }

    fn snapshot_with_dependency_check(
        &self,
        check_persisted_dependents: bool,
    ) -> io::Result<Snapshot> {
        let catalog_path = self.source.join(match self.kind {
            CliKind::Copilot => r".github\plugin\marketplace.json",
            CliKind::Claude => r".claude-plugin\marketplace.json",
            CliKind::Codex => r".agents\plugins\marketplace.json",
            _ => return Err(invalid()),
        });
        let manifest = read_bounded(&catalog_path)?.ok_or_else(invalid)?;
        let catalog: Value = serde_json::from_slice(&manifest)?;
        if catalog["name"] != MARKETPLACE_NAME
            || !matches!(catalog["plugins"].as_array().map(Vec::as_slice), Some([plugin]) if plugin["name"] == PLUGIN_NAME)
        {
            return Err(invalid());
        }
        let (source, snapshot) = self.registration(check_persisted_dependents)?;
        if source
            .as_deref()
            .is_some_and(|source| !paths_equivalent(source, &self.source))
        {
            return Err(invalid());
        }
        Ok(snapshot)
    }

    fn copilot_copied_opt_out(&self) -> io::Result<bool> {
        if self.kind != CliKind::Copilot {
            return Ok(false);
        }
        Ok(
            read_copilot_settings(&self.profile.join("config.json"))?.is_some_and(|config| {
                config["installedPlugins"].as_array().is_some_and(|rows| {
                    rows.iter().any(|row| {
                        row["name"] == PLUGIN_NAME
                            && row["marketplace"] == MARKETPLACE_NAME
                            && row["enabled"] != true
                    })
                })
            }),
        )
    }

    fn can_begin_cleanup(&self, before: &Snapshot, installed: Installed) -> bool {
        before.registered
            && before.preference == Some(true)
            && installed == Installed::Enabled
            && (!before.copilot_copied_opt_out
                || super::copilot_live_registration(super::copilot_marketplace_info_in(
                    &self.profile,
                ))
                .is_some_and(|(dir, _)| paths_equivalent(&dir, &self.source)))
    }

    /// Settings-only readback for validating a stale registration before
    /// source repair. In particular it never reads the old catalog's files.
    fn registration(
        &self,
        check_persisted_dependents: bool,
    ) -> io::Result<(Option<PathBuf>, Snapshot)> {
        let settings_path = self.profile.join("settings.json");
        let (source, preference) = if self.kind == CliKind::Codex {
            let raw = read_bounded(&self.profile.join("config.toml"))?.unwrap_or_default();
            let config: toml::Table =
                toml::from_str(std::str::from_utf8(&raw).map_err(|_| invalid())?)
                    .map_err(|_| invalid())?;
            if check_persisted_dependents && codex_has_sibling(&config)? {
                return Err(invalid());
            }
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
            let settings: Value = match self.kind {
                CliKind::Copilot => read_copilot_settings(&settings_path)?.unwrap_or_default(),
                CliKind::Claude => serde_json::from_slice(
                    read_bounded(&settings_path)?.as_deref().unwrap_or(b"{}"),
                )?,
                _ => return Err(invalid()),
            };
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
                let raw = read_bounded(&self.profile.join(r"plugins\known_marketplaces.json"))?;
                let registry: Value = serde_json::from_slice(raw.as_deref().unwrap_or(b"{}"))?;
                if registry.get(MARKETPLACE_NAME).map(|row| &row["source"]) != entry {
                    return Err(invalid());
                }
            }
            let flag = settings["enabledPlugins"]
                .get(PLUGIN)
                .map(|v| v.as_bool().ok_or_else(invalid))
                .transpose()?;
            (source, flag)
        };
        let snapshot = Snapshot {
            preference,
            registered: source.is_some(),
            copilot_copied_opt_out: self.copilot_copied_opt_out()?,
        };
        Ok((source, snapshot))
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
        self.effective_source_present_from(&self.source).await
    }

    async fn effective_source_present_from(&self, cwd: &Path) -> io::Result<bool> {
        let args: &[&str] = if self.kind == CliKind::Codex {
            &["plugin", "marketplace", "list"]
        } else {
            &["plugin", "marketplace", "list", "--json"]
        };
        let out = self.call_from(cwd, args).await?;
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
        if !after.registered && after.has_same_preferences(before) {
            Ok(after)
        } else {
            Err(invalid())
        }
    }

    fn copilot_catalog_is_gone(&self) -> bool {
        // Loss of the directory itself, not malformed catalog content,
        // denied access or an unsupported provider.
        self.kind == CliKind::Copilot
            && self
                .source
                .symlink_metadata()
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
    }

    /// Only called after native readback verified this exact owned registration
    /// while its single-plugin catalog was still readable.
    async fn force_unregister_lost_copilot_catalog(
        &self,
        verified: &Snapshot,
        permitted: impl Fn() -> bool,
    ) -> io::Result<Snapshot> {
        let inventory = || {
            let settings =
                read_copilot_settings(&self.profile.join("settings.json"))?.ok_or_else(invalid)?;
            let legacy = read_copilot_settings(&self.profile.join("config.json"))?
                .unwrap_or_else(|| serde_json::json!({}));
            Ok::<_, io::Error>((settings, legacy))
        };
        if !self.copilot_catalog_is_gone()
            || !permitted()
            || !verified.registered
            || verified.preference.is_none()
        {
            return Err(invalid());
        }
        let (settings, legacy) = inventory()?;
        let (source, observed) = self.registration(false)?;
        if observed != *verified
            || !source.is_some_and(|source| paths_equivalent(&source, &self.source))
            || !copilot_force_inventory_is_safe(&settings, &legacy)
            || !self.effective_source_present_from(&self.profile).await?
            || !self.copilot_catalog_is_gone()
            || inventory()? != (settings.clone(), legacy.clone())
            || !permitted()
        {
            return Err(invalid());
        }
        // The lease serializes WTA workers, not direct provider writes.
        // Copilot has no compare-and-remove option, so keep the exact
        // registration and inventory checks immediately before invocation.
        self.call_from(
            &self.profile,
            &[
                "plugin",
                "marketplace",
                "remove",
                MARKETPLACE_NAME,
                "--force",
            ],
        )
        .await?;
        // Current Copilot removes a true flag but retains a false one.
        // Accept only that exact change and preserve unrelated registrations.
        let expected = copilot_force_expected(settings, verified.preference == Some(true))?;
        let (source, after) = self.registration(false)?;
        if source.is_some()
            || self.effective_source_present_from(&self.profile).await?
            || inventory()? != (expected, legacy)
        {
            return Err(invalid());
        }
        Ok(after)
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
        if after.registered && after.has_same_preferences(before) {
            Ok(after)
        } else {
            Err(invalid())
        }
    }
}

impl Snapshot {
    fn has_same_preferences(&self, other: &Self) -> bool {
        self.preference == other.preference
            && self.copilot_copied_opt_out == other.copilot_copied_opt_out
    }
}

fn confirms_plugin_removal(
    kind: CliKind,
    before: &Snapshot,
    after: &Snapshot,
    installed: Installed,
) -> bool {
    // The native uninstall may change the live preference, not the copied one.
    after.registered
        && after.copilot_copied_opt_out == before.copilot_copied_opt_out
        && match kind {
            CliKind::Copilot => after.preference == Some(false) && installed == Installed::Disabled,
            _ => after.preference.is_none() && installed == Installed::Missing,
        }
}

async fn finish_lost_catalog_cleanup(
    provider: &Provider,
    path: &Path,
    state: &mut State,
    key: &str,
    verified: &Snapshot,
    permitted: impl Fn() -> bool,
) -> io::Result<()> {
    if !state.pending.contains_key(key) {
        return Err(invalid());
    }
    // The existing write-ahead receipt still describes the ordinary
    // cleanup. Do not turn a rejected or interrupted force attempt into
    // permission to re-enable a plugin.
    let after = provider
        .force_unregister_lost_copilot_catalog(verified, permitted)
        .await?;
    let receipt = state.pending.get_mut(key).ok_or_else(invalid)?;
    receipt.after = Some(after);
    receipt.plugin_removal_pending = false;
    receipt.unregister_pending = false;
    save(path, state)
}

async fn change_provider(
    path: &Path,
    state: &mut State,
    owner: &Owner,
    kind: CliKind,
    change: Change,
    allowed: impl Fn() -> bool,
) -> io::Result<()> {
    let shutdown = change == Change::Cleanup;
    if !allowed() {
        return Ok(());
    }
    let profile = active_profile(kind).ok_or_else(invalid)?;
    let key = &state.receipt_key(kind, &profile);
    if state
        .pending
        .get(key)
        .is_some_and(|receipt| !paths_equivalent(&receipt.profile, &profile))
    {
        return Err(invalid());
    }
    if shutdown && state.pending.contains_key(key) {
        return Ok(());
    }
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
        repair_receipted_source(
            path,
            state,
            key,
            &provider,
            || {
                allowed()
                    && active_profile(kind)
                        .is_some_and(|profile| paths_equivalent(&profile, &provider.profile))
            },
            |old| verified_package_transition(kind, &source, old),
            async |allowed| repair_existing_source(kind, allowed).await,
        )
        .await?;
        if change == Change::RepairReceipt {
            return Ok(());
        }
    }
    let staging = || package_stage(&owner.family, kind);
    let mut before = match provider.snapshot() {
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
        let permitted = || {
            !other_host_exists(owner)
                && active_profile(kind)
                    .is_some_and(|profile| paths_equivalent(&profile, &provider.profile))
                && allowed()
        };
        if state.pending.contains_key(key)
            || !provider.can_begin_cleanup(&before, installed)
            || provider.snapshot()? != before
            || !permitted()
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
        if provider.copilot_catalog_is_gone() {
            return finish_lost_catalog_cleanup(&provider, path, state, key, &before, permitted)
                .await;
        }
        if provider.snapshot()? != before || !permitted() {
            state.pending.remove(key);
            return save(path, state);
        }
        let args: &[&str] = match kind {
            CliKind::Copilot => &["plugin", "uninstall", PLUGIN],
            CliKind::Claude => &["plugin", "uninstall", PLUGIN, "--scope", "user"],
            CliKind::Codex => &["plugin", "remove", PLUGIN],
            _ => return Err(invalid()),
        };
        if let Err(error) = provider.call(args).await {
            if provider.copilot_catalog_is_gone() {
                return finish_lost_catalog_cleanup(
                    &provider, path, state, key, &before, permitted,
                )
                .await;
            }
            return Err(error);
        }
        let after = provider.snapshot()?;
        if !confirms_plugin_removal(kind, &before, &after, provider.plugin().await?)
            || provider.snapshot()? != after
        {
            return Err(invalid());
        }
        let receipt = state.pending.get_mut(key).ok_or_else(invalid)?;
        receipt.after = Some(after.clone());
        receipt.plugin_removal_pending = false;
        save(path, state)?;
        // The CLI readback rejects listed dependents. Codex only lists manifest
        // entries, so also check persisted plugins before unregistering.
        if provider.copilot_catalog_is_gone() {
            return finish_lost_catalog_cleanup(&provider, path, state, key, &after, permitted)
                .await;
        }
        if let Err(error) = provider.assert_source(&after).await {
            if provider.copilot_catalog_is_gone() {
                return finish_lost_catalog_cleanup(&provider, path, state, key, &after, permitted)
                    .await;
            }
            return Err(error);
        }
        if !permitted() {
            return Ok(());
        }
        state
            .pending
            .get_mut(key)
            .ok_or_else(invalid)?
            .unregister_pending = true;
        save(path, state)?;
        if provider.copilot_catalog_is_gone() {
            return finish_lost_catalog_cleanup(&provider, path, state, key, &after, permitted)
                .await;
        }
        if !provider
            .snapshot_with_dependency_check(true)
            .is_ok_and(|seen| seen == after)
            || !permitted()
        {
            state
                .pending
                .get_mut(key)
                .ok_or_else(invalid)?
                .unregister_pending = false;
            return save(path, state);
        }
        let absent = match provider.unregister(&after).await {
            Ok(absent) => absent,
            Err(_) if provider.copilot_catalog_is_gone() => {
                return finish_lost_catalog_cleanup(&provider, path, state, key, &after, permitted)
                    .await;
            }
            Err(error) => return Err(error),
        };
        let receipt = state.pending.get_mut(key).ok_or_else(invalid)?;
        receipt.after = Some(absent);
        receipt.unregister_pending = false;
        return save(path, state);
    }
    if let Some(receipt) = state.pending.get(key) {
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
                && !before.copilot_copied_opt_out
                && installed == Installed::Missing)
        {
            return Ok(());
        }
    } else {
        return Ok(());
    }
    if !allowed() || provider.snapshot()? != before {
        return Ok(());
    }
    if kind == CliKind::Claude {
        let target = prepare_claude_receipt_payload(
            &provider.profile,
            &source,
            &provider.source,
            before.registered,
            staging(),
        )?;
        if before.registered && !paths_equivalent(&target, &provider.source) {
            // Claude may be unable to copy plugins from the protected bundle.
            // Retarget only the verified, dependent-free registration, with
            // the same recoverable checkpoints as normal catalog cleanup.
            provider.assert_source(&before).await?;
            if before.preference == Some(false)
                || provider.plugin().await? != Installed::Missing
                || !allowed()
                || provider.snapshot()? != before
            {
                return Ok(());
            }
            let receipt = state.pending.get_mut(key).ok_or_else(invalid)?;
            receipt.source = provider.source.clone();
            receipt.after = Some(before.clone());
            receipt.plugin_removal_pending = false;
            receipt.unregister_pending = true;
            save(path, state)?;
            if !allowed() || !provider.snapshot().is_ok_and(|seen| seen == before) {
                let receipt = state.pending.get_mut(key).ok_or_else(invalid)?;
                receipt.unregister_pending = false;
                return save(path, state);
            }
            before = provider.unregister(&before).await?;
            let receipt = state.pending.get_mut(key).ok_or_else(invalid)?;
            receipt.after = Some(before.clone());
            receipt.unregister_pending = false;
            save(path, state)?;
        }
        provider.source = target;
        if provider.snapshot()? != before {
            return Ok(());
        }
    }
    let before_install = if before.registered {
        before
    } else {
        if !allowed() || provider.snapshot()? != before {
            return Ok(());
        }
        let registered = provider.register(&before).await?;
        if let Some(receipt) = state.pending.get_mut(key) {
            receipt.source = provider.source.clone();
            receipt.after = Some(registered.clone());
            receipt.unregister_pending = false;
            save(path, state)?;
        }
        registered
    };
    if !allowed() || provider.snapshot()? != before_install {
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
    if !allowed() || provider.snapshot()? != before_install {
        return Ok(());
    }
    provider.call(args).await?;
    if provider.plugin().await? != Installed::Enabled {
        return Err(invalid());
    }
    state.pending.remove(key);
    save(path, state)
}

async fn repair_receipted_source(
    path: &Path,
    state: &mut State,
    key: &str,
    provider: &Provider,
    permitted: impl Fn() -> bool,
    verified_transition: impl FnOnce(&Path) -> bool,
    repair: impl AsyncFnOnce(&dyn Fn(&Path) -> bool) -> io::Result<bool>,
) -> io::Result<bool> {
    let Some(receipt) = state.pending.get_mut(key) else {
        return Ok(false);
    };
    if !paths_equivalent(&receipt.profile, &provider.profile) {
        return Err(invalid());
    }
    let (registered, observed) = provider.registration(false)?;
    if !pending_registered_source_needs_refresh(
        provider.kind,
        receipt,
        registered.as_deref(),
        &observed,
        &provider.source,
    ) || !verified_transition(&receipt.source)
    {
        return Ok(false);
    }
    if !repair(&|old| {
        permitted()
            && paths_equivalent(old, &receipt.source)
            && provider
                .registration(false)
                .is_ok_and(|(_, seen)| seen == observed)
    })
    .await?
    {
        return Ok(false);
    }
    let (registered, after) = provider.registration(false)?;
    if after != observed
        || !registered.is_some_and(|source| paths_equivalent(&source, &provider.source))
    {
        return Err(invalid());
    }
    // Keep the verified cleanup evidence and advance only the source, so
    // another package update can repair this receipt without restoring it.
    receipt.source.clone_from(&provider.source);
    save(path, state)?;
    Ok(true)
}

fn pending_registered_source_needs_refresh(
    kind: CliKind,
    receipt: &Receipt,
    observed_source: Option<&Path>,
    observed: &Snapshot,
    current: &Path,
) -> bool {
    !paths_equivalent(&receipt.source, current)
        && observed_source.is_some_and(|old| paths_equivalent(old, &receipt.source))
        && receipt
            .after
            .as_ref()
            .is_some_and(|after| after.registered && after.has_same_preferences(observed))
        && match kind {
            CliKind::Copilot => observed.preference == Some(false),
            CliKind::Claude | CliKind::Codex => observed.preference.is_none(),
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

fn package_stage(family: &str, kind: CliKind) -> Option<PathBuf> {
    Some(
        local_app_data()?
            .join("Packages")
            .join(family)
            .join(r"LocalCache\Local\IntelligentTerminal")
            .join(super::STAGING_SUBDIR)
            .join(kind.dir_name()),
    )
}

fn official_claude_stage(kind: CliKind, old: &Path) -> bool {
    kind == CliKind::Claude
        && package_stage(OFFICIAL, kind).is_some_and(|stage| paths_equivalent(&stage, old))
}

fn verified_package_transition(kind: CliKind, current: &Path, old: &Path) -> bool {
    let Some(package) = CopilotPackage::registered() else {
        return false;
    };
    std::env::current_exe().is_ok_and(|image| package.contains_worker(&image))
        && package_catalog(&package, kind)
            .as_deref()
            .is_some_and(|path| paths_equivalent(path, current))
        // Servicing can move a still-registered Claude stage after plugin removal.
        // Only accept the exact stage recorded by cleanup, not arbitrary legacy caches.
        && (official_claude_stage(kind, old) || package.owns_recoverable_catalog(kind, old))
}

fn package_catalog(package: &CopilotPackage, kind: CliKind) -> Option<PathBuf> {
    if kind == CliKind::Copilot {
        package.catalog()
    } else {
        package.catalog_for(kind)
    }
}

fn prepare_claude_receipt_payload(
    profile: &Path,
    current_bundle: &Path,
    verified_source: &Path,
    registered: bool,
    current_stage: Option<PathBuf>,
) -> io::Result<PathBuf> {
    // Use the current package's staging payload, never the previous receipt's
    // payload or an environment override. This also covers source repair that
    // has repointed a still-registered source to the protected current bundle.
    let stage = if super::is_under_windows_apps(current_bundle) {
        Some(current_stage.ok_or_else(invalid)?)
    } else if registered {
        current_stage.filter(|stage| paths_equivalent(stage, verified_source))
    } else {
        None
    };
    super::prepare_claude_payload(profile, current_bundle, stage.as_deref(), &|| true)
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
    after.has_same_preferences(observed)
        && (if observed.registered {
            after.registered && (same_source || verified_migration)
        } else {
            !after.registered || receipt.unregister_pending
        })
}

fn live_process_handle(pid: u32) -> io::Result<Option<OwnedHandle>> {
    let handle = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        )
    };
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
    match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
        WAIT_OBJECT_0 => Ok(None),
        WAIT_TIMEOUT => Ok(Some(handle)),
        _ => Err(io::Error::last_os_error()),
    }
}

fn process_start(handle: &OwnedHandle) -> io::Result<u64> {
    let (mut created, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    if unsafe {
        GetProcessTimes(
            handle.as_raw_handle(),
            &mut created,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

fn package_family(handle: &OwnedHandle) -> io::Result<String> {
    let mut family = [0; 256];
    let mut size = family.len() as u32;
    let code =
        unsafe { GetPackageFamilyName(handle.as_raw_handle(), &mut size, family.as_mut_ptr()) };
    match code {
        0 => String::from_utf16(
            family
                .get(..size.saturating_sub(1) as usize)
                .ok_or_else(invalid)?,
        )
        .map_err(|_| invalid()),
        15700 => Ok(String::new()), // APPMODEL_ERROR_NO_PACKAGE
        ERROR_INSUFFICIENT_BUFFER => Err(invalid()),
        _ => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

fn process(pid: u32) -> io::Result<Option<Owner>> {
    let Some(handle) = live_process_handle(pid)? else {
        return Ok(None);
    };
    let mut image = vec![0; 32768];
    let mut len = image.len() as u32;
    if unsafe {
        QueryFullProcessImageNameW(handle.as_raw_handle(), 0, image.as_mut_ptr(), &mut len)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(Some(Owner {
        pid,
        start: process_start(&handle)?,
        family: package_family(&handle)?,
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

// WTS_PROCESS_INFOW includes the user SID without requiring OpenProcess access.
#[repr(C)]
struct TerminalServicesProcess {
    session_id: u32,
    pid: u32,
    name: *mut u16,
    sid: PSID,
}

fn other_host_exists(owner: &Owner) -> bool {
    #[link(name = "wtsapi32")]
    extern "system" {
        fn WTSEnumerateProcessesW(
            server: *mut std::ffi::c_void,
            reserved: u32,
            version: u32,
            rows: *mut *mut TerminalServicesProcess,
            count: *mut u32,
        ) -> i32;
        fn WTSFreeMemory(memory: *mut std::ffi::c_void);
    }

    let mut rows = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: version 1 returns `count` WTS_PROCESS_INFOW rows for the local
    // server. All nested pointers belong to this allocation until WTSFreeMemory.
    unsafe {
        if WTSEnumerateProcessesW(std::ptr::null_mut(), 0, 1, &mut rows, &mut count) == 0
            || rows.is_null()
        {
            return true;
        }
        let found = scan_hosts(std::slice::from_raw_parts(rows, count as usize), |pid| {
            let Some(handle) = live_process_handle(pid)? else {
                return Ok(false);
            };
            Ok(accepted_family(&package_family(&handle)?)
                && (pid != owner.pid || process_start(&handle)? != owner.start))
        });
        WTSFreeMemory(rows.cast());
        found
    }
}

// SAFETY: rows must retain the NUL-terminated names and SIDs provided by Terminal Services.
unsafe fn scan_hosts(
    rows: &[TerminalServicesProcess],
    is_competing_package: impl Fn(u32) -> io::Result<bool>,
) -> bool {
    let Some(worker) = rows.iter().find(|row| row.pid == std::process::id()) else {
        return true;
    };
    if worker.sid.is_null() || unsafe { IsValidSid(worker.sid) } == 0 {
        return true;
    }
    // The profile follows the user across logon sessions. Exclude known
    // foreign users before opening processes, even if their hosts deny access.
    let terminal = windows_sys::w!("WindowsTerminal.exe");
    rows.iter().any(|row| {
        if row.name.is_null()
            || unsafe { CompareStringOrdinal(row.name, -1, terminal, -1, 1) } != CSTR_EQUAL
        {
            return false;
        }
        if !row.sid.is_null()
            && unsafe { IsValidSid(row.sid) != 0 && EqualSid(worker.sid, row.sid) == 0 }
        {
            return false;
        }
        is_competing_package(row.pid).unwrap_or(true)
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
    fn registered_claude_cleanup_can_follow_official_stage_to_bundle() {
        let kind = CliKind::Claude;
        let stage = local_app_data()
            .unwrap()
            .join("Packages")
            .join(OFFICIAL)
            .join(r"LocalCache\Local\IntelligentTerminal\hook-bundle-staging\claude");
        let bundle = Path::new(r"Q:\WindowsApps\current\wt-agent-hooks\claude");
        let removed = Snapshot {
            preference: None,
            registered: true,
            ..Snapshot::default()
        };
        let receipt = Receipt {
            profile: "profile".into(),
            source: stage.clone(),
            after: Some(removed.clone()),
            plugin_removal_pending: false,
            unregister_pending: false,
        };
        assert!(pending_registered_source_needs_refresh(
            kind,
            &receipt,
            Some(&stage),
            &removed,
            bundle
        ));
        let opted_out = Snapshot {
            preference: Some(false),
            ..removed.clone()
        };
        assert!(!pending_registered_source_needs_refresh(
            kind,
            &receipt,
            Some(&stage),
            &opted_out,
            bundle
        ));
        let migrated = official_claude_stage(kind, &receipt.source);
        assert!(may_restore(
            &receipt,
            &removed,
            Installed::Missing,
            false,
            migrated
        ));
        assert!(!may_restore(
            &receipt,
            &opted_out,
            Installed::Missing,
            false,
            migrated
        ));
        let custom = stage.join("custom");
        assert!(!pending_registered_source_needs_refresh(
            kind,
            &receipt,
            Some(&custom),
            &removed,
            bundle
        ));
        assert!(!official_claude_stage(kind, &custom));
        assert!(!official_claude_stage(
            kind,
            &package_stage(DEV, kind).unwrap()
        ));
        assert!(!official_claude_stage(CliKind::Codex, &stage));
    }

    #[tokio::test(start_paused = true)]
    async fn startup_waits_out_shutdown_then_gets_a_full_repair_budget() {
        let lock = tokio::sync::Mutex::new(());
        let try_acquire = || lock.try_lock().ok();
        let started = Instant::now();
        let (shutdown, cleanup_deadline) =
            acquire_for_lifecycle(HookLifecycleAction::Shutdown, started, try_acquire)
                .await
                .unwrap();
        let (_, startup) = tokio::join!(
            async {
                tokio::time::sleep_until(cleanup_deadline).await;
                drop(shutdown);
            },
            acquire_for_lifecycle(HookLifecycleAction::Startup, started, try_acquire)
        );
        let (_startup, deadline) = startup.unwrap();
        assert!(Instant::now() >= started + BUDGET);
        assert_eq!(deadline - Instant::now(), BUDGET);

        // A second startup must still give up if the lock stays busy.
        let blocked =
            acquire_for_lifecycle(HookLifecycleAction::Startup, Instant::now(), try_acquire);
        assert!(timeout_at(deadline + BUDGET, blocked)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn overlapping_shutdowns_release_locks_and_retry_within_one_budget() {
        use std::cell::Cell;
        let lock = tokio::sync::Mutex::new(());
        let peer_live = Cell::new(true);
        let try_acquire = || lock.try_lock().ok();
        let started = Instant::now();
        let initial = lock.try_lock().unwrap();
        let (ready, ()) = tokio::join!(
            wait_for_last_exit(
                started,
                initial,
                try_acquire,
                || true,
                || {
                    assert!(lock.try_lock().is_err());
                    Ok(Some(peer_live.get()))
                }
            ),
            async {
                // The second shutdown dispatch can acquire the ledger while
                // the first waits for its host to finish exiting.
                let _peer = lock.lock().await;
                tokio::time::sleep(HOST_EXIT_RETRY * 2).await;
                peer_live.set(false);
            }
        );
        let (locks, deadline) = ready.unwrap().unwrap();
        assert_eq!(deadline, started + BUDGET);
        assert!(Instant::now() > started);
        drop(locks);
        let started = Instant::now();
        assert!(wait_for_last_exit(
            started,
            lock.try_lock().unwrap(),
            try_acquire,
            || true,
            || { Ok(Some(true)) }
        )
        .await
        .unwrap()
        .is_none());
        assert_eq!(Instant::now(), started + BUDGET);
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_shutdown_honors_saved_sessions_opt_out_from_closing_peer() {
        use std::cell::Cell;
        let settings = std::env::current_exe().unwrap().with_file_name(format!(
            "wta-shutdown-settings-{}.json",
            uuid::Uuid::new_v4()
        ));
        struct Cleanup<'a>(&'a Path);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = fs::remove_file(self.0);
            }
        }
        let _cleanup = Cleanup(&settings);
        fs::write(&settings, b"{}").unwrap();
        let lock = tokio::sync::Mutex::new(());
        let peer_live = Cell::new(true);
        let checks = Cell::new(0);
        let (ready, ()) = tokio::join!(
            biased;
            wait_for_last_exit(
                Instant::now(),
                lock.try_lock().unwrap(),
                || lock.try_lock().ok(),
                || shutdown_sessions_enabled(false, Some(&settings)),
                || {
                    checks.set(checks.get() + 1);
                    Ok(Some(peer_live.get()))
                },
            ),
            async {
                let _peer_shutdown = lock.lock().await;
                assert_eq!(checks.get(), 1);
                fs::write(&settings, br#"{"agentSessionManagementEnabled":false}"#).unwrap();
                peer_live.set(false);
            }
        );
        assert!(ready.unwrap().is_none());
        assert!(!shutdown_sessions_enabled(false, None));
    }

    #[test]
    fn normal_startup_repairs_receipt_sources_without_restoring_when_sessions_are_off() {
        let has_receipt = |kind| kind == CliKind::Codex;
        assert_eq!(
            startup_work(false, false, has_receipt),
            [
                (CliKind::Codex, Work::Change(Change::Restore)),
                (CliKind::Copilot, Work::Repair),
                (CliKind::Claude, Work::Repair),
                (CliKind::Copilot, Work::Setup),
                (CliKind::Claude, Work::Setup),
            ]
        );
        assert_eq!(
            startup_work(true, false, has_receipt),
            [
                (CliKind::Codex, Work::Change(Change::RepairReceipt)),
                (CliKind::Copilot, Work::Repair),
                (CliKind::Claude, Work::Repair),
            ]
        );
    }

    async fn assert_held_lock_startup(
        committed_on: bool,
        before_dispatch: Option<bool>,
        expected: &[(CliKind, Work)],
    ) {
        use std::cell::Cell;

        let settings_path = std::env::current_exe().unwrap().with_file_name(format!(
            "wta-startup-settings-{}.json",
            uuid::Uuid::new_v4()
        ));
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        let _cleanup = Cleanup(settings_path.clone());
        let commit = |enabled| {
            fs::write(
                &settings_path,
                format!(r#"{{"agentSessionManagementEnabled":{enabled}}}"#),
            )
            .unwrap();
        };
        commit(true);
        let lock = tokio::sync::Mutex::new(());
        let held = lock.try_lock().unwrap();
        let waited = Cell::new(false);
        let settings_reads = Cell::new(0);
        let sessions_enabled = || {
            assert!(lock.try_lock().is_err());
            settings_reads.set(settings_reads.get() + 1);
            startup_sessions_enabled(false, Some(&settings_path))
        };
        let (acquired, ()) = tokio::join!(
            biased;
            acquire_initial_locks(
                HookLifecycleAction::Startup,
                Instant::now(),
                || {
                    let guard = lock.try_lock().ok();
                    waited.set(waited.get() || guard.is_none());
                    guard
                },
                sessions_enabled,
            ),
            async {
                assert!(waited.get(), "startup must already be waiting for the lock");
                assert_eq!(settings_reads.get(), 0, "no settings read before acquisition");
                commit(committed_on);
                drop(held);
            },
        );
        let (_locks, deadline, sessions_off) = acquired.unwrap();
        assert_eq!(settings_reads.get(), 1);
        assert_eq!(sessions_off, !committed_on);
        if let Some(enabled) = before_dispatch {
            commit(enabled);
        }
        let mut dispatched = Vec::new();
        run_work(
            startup_work(sessions_off, false, |kind| kind == CliKind::Codex),
            deadline,
            || true,
            sessions_enabled,
            |_| true,
            async |kind, work| {
                dispatched.push((kind, work));
                Ok(())
            },
        )
        .await;
        assert_eq!(dispatched, expected);
    }

    #[tokio::test(start_paused = true)]
    async fn held_lock_startup_committed_off_only_dispatches_source_repairs() {
        assert_held_lock_startup(
            false,
            None,
            &[
                (CliKind::Codex, Work::Change(Change::RepairReceipt)),
                (CliKind::Copilot, Work::Repair),
                (CliKind::Claude, Work::Repair),
            ],
        )
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn held_lock_startup_committed_on_dispatches_restore_and_setup() {
        assert_held_lock_startup(
            true,
            None,
            &[
                (CliKind::Codex, Work::Change(Change::Restore)),
                (CliKind::Copilot, Work::Repair),
                (CliKind::Claude, Work::Repair),
                (CliKind::Copilot, Work::Setup),
                (CliKind::Claude, Work::Setup),
            ],
        )
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn held_lock_startup_rechecks_sessions_before_dispatch() {
        assert_held_lock_startup(
            true,
            Some(false),
            &[
                (CliKind::Codex, Work::Change(Change::RepairReceipt)),
                (CliKind::Copilot, Work::Repair),
                (CliKind::Claude, Work::Repair),
            ],
        )
        .await;
    }

    #[test]
    fn servicing_waits_for_enable_recovery_and_rejects_shutdown() {
        let mut state = State::default();
        let host = owner(10, 100);
        assert!(accept_intent(&mut state, host.clone(), 110, false));
        assert!(!has_live_startup_intent(&state, 10, 100, 130));
        assert!(accept_intent(&mut state, host.clone(), 130, false));
        assert!(has_live_startup_intent(&state, 10, 100, 130));
        assert!(accept_intent(&mut state, host.clone(), 140, false));
        assert!(has_live_startup_intent(&state, 10, 100, 130));
        assert!(accept_intent(&mut state, host, 150, true));
        assert!(!has_live_startup_intent(&state, 10, 100, 130));
    }

    #[tokio::test]
    async fn standalone_receipt_repair_carries_source_to_sessions_off_startup() {
        use serde_json::json;
        use std::cell::Cell;

        let root = std::env::current_exe()
            .unwrap()
            .with_file_name(format!("wta-receipt-repair-{}", uuid::Uuid::new_v4()));
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let mut provider = Provider {
            kind: CliKind::Claude,
            exe: PathBuf::new(),
            profile: root.join("profile"),
            source: root.join(r"WindowsApps\B\wt-agent-hooks\claude"),
            fixture_env: None,
        };
        let mut old = root.join(r"WindowsApps\A\wt-agent-hooks\claude");
        let ledger = root.join("lifecycle.json");
        let registry_path = provider.profile.join(r"plugins\known_marketplaces.json");
        let settings_path = provider.profile.join("settings.json");
        let installed_path = provider.profile.join(r"plugins\installed_plugins.json");
        fs::create_dir_all(registry_path.parent().unwrap()).unwrap();
        let read_json =
            |path: &Path| serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap();
        let write_json = |path: &Path, value: &Value| fs::write(path, value.to_string()).unwrap();
        let registry = |source: &Path| json!({(MARKETPLACE_NAME): {"source": {"source":"directory", "path":source}}});
        let settings = |source: &Path| json!({"extraKnownMarketplaces": registry(source), "enabledPlugins": {"other@sibling":true}});
        let installed = json!({"version":2,"plugins":{"other@sibling":[{"version":"1.0.0"}]}});
        write_json(&installed_path, &installed);

        write_json(&settings_path, &settings(&old));
        write_json(&registry_path, &registry(&old));
        let receipt = |source| Receipt {
            profile: root.join("profile"),
            source,
            after: Some(Snapshot {
                registered: true,
                ..Snapshot::default()
            }),
            plugin_removal_pending: false,
            unregister_pending: true,
        };
        let key = receipt_key(provider.kind, &provider.profile);
        let mut state = State::default();
        state
            .pending
            .insert(key.clone(), receipt(root.join("unrelated")));
        save(&ledger, &state).unwrap();
        for (matches, destination) in [(false, "B"), (true, "B"), (true, "C")] {
            provider.source = root
                .join("WindowsApps")
                .join(destination)
                .join(r"wt-agent-hooks\claude");
            let mut state = load(&ledger).unwrap();
            let writes = Cell::new(0);
            let repair = async |allowed: &dyn Fn(&Path) -> bool| {
                assert!(matches, "a mismatched receipt must not reach the provider");
                provider_marketplaces::refresh_claude_with(
                    &provider.profile,
                    &provider.source,
                    &old,
                    || allowed(&old),
                    || allowed(&old),
                    async |args| match args {
                        ["plugin", "marketplace", "list", "--json"] => {
                            let source = read_json(&registry_path)[MARKETPLACE_NAME]["source"]
                                ["path"]
                                .clone();
                            Ok(serde_json::to_vec(&json!([{"name":MARKETPLACE_NAME,
                                "source":"directory", "path":source, "installLocation":source}]))
                            .unwrap())
                        }
                        ["plugin", "marketplace", "add", target, "--scope", "user"] => {
                            assert_eq!(Path::new(target), provider.source);
                            writes.set(writes.get() + 1);
                            write_json(&settings_path, &settings(Path::new(target)));
                            write_json(&registry_path, &registry(Path::new(target)));
                            Ok(Vec::new())
                        }
                        _ => panic!("unexpected Claude command: {args:?}"),
                    },
                )
                .await
            };
            let verified = |source: &Path| paths_equivalent(source, &old);
            let repaired = if destination == "B" {
                repair_standalone_source(&ledger, &mut state, &provider, || true, verified, repair)
                    .await
            } else {
                assert_eq!(
                    startup_work(true, false, |kind| kind == provider.kind)[0],
                    (provider.kind, Work::Change(Change::RepairReceipt))
                );
                repair_receipted_source(
                    &ledger,
                    &mut state,
                    &key,
                    &provider,
                    || true,
                    verified,
                    repair,
                )
                .await
            }
            .unwrap();
            assert_eq!(repaired, matches);
            assert_eq!(writes.get(), u32::from(matches));
            let expected = if matches { &provider.source } else { &old };
            assert_eq!(read_json(&settings_path), settings(expected));
            assert_eq!(read_json(&registry_path), registry(expected));
            assert_eq!(read_json(&installed_path), installed);
            let mut saved = load(&ledger).unwrap();
            let expected_receipt = receipt(if matches {
                provider.source.clone()
            } else {
                root.join("unrelated")
            });
            assert_eq!(
                serde_json::to_value(&saved.pending[&key]).unwrap(),
                serde_json::to_value(&expected_receipt).unwrap()
            );
            if matches {
                old.clone_from(&provider.source);
            } else {
                saved.pending.insert(key.clone(), receipt(old.clone()));
                save(&ledger, &saved).unwrap();
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn normal_startup_recovery_and_repairs_share_one_deadline() {
        let deadline = Instant::now() + BUDGET;
        let mut attempted = Vec::new();
        run_work(
            startup_work(false, false, |kind| kind == CliKind::Codex),
            deadline,
            || true,
            || true,
            |kind| kind != CliKind::Copilot,
            async |kind, work| {
                attempted.push((kind, work));
                if work == Work::Change(Change::Restore) {
                    tokio::time::sleep(BUDGET / 2).await;
                    return Err(invalid());
                }
                std::future::pending().await
            },
        )
        .await;
        assert_eq!(
            attempted,
            [
                (CliKind::Codex, Work::Change(Change::Restore)),
                (CliKind::Claude, Work::Repair)
            ]
        );
        assert_eq!(Instant::now(), deadline);
    }

    #[test]
    fn codex_persisted_inventory_blocks_unlisted_siblings_even_when_disabled() {
        let config = r#"
[marketplaces.wt-local]
source_type = "local"
source = 'Q:\fixture\codex'
[plugins."wt-agent-hooks@wt-local"]
enabled = false
[plugins."different@sibling"]
enabled = false
"#;
        assert!(!codex_has_sibling(&toml::from_str(config).unwrap()).unwrap());
        for enabled in [true, false] {
            let with_sibling =
                format!("{config}\n[plugins.\"not-in-manifest@wt-local\"]\nenabled = {enabled}");
            assert!(codex_has_sibling(&toml::from_str(&with_sibling).unwrap()).unwrap());
        }
        assert!(codex_has_sibling(&toml::from_str("plugins = []").unwrap()).is_err());
    }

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
                ..Snapshot::default()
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

        fs::remove_file(&settings_path).unwrap();
        assert_eq!(
            prepare_claude_receipt_payload(&profile, &latest, &staged, false, Some(staged.clone()))
                .unwrap(),
            staged
        );
        assert_eq!(
            super::super::copilot_package::read_value(&staged.join(manifest)).unwrap()["version"],
            "2.0.0"
        );

        // Source repair already moved the partial registration to the protected
        // bundle. The restore path must still select the staged current payload.
        let registration = serde_json::json!({"source":{"source":"directory","path":latest}});
        let settings = serde_json::json!({
            "extraKnownMarketplaces": {(MARKETPLACE_NAME): &registration, "unrelated": {}},
            "enabledPlugins": {"unrelated@sibling": false}
        });
        let registry_path = profile.join(r"plugins\known_marketplaces.json");
        fs::create_dir_all(registry_path.parent().unwrap()).unwrap();
        fs::write(&settings_path, settings.to_string()).unwrap();
        fs::write(
            &registry_path,
            serde_json::json!({(MARKETPLACE_NAME): registration}).to_string(),
        )
        .unwrap();
        assert_eq!(
            prepare_claude_receipt_payload(&profile, &latest, &latest, true, Some(staged.clone()))
                .unwrap(),
            staged
        );
        assert_eq!(
            super::super::copilot_package::read_value(&settings_path),
            Some(settings)
        );
    }

    #[test]
    fn copilot_registration_reads_jsonc_settings_and_legacy_config() {
        let root = std::env::temp_dir().join(format!("wta-copilot-jsonc-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let provider = Provider {
            kind: CliKind::Copilot,
            exe: PathBuf::new(),
            profile: root.clone(),
            source: root.join("catalog"),
            fixture_env: None,
        };
        let settings = serde_json::json!({
            "extraKnownMarketplaces": {(MARKETPLACE_NAME): {"source":{"source":"directory","path":provider.source}}},
            "enabledPlugins": {(PLUGIN): true},
        });
        fs::write(root.join("settings.json"), format!("// banner\n{settings}")).unwrap();
        fs::write(root.join("config.json"), "// another banner\n{}").unwrap();
        let observed = provider.registration(false);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            observed.unwrap(),
            (
                Some(provider.source),
                Snapshot {
                    preference: Some(true),
                    registered: true,
                    ..Snapshot::default()
                }
            )
        );
    }

    #[tokio::test]
    async fn saved_sessions_opt_out_during_provider_readback_blocks_force_removal() {
        let root = std::env::current_exe()
            .unwrap()
            .with_file_name(format!("wta-copilot-cleanup-{}", uuid::Uuid::new_v4()));
        struct Cleanup<'a>(&'a Path);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(self.0);
            }
        }
        let _cleanup = Cleanup(&root);
        fs::create_dir(&root).unwrap();
        let provider = Provider {
            kind: CliKind::Copilot,
            exe: root.join("provider.cmd"),
            profile: root.clone(),
            source: root.join("retired-catalog"),
            fixture_env: None,
        };
        let terminal_settings = root.join("terminal-settings.json");
        fs::write(&terminal_settings, b"{}").unwrap();
        fs::write(
            root.join("opt-out.json"),
            br#"{"agentSessionManagementEnabled":false}"#,
        )
        .unwrap();
        fs::write(
            root.join("settings.json"),
            serde_json::json!({
                "extraKnownMarketplaces": {(MARKETPLACE_NAME): {"source":{"source":"directory","path":provider.source}}},
                "enabledPlugins": {(PLUGIN): true},
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            root.join("catalog.json"),
            serde_json::json!([{"name": MARKETPLACE_NAME, "path": provider.source}]).to_string(),
        )
        .unwrap();
        fs::write(
            &provider.exe,
            "@echo off\r\n\
             if \"%~6\"==\"remove\" (echo unexpected>\"%~dp0removed\" & exit /b 1)\r\n\
             if not \"%~6\"==\"list\" exit /b 1\r\n\
             copy /y \"%~dp0opt-out.json\" \"%~dp0terminal-settings.json\" >nul\r\n\
             type \"%~dp0catalog.json\"\r\n",
        )
        .unwrap();
        let verified = provider.registration(false).unwrap().1;
        let sessions_enabled = || shutdown_sessions_enabled(false, Some(&terminal_settings));
        let checks = std::cell::Cell::new(0);
        assert!(sessions_enabled());
        assert!(provider
            .force_unregister_lost_copilot_catalog(&verified, || {
                checks.set(checks.get() + 1);
                sessions_enabled()
            })
            .await
            .is_err());
        assert_eq!(
            checks.get(),
            2,
            "cleanup must reach the final mutation gate"
        );
        assert!(!sessions_enabled(), "readback must have saved Sessions off");
        assert!(!root.join("removed").exists());
        assert_eq!(provider.registration(false).unwrap().1, verified);
    }

    #[test]
    fn copilot_stale_copied_opt_out_allows_only_verified_live_cleanup_and_receipt() {
        let root = std::env::current_exe()
            .unwrap()
            .with_file_name(format!("wta-copilot-lifecycle-{}", uuid::Uuid::new_v4()));
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let provider = Provider {
            kind: CliKind::Copilot,
            exe: PathBuf::new(),
            profile: root.clone(),
            source: root.join("catalog"),
            fixture_env: None,
        };
        let copied = serde_json::json!({
            "installedPlugins": [{"name": PLUGIN_NAME, "marketplace": MARKETPLACE_NAME, "enabled": false}]
        });
        let catalog = provider.source.join(r".github\plugin");
        fs::create_dir_all(&catalog).unwrap();
        fs::write(
            catalog.join("marketplace.json"),
            serde_json::json!({"name": MARKETPLACE_NAME, "plugins": [{"name": PLUGIN_NAME}]})
                .to_string(),
        )
        .unwrap();
        fs::write(root.join("config.json"), copied.to_string()).unwrap();
        let settings_path = root.join("settings.json");
        let mut settings = serde_json::json!({
            "extraKnownMarketplaces": {(MARKETPLACE_NAME): {"source":{"source":"directory","path":provider.source}}},
            "enabledPlugins": {(PLUGIN): true},
        });
        fs::write(&settings_path, settings.to_string()).unwrap();
        let enabled = provider.snapshot().unwrap();
        assert!(!provider.can_begin_cleanup(&enabled, Installed::Enabled));
        let payload = provider.source.join(PLUGIN_NAME);
        fs::create_dir(&payload).unwrap();
        fs::write(payload.join("plugin.json"), r#"{"version":"1.0.0"}"#).unwrap();
        assert!(provider.can_begin_cleanup(&enabled, Installed::Enabled));
        assert!(!provider.can_begin_cleanup(&enabled, Installed::Disabled));
        settings["enabledPlugins"][PLUGIN] = false.into();
        fs::write(&settings_path, settings.to_string()).unwrap();
        let disabled = provider.snapshot().unwrap();
        assert!(!provider.can_begin_cleanup(&disabled, Installed::Enabled));
        assert!(confirms_plugin_removal(
            CliKind::Copilot,
            &enabled,
            &disabled,
            Installed::Disabled
        ));
        assert!(!confirms_plugin_removal(
            CliKind::Copilot,
            &Snapshot {
                copilot_copied_opt_out: false,
                ..enabled.clone()
            },
            &disabled,
            Installed::Disabled
        ));
        settings
            .as_object_mut()
            .unwrap()
            .remove("extraKnownMarketplaces");
        fs::write(&settings_path, settings.to_string()).unwrap();
        let absent = provider.snapshot().unwrap();
        assert!(!provider.can_begin_cleanup(&absent, Installed::Enabled));
        let mut receipt = Receipt {
            profile: provider.profile.clone(),
            source: provider.source.clone(),
            after: Some(absent.clone()),
            plugin_removal_pending: false,
            unregister_pending: false,
        };
        assert!(may_restore(
            &receipt,
            &absent,
            Installed::Missing,
            true,
            false
        ));
        receipt.after.as_mut().unwrap().copilot_copied_opt_out = false;
        assert!(!may_restore(
            &receipt,
            &absent,
            Installed::Missing,
            true,
            false
        ));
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
    fn host_scan_scopes_access_failures_by_user_not_session() {
        use windows_sys::Win32::Security::{SECURITY_NT_AUTHORITY, SID};

        let sid = |rid| SID {
            Revision: 1,
            SubAuthorityCount: 1,
            IdentifierAuthority: SECURITY_NT_AUTHORITY,
            SubAuthority: [rid],
        };
        let mut user = sid(1001);
        let mut same_user = sid(1001);
        let mut foreign = sid(1002);
        let mut rows = [
            TerminalServicesProcess {
                session_id: 1,
                pid: std::process::id(),
                name: windows_sys::w!("wta.exe").cast_mut(),
                sid: std::ptr::addr_of_mut!(user).cast(),
            },
            TerminalServicesProcess {
                session_id: 1,
                pid: 11,
                name: windows_sys::w!("WindowsTerminal.exe").cast_mut(),
                sid: std::ptr::addr_of_mut!(foreign).cast(),
            },
        ];
        let denied = |_| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        // SAFETY: names are static wide strings and all SIDs outlive the scan.
        unsafe {
            assert!(!scan_hosts(&rows, |_| panic!("foreign host")));
            rows[1].session_id = 2;
            rows[1].sid = std::ptr::addr_of_mut!(same_user).cast();
            assert!(scan_hosts(&rows, denied));
            assert!(scan_hosts(&rows, |_| Ok(true)));
            assert!(!scan_hosts(&rows, |_| Ok(false)));
            rows[1].sid = std::ptr::null_mut();
            assert!(scan_hosts(&rows, denied));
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
    fn shutdown_dominates_later_launched_startup_in_both_lock_orders() {
        for shutdown_first in [false, true] {
            let mut state = State::default();
            let host = owner(10, 100);
            assert!(accept_intent(&mut state, host.clone(), 110, false));
            // Both orders use the same launch times: the enable worker was
            // launched after shutdown, but either can take the locks first.
            if shutdown_first {
                assert!(accept_intent(&mut state, host.clone(), 120, true));
                assert!(!accept_intent(&mut state, host.clone(), 130, false));
            } else {
                assert!(accept_intent(&mut state, host.clone(), 130, false));
                assert!(accept_intent(&mut state, host.clone(), 120, true));
            }
            let winner = &state.owners[&host.pid];
            assert_eq!(winner.owner, host);
            assert!(winner.shutdown);
            assert_eq!(winner.launched, 120);
        }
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
                        settings_path,
                        host_settings_path,
                        servicing_event: None,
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
            (
                allowed_agent_ids,
                no_session_management,
                settings_path,
                host_settings_path,
            )
        };
        assert!(host_allows(CliKind::Copilot, &parse("startup", &[]).0));
        let path = r"C:\Test Package\settings.json";
        let (none, sessions_off, settings_path, host_settings_path) = parse(
            "shutdown",
            &[
                "--allowed-agent-ids=",
                "--no-session-management",
                "--host-settings-path",
                path,
            ],
        );
        assert!(sessions_off);
        assert!(settings_path.is_none());
        assert_eq!(host_settings_path.as_deref(), Some(Path::new(path)));
        assert!(!host_allows(CliKind::Copilot, &none));
        let (some, sessions_off, settings_path, host_settings_path) = parse(
            "startup",
            &["--allowed-agent-ids=copilot,codex", "--settings-path", path],
        );
        assert!(!sessions_off);
        assert_eq!(settings_path.as_deref(), Some(Path::new(path)));
        assert!(host_settings_path.is_none());
        assert!(host_allows(CliKind::Copilot, &some));
        assert!(host_allows(CliKind::Codex, &some));
        assert!(!host_allows(CliKind::Claude, &some));
        let (_, sessions_off, settings_path, host_settings_path) = parse(
            "startup",
            &["--no-session-management", "--startup-settings-path", path],
        );
        assert!(sessions_off);
        assert!(settings_path.is_none());
        assert_eq!(host_settings_path.as_deref(), Some(Path::new(path)));
    }

    #[test]
    fn sessions_enable_prioritizes_receipts_without_dropping_ordinary_setup() {
        let has_receipt = |kind| matches!(kind, CliKind::Copilot | CliKind::Codex);
        let order = startup_work(false, true, has_receipt);
        assert_eq!(
            &order[..2],
            &[
                (CliKind::Copilot, Work::Change(Change::Restore)),
                (CliKind::Codex, Work::Change(Change::Restore)),
            ]
        );
        for &kind in CliKind::ALL {
            assert_eq!(
                order
                    .iter()
                    .filter(|(candidate, work)| *candidate == kind && *work != Work::Repair)
                    .count(),
                1
            );
        }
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
            ..Snapshot::default()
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
    fn receipts_are_independent_by_provider_and_equivalent_profile() {
        let kind = CliKind::Copilot;
        let profile_a = Path::new(r"Q:\profiles\A");
        let profile_b = Path::new(r"Q:\profiles\B");
        let alias_b = Path::new(r"\\?\q:\Profiles\b\");
        let mut state: State = serde_json::from_value(serde_json::json!({
            "owners": {},
            "pending": {"copilot": {"profile": profile_a, "source": "old", "after": null}}
        }))
        .unwrap();
        let key_a = state.receipt_key(kind, profile_a);
        let key_b = state.receipt_key(kind, profile_b);
        assert!(state.pending.contains_key(&key_a));
        assert!(!state.pending.contains_key(&key_b));
        assert_eq!(key_b, state.receipt_key(kind, alias_b));
        assert_ne!(key_b, state.receipt_key(CliKind::Claude, profile_b));
        let receipt_b = Receipt {
            profile: profile_b.to_path_buf(),
            source: "new".into(),
            ..state.pending[&key_a].clone()
        };
        state.pending.insert(key_b, receipt_b);
        let mut state: State =
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert_eq!(
            state.pending[&state.receipt_key(kind, alias_b)].source,
            Path::new("new")
        );
        state.pending.remove(&state.receipt_key(kind, alias_b));
        assert_eq!(state.pending[&key_a].source, Path::new("old"));
    }

    #[test]
    fn manually_readded_disabled_catalog_does_not_match_an_absent_receipt() {
        let disabled = Snapshot {
            preference: Some(false),
            registered: true,
            ..Snapshot::default()
        };
        let mut receipt = Receipt {
            profile: "profile".into(),
            source: "source".into(),
            after: Some(Snapshot {
                preference: Some(false),
                registered: false,
                ..Snapshot::default()
            }),
            plugin_removal_pending: false,
            unregister_pending: false,
        };
        assert!(!may_restore(
            &receipt,
            &disabled,
            Installed::Disabled,
            true,
            false
        ));
        receipt.after = Some(disabled.clone());
        assert!(may_restore(
            &receipt,
            &disabled,
            Installed::Disabled,
            true,
            false
        ));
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
            ..Snapshot::default()
        };
        let removed = Snapshot {
            preference: None,
            registered: true,
            ..Snapshot::default()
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
            ..Snapshot::default()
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
            ..Snapshot::default()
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
            ..Snapshot::default()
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
        tokio::time::timeout(Duration::from_secs(90), async {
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
            let (registered, observed) = upgraded.registration(false).unwrap();
            let needs_refresh = |source, observed| {
                pending_registered_source_needs_refresh(
                    CliKind::Copilot,
                    &receipt,
                    source,
                    observed,
                    &upgraded.source,
                )
            };
            assert!(needs_refresh(registered.as_deref(), &observed));
            assert!(!needs_refresh(Some(&sibling), &observed));
            assert!(!needs_refresh(
                registered.as_deref(),
                &Snapshot {
                    preference: None,
                    ..observed.clone()
                }
            ));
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
                    registered: true,
                    ..Snapshot::default()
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

            let verified = upgraded.snapshot().unwrap();
            assert!(upgraded.can_begin_cleanup(&verified, upgraded.plugin().await.unwrap()));
            upgraded.assert_source(&verified).await.unwrap();
            // Negative controls: no force with a readable catalog or changed policy.
            assert!(upgraded
                .force_unregister_lost_copilot_catalog(&verified, || true)
                .await
                .is_err());
            fs::remove_dir_all(&upgraded.source).unwrap();
            assert!(upgraded
                .force_unregister_lost_copilot_catalog(&verified, || false)
                .await
                .is_err());
            assert_eq!(upgraded.registration(false).unwrap().1, verified);

            let ledger = root.join("state-v2.json");
            let mut state = State::default();
            let key = state.receipt_key(CliKind::Copilot, &upgraded.profile);
            state.pending.insert(
                key.clone(),
                Receipt {
                    profile: upgraded.profile.clone(),
                    source: upgraded.source.clone(),
                    after: None,
                    plugin_removal_pending: true,
                    unregister_pending: false,
                },
            );
            finish_lost_catalog_cleanup(&upgraded, &ledger, &mut state, &key, &verified, || true)
                .await
                .unwrap();
            let state = load(&ledger).unwrap();
            let receipt = state.pending.get(&key).unwrap();
            let absent = receipt.after.as_ref().unwrap();
            assert!(!receipt.plugin_removal_pending && !receipt.unregister_pending);
            assert_eq!(*absent, Snapshot::default());

            let next = Provider {
                source: make_catalog("next-current", MARKETPLACE_NAME),
                ..upgraded
            };
            assert!(may_restore(
                receipt,
                &next.snapshot().unwrap(),
                next.plugin().await.unwrap(),
                false,
                false,
            ));
            next.register(absent).await.unwrap();
            next.call(&["plugin", "install", PLUGIN]).await.unwrap();
            assert!(next.plugin().await.unwrap() == Installed::Enabled);
            let peer_listings = next
                .call(&["plugin", "marketplace", "list", "--json"])
                .await
                .unwrap();
            for name in ["fixture-sibling", "fixture-new-sibling"] {
                assert!(String::from_utf8_lossy(&peer_listings).contains(name));
            }

            // A user opt-out must not match our previously verified enabled
            // snapshot. If native uninstall was verified instead, the same
            // false flag must remain false even when force removes the source.
            let enabled = next.snapshot().unwrap();
            next.call(&["plugin", "uninstall", PLUGIN]).await.unwrap();
            let disabled = next.snapshot().unwrap();
            assert!(confirms_plugin_removal(
                CliKind::Copilot,
                &enabled,
                &disabled,
                next.plugin().await.unwrap(),
            ));
            next.assert_source(&disabled).await.unwrap();
            fs::remove_dir_all(&next.source).unwrap();
            assert!(next
                .force_unregister_lost_copilot_catalog(&enabled, || true)
                .await
                .is_err());
            assert_eq!(next.registration(false).unwrap().1, disabled);
            let absent = next
                .force_unregister_lost_copilot_catalog(&disabled, || true)
                .await
                .unwrap();
            assert!(!absent.registered);
            assert_eq!(absent.preference, Some(false));
        })
        .await
        .unwrap();
    }

    #[test]
    fn lost_copilot_catalog_force_rejects_persisted_dependents_and_ambiguous_inventory() {
        let settings = serde_json::json!({
            "extraKnownMarketplaces": { "wt-local": {}, "other": {} },
            "enabledPlugins": { (PLUGIN): true, "peer@other": true },
        });
        let empty = serde_json::json!({});
        assert!(copilot_force_inventory_is_safe(&settings, &empty));
        for (id, state) in [
            ("same-sibling@wt-local", true),
            ("same-sibling@WT-LOCAL", false),
            ("WT-AGENT-HOOKS@wt-local", true),
        ] {
            let mut with_sibling = settings.clone();
            with_sibling["enabledPlugins"][id] = state.into();
            assert!(!copilot_force_inventory_is_safe(&with_sibling, &empty));
        }
        for legacy in [
            serde_json::json!({"enabledPlugins": []}),
            serde_json::json!({"enabledPlugins": { "same-sibling@wt-local": false }}),
            serde_json::json!({"extraKnownMarketplaces": { "WT-LOCAL": {} }}),
            serde_json::json!({"installedPlugins": [{ "marketplace": "wt-local", "enabled": false }]}),
        ] {
            assert!(!copilot_force_inventory_is_safe(&settings, &legacy));
        }
    }
}
