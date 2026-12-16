use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{
    gemini_extension_dir, read_hook_config, run_plugin_cli_capture_in, HookRestoreOutcome,
    GEMINI_EXTENSION_DIR_NAME,
};

pub(super) fn config_home(home: &Path) -> PathBuf {
    std::env::var_os("GEMINI_CLI_HOME")
        .filter(|path| !path.is_empty())
        .map_or_else(|| home.to_path_buf(), PathBuf::from)
}

fn overrides(home: &Path) -> Result<Vec<String>, ()> {
    let path = home
        .join(".gemini")
        .join("extensions")
        .join("extension-enablement.json");
    let Some(config) = read_hook_config(&path)? else {
        return Ok(Vec::new());
    };
    let Some(extension) = config.get(GEMINI_EXTENSION_DIR_NAME) else {
        return Ok(Vec::new());
    };
    extension
        .get("overrides")
        .and_then(Value::as_array)
        .ok_or(())?
        .iter()
        .map(|rule| rule.as_str().map(str::to_owned).ok_or(()))
        .collect()
}

pub(super) fn protects(home: &Path) -> bool {
    overrides(home).map_or(true, |rules| rules.iter().any(|rule| rule.starts_with('!')))
}

fn user_rule(home: &Path) -> Option<String> {
    if !home.is_absolute() {
        return None;
    }
    let path = home.to_str()?.replace('\\', "/");
    let root = path.trim_matches('/');
    // Keep UNC's second leading slash, as Gemini does.
    let leading = if path.starts_with("//") { "//" } else { "/" };
    Some(format!("{leading}{root}/*"))
}

pub(super) fn restore(home: &Path, active: impl Fn() -> bool) -> HookRestoreOutcome {
    restore_with(home, |args| {
        if !active() {
            return None;
        }
        run_plugin_cli_capture_in("gemini", args, &[], Some(home))
            .ok()
            .filter(|result| result.success)
            .map(|result| {
                if result.stdout.trim().is_empty() {
                    result.stderr
                } else {
                    result.stdout
                }
            })
    })
}

pub(super) fn restore_with(
    home: &Path,
    mut run: impl FnMut(&[&str]) -> Option<String>,
) -> HookRestoreOutcome {
    use HookRestoreOutcome::*;

    let Some(enabled_rule) = user_rule(home) else {
        return Unverified;
    };
    let disabled_rule = format!("!{enabled_rule}");
    let state = || match overrides(home) {
        Ok(rules) if rules.iter().any(|rule| rule.starts_with('!')) => {
            // Gemini removes child rules when enabling their parent scope.
            if rules == [disabled_rule.as_str()] {
                Ok(true)
            } else {
                Err(Blocked)
            }
        }
        Ok(_) => Ok(false),
        Err(()) => Err(Unverified),
    };
    match state() {
        Ok(true) => {}
        Ok(false) => return Unchanged,
        Err(outcome) => return outcome,
    }
    let directory = gemini_extension_dir(home);
    let listed = |stdout: &str| {
        let rows: Vec<Value> = serde_json::from_str(stdout).map_err(|_| ())?;
        let mut matches = rows.iter().filter(|row| {
            row.get("name").and_then(Value::as_str) == Some(GEMINI_EXTENSION_DIR_NAME)
        });
        let row = matches.next();
        if matches.next().is_some() {
            return Err(());
        }
        row.filter(|row| {
            row.get("path").and_then(Value::as_str).map(Path::new) == Some(directory.as_path())
                && row.pointer("/installMetadata/type").and_then(Value::as_str) == Some("local")
                && row
                    .get("hooks")
                    .and_then(Value::as_object)
                    .is_some_and(|hooks| !hooks.is_empty())
                && row.get("mcpServers").is_none_or(|value| {
                    value.is_null() || value.as_object().is_some_and(|servers| servers.is_empty())
                })
        })
        .map(|row| row.get("isActive").and_then(Value::as_bool).ok_or(()))
        .transpose()
    };
    let list_args = ["extensions", "list", "-o", "json"];
    match run(&list_args).map(|stdout| listed(&stdout)) {
        Some(Ok(Some(false))) => {}
        Some(Ok(_)) => return Blocked,
        _ => return Unverified,
    }
    match state() {
        Ok(true) => {}
        Ok(false) => return Unchanged,
        Err(outcome) => return outcome,
    }
    if run(&[
        "extensions",
        "enable",
        GEMINI_EXTENSION_DIR_NAME,
        "--scope",
        "user",
    ])
    .is_none()
    {
        return Failed;
    }
    if run(&list_args).is_some_and(|stdout| listed(&stdout) == Ok(Some(true)))
        && overrides(home).is_ok_and(|rules| rules == [enabled_rule.as_str()])
    {
        ReEnabled
    } else {
        Unverified
    }
}
