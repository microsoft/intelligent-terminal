// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::{io, path::Path};

use serde_json::{json, Map, Value};

use super::{
    copilot_package::{read_copilot_settings, CopilotPackage},
    copilot_repoint::{plan_repoint, Repoint},
    copilot_rpc::CopilotRpc,
    paths_equivalent, try_hook_mutation_mutex, CliKind, MARKETPLACE_NAME, PLUGIN_NAME,
};

const MAP: &str = "extraKnownMarketplaces";

pub(super) fn repair(cancel: Option<tokio::sync::watch::Receiver<()>>) {
    match repair_for_current_user(cancel) {
        Ok(true) => {
            tracing::info!(target: "copilot_hooks", "repaired the packaged Copilot marketplace")
        }
        Ok(false) => {}
        Err(error) => tracing::debug!(
            target: "copilot_hooks",
            reason = ?error.kind(),
            "Copilot marketplace servicing did not complete"
        ),
    }
}

fn repair_for_current_user(cancel: Option<tokio::sync::watch::Receiver<()>>) -> io::Result<bool> {
    let Some(_guard) = try_hook_mutation_mutex() else {
        return Ok(false);
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(until_cancelled(cancel, repair_locked(|_| true)))
}

/// Caller owns the WTA mutation mutex. A lifecycle caller can further narrow
/// the old source; normal update repair relies on package ownership alone.
pub(super) async fn repair_locked(receipt_allows: impl Fn(&Path) -> bool) -> io::Result<bool> {
    if !crate::cli::native_agent::hooks_allowed("copilot") {
        return Ok(false);
    }
    let Some(package) = CopilotPackage::registered() else {
        return Ok(false);
    };
    if !package.contains_worker(&std::env::current_exe()?) {
        return Ok(false);
    }
    let Some(destination) = package.catalog() else {
        return Ok(false);
    };
    let Some(profile) = crate::runtime_paths::copilot_profile(None).filter(|home| home.is_dir())
    else {
        return Ok(false);
    };
    let settings = profile.join("settings.json");
    let Some(initial) = read_user_map(&settings) else {
        return Ok(false);
    };
    let owns =
        |old: &Path| package.owns_recoverable_catalog(CliKind::Copilot, old) && receipt_allows(old);
    if !matches!(
        plan_repoint(&initial, &initial, &destination, owns),
        Repoint::Replace { .. }
    ) {
        return Ok(false);
    }
    let Ok(exe) = which::which("copilot") else {
        return Ok(false);
    };
    let mut command = tokio::process::Command::new(exe);
    command.current_dir(&destination);
    repair_with_provider(command, &settings, &destination, &initial, owns, || {
        CopilotPackage::registered().as_ref() == Some(&package)
            && crate::cli::native_agent::hooks_allowed("copilot")
    })
    .await
}

pub(super) async fn until_cancelled(
    cancel: Option<tokio::sync::watch::Receiver<()>>,
    repair: impl std::future::Future<Output = io::Result<bool>>,
) -> io::Result<bool> {
    if let Some(mut cancel) = cancel {
        tokio::select! {
            biased;
            _ = cancel.changed() => Ok(false),
            result = repair => result,
        }
    } else {
        repair.await
    }
}

pub(super) async fn repair_with_provider(
    command: tokio::process::Command,
    settings: &Path,
    destination: &Path,
    initial: &Map<String, Value>,
    is_owned: impl FnOnce(&Path) -> bool,
    still_eligible: impl Fn() -> bool,
) -> io::Result<bool> {
    let Some(initial_settings) = read_copilot_settings(settings).ok().flatten() else {
        return Ok(false);
    };
    if !preserves_legacy_opt_out(settings, &initial_settings) {
        return Ok(false);
    }
    let mut rpc = CopilotRpc::connect(command).await?;
    let paths = rpc.call("user.settings.getPaths", json!({})).await?;
    if !paths["userSettings"]
        .as_str()
        .is_some_and(|path| paths_equivalent(Path::new(path), settings))
    {
        return Ok(false);
    }
    let policy = rpc.call("managedSettings.resolve", json!({})).await?;
    if !unmanaged(&policy) {
        return Ok(false);
    }
    let observed = rpc.call("user.settings.get", json!({})).await?;
    let Some(observed) = observed["settings"][MAP]["value"].as_object() else {
        return Ok(false);
    };
    let Some(raw) = read_copilot_settings(settings).ok().flatten() else {
        return Ok(false);
    };
    let Some(latest) = raw[MAP].as_object() else {
        return Ok(false);
    };
    let enabled_before = raw.get("enabledPlugins");
    let plugin_id = format!("{PLUGIN_NAME}@{MARKETPLACE_NAME}");
    let explicit_enabled = enabled_before.and_then(|plugins| plugins.get(&plugin_id));
    if latest != initial
        || explicit_enabled.is_some_and(|enabled| !enabled.is_boolean())
        || !preserves_legacy_opt_out(settings, &raw)
        || !still_eligible()
    {
        return Ok(false);
    }
    let Repoint::Replace { expected, updated } =
        plan_repoint(latest, observed, destination, is_owned)
    else {
        return Ok(false);
    };

    // This does not replace the map. Copilot compares the old entry in
    // its transaction and merges the new one, preserving unrelated entries.
    let result = rpc
        .call(
            "user.settings.update",
            json!({
                "key": MAP,
                "value": { (MARKETPLACE_NAME): &updated },
                "ifFieldsMatch": { (MARKETPLACE_NAME): expected },
            }),
        )
        .await?;
    if result["applied"].as_bool() == Some(false) {
        return Ok(false);
    }
    if result["applied"].as_bool() != Some(true)
        || result["value"][MARKETPLACE_NAME] != updated
        || !read_copilot_settings(settings)
            .ok()
            .flatten()
            .is_some_and(|readback| {
                readback[MAP].get(MARKETPLACE_NAME) == Some(&updated)
                    && readback.get("enabledPlugins") == enabled_before
            })
    {
        return Err(unverified());
    }
    let catalog = rpc
        .call(
            "plugins.marketplaces.browse",
            json!({"name": MARKETPLACE_NAME}),
        )
        .await?;
    if !catalog["plugins"].as_array().is_some_and(|plugins| {
        plugins
            .iter()
            .any(|entry| entry["name"].as_str() == Some(PLUGIN_NAME))
    }) {
        return Err(unverified());
    }
    // A deleted A can disappear from plugins.list even though the persisted
    // enablement survives. Verify installation only after B is usable.
    if let Some(expected_enabled) = explicit_enabled {
        let installed = rpc.call("plugins.list", json!({})).await?;
        if !matching_plugin_state(&installed, expected_enabled, destination) {
            return Err(unverified());
        }
    }
    if !still_eligible() {
        return Err(unverified());
    }
    Ok(true)
}

fn preserves_legacy_opt_out(settings: &Path, observed: &Value) -> bool {
    let plugin_id = format!("{PLUGIN_NAME}@{MARKETPLACE_NAME}");
    if observed["enabledPlugins"][&plugin_id].as_bool() == Some(false) {
        return true;
    }
    let Some(profile) = settings.parent() else {
        return false;
    };
    // An explicitly enabled, readable live install outranks a copied record.
    // Otherwise repointing could turn a copy-only opt-out into an enabled hook.
    !super::protect_hook_setting(&profile.join("config.json"), |config| {
        config["installedPlugins"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["name"] == PLUGIN_NAME
                    && row["marketplace"] == MARKETPLACE_NAME
                    && row
                        .get("enabled")
                        .is_some_and(|value| value.as_bool() != Some(true))
            })
        }) && !(observed["enabledPlugins"][&plugin_id].as_bool() == Some(true)
            && super::copilot_live_registration(super::copilot_marketplace_from_settings(observed))
                .is_some())
    })
}

fn matching_plugin_state(installed: &Value, expected: &Value, destination: &Path) -> bool {
    let Some(rows) = installed["plugins"].as_array() else {
        return false;
    };
    let mut matching = rows.iter().filter(|row| {
        row["name"].as_str() == Some(PLUGIN_NAME)
            && row["marketplace"].as_str() == Some(MARKETPLACE_NAME)
    });
    matching.next().is_some_and(|row| {
        let source_matches = row.get("rootPath").is_none_or(|root| {
            root.as_str().is_some_and(|root| {
                paths_equivalent(Path::new(root), &destination.join(PLUGIN_NAME))
            })
        });
        expected.is_boolean() && row["enabled"] == *expected && source_matches
    }) && matching.next().is_none()
}

fn read_user_map(settings: &Path) -> Option<Map<String, Value>> {
    read_copilot_settings(settings)
        .ok()??
        .as_object_mut()?
        .remove(MAP)?
        .as_object()
        .cloned()
}

fn unmanaged(policy: &Value) -> bool {
    let resolved = &policy["resolved"];
    let Some(settings) = resolved["settings"].as_object() else {
        return false;
    };
    // The device/runtime supplies an unrelated remote-control default. Do
    // not infer that other, unknown policy controls are unrelated as well.
    settings.keys().all(|key| key == "remoteControl")
        && resolved.get("managedKeys").is_none_or(|keys| {
            keys.as_array()
                .is_some_and(|keys| keys.iter().all(|key| key.as_str() == Some("remoteControl")))
        })
        && not_set(resolved.get("failClosed"))
        && not_set(resolved.get("policyHelperConfigured"))
        && not_set(policy["permissionsContext"].get("failClosed"))
        && policy.get("errorMessage").is_none_or(Value::is_null)
}

fn not_set(flag: Option<&Value>) -> bool {
    flag.is_none_or(|value| value.is_null() || value.as_bool() == Some(false))
}

fn unverified() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "uncertain Copilot marketplace state",
    )
}

#[cfg(test)]
#[path = "copilot_servicing_tests.rs"]
mod tests;
