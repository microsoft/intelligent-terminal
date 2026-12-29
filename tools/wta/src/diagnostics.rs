use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

pub(crate) mod context;
pub(crate) mod hooks;
pub(crate) mod provider;
mod sidebar;
pub(crate) mod startup;
mod ui;

// Only an isolated E2E run needs to join a known fixture ID to local log
// records. Ordinary runs log no alias. Neither the salt nor aliases are packed.
pub(crate) fn test_alias(value: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    static SALT: std::sync::OnceLock<Option<uuid::Uuid>> = std::sync::OnceLock::new();
    let salt = SALT
        .get_or_init(|| std::env::var("ITE2E_LOG_SALT").ok()?.parse().ok())
        .as_ref()?;
    let mut hash = Sha256::new();
    hash.update(salt.simple().to_string());
    hash.update(value.as_bytes());
    Some(format!("{:x}", hash.finalize()))
}

// Only the owning helper may reply. The random, single-completion
// event names never enter the bundle. No extra wtcli process per command.
pub(crate) fn acknowledge(
    params: &serde_json::Value,
    owner: Option<&str>,
    trigger: bool,
) -> Option<uuid::Uuid> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};

    let id = params.get("diagnosticId")?.as_str()?;
    if owner.is_none_or(str::is_empty) || params.get("tab_id").and_then(|v| v.as_str()) != owner {
        return None;
    }
    let id = uuid::Uuid::parse_str(id).ok()?;
    let suffix = if trigger { "trigger" } else { "informational" };
    let name: Vec<u16> = format!(
        "Local\\IT.Shell.{}.{suffix}\0",
        id.to_string().to_ascii_uppercase()
    )
    .encode_utf16()
    .collect();
    // SAFETY: the string is NUL terminated and lives through OpenEventW.
    // The handle is private to this call. A closed/evicted record stays unknown.
    unsafe {
        let handle = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if handle.is_null() {
            return None;
        }
        let signaled = SetEvent(handle);
        CloseHandle(handle);
        (signaled != 0).then_some(id)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Status {
    Zero,
    Nonzero,
    Unknown,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Helper {
    Informational,
    Trigger,
    Unknown,
    Conflict,
}

#[derive(Deserialize, Serialize)]
#[serde(
    tag = "event",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Record {
    ShellCompletion {
        sequence: u64,
        elapsed_ms: u64,
        pane: u32,
        reported_status: Status,
        published: bool,
        helper: Helper,
    },
    DetectedGroup {
        sequence: u64,
        elapsed_ms: u64,
        pane: u32,
        completion: Option<u64>,
        visible: bool,
    },
}

impl Record {
    fn sequence(&self) -> u64 {
        match self {
            Self::ShellCompletion { sequence, .. } | Self::DetectedGroup { sequence, .. } => {
                *sequence
            }
        }
    }
}

// These private ordinal tables mirror FirstRun in FreDiagnostics.h.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FirstRun {
    phase: usize,
    last_problem: usize,
    last_policy: usize,
    saves: u32,
    completion_handled: bool,
    settings_write_failed: bool,
}

impl FirstRun {
    fn encode(&self) -> Result<serde_json::Value> {
        const PHASES: &[&str] = &[
            "unknown",
            "notRequired",
            "required",
            "welcome",
            "settings",
            "saving",
            "agentSetup",
            "shellIntegration",
            "hooks",
            "blocked",
            "saved",
            "dismissed",
        ];
        const PROBLEMS: &[&str] = &[
            "none",
            "prerequisite",
            "policy",
            "shellIntegration",
            "hooks",
        ];
        const POLICIES: &[&str] = &["unobserved", "notNeeded", "remediated", "failed"];
        ensure!(
            self.phase < PHASES.len()
                && self.last_problem < PROBLEMS.len()
                && self.last_policy < POLICIES.len(),
            "unknown first-run observation"
        );
        Ok(serde_json::json!({
            "phase": PHASES[self.phase],
            "lastProblem": PROBLEMS[self.last_problem],
            "lastPolicy": POLICIES[self.last_policy],
            "saves": self.saves,
            "completionHandled": self.completion_handled,
            "settingsWriteFailed": self.settings_write_failed
        }))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Snapshot {
    first_run: FirstRun,
    sidebar: sidebar::Snapshot,
    ui_trail: ui::Snapshot,
    shell: Vec<Record>,
    startup: Vec<startup::Channel>,
    providers: Vec<startup::Channel>,
    evicted_panes: u32,
    evicted: u32,
}

fn encode(input: &[u8]) -> Result<[(&'static str, Vec<u8>); 3]> {
    let snapshot: Snapshot = serde_json::from_slice(input)?;
    let records = snapshot.shell;
    ensure!(records.len() <= 128, "too many shell records");
    let mut events = Vec::new();
    let dropped = records
        .first()
        .map_or(0, |r| r.sequence().saturating_sub(1));
    for (index, record) in records.iter().enumerate() {
        ensure!(
            dropped.checked_add(index as u64 + 1) == Some(record.sequence()),
            "invalid sequence"
        );
        serde_json::to_writer(&mut events, record)?;
        events.push(b'\n');
    }
    let mut startup = Vec::new();
    let (startup_count, missing, unavailable) = startup::encode(&snapshot.startup, &mut startup)?;
    snapshot.sidebar.validate()?;
    let provider = provider::encode(&snapshot.providers, snapshot.evicted_panes)?;
    let (trail, ui_count, ui_lost) = snapshot.ui_trail.encode()?;
    let count = records.len()
        + startup_count
        + snapshot.sidebar.events.len()
        + provider.events.len()
        + ui_count;
    let lost = dropped
        .checked_add(missing)
        .and_then(|n| n.checked_add(provider.missing))
        .and_then(|n| n.checked_add(snapshot.sidebar.dropped))
        .and_then(|n| n.checked_add(ui_lost))
        .ok_or_else(|| anyhow::anyhow!("invalid loss count"))?;
    let manifest = serde_json::json!({
        "schemaVersion": 11,
        "uiTrail": trail,
        "provider": provider,
        "sidebar": snapshot.sidebar,
        "firstRun": snapshot.first_run.encode()?,
        "scope": "currentWindowAndHostHistory",
        "status": if count == 0 && snapshot.first_run.phase == 0 && snapshot.sidebar.tabs == 0 { "empty" } else { "partial" },
        "recordCount": count,
        "droppedRecords": lost,
        "startupMissingRecords": missing,
        "evictedHelpers": snapshot.evicted,
        "helpersWithoutStart": unavailable,
        "covered": ["shellCompletion", "helperDispatch", "detectedGroupVisibility", "agentStartup", "authentication", "firstRun", "sidebar", "providerHooks", "acpPrompts", "masterHookReconciliation", "hookBridgeDrops", "autoFix", "approvalLayout", "plannerContext", "sessionCwd", "agentExecutionSource", "uiTrail", "lineEditing", "uiHistory", "windowHistory"],
        "notCovered": ["accountState", "agentInput", "sessionContents", "otherActivationClients", "upstreamProviderEvents",
                       "pluginRuntime", "manualHookChanges", "wslRuntime", "crashCause", "fullRunHistory", "otherWindowDetails", "analysisResults"],
        "interpretation": {
            "windowHistory": "Prior host runs only. First two initialized windows, last known setup phase, latest two helpers (startup and auth stages only), last 16 shell events renumbered within each window. OmittedWindows and evictedHelpers count excluded windows and channels, not events. Sample is best effort at initialization and about every five seconds; windowClosing precedes pane teardown, not proof of shutdown. Later outcomes or receipts can be missing. Ordinals do not link windows, runs or streams.",
            "uiTrail": "Last 16 selected milestones per host across windows, not per tab. ShutdownObserved means the shutdown hook ran; absence is not proof of a crash. Recording is best effort, not disk durability. ReorderSynced and SelectionApplied mean calls returned. Menu requests are from Agent; acceptance includes direct handling. Flyouts include shell menus. No overflow or command execution evidence.",
            "uiHistory": "Prior exclusive writers newest first, not all launches. Up to 20 starts under seven days, three package versions including current. Busy means a sharing conflict. InvalidSlots counts damaged pairs including degraded recoveries; their last action or shutdown may be lost. Omitted counts retention exclusions at startup and collection, not lifetime losses. Event counts include retained history. No join to current helper or window.",
            "lineEditing": "Helper decoded shortcuts, not physical keys. Shift or Alt line insertion changes the draft; Alt can encode Shift. ControlJIgnored is the unhandled control chord. Not submission or rendering. First 64 startup slots only.",
            "context": "AgentHost or AgentWsl is Master selection, not launch success. PlannerContext compares pane cwd to the submitted source directory as exact text, not the live process. Output names the capture path, not agent receipt. Terminal report compares shell directory updates across non-metadata context requests on that pane; firstReport is a baseline. NoNewReport can indicate stale context or no activity. Sampling is not atomic. No cross-stream request identity.",
            "cwd": "Master cwd compares registry snapshots around selected hooks, not Sidebar rendering. Unbound means no known session for a directory change. Changed is not proof the hook alone caused it. WslSourceRejected is a bridge source check failure, not evidence of a WSL process. External hooks that never reach the bridge are not observable.",
            "interactions": "Helper observations share the first 64 startup slots. FixDispatched is local handoff, not agent receipt. No request identity: concurrent fixes may interleave. Escape names the consuming branch, not all keys. FixDismissed confirms removal from turn state. Render changes follow backend flush, not screen visibility. Hidden includes occlusion. ApprovalSuppressedMenu means approval had space and autocomplete yielded. InteractionCleared ends menu/approval layout, not proof of a decision.",
            "hooks": "Master startup check replayed per helper connection at observation time, not a new install. Plan is intended work; flags describe final detection. Failed includes lock or command failures. Incomplete means repair still planned. WindowsApps is a path hint only. Complete ends the check, not proof of plugin loading, access or delivery.",
            "provider": "First 64 selected observations per retained pane. wtcli records drops, not delivery. Filtered includes invalid inputs and intentionally suppressed events. Master excludedWorker and unresolvedSession precede planning. Ignored means no planned transition. Changed includes metadata. Tool return is not approval. Pane ordinals and clocks are local to this stream, not session identities. Unavailable and evicted count channels.",
            "prompts": "In startup, masterPrompt operations identify turns within a helper, not connections. Queued is not execution. Responded is a local handoff, not rendering. Failed includes lost connections. Helper stages are independent observations. FirstUpdate is the first session update while timing a turn, not necessarily text. Native hooks and ACP turns are separate paths.",
            "sidebar": "Last 64 page events, included in recordCount. Milliseconds from page creation. Nonzero operations link one Sidebar activation to its receipt, not to a specific tab or session. Receipt queries are recorded on return.",
            "tabs": "Compare page tabs, stripTabs and listTabs only in stable vertical layout. Visible and collapsed count realized containers, not pixels. Search and agent filters can hide tabs.",
            "sessions": "Status totals are from the last committed history response before filtering and grouping. Projected rows can exclude sessions represented by tabs. Ready is history readiness, not agent readiness. Pane closure is a local signal, not Master acknowledgement.",
            "firstRun": "Latest overlay phase. Last problem and policy result may precede a retry. Completion is not sign-in.",
            "authentication": "Helper cancellation stops waiting, not the provider. A late provider result does not establish sign-in, a session, or readiness.",
            "history": "Bootstrap response does not establish session list contents or visibility.",
            "startup": "Grouped by helper. Operation 0 is helper-wide. Milliseconds since lease request. Only the first 64 observations per retained helper are captured.",
            "pool": "Pool reuse includes waiting for another initializer. Spawn and initialize refer only to work done by this request, not background discovery.",
            "attempts": "Pipe events count connection attempts. Startup failure reports count attempts in the shared startup budget, including other requests. Zero means not applicable or unavailable.",
            "ui": "Helper connected state with session capabilities (ready) or without (placeholder), not proof of rendering or prompt completion.",
            "reportedStatus": "Shell report only, not actual command success.",
            "helper": "Branch observed by snapshot; trigger does not confirm analysis or UI.",
            "detectedGroup": "XAML visibility for the linked completion sequence, not proof of user perception. Null means unlinked.",
            "missing": "No event does not establish inactivity or absence of errors."
        }
    });
    Ok([
        ("collection-manifest.json", serde_json::to_vec(&manifest)?),
        ("events/shell.jsonl", events),
        ("events/startup.jsonl", startup),
    ])
}

pub(crate) fn pack() -> Result<()> {
    // 40 windows x (128 decimal u64s, 16 shell rows and metadata) < 280 KiB.
    // Reserve another 128 KiB for live channels, shell, sidebar and UI trails.
    const LIMIT: usize = 416 * 1024;
    let mut input = Vec::new();
    File::open("snapshot.json")?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut input)?;
    ensure!(input.len() <= LIMIT, "oversized diagnostic snapshot");
    let entries = encode(&input)?;
    let file = File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open("bundle.tmp")?;
    let mut writer = ZipWriter::new(file);
    for (name, bytes) in &entries {
        writer.start_file(*name, SimpleFileOptions::default())?;
        writer.write_all(bytes)?;
    }
    let file = writer.finish()?;
    file.sync_all()?;
    let mut archive = ZipArchive::new(file)?;
    ensure!(archive.len() == entries.len(), "wrong entry count");
    for (name, expected) in entries {
        let mut data = Vec::new();
        archive
            .by_name(name)?
            .take(expected.len() as u64 + 1)
            .read_to_end(&mut data)?;
        ensure!(data == expected, "archive verification failed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_trail() -> serde_json::Value {
        serde_json::json!({"source":0,"recording":false,"version":[0,0,0,0],"current":[],"history":[],"dropped":0,"invalidSlots":0,"omitted":0})
    }

    #[test]
    fn rejects_untyped_or_discontinuous_evidence() {
        let mut event = serde_json::json!({"event":"shellCompletion", "pane":1, "sequence":5,
            "elapsedMs":10, "reportedStatus":"zero", "helper":"informational", "published":true});
        let snapshot = |events: serde_json::Value| {
            encode(
                serde_json::json!({"uiTrail":empty_trail(),"shell":events,"startup":[],"evicted":0,"providers":[],"evictedPanes":0,"sidebar":sidebar::Snapshot::default(),"firstRun":{"phase":1,"lastProblem":0,"lastPolicy":0,"saves":0,"completionHandled":false,"settingsWriteFailed":false}})
                    .to_string()
                    .as_bytes(),
            )
        };
        let encode_one = |e: &serde_json::Value| snapshot(serde_json::json!([e]));
        let entries = encode_one(&event).unwrap();
        let manifest: serde_json::Value = serde_json::from_slice(&entries[0].1).unwrap();
        assert_eq!(manifest["droppedRecords"], 4);
        assert!(snapshot(serde_json::json!([event, event])).is_err());
        event["command"] = "private".into();
        assert!(encode_one(&event).is_err());
        event.as_object_mut().unwrap().remove("command");
        event["helper"] = "private".into();
        assert!(encode_one(&event).is_err());
    }

    #[test]
    fn first_run_retains_policy_failure_across_retry_without_free_text() {
        let mut snapshot = serde_json::json!({"uiTrail":empty_trail(),"shell":[],"startup":[],"evicted":0,"providers":[],"evictedPanes":0,"sidebar":sidebar::Snapshot::default(),"firstRun":{
            "phase":10,"lastProblem":2,"lastPolicy":3,"saves":2,"completionHandled":true,"settingsWriteFailed":false
        }});
        let entries = encode(snapshot.to_string().as_bytes()).unwrap();
        let manifest: serde_json::Value = serde_json::from_slice(&entries[0].1).unwrap();
        assert_eq!(manifest["status"], "partial");
        assert_eq!(manifest["firstRun"]["phase"], "saved");
        assert_eq!(manifest["firstRun"]["lastProblem"], "policy");
        snapshot["firstRun"]["phase"] = 255.into();
        assert!(encode(snapshot.to_string().as_bytes()).is_err());
        snapshot["firstRun"]["phase"] = 1.into();
        snapshot["firstRun"]["message"] = "private".into();
        assert!(encode(snapshot.to_string().as_bytes()).is_err());
    }
}
