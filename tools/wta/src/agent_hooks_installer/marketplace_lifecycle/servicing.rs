// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Best-effort Copilot continuation for a confirmed servicing close. The
//! ordinary startup and shutdown worker still owns all other hook lifecycle.

use super::*;
use sha2::{Digest, Sha256};
use std::{
    ffi::{OsStr, OsString},
    os::windows::{ffi::OsStrExt, fs::MetadataExt, process::CommandExt},
    process::{Child, Command as SystemCommand},
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND},
    System::{
        Registry::{RegGetValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_ANY},
        Threading::{
            OpenEventW, CREATE_NO_WINDOW, PROCESS_SYNCHRONIZE, SYNCHRONIZATION_SYNCHRONIZE,
        },
    },
};

const EVENT_PREFIX: &str = r"Local\wta-hook-servicing-";
const PROGRAM: &str = include_str!("servicing.ps1");
const MAX_AGE: u64 = 7 * 24 * 60 * 60;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Attempt {
    profile: PathBuf,
    source: PathBuf,
    expected_after: String,
    legacy: Option<String>,
    prepared: u64,
}

#[derive(Serialize)]
struct Dispatch<'a> {
    parent: u32,
    start: String,
    event: &'a str,
    terminal_settings: &'a Path,
    terminal_fingerprint: String,
    host_families: [&'static str; 2],
    expires: u64,
    profile: &'a Path,
    source: &'a Path,
    executable: &'a Path,
    executable_length: String,
    executable_modified: String,
    config: String,
    legacy: &'a Option<String>,
    ledger: &'a Path,
    attempt: String,
    receipt_key: String,
    lock: PathBuf,
    result: PathBuf,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn fingerprint(raw: &[u8]) -> String {
    format!("{:X}", Sha256::digest(raw))
}

fn digest(path: &Path) -> io::Result<Option<String>> {
    Ok(read_bounded(path)?.as_deref().map(fingerprint))
}

fn encoded(script: &str) -> String {
    crate::osc52::base64_encode(
        &script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    )
}

fn encoded_program() -> String {
    crate::osc52::base64_encode(PROGRAM.as_bytes())
}

fn result_path(ledger: &Path, id: uuid::Uuid) -> PathBuf {
    ledger.with_file_name(format!("servicing-{id}.confirmed"))
}

fn retire_unsignaled(path: &Path, state: &mut State) -> io::Result<()> {
    let mut retired = Vec::new();
    state.servicing.retain(|id, _| {
        let Ok(id) = uuid::Uuid::parse_str(id) else {
            return true;
        };
        let result = result_path(path, id);
        let marker = result.with_extension("unsignaled");
        // Missing evidence is not enough: the executor may still be
        // waiting for the host or preparing a result.
        if matches!(result.try_exists(), Ok(false))
            && read_bounded(&marker).is_ok_and(|raw| raw.as_deref() == Some(b"unsignaled"))
        {
            retired.push(marker);
            false
        } else {
            true
        }
    });
    if !retired.is_empty() {
        save(path, state)?;
        for marker in retired {
            let _ = fs::remove_file(marker);
        }
    }
    Ok(())
}

fn confirmed_profile(attempt: &Attempt, result: &Path) -> io::Result<Option<String>> {
    let settings = attempt.profile.join("settings.json");
    let raw = digest(&settings)?;
    let evidence = read_bounded(result)?;
    let matches = raw
        .as_ref()
        .zip(evidence.as_ref())
        .is_some_and(|(raw, evidence)| raw.as_bytes() == evidence)
        && digest(&attempt.profile.join("config.json"))? == attempt.legacy
        && read_copilot_settings(&settings)?
            .as_ref()
            .is_some_and(|parsed| {
                serde_json::to_vec(parsed)
                    .is_ok_and(|bytes| fingerprint(&bytes) == attempt.expected_after)
            })
        && digest(&settings)? == raw;
    Ok(if matches { raw } else { None })
}

fn policy_unconfigured() -> bool {
    // Limit this optional route to the default policy. Configured policy,
    // including an explicit allow, does not use this optional route.
    let wide = |value: &str| {
        OsStr::new(value)
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    let key = wide(r"Software\Policies\Microsoft\IntelligentTerminal");
    [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER]
        .into_iter()
        .all(|hive| {
            [
                "AllowAgentSessionHooks",
                "AllowedAgents",
                "AllowAutomaticApproval",
            ]
            .into_iter()
            .all(|name| {
                let mut size = 0;
                let name = wide(name);
                let result = unsafe {
                    RegGetValueW(
                        hive,
                        key.as_ptr(),
                        name.as_ptr(),
                        RRF_RT_ANY,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        &mut size,
                    )
                };
                matches!(result, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)
            })
        })
}

pub(crate) fn prepare_servicing(
    pid: u32,
    start: u64,
    allowed: &[String],
    terminal_settings: &Path,
    event: &str,
) {
    if let Err(error) = prepare(pid, start, allowed, terminal_settings, event) {
        tracing::debug!(target: "agent_hooks", reason = ?error.kind(), "servicing handoff not dispatched");
    }
}

fn prepare(
    pid: u32,
    start: u64,
    allowed: &[String],
    terminal_settings: &Path,
    event: &str,
) -> io::Result<()> {
    if event
        .strip_prefix(EVENT_PREFIX)
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .is_none()
        || !terminal_settings.is_absolute()
        || !is_allowed(CliKind::Copilot, allowed)
        || !policy_unconfigured()
    {
        return Ok(());
    }
    let wide: Vec<_> = OsStr::new(event).encode_wide().chain(Some(0)).collect();
    let event_handle = unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, wide.as_ptr()) };
    if event_handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _event_handle = unsafe { OwnedHandle::from_raw_handle(event_handle) };
    let owner_handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if owner_handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let owner_handle = unsafe { OwnedHandle::from_raw_handle(owner_handle) };
    let path = state_path().ok_or_else(invalid)?;
    fs::create_dir_all(path.parent().ok_or_else(invalid)?)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let config = || digest(terminal_settings);
    let preflight = async {
        let try_acquire = || {
            let mutex = try_hook_mutation_mutex()?;
            let lease = try_lease(&path).ok()?;
            let state = load(&path).ok()?;
            // Never hold the shared mutation lock ahead of ordinary startup.
            // Its owner intent is written before it performs startup work,
            // and it retains the same lock until that work finishes.
            if !state
                .owners
                .get(&pid)
                .is_some_and(|intent| intent.owner.start == start && !intent.shutdown)
            {
                return None;
            }
            Some((mutex, lease, state))
        };
        let ((_mutex, _lease, mut state), deadline) =
            acquire_for_lifecycle(HookLifecycleAction::Startup, Instant::now(), try_acquire)
                .await
                .ok_or_else(invalid)?;
        let (owner, _) = validate_owner(&state, &std::env::current_exe()?, pid, start)?;
        let settings = config()?.ok_or_else(invalid)?;
        if process(pid)?.as_ref() != Some(&owner)
            || !startup_sessions_enabled(false, Some(terminal_settings))
        {
            return Err(invalid());
        }
        let profile = active_profile(CliKind::Copilot).ok_or_else(invalid)?;
        if !profile.is_absolute() || has_pending_for_active_profile(&state, CliKind::Copilot) {
            return Err(invalid());
        }
        let source = owner
            .image
            .parent()
            .ok_or_else(invalid)?
            .join(r"wt-agent-hooks\copilot");
        let exe = which::which("copilot").map_err(|_| invalid())?;
        if !exe.is_absolute()
            || !exe
                .extension()
                .and_then(OsStr::to_str)
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            || exe.starts_with(owner.image.parent().ok_or_else(invalid)?)
        {
            return Err(invalid());
        }
        if normalized_path_components(&exe.canonicalize()?).starts_with(
            &normalized_path_components(owner.image.parent().ok_or_else(invalid)?),
        ) {
            return Err(invalid());
        }
        let exe_metadata = exe.metadata()?;
        if !exe_metadata.is_file() {
            return Err(invalid());
        }
        let provider = Provider {
            kind: CliKind::Copilot,
            exe: exe.clone(),
            profile: profile.clone(),
            source: source.clone(),
            #[cfg(test)]
            fixture_env: None,
        };
        let settings_file = profile.join("settings.json");
        let legacy_file = profile.join("config.json");
        let raw_digest = digest(&settings_file)?.ok_or_else(invalid)?;
        let legacy = digest(&legacy_file)?;
        let before = provider.snapshot()?;
        timeout_at(deadline, async {
            provider.assert_source(&before).await?;
            if !provider.can_begin_cleanup(&before, provider.plugin().await?) {
                return Err(invalid());
            }
            Ok(())
        })
        .await
        .map_err(io::Error::other)??;
        let parsed = read_copilot_settings(&settings_file)?.ok_or_else(invalid)?;
        let legacy_parsed =
            read_copilot_settings(&legacy_file)?.unwrap_or_else(|| serde_json::json!({}));
        if !copilot_force_inventory_is_safe(&parsed, &legacy_parsed)
            || digest(&settings_file)?.as_deref() != Some(&raw_digest)
            || digest(&legacy_file)? != legacy
            || config()?.as_deref() != Some(&settings)
            || !policy_unconfigured()
        {
            return Err(invalid());
        }
        let id = uuid::Uuid::new_v4();
        let expected_after =
            fingerprint(&serde_json::to_vec(&copilot_force_expected(parsed, true)?)?);
        let attempt = Attempt {
            profile,
            source,
            expected_after,
            legacy,
            prepared: now(),
        };
        retire_unsignaled(&path, &mut state)?;
        if state.servicing.len() >= 64 {
            return Err(invalid());
        }
        let receipt_key = state.receipt_key(CliKind::Copilot, &attempt.profile);
        state.servicing.insert(id.to_string(), attempt.clone());
        save(&path, &state)?;
        Ok::<_, io::Error>((
            id,
            (attempt, raw_digest),
            settings,
            exe,
            exe_metadata,
            receipt_key,
        ))
    };
    let (id, plan, settings, exe, exe_metadata, receipt_key) = runtime.block_on(async {
        tokio::select! {
            result = preflight => result,
            _ = async {
                while unsafe { WaitForSingleObject(owner_handle.as_raw_handle(), 0) }
                    == windows_sys::Win32::Foundation::WAIT_TIMEOUT
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            } => Err(invalid()),
        }
    })?;
    // Dispatch while the package and exact host are still running. The
    // package-independent child owns the wait; WTA never races teardown
    // to create another process after WM_ENDSESSION.
    if unsafe { WaitForSingleObject(owner_handle.as_raw_handle(), 0) }
        != windows_sys::Win32::Foundation::WAIT_TIMEOUT
        || !is_allowed(CliKind::Copilot, allowed)
        || !policy_unconfigured()
        || config()?.as_deref() != Some(&settings)
    {
        if let (Some(_mutex), Ok(_lease)) = (try_hook_mutation_mutex(), try_lease(&path)) {
            if let Ok(mut state) = load(&path) {
                state.servicing.remove(&id.to_string());
                let _ = save(&path, &state);
            }
        }
        return Ok(());
    }
    let dispatch = Dispatch {
        parent: pid,
        start: start.to_string(),
        event,
        terminal_settings,
        terminal_fingerprint: settings,
        host_families: HOST_FAMILIES,
        expires: plan.0.prepared.saturating_add(MAX_AGE),
        profile: &plan.0.profile,
        source: &plan.0.source,
        executable: &exe,
        executable_length: exe_metadata.file_size().to_string(),
        executable_modified: exe_metadata.last_write_time().to_string(),
        config: plan.1,
        legacy: &plan.0.legacy,
        ledger: &path,
        attempt: id.to_string(),
        receipt_key,
        lock: path.with_extension("lock"),
        result: result_path(&path, id),
    };
    let child = dispatch_system_command(&dispatch)?;
    tracing::debug!(target: "agent_hooks", pid = child.id(), "servicing executor dispatched before shutdown");
    Ok(())
}

fn dispatch_system_command(dispatch: &Dispatch<'_>) -> io::Result<Child> {
    let directory = system_directory()?;
    // The environment carries fixed embedded executable bytes and separate
    // typed JSON. Neither is expanded or parsed by cmd.
    let loader = encoded("$ErrorActionPreference='Stop';&([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($env:WTA_SERVICING_PROGRAM))))");
    let command = format!(
        r#"/d /v:off /s /c ".\WindowsPowerShell\v1.0\powershell.exe -NoLogo -NoProfile -NonInteractive -EncodedCommand {loader}""#
    );
    SystemCommand::new(directory.join("cmd.exe"))
        .raw_arg(command)
        .current_dir(&directory)
        .env(
            "PSModulePath",
            directory.join(r"WindowsPowerShell\v1.0\Modules"),
        )
        .env("WTA_SERVICING_PROGRAM", encoded_program())
        .env("WTA_SERVICING_DATA", serde_json::to_string(dispatch)?)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn system_directory() -> io::Result<PathBuf> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemDirectoryW(path: *mut u16, size: u32) -> u32;
    }
    let mut directory = [0u16; 260];
    let length =
        unsafe { GetSystemDirectoryW(directory.as_mut_ptr(), directory.len() as u32) } as usize;
    if !(1..directory.len()).contains(&length) {
        return Err(invalid());
    }
    Ok(OsString::from_wide(&directory[..length]).into())
}

pub(super) async fn reconcile(path: &Path, state: &mut State, owner: &Owner) -> io::Result<()> {
    let Some(profile) = active_profile(CliKind::Copilot) else {
        return Ok(());
    };
    let key = state.receipt_key(CliKind::Copilot, &profile);
    if state.pending.contains_key(&key) {
        return Ok(());
    }
    let settings = profile.join("settings.json");
    let results: Vec<_> = state
        .servicing
        .iter()
        .filter_map(|(id, attempt)| {
            if !paths_equivalent(&profile, &attempt.profile)
                || now().saturating_sub(attempt.prepared) > MAX_AGE
            {
                return None;
            }
            let result = result_path(path, uuid::Uuid::parse_str(id).ok()?);
            result.is_file().then(|| (id.clone(), result))
        })
        .collect();
    for (id, result) in results {
        let attempt = state.servicing.get(&id).ok_or_else(invalid)?;
        let raw = confirmed_profile(attempt, &result)?;
        if raw.is_some()
            && is_allowed(CliKind::Copilot, &[])
            && active_profile(CliKind::Copilot)
                .as_ref()
                .is_some_and(|current| paths_equivalent(current, &profile))
        {
            let provider = Provider {
                kind: CliKind::Copilot,
                exe: which::which("copilot").map_err(|_| invalid())?,
                profile: profile.clone(),
                source: owner
                    .image
                    .parent()
                    .ok_or_else(invalid)?
                    .join(r"wt-agent-hooks\copilot"),
                #[cfg(test)]
                fixture_env: None,
            };
            let after = provider.snapshot()?;
            provider.assert_source(&after).await?;
            if after == Snapshot::default()
                && provider.plugin().await? == Installed::Missing
                && digest(&settings)? == raw
                && confirmed_profile(attempt, &result)? == raw
            {
                state.pending.insert(
                    key.clone(),
                    Receipt {
                        profile: profile.clone(),
                        source: attempt.source.clone(),
                        after: Some(after),
                        plugin_removal_pending: false,
                        unregister_pending: false,
                    },
                );
            }
        }
        state.servicing.remove(&id);
        save(path, state)?;
        let _ = fs::remove_file(result);
        if state.pending.contains_key(&key) {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servicing_cap_reclaims_only_positively_unsignaled_attempts() {
        let root = std::env::current_exe()
            .unwrap()
            .with_file_name(format!("wta-servicing-cap-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _fixture = Cleanup(root.clone());
        let path = root.join("lifecycle.json");
        let mut state = State::default();
        let mut insert = |prepared| {
            let id = uuid::Uuid::new_v4();
            state.servicing.insert(
                id.to_string(),
                Attempt {
                    profile: root.join("profile"),
                    source: root.join("source"),
                    expected_after: String::new(),
                    legacy: None,
                    prepared,
                },
            );
            result_path(&path, id)
        };
        let live = insert(now());
        let expired = now().saturating_sub(MAX_AGE + 1);
        let unknown = insert(expired);
        let confirmed = insert(expired);
        fs::write(&confirmed, b"confirmation must survive").unwrap();
        fs::write(confirmed.with_extension("unsignaled"), b"unsignaled").unwrap();
        let malformed = insert(now());
        fs::write(malformed.with_extension("unsignaled"), b"partial").unwrap();
        let mut retired = Vec::new();
        for _ in 4..64 {
            let marker = insert(now()).with_extension("unsignaled");
            fs::write(&marker, b"unsignaled").unwrap();
            retired.push(marker);
        }
        assert_eq!(state.servicing.len(), 64);
        save(&path, &state).unwrap();

        retire_unsignaled(&path, &mut state).unwrap();

        let saved = load(&path).unwrap();
        assert_eq!(saved.servicing.len(), 4);
        for result in [&live, &unknown, &confirmed, &malformed] {
            let id = result.file_stem().unwrap().to_str().unwrap();
            assert!(saved
                .servicing
                .contains_key(id.strip_prefix("servicing-").unwrap()));
        }
        assert_eq!(fs::read(&confirmed).unwrap(), b"confirmation must survive");
        assert!(retired.into_iter().all(|marker| !marker.exists()));
    }

    #[test]
    fn servicing_scan_ignores_unrelated_hosts_and_blocks_uncertain_relevant_hosts() {
        // Load only scan functions, never the servicing program or real profiles.
        let script = r#"
$ErrorActionPreference = 'Stop'
$program = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($env:WTA_SERVICING_PROGRAM))
$tokens = $errors = $null
$ast = [Management.Automation.Language.Parser]::ParseInput($program, [ref]$tokens, [ref]$errors)
if ($errors) { throw ($errors | Out-String) }
foreach ($fn in $ast.EndBlock.Statements) {
    if ($fn -is [Management.Automation.Language.FunctionDefinitionAst] -and
        $fn.Name -in 'HostApi','TerminalProcesses','HostFamily','OtherHost') {
        . ([ScriptBlock]::Create($fn.Extent.Text))
    }
}
# Bind the actual interop and query this test process, not any host.
$null = HostFamily $PID
$plan = @{ host_families = (ConvertFrom-Json $env:WTA_TEST_HOST_FAMILIES) }
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
try { $currentUser = $identity.User.Value } finally { $identity.Dispose() }
$foreignUser = if ($currentUser -eq 'S-1-5-18') { 'S-1-5-19' } else { 'S-1-5-18' }
function TerminalProcesses {
    @{ Id = 1; User = $foreignUser }
    @{ Id = 2; User = $currentUser }
    @{ Id = 3; User = $null }
}
function HostFamily($id) {
    if ($id -eq 1) { throw 'foreign host must not be inspected' }
    if ($id -eq 2) {
        if ($scenario -eq 'same-user-live') { return $plan.host_families[0].ToUpperInvariant() }
        return 'Microsoft.WindowsTerminal_8wekyb3d8bbwe'
    }
    if ($scenario -eq 'uncertain') { throw 'cannot inspect candidate' }
    if ($scenario -eq 'live') { return $plan.host_families[1] }
}
$scenario = 'unpackaged'
if (OtherHost) { throw 'unrelated hosts blocked servicing' }
$scenario = 'same-user-live'
if (-not (OtherHost)) { throw 'same-user packaged host was missed' }
$scenario = 'live'
if (-not (OtherHost)) { throw 'packaged host with an unknown SID was missed' }
$scenario = 'uncertain'
$blocked = $false
try { $null = OtherHost }
catch { if ($_.Exception.Message -ne 'cannot inspect candidate') { throw }; $blocked = $true }
if (-not $blocked) { throw 'uncertain candidate did not block servicing' }
"#;
        let output = SystemCommand::new(
            system_directory()
                .unwrap()
                .join(r"WindowsPowerShell\v1.0\powershell.exe"),
        )
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
        ])
        .arg(encoded(script))
        .env("WTA_SERVICING_PROGRAM", encoded_program())
        .env(
            "WTA_TEST_HOST_FAMILIES",
            serde_json::to_string(&HOST_FAMILIES).unwrap(),
        )
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn successful_exit_or_changed_opt_out_is_not_receipt_evidence() {
        let path =
            std::env::temp_dir().join(format!("wta-servicing-evidence-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _fixture = Cleanup(path.clone());
        let before = serde_json::json!({
            "extraKnownMarketplaces": { "wt-local": {"source":"owned"}, "unrelated": {} },
            "enabledPlugins": { "wt-agent-hooks@wt-local": true, "peer@unrelated": true },
        });
        let after = copilot_force_expected(before, true).unwrap();
        let expected = serde_json::to_vec(&after).unwrap();
        let attempt = Attempt {
            profile: path.clone(),
            source: path.join("retired"),
            expected_after: fingerprint(&expected),
            legacy: None,
            prepared: now(),
        };
        let settings = path.join("settings.json");
        let result = path.join("observed");
        let matches = || confirmed_profile(&attempt, &result).unwrap();
        fs::write(&settings, &expected).unwrap();
        assert_eq!(matches(), None); // No completion evidence.
        fs::write(&result, b"0").unwrap(); // A child exit code is not evidence.
        assert_eq!(matches(), None);
        fs::write(&result, fingerprint(&expected)).unwrap();
        assert_eq!(matches(), Some(fingerprint(&expected)));
        for (plugin, value) in [
            ("wt-agent-hooks@wt-local", false),
            ("peer@unrelated", false),
        ] {
            let mut changed = after.clone();
            changed["enabledPlugins"][plugin] = value.into();
            let changed = serde_json::to_vec(&changed).unwrap();
            fs::write(&settings, &changed).unwrap();
            // Even a hash matching the current file isn't a valid outcome
            // when it differs semantically from the authorized transition.
            fs::write(&result, fingerprint(&changed)).unwrap();
            assert_eq!(matches(), None);
        }
    }
}
