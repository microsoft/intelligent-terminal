// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::path::Path;

use serde_json::{Map, Value};

use super::{paths_equivalent, MARKETPLACE_NAME};

#[derive(Debug, PartialEq)]
pub(super) enum Repoint {
    Unchanged,
    Conflict,
    Replace { expected: Value, updated: Value },
}

/// Prepare the single entry only. Profile selection, package validation and
/// provider policy must already have been checked by the caller.
pub(super) fn plan_repoint(
    user: &Map<String, Value>,
    observed: &Map<String, Value>,
    destination: &Path,
    is_owned: impl FnOnce(&Path) -> bool,
) -> Repoint {
    if user != observed {
        return Repoint::Conflict;
    }
    let Some(entry) = user.get(MARKETPLACE_NAME) else {
        return Repoint::Unchanged;
    };
    let source = &entry["source"];
    if source["source"].as_str() != Some("directory") {
        return Repoint::Unchanged;
    }
    let Some(prior) = source["path"].as_str().map(Path::new) else {
        return Repoint::Conflict;
    };
    if !prior.is_absolute() || !destination.is_absolute() {
        return Repoint::Conflict;
    }
    if paths_equivalent(prior, destination) {
        return Repoint::Unchanged;
    }
    if !is_owned(prior) {
        return Repoint::Unchanged;
    }
    let Some(path) = destination.to_str() else {
        return Repoint::Conflict;
    };
    let mut updated = entry.clone();
    updated["source"]["path"] = Value::String(path.to_owned());
    Repoint::Replace {
        expected: entry.clone(),
        updated,
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use serde_json::json;

    const OLD: &str = r"Q:\WindowsApps\Terminal_A\wt-agent-hooks\copilot";
    const NEW: &str = r"Q:\WindowsApps\Terminal_B\wt-agent-hooks\copilot";

    fn registrations(path: &str) -> Map<String, Value> {
        json!({
            "wt-local": {
                "source": {"source": "directory", "path": path},
                "lastUpdated": "fixture",
            },
            "other": {"source": {"source": "github", "repo": "fixture/other"}},
        })
        .as_object()
        .unwrap()
        .clone()
    }

    #[test]
    fn missing_owned_source_changes_only_its_path_and_preserves_metadata() {
        let regs = registrations(OLD);
        assert_eq!(
            plan_repoint(&regs, &regs, Path::new(NEW), |prior| prior
                == Path::new(OLD)),
            Repoint::Replace {
                expected: regs["wt-local"].clone(),
                updated: registrations(NEW)["wt-local"].clone(),
            }
        );
    }

    #[test]
    fn current_source_does_not_consult_old_ownership() {
        let regs = registrations(NEW);
        assert_eq!(
            plan_repoint(&regs, &regs, Path::new(NEW), |_| panic!("already current")),
            Repoint::Unchanged
        );
    }

    #[test]
    fn non_owned_or_unregistered_catalog_is_inert() {
        let mut regs = registrations(r"Q:\unrelated\copilot");
        assert_eq!(
            plan_repoint(&regs, &regs, Path::new(NEW), |_| false),
            Repoint::Unchanged
        );
        regs.remove("wt-local");
        assert_eq!(
            plan_repoint(&regs, &regs, Path::new(NEW), |_| panic!("not registered")),
            Repoint::Unchanged
        );
    }

    #[test]
    fn disagreement_about_registration_or_siblings_is_a_conflict() {
        let regs = registrations(OLD);
        let mut other = regs.clone();
        other.remove("other");
        assert_eq!(
            plan_repoint(&regs, &other, Path::new(NEW), |_| panic!("conflict")),
            Repoint::Conflict
        );
    }
}
