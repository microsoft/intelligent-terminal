use super::startup::{Stage, Trace};
use crate::agent_hooks_installer::{
    is_under_windows_apps, CliKind, InstallAction, ReconciliationResult,
};
use anyhow::{ensure, Result};
use std::sync::OnceLock;
use tokio::sync::watch;

// One background reconciliation per Master. Retain only its finite projection,
// not the installer report (which contains paths and command errors).
enum Check {
    Pending,
    Complete(Vec<u16>),
    Aborted,
}

static CHECK: OnceLock<watch::Sender<Check>> = OnceLock::new();

pub(crate) fn start() {
    CHECK.get_or_init(|| watch::channel(Check::Pending).0);
}

pub(crate) fn finish(result: Option<&ReconciliationResult>) {
    if let Some(tx) = CHECK.get() {
        tx.send_replace(match result {
            Some(result) => Check::Complete(project(result)),
            None => Check::Aborted,
        });
    }
}

pub(super) fn observe(trace: Trace) {
    let Some(tx) = CHECK.get() else {
        trace.record(Stage::HooksDisabled);
        return;
    };
    let mut rx = tx.subscribe();
    match &*rx.borrow_and_update() {
        // A plugin command may never return. Bound waiting observers even
        // when clients disconnect and repeatedly open new helpers.
        Check::Pending if tx.receiver_count() > super::startup::CAPACITY => {
            return trace.record(Stage::HooksObserverLimit);
        }
        Check::Pending => trace.record(Stage::HooksPending),
        state => return report(trace, state),
    }
    tokio::spawn(async move {
        if rx.changed().await.is_ok() {
            report(trace, &rx.borrow());
        }
    });
}

fn report(trace: Trace, state: &Check) {
    let Check::Complete(rows) = state else {
        trace.record(Stage::HooksAborted);
        return;
    };
    for &flags in rows {
        trace.hook_check(flags);
    }
    trace.record(Stage::HooksComplete);
}

// Low three bits index CliKind::ALL, next two bits hold the plan.
const PRESENT: u16 = 1 << 5;
const REGISTERED: u16 = 1 << 6;
const VALID: u16 = 1 << 7;
const INSTALLED: u16 = 1 << 8;
const ENABLED: u16 = 1 << 9;
const FALLBACK: u16 = 1 << 10;
const WINDOWS_APPS: u16 = 1 << 11;
const FAILED: u16 = 1 << 12;
const INCOMPLETE: u16 = 1 << 13;

fn project(result: &ReconciliationResult) -> Vec<u16> {
    let mut rows = Vec::new();
    for (index, &kind) in CliKind::ALL.iter().enumerate() {
        let name = kind.name();
        let Some(row) = result.status.clis.iter().find(|row| row.name == name) else {
            continue;
        };
        let action = result.plan.iter().find(|(cli, _)| *cli == kind);
        let plan = match action.map(|(_, action)| action) {
            Some(InstallAction::Install) => 1,
            Some(InstallAction::Upgrade) => 2,
            _ if row.binary_on_path => 0,
            _ => 3,
        };
        let mut word = index as u16 | plan << 3;
        // Historical Windows bundles differ in PreToolUse behavior. A marker
        // identifies a release family, not the commands actually loaded.
        if kind == CliKind::Antigravity {
            word |= match row.installed_version.as_deref() {
                Some("0.1.2") => 1 << 14,
                Some("0.1.3") => 2 << 14,
                Some("0.1.4") => 3 << 14,
                _ => 0,
            };
        }
        for (flag, set) in [
            (PRESENT, row.binary_on_path),
            (REGISTERED, row.marketplace_registered),
            (VALID, row.marketplace_path_valid),
            (INSTALLED, row.plugin_installed),
            (ENABLED, row.plugin_enabled),
            (FALLBACK, row.detection_fallback.is_some()),
            (
                WINDOWS_APPS,
                row.marketplace_path
                    .as_deref()
                    .is_some_and(|p| is_under_windows_apps(p.as_ref())),
            ),
            (FAILED, result.spawn_failures.iter().any(|f| f.cli == name)),
            (INCOMPLETE, result.missing.contains(&name)),
        ] {
            if set {
                word |= flag;
            }
        }
        rows.push(word);
    }
    rows
}

pub(super) fn decode(word: u16, helper: usize, elapsed: u64) -> Result<serde_json::Value> {
    let provider = CliKind::ALL
        .get(usize::from(word & 7))
        .ok_or_else(|| anyhow::anyhow!("unknown hook provider"))?;
    ensure!(
        *provider == CliKind::Antigravity || word >> 14 == 0,
        "unexpected hook marker"
    );
    let plan = ["skip", "install", "upgrade", "notDetected"][usize::from(word >> 3 & 3)];
    let mut row = serde_json::json!({
        "event":"hookCheck", "helper":helper, "elapsedMs":elapsed, "provider":provider.name(),
        "plan":plan, "detected":word & PRESENT != 0, "registered":word & REGISTERED != 0,
        "pathValid":word & VALID != 0, "installed":word & INSTALLED != 0, "enabled":word & ENABLED != 0,
        "fallback":word & FALLBACK != 0, "windowsApps":word & WINDOWS_APPS != 0,
        "failed":word & FAILED != 0, "incomplete":word & INCOMPLETE != 0
    });
    if *provider == CliKind::Antigravity {
        row["bundleMarker"] =
            ["unknown", "0.1.2", "0.1.3", "0.1.4"][usize::from(word >> 14)].into();
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_hooks_installer::{BundleSourceInfo, CliStatus, InstallFailure, StatusReport};

    #[test]
    fn projection_separates_detection_from_failure_without_exporting_private_fields() {
        let result = ReconciliationResult {
            plan: vec![(CliKind::Copilot, InstallAction::Upgrade)],
            status: StatusReport {
                schema_version: 1,
                bundle_source: BundleSourceInfo {
                    kind: "none",
                    path: Some("PRIVATE".into()),
                },
                clis: vec![CliStatus {
                    name: "copilot",
                    binary_on_path: true,
                    binary_path: Some("PRIVATE".into()),
                    marketplace_registered: true,
                    marketplace_path: Some(r"C:\WindowsApps\PRIVATE".into()),
                    marketplace_path_valid: true,
                    plugin_installed: true,
                    plugin_enabled: true,
                    installed_version: Some("PRIVATE".into()),
                    bundle_version: None,
                    detection_fallback: None,
                }],
            },
            spawn_failures: vec![InstallFailure {
                cli: "copilot",
                reason: "PRIVATE".into(),
            }],
            missing: vec!["copilot"],
        };
        let flags = project(&result)[0];
        let row = decode(flags, 1, 2).unwrap();
        assert_eq!(row["plan"], "upgrade");
        for key in ["enabled", "windowsApps", "incomplete", "failed"] {
            assert_eq!(row[key], true);
        }
        assert!(!row.to_string().contains("PRIVATE"));
        assert!(decode(flags | 1 << 14, 1, 2).is_err());
        assert!(decode(7, 1, 2).is_err());
    }
}
