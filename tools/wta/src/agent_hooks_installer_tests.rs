//! `agent_hooks_installer` unit tests, split out of the large module file so
//! it lives in its own file. This is a child module of
//! `agent_hooks_installer` (declared with `#[path]` in the parent file), not
//! of the crate root, so it can reach the module's private items directly,
//! the same way the file used to when this was an inline
//! `mod tests { ... }` block.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

pub(super) fn unique_dir(label: &str) -> PathBuf {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let p = std::env::temp_dir().join(format!("wta-hooks-{}-{}-{}", label, pid, n));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

// ---- bundle resolver -------------------------------------------------

/// `bundle::find_loose_dir` returns the per-CLI subdirectory when it
/// exists under one of the candidate roots. Test exercises the inner
/// helper directly so we don't have to mutate process-wide env state.
#[test]
fn bundle_find_loose_dir_picks_first_match() {
    let root_a = unique_dir("loose-a");
    let root_b = unique_dir("loose-b");
    // Only root_b has the claude/ subtree.
    fs::create_dir_all(root_b.join("claude")).unwrap();

    let roots = vec![root_a.clone(), root_b.clone()];
    let resolved = bundle::find_loose_dir(CliKind::Claude, &roots).expect("found in root_b");
    assert_eq!(resolved, root_b.join("claude"));

    // Nothing for Copilot anywhere → None.
    assert!(bundle::find_loose_dir(CliKind::Copilot, &roots).is_none());
}

// ---- WindowsApps staging workaround (Claude) ------------------------

/// `is_under_windows_apps` should be true for the MSIX install layout
/// regardless of slash direction or letter case, and false for normal
/// dev-tree / user paths.
#[test]
fn is_under_windows_apps_recognises_packaged_paths() {
    assert!(is_under_windows_apps(Path::new(
        r"C:\Program Files\WindowsApps\IntelligentTerminal_0.7.0.11_x64__rd9vj3e6a2mbr\wt-agent-hooks\claude",
    )));
    // Case-insensitive match.
    assert!(is_under_windows_apps(Path::new(
        r"C:\Program Files\windowsapps\Foo\bar",
    )));
    // Forward slashes (rare but possible if a caller normalises them).
    assert!(is_under_windows_apps(Path::new(
        "C:/Program Files/WindowsApps/Foo/bar",
    )));
    // Dev-tree / user paths should not match.
    assert!(!is_under_windows_apps(Path::new(
        r"Q:\git\intelligent-terminal\tools\wta\wt-agent-hooks\claude",
    )));
    assert!(!is_under_windows_apps(Path::new(
        r"C:\Users\someone\AppData\Local\IntelligentTerminal\hook-bundle-staging\claude",
    )));
    // Substring `windowsapps` only matches when it's a full path segment.
    // (Our heuristic intentionally requires the surrounding slashes so a
    // user folder literally named `WindowsAppsStuff` doesn't get
    // misclassified.)
    assert!(!is_under_windows_apps(Path::new(
        r"C:\Users\me\WindowsAppsStuff\foo",
    )));
}

/// `copy_dir_recursive` must reproduce a nested directory tree
/// byte-for-byte at the destination, creating intermediate
/// directories as it goes.
#[test]
fn copy_dir_recursive_mirrors_tree() {
    let src = unique_dir("stage-src");
    let dst = unique_dir("stage-dst").join("staged");

    fs::create_dir_all(src.join(".claude-plugin")).unwrap();
    fs::create_dir_all(src.join("wt-agent-hooks/hooks")).unwrap();
    fs::write(
        src.join(".claude-plugin/marketplace.json"),
        r#"{"name":"wt-local"}"#,
    )
    .unwrap();
    fs::write(
        src.join("wt-agent-hooks/.claude-plugin/plugin.json"),
        r#"{"name":"wt-agent-hooks"}"#,
    )
    .ok();
    fs::create_dir_all(src.join("wt-agent-hooks/.claude-plugin")).unwrap();
    fs::write(
        src.join("wt-agent-hooks/.claude-plugin/plugin.json"),
        r#"{"name":"wt-agent-hooks"}"#,
    )
    .unwrap();
    fs::write(
        src.join("wt-agent-hooks/hooks/hooks.json"),
        r#"{"hooks":{}}"#,
    )
    .unwrap();
    fs::write(
        src.join("wt-agent-hooks/hooks/native-hook.json"),
        r#"{"command":"wtcli.exe agent-hook"}"#,
    )
    .unwrap();

    copy_dir_recursive(&src, &dst).expect("copy succeeds");

    assert_eq!(
        fs::read_to_string(dst.join(".claude-plugin/marketplace.json")).unwrap(),
        r#"{"name":"wt-local"}"#,
    );
    assert_eq!(
        fs::read_to_string(dst.join("wt-agent-hooks/.claude-plugin/plugin.json")).unwrap(),
        r#"{"name":"wt-agent-hooks"}"#,
    );
    assert_eq!(
        fs::read_to_string(dst.join("wt-agent-hooks/hooks/hooks.json")).unwrap(),
        r#"{"hooks":{}}"#,
    );
    assert_eq!(
        fs::read_to_string(dst.join("wt-agent-hooks/hooks/native-hook.json")).unwrap(),
        r#"{"command":"wtcli.exe agent-hook"}"#,
    );
}

/// `restage_bundle_dir` removes a preexisting staging directory
/// before re-mirroring `src`. Verifies that stale files from a prior
/// MSIX version (e.g. an old plugin.json) don't survive the
/// re-staging.
#[test]
fn restage_bundle_dir_replaces_stale_contents() {
    let src = unique_dir("restage-src");
    let dst = unique_dir("restage-dst").join("staged");

    fs::create_dir_all(&dst).unwrap();
    fs::write(dst.join("STALE.txt"), "leftover from a prior MSIX version").unwrap();

    fs::write(src.join("fresh.json"), r#"{"v":2}"#).unwrap();

    restage_bundle_dir(&src, &dst).expect("restage succeeds");

    assert!(!dst.join("STALE.txt").exists(), "stale file must be gone");
    assert_eq!(
        fs::read_to_string(dst.join("fresh.json")).unwrap(),
        r#"{"v":2}"#,
    );
}

fn write_opencode_test_bundle(root: &Path, js: &str) {
    fs::create_dir_all(root.join("v1")).unwrap();
    fs::create_dir_all(root.join("shared")).unwrap();
    fs::write(root.join("v1").join(OPENCODE_PLUGIN_JS), js).unwrap();
    fs::write(
        root.join("shared").join("bridge.js"),
        OPENCODE_BRIDGE_JS_CONTENT,
    )
    .unwrap();
    fs::write(
        root.join(OPENCODE_MANIFEST),
        r#"{"name":"wt-agent-hooks","version":"0.1.3","managed_by":"Intelligent Terminal: wt-agent-hooks"}"#,
    )
    .unwrap();
}

fn antigravity_test_home(label: &str) -> PathBuf {
    let home = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("antigravity-{label}-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&home).unwrap();
    home
}

fn write_antigravity_test_install(home: &Path) -> PathBuf {
    let config = home.join(".gemini").join("config");
    let plugin = config.join("plugins").join(PLUGIN_NAME);
    fs::create_dir_all(&plugin).unwrap();
    fs::write(
        plugin.join("plugin.json"),
        r#"{"name":"wt-agent-hooks","description":"Managed by Intelligent Terminal: wt-agent-hooks"}"#,
    )
    .unwrap();
    fs::write(
        plugin.join("hooks.json"),
        r#"{"wt-agent-hooks":{"PreInvocation":[{"type":"command","command":"wtcli.exe agent-hook --cli-source antigravity --event agent.prompt.submit"}],"Stop":[{"type":"command","command":"wtcli.exe agent-hook --cli-source antigravity --event agent.stop"}]}}"#,
    )
    .unwrap();
    fs::write(
        plugin.join("intelligent-terminal.json"),
        r#"{"name":"wt-agent-hooks","managed_by":"Intelligent Terminal: wt-agent-hooks","version":"0.1.1"}"#,
    )
    .unwrap();
    fs::write(
        config.join("import_manifest.json"),
        r#"{"imports":[{"name":"wt-agent-hooks","source":"antigravity","components":["hooks"]},{"name":"user-plugin","source":"antigravity","components":["rules"]}],"userField":"keep"}"#,
    )
    .unwrap();
    fs::write(
        config.join("config.json"),
        r#"{"plugins":{"wt-agent-hooks":{"enabled":true},"user-plugin":{"enabled":false}},"unrelated":{"keep":true}}"#,
    )
    .unwrap();
    plugin
}

#[test]
fn antigravity_restore_enables_the_managed_user_plugin_and_verifies_readback() {
    let home = antigravity_test_home("restore-user");
    let plugin = write_antigravity_test_install(&home);
    let settings = home.join(".gemini/config/config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
    config["plugins"][PLUGIN_NAME]["enabled"] = Value::Bool(false);
    fs::write(&settings, config.to_string()).unwrap();
    let mut calls = Vec::new();
    let mut enabled = false;
    let outcome = antigravity::restore_with(&home, |args| {
        calls.push(args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
        if args == ["plugin", "list", "--json"] {
            return Some(antigravity_restore_listing(&plugin, enabled));
        }
        assert_eq!(args, ["plugin", "enable", PLUGIN_NAME]);
        enabled = true;
        config["plugins"][PLUGIN_NAME]["enabled"] = Value::Bool(true);
        fs::write(&settings, config.to_string()).unwrap();
        Some(String::new())
    });

    assert_eq!(outcome, HookRestoreOutcome::ReEnabled);
    assert_eq!(
        calls,
        [
            ["plugin", "list", "--json"],
            ["plugin", "enable", PLUGIN_NAME],
            ["plugin", "list", "--json"],
        ]
    );
    fs::remove_dir_all(home).unwrap();
}

fn antigravity_restore_listing(path: &Path, enabled: bool) -> String {
    serde_json::json!([{
        "name": PLUGIN_NAME,
        "source": "antigravity",
        "path": path,
        "enabled": enabled,
        "hooks": [PLUGIN_NAME],
    }])
    .to_string()
}

#[test]
fn antigravity_restore_never_enables_a_different_or_incomplete_install() {
    let home = antigravity_test_home("restore-blocked");
    let plugin = write_antigravity_test_install(&home);
    let settings = home.join(".gemini/config/config.json");
    assert_eq!(
        antigravity::restore_with(&home, |_| panic!("no user opt-out")),
        HookRestoreOutcome::Unchanged
    );
    fs::write(
        &settings,
        r#"{"plugins":{"wt-agent-hooks":{"enabled":false}}}"#,
    )
    .unwrap();
    let workspace_plugin = home.join("workspace");
    fs::create_dir(&workspace_plugin).unwrap();
    assert_eq!(
        antigravity::restore_with(&home, |args| {
            assert_eq!(args, ["plugin", "list", "--json"]);
            Some(antigravity_restore_listing(&workspace_plugin, false))
        }),
        HookRestoreOutcome::Blocked
    );
    fs::remove_file(plugin.join(antigravity::MANIFEST)).unwrap();
    assert_eq!(
        antigravity::restore_with(&home, |_| panic!("incomplete managed install")),
        HookRestoreOutcome::Blocked
    );
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn antigravity_restore_does_not_claim_success_on_cli_readback_alone() {
    let home = antigravity_test_home("restore-readback");
    let plugin = write_antigravity_test_install(&home);
    fs::write(
        home.join(".gemini/config/config.json"),
        r#"{"plugins":{"wt-agent-hooks":{"enabled":false}}}"#,
    )
    .unwrap();
    let mut enabled = false;
    assert_eq!(
        antigravity::restore_with(&home, |args| {
            if args == ["plugin", "list", "--json"] {
                return Some(antigravity_restore_listing(&plugin, enabled));
            }
            assert_eq!(args, ["plugin", "enable", PLUGIN_NAME]);
            enabled = true;
            Some(String::new())
        }),
        HookRestoreOutcome::Unverified
    );
    assert!(enabled);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn antigravity_install_preflight_rejects_conflicting_ownership_before_native_runner() {
    for collision in [
        "descriptor",
        "marker",
        "unowned-hooks",
        "hooks-directory",
        "malformed-descriptor",
        "malformed-marker",
    ] {
        let home = antigravity_test_home("install-collision");
        let plugin = write_antigravity_test_install(&home);
        let source = write_antigravity_test_install(&home.join("source-home"));
        match collision {
            "descriptor" => fs::write(
                plugin.join("plugin.json"),
                r#"{"name":"wt-agent-hooks","description":"user owned"}"#,
            )
            .unwrap(),
            "marker" => fs::write(
                plugin.join("intelligent-terminal.json"),
                r#"{"name":"wt-agent-hooks","managed_by":"user"}"#,
            )
            .unwrap(),
            "unowned-hooks" => {
                fs::remove_file(plugin.join("plugin.json")).unwrap();
                fs::remove_file(plugin.join("intelligent-terminal.json")).unwrap();
            }
            "hooks-directory" => {
                fs::remove_file(plugin.join("hooks.json")).unwrap();
                fs::create_dir(plugin.join("hooks.json")).unwrap();
            }
            "malformed-descriptor" => fs::write(plugin.join("plugin.json"), "invalid").unwrap(),
            "malformed-marker" => {
                fs::write(plugin.join("intelligent-terminal.json"), "invalid").unwrap()
            }
            _ => unreachable!(),
        }
        let files = ["plugin.json", "intelligent-terminal.json", "hooks.json"];
        let before: Vec<_> = files
            .iter()
            .map(|name| fs::read(plugin.join(name)).ok())
            .collect();
        let mut called = false;
        let result = antigravity::install_with(&home, &source, &home.join("staging"), |_, _, _| {
            called = true;
            Err(std::io::Error::other("stop at native runner"))
        });
        let after: Vec<_> = files
            .iter()
            .map(|name| fs::read(plugin.join(name)).ok())
            .collect();
        fs::remove_dir_all(home).unwrap();
        assert!(result.is_err(), "{collision}");
        assert!(!called, "native runner was called for {collision}");
        assert_eq!(before, after, "{collision}");
    }
}

#[test]
fn antigravity_install_preflight_repairs_missing_managed_files() {
    for missing in [
        Some("plugin.json"),
        Some("intelligent-terminal.json"),
        Some("hooks.json"),
        None,
    ] {
        let home = antigravity_test_home("install-repair");
        let plugin = write_antigravity_test_install(&home);
        let source = write_antigravity_test_install(&home.join("source-home"));
        if let Some(name) = missing {
            fs::remove_file(plugin.join(name)).unwrap();
        } else {
            fs::remove_dir_all(&plugin).unwrap();
        }
        let root = home.join("staging");
        let mut calls = 0;
        let result = antigravity::install_with(&home, &source, &root, |exe, args, environment| {
            calls += 1;
            assert_eq!(exe, "agy");
            assert_eq!(&args[..2], &["plugin", "install"]);
            let home_value = home.to_string_lossy();
            assert_eq!(
                environment,
                [
                    ("USERPROFILE", home_value.as_ref()),
                    ("HOME", home_value.as_ref())
                ]
            );
            let staged = Path::new(args[2]);
            assert!(!staged.join("intelligent-terminal.json").exists());
            fs::create_dir_all(&plugin).unwrap();
            for name in ["plugin.json", "hooks.json"] {
                fs::copy(staged.join(name), plugin.join(name)).unwrap();
            }
            Ok(())
        });
        let complete = antigravity::installed(&home).unwrap().unwrap();
        let empty = fs::read_dir(root).unwrap().next().is_none();
        fs::remove_dir_all(home).unwrap();
        assert_eq!(result, Ok(()), "{missing:?}");
        assert_eq!(calls, 1);
        assert_eq!(complete.version, Some("0.1.1".parse().unwrap()));
        assert!(complete.enabled && empty);
    }
}

#[test]
fn antigravity_install_repairs_owned_local_install_registration() {
    let fixture_home = antigravity_test_home("local-install");
    let plugin = write_antigravity_test_install(&fixture_home);
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("wt-agent-hooks/antigravity");
    let imports_path = fixture_home.join(".gemini/config/import_manifest.json");
    let mut imports: Value = serde_json::from_slice(&fs::read(&imports_path).unwrap()).unwrap();
    imports["imports"][0]["source"] = serde_json::json!("local-install");
    imports["imports"][0]["components"] = serde_json::json!(["installed"]);
    // A failed native reinstall can leave both the old and new registrations.
    imports["imports"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "name": PLUGIN_NAME,
            "source": "antigravity",
            "components": ["hooks"]
        }));
    fs::write(&imports_path, serde_json::to_vec(&imports).unwrap()).unwrap();
    fs::remove_file(plugin.join(antigravity::MANIFEST)).unwrap();
    let config_path = fixture_home.join(".gemini/config/config.json");
    let config_before = fs::read(&config_path).unwrap();

    let status = status_for(CliKind::Antigravity, Some(&fixture_home));
    assert!(status.marketplace_registered);
    assert!(!status.plugin_installed);
    let mut calls = 0;
    antigravity::install_with(
        &fixture_home,
        &source,
        &fixture_home.join("staging"),
        |exe, args, _| {
            calls += 1;
            assert_eq!(exe, "agy");
            if calls == 1 {
                assert_eq!(args, ["plugin", "uninstall", PLUGIN_NAME]);
                emulate_antigravity_uninstall(&fixture_home, true, true);
                imports["imports"].as_array_mut().unwrap().pop();
                return Ok(());
            }
            assert_eq!(&args[..2], &["plugin", "install"]);
            copy_dir_recursive(Path::new(args[2]), &plugin)?;
            imports["imports"][0]["source"] = serde_json::json!("antigravity");
            imports["imports"][0]["components"] = serde_json::json!(["hooks"]);
            fs::write(&imports_path, serde_json::to_vec(&imports).unwrap())
        },
    )
    .unwrap();
    let repaired = status_for(CliKind::Antigravity, Some(&fixture_home));
    assert!(repaired.plugin_installed && repaired.plugin_enabled);
    assert_eq!(
        repaired.installed_version,
        read_version_field(&source.join(antigravity::MANIFEST)).map(|version| version.to_string())
    );
    assert_eq!(calls, 2);
    let config_before: Value = serde_json::from_slice(&config_before).unwrap();
    let config_after: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    assert_eq!(
        config_after["plugins"]["user-plugin"],
        config_before["plugins"]["user-plugin"]
    );
    assert_eq!(config_after["unrelated"], config_before["unrelated"]);
    assert_eq!(
        fs::read(plugin.join("hooks.json")).unwrap(),
        fs::read(source.join("hooks.json")).unwrap()
    );

    imports["imports"][0]["source"] = serde_json::json!("local-install");
    imports["imports"][0]["components"] = serde_json::json!(["installed"]);
    fs::write(&imports_path, serde_json::to_vec(&imports).unwrap()).unwrap();
    fs::remove_file(plugin.join(antigravity::MANIFEST)).unwrap();
    fs::write(
        plugin.join("plugin.json"),
        r#"{"name":"wt-agent-hooks","description":"user owned"}"#,
    )
    .unwrap();
    let error = antigravity::install_with(
        &fixture_home,
        &source,
        &fixture_home.join("staging"),
        |_, _, _| panic!("must not change an unowned local-install plugin"),
    )
    .unwrap_err();
    assert!(error.contains("conflicting Antigravity hook import registration"));
    fs::remove_dir_all(fixture_home).unwrap();
}

#[test]
fn antigravity_legacy_migration_keeps_ownership_when_native_cleanup_fails() {
    let fixture_home = antigravity_test_home("legacy-migration-failure");
    let plugin = write_antigravity_test_install(&fixture_home);
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("wt-agent-hooks/antigravity");
    let imports_path = fixture_home.join(".gemini/config/import_manifest.json");
    let mut imports: Value = serde_json::from_slice(&fs::read(&imports_path).unwrap()).unwrap();
    imports["imports"][0]["source"] = serde_json::json!("local-install");
    imports["imports"][0]["components"] = serde_json::json!(["installed"]);
    fs::write(&imports_path, serde_json::to_vec(&imports).unwrap()).unwrap();
    let before: Vec<_> = ["plugin.json", "hooks.json", antigravity::MANIFEST]
        .map(|name| fs::read(plugin.join(name)).unwrap())
        .into();
    let mut calls = 0;
    let error = antigravity::install_with(
        &fixture_home,
        &source,
        &fixture_home.join("staging"),
        |_, args, _| {
            calls += 1;
            assert_eq!(args, ["plugin", "uninstall", PLUGIN_NAME]);
            Err(std::io::Error::other("fixture cleanup failure"))
        },
    )
    .unwrap_err();
    assert!(error.contains("cannot migrate legacy Antigravity hooks"));
    assert!(error.contains("fixture cleanup failure"));
    assert_eq!(calls, 1);
    let after: Vec<_> = ["plugin.json", "hooks.json", antigravity::MANIFEST]
        .map(|name| fs::read(plugin.join(name)).unwrap())
        .into();
    assert_eq!(after, before);
    fs::remove_dir_all(fixture_home).unwrap();
}

#[test]
fn antigravity_staging_cleanup_preserves_install_errors_and_removes_copies() {
    for phase in ["native install", "verification", "ownership copy"] {
        let home = antigravity_test_home("staging-failure");
        let source = write_antigravity_test_install(&home);
        let root = home.join("staging");
        let sibling = root.join("unrelated-run");
        fs::create_dir_all(&sibling).unwrap();
        fs::write(sibling.join("user.txt"), "preserve").unwrap();
        let expected = format!("{phase} failed");
        let result = antigravity::with_staged_bundle(&source, &root, |staging| {
            assert!(staging.join("hooks.json").is_file());
            assert!(!staging.join("intelligent-terminal.json").exists());
            Err(expected.clone())
        });
        let remaining = fs::read_dir(&root).unwrap().count();
        let sibling_untouched = fs::read_to_string(sibling.join("user.txt")).unwrap();
        let source_untouched = source.join("intelligent-terminal.json").is_file();
        fs::remove_dir_all(home).unwrap();
        assert_eq!(result, Err(expected));
        assert_eq!(remaining, 1, "{phase} left a staging copy");
        assert_eq!(sibling_untouched, "preserve");
        assert!(source_untouched);
    }
}

#[test]
fn antigravity_staging_cleanup_removes_successful_and_partial_copies() {
    for scenario in ["success", "missing-source", "missing-marker"] {
        let home = antigravity_test_home("staging-setup");
        let mut source = write_antigravity_test_install(&home);
        if scenario == "missing-source" {
            source = home.join("missing");
        } else if scenario == "missing-marker" {
            fs::remove_file(source.join("intelligent-terminal.json")).unwrap();
        }
        let root = home.join("staging");
        let mut called = false;
        let result = antigravity::with_staged_bundle(&source, &root, |staging| {
            called = true;
            assert!(staging.join("hooks.json").is_file());
            assert!(staging.join("plugin.json").is_file());
            assert!(!staging.join("intelligent-terminal.json").exists());
            Ok(())
        });
        let remaining = fs::read_dir(&root).unwrap().count();
        fs::remove_dir_all(home).unwrap();
        assert_eq!(called, scenario == "success", "{scenario}");
        assert_eq!(
            result.is_ok(),
            scenario == "success",
            "{scenario}: {result:?}"
        );
        assert_eq!(remaining, 0, "{scenario} left a staging copy");
    }
}

#[test]
#[cfg(windows)]
fn antigravity_staging_cleanup_reports_errors_without_hiding_install_failure() {
    use std::os::windows::fs::OpenOptionsExt;

    for install_failed in [false, true] {
        let home = antigravity_test_home("staging-cleanup-error");
        let source = write_antigravity_test_install(&home);
        let root = home.join("staging");
        let mut locked = None;
        let result = antigravity::with_staged_bundle(&source, &root, |staging| {
            locked = Some(
                fs::OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(staging.join("hooks.json"))
                    .unwrap(),
            );
            if install_failed {
                Err("original native install failure".into())
            } else {
                Ok(())
            }
        });
        drop(locked);
        fs::remove_dir_all(home).unwrap();
        let error = result.expect_err("cleanup failure must not report installation success");
        assert!(error.contains("cannot clean Antigravity hook staging"));
        assert!(error.contains(root.to_string_lossy().as_ref()));
        assert_eq!(
            error.contains("original native install failure"),
            install_failed
        );
    }
}

fn emulate_antigravity_uninstall(home: &Path, registration: bool, assets: bool) {
    let config = home.join(".gemini").join("config");
    if registration {
        let imports = config.join("import_manifest.json");
        let mut value: Value = serde_json::from_slice(&fs::read(&imports).unwrap()).unwrap();
        value["imports"]
            .as_array_mut()
            .unwrap()
            .retain(|entry| entry["name"].as_str() != Some(PLUGIN_NAME));
        fs::write(imports, serde_json::to_vec(&value).unwrap()).unwrap();
        let settings = config.join("config.json");
        let mut value: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        value["plugins"]
            .as_object_mut()
            .unwrap()
            .remove(PLUGIN_NAME);
        fs::write(settings, serde_json::to_vec(&value).unwrap()).unwrap();
    }
    if assets {
        fs::remove_dir_all(config.join("plugins").join(PLUGIN_NAME)).unwrap();
    }
}

#[test]
fn antigravity_hooks_uninstall_without_agy_preserves_managed_state() {
    let home = antigravity_test_home("missing-cli");
    let plugin = write_antigravity_test_install(&home);
    let files = [
        plugin.join("plugin.json"),
        plugin.join("hooks.json"),
        plugin.join("intelligent-terminal.json"),
        home.join(".gemini")
            .join("config")
            .join("import_manifest.json"),
        home.join(".gemini").join("config").join("config.json"),
    ];
    let before: Vec<_> = files.iter().map(|path| fs::read(path).ok()).collect();
    let result = antigravity::uninstall_with(Some(&home), false, |_, _, _| {
        panic!("must not run an unavailable provider")
    });
    let after: Vec<_> = files.iter().map(|path| fs::read(path).ok()).collect();
    fs::remove_dir_all(home).unwrap();
    assert_eq!(result.plugin_uninstalled, Some(false));
    assert!(!result.attempted);
    assert_eq!(before, after);
    assert!(result.messages.join(" ").contains("agy"));
}

#[test]
fn antigravity_hooks_report_native_import_enablement_and_partial_state() {
    let cli = CliKind::from_name("antigravity").expect("Antigravity hook integration");
    assert_eq!(CliKind::from_name("ANTIGRAVITY"), Some(cli));
    assert!(CliKind::ALL.contains(&cli));
    let home = antigravity_test_home("status");
    let plugin = write_antigravity_test_install(&home);
    let status = status_for(cli, Some(&home));
    assert!(status.marketplace_registered && status.marketplace_path_valid);
    assert!(status.plugin_installed && status.plugin_enabled);
    assert_eq!(status.installed_version.as_deref(), Some("0.1.1"));
    let installed = probe_installed(cli, &home).unwrap().unwrap();
    assert_eq!(
        decide_upgrade(cli, Some("0.2.0".parse().unwrap()), Some(&installed), None),
        UpgradeAction::UpdatePlugin
    );

    fs::write(
        home.join(".gemini/config/config.json"),
        r#"{"plugins":{"wt-agent-hooks":{"enabled":false}}}"#,
    )
    .unwrap();
    assert!(!status_for(cli, Some(&home)).plugin_enabled);
    fs::remove_file(plugin.join("hooks.json")).unwrap();
    let mut partial = status_for(cli, Some(&home));
    assert!(partial.marketplace_registered);
    assert!(!partial.plugin_installed);
    partial.binary_on_path = true;
    assert_eq!(
        decide_install_action(cli, &partial, None),
        InstallAction::Install
    );
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn antigravity_hooks_uninstall_preserves_user_data_and_ownership_on_failure() {
    let home = antigravity_test_home("uninstall");
    let plugin = write_antigravity_test_install(&home);
    let config = home.join(".gemini/config");
    let imports = fs::read(config.join("import_manifest.json")).unwrap();
    fs::write(config.join("import_manifest.json"), "not json").unwrap();
    let failed = antigravity::uninstall_with(Some(&home), true, |_, _, _| {
        panic!("must not uninstall with malformed metadata")
    });
    assert_eq!(failed.plugin_uninstalled, Some(false));
    assert!(plugin.join("intelligent-terminal.json").is_file());
    assert!(plugin.join("hooks.json").is_file());

    fs::write(config.join("import_manifest.json"), imports).unwrap();
    let removed = antigravity::uninstall_with(Some(&home), true, |exe, args, environment| {
        assert_eq!(exe, "agy");
        assert_eq!(args, ["plugin", "uninstall", PLUGIN_NAME]);
        let scoped_home = home.to_string_lossy();
        assert_eq!(
            environment,
            [
                ("USERPROFILE", scoped_home.as_ref()),
                ("HOME", scoped_home.as_ref())
            ]
        );
        let settings = config.join("config.json");
        let mut latest: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        latest["providerEdit"] = serde_json::json!("preserve");
        fs::write(&settings, serde_json::to_vec(&latest).unwrap()).unwrap();
        emulate_antigravity_uninstall(&home, true, true);
        Ok(())
    });
    assert_eq!(removed.plugin_uninstalled, Some(true));
    assert!(removed.attempted);
    assert!(!plugin.join("hooks.json").exists());
    assert!(!plugin.join("intelligent-terminal.json").exists());
    let imports: Value =
        serde_json::from_slice(&fs::read(config.join("import_manifest.json")).unwrap()).unwrap();
    assert_eq!(imports["imports"].as_array().unwrap().len(), 1);
    assert_eq!(imports["imports"][0]["name"], "user-plugin");
    assert_eq!(imports["userField"], "keep");
    let settings: Value =
        serde_json::from_slice(&fs::read(config.join("config.json")).unwrap()).unwrap();
    assert!(settings["plugins"].get(PLUGIN_NAME).is_none());
    assert_eq!(settings["plugins"]["user-plugin"]["enabled"], false);
    assert_eq!(settings["unrelated"]["keep"], true);
    assert_eq!(settings["providerEdit"], "preserve");

    fs::create_dir_all(&plugin).unwrap();
    fs::write(
        plugin.join("plugin.json"),
        r#"{"name":"wt-agent-hooks","description":"user owned"}"#,
    )
    .unwrap();
    fs::write(plugin.join("hooks.json"), "user hooks").unwrap();
    let rejected = antigravity::uninstall_with(Some(&home), true, |_, _, _| {
        panic!("must not remove unowned hooks")
    });
    assert_eq!(rejected.plugin_uninstalled, Some(false));
    assert_eq!(
        fs::read_to_string(plugin.join("hooks.json")).unwrap(),
        "user hooks"
    );
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn antigravity_hooks_uninstall_rejects_collisions_before_native_runner() {
    for collision in [
        "extra-file",
        "extra-directory",
        "hooks-directory",
        "descriptor",
        "marker",
    ] {
        let home = antigravity_test_home(collision);
        let plugin = write_antigravity_test_install(&home);
        match collision {
            "extra-file" => fs::write(plugin.join("user.txt"), "user data").unwrap(),
            "extra-directory" => fs::create_dir(plugin.join("user-directory")).unwrap(),
            "hooks-directory" => {
                fs::remove_file(plugin.join("hooks.json")).unwrap();
                fs::create_dir(plugin.join("hooks.json")).unwrap();
            }
            "descriptor" => fs::write(
                plugin.join("plugin.json"),
                r#"{"name":"wt-agent-hooks","description":"user owned"}"#,
            )
            .unwrap(),
            "marker" => fs::write(
                plugin.join("intelligent-terminal.json"),
                r#"{"name":"wt-agent-hooks","managed_by":"user"}"#,
            )
            .unwrap(),
            _ => unreachable!(),
        }
        let imports = home
            .join(".gemini")
            .join("config")
            .join("import_manifest.json");
        let original = fs::read(&imports).unwrap();
        let result = antigravity::uninstall_with(Some(&home), true, |_, _, _| {
            panic!("must reject {collision} before invoking native recursive uninstall")
        });
        assert_eq!(result.plugin_uninstalled, Some(false), "{collision}");
        assert!(!result.attempted);
        assert_eq!(fs::read(imports).unwrap(), original);
        assert!(plugin.join("intelligent-terminal.json").exists());
        fs::remove_dir_all(home).unwrap();
    }
}

#[test]
fn antigravity_hooks_uninstall_verifies_native_result_and_reports_failure() {
    for (registration, assets) in [(false, false), (false, true), (true, false)] {
        let home = antigravity_test_home("incomplete-native");
        write_antigravity_test_install(&home);
        let result = antigravity::uninstall_with(Some(&home), true, |_, _, _| {
            emulate_antigravity_uninstall(&home, registration, assets);
            Ok(())
        });
        assert_eq!(result.plugin_uninstalled, Some(false));
        assert!(result.attempted);
        assert!(result.messages.join(" ").contains("did not remove"));
        fs::remove_dir_all(home).unwrap();
    }
    let home = antigravity_test_home("native-failure");
    let plugin = write_antigravity_test_install(&home);
    let config = home.join(".gemini").join("config").join("config.json");
    let original = fs::read(&config).unwrap();
    let failed = antigravity::uninstall_with(Some(&home), true, |_, _, _| {
        Err(std::io::Error::other("native failure"))
    });
    assert_eq!(failed.plugin_uninstalled, Some(false));
    assert!(failed.attempted);
    assert!(failed.messages.join(" ").contains("native failure"));
    assert_eq!(fs::read(config).unwrap(), original);
    assert!(plugin.join("intelligent-terminal.json").is_file());
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn antigravity_hooks_uninstall_detects_config_only_residue_and_is_idempotent() {
    let home = antigravity_test_home("residue");
    write_antigravity_test_install(&home);
    let config = home.join(".gemini").join("config").join("config.json");
    let failed = antigravity::uninstall_with(Some(&home), true, |_, _, _| {
        emulate_antigravity_uninstall(&home, true, true);
        fs::write(
            &config,
            r#"{"plugins":{"wt-agent-hooks":{"enabled":false}}}"#,
        )
        .unwrap();
        Ok(())
    });
    assert_eq!(failed.plugin_uninstalled, Some(false));
    let refused = antigravity::uninstall_with(Some(&home), false, |_, _, _| {
        panic!("must not invoke a missing provider")
    });
    assert_eq!(refused.plugin_uninstalled, Some(false));
    fs::write(config, r#"{"plugins":{}}"#).unwrap();
    let absent = antigravity::uninstall_with(Some(&home), false, |_, _, _| {
        panic!("must not invoke provider for absent hooks")
    });
    assert_eq!(absent.plugin_uninstalled, Some(true));
    assert!(!absent.attempted);
    fs::remove_dir_all(home).unwrap();
}

#[test]
#[cfg(windows)]
fn antigravity_hooks_uninstall_rejects_plugin_directory_junction() {
    let home = antigravity_test_home("junction");
    let plugin = write_antigravity_test_install(&home);
    let saved = home.join("user-plugin");
    fs::rename(&plugin, &saved).unwrap();
    let output = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&plugin)
        .arg(&saved)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result = antigravity::uninstall_with(Some(&home), true, |_, _, _| {
        panic!("must not invoke native uninstall through a junction")
    });
    assert_eq!(result.plugin_uninstalled, Some(false));
    assert!(!result.attempted);
    assert!(saved.join("hooks.json").is_file());
    fs::remove_dir(&plugin).unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn copy_opencode_bundle_installs_managed_files() {
    let source = unique_dir("opencode-source");
    let home = unique_dir("opencode-home");
    write_opencode_test_bundle(&source, OPENCODE_PLUGIN_JS_CONTENT);

    copy_opencode_bundle(&source, &home).unwrap();

    let installed = opencode_plugins_dir(&home);
    let support_dir = opencode_support_dir(&home);
    assert_eq!(
        fs::read_to_string(installed.join(OPENCODE_PLUGIN_JS)).unwrap(),
        OPENCODE_PLUGIN_JS_CONTENT
    );
    assert!(support_dir.join(OPENCODE_MANIFEST).is_file());
}

#[test]
fn opencode_plugins_dir_honors_xdg_config_home() {
    let home = Path::new(r"C:\Users\example");
    let xdg = Path::new(r"D:\config");

    assert_eq!(
        opencode_plugins_dir_from(home, Some(xdg)),
        xdg.join("opencode").join("plugins")
    );
    assert_eq!(
        opencode_plugins_dir_from(home, None),
        home.join(".config").join("opencode").join("plugins")
    );
}

#[test]
fn copy_opencode_bundle_preserves_non_managed_collision() {
    let source = unique_dir("opencode-collision-source");
    let home = unique_dir("opencode-collision-home");
    write_opencode_test_bundle(&source, OPENCODE_PLUGIN_JS_CONTENT);
    let installed = opencode_plugins_dir(&home);
    fs::create_dir_all(&installed).unwrap();
    fs::write(installed.join(OPENCODE_PLUGIN_JS), "user plugin").unwrap();

    let error = copy_opencode_bundle(&source, &home).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(
        fs::read_to_string(installed.join(OPENCODE_PLUGIN_JS)).unwrap(),
        "user plugin"
    );
    assert!(!opencode_support_dir(&home).exists());
}

#[test]
fn copy_opencode_bundle_rejects_non_file_plugin_collision() {
    let source = unique_dir("opencode-directory-collision-source");
    let home = unique_dir("opencode-directory-collision-home");
    write_opencode_test_bundle(&source, OPENCODE_PLUGIN_JS_CONTENT);
    let installed_js = opencode_plugins_dir(&home).join(OPENCODE_PLUGIN_JS);
    fs::create_dir_all(&installed_js).unwrap();

    let error = copy_opencode_bundle(&source, &home).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(error.to_string().contains("not a regular managed file"));
    assert!(installed_js.is_dir());
    assert!(!opencode_support_dir(&home).exists());
}

#[test]
fn copy_opencode_bundle_preserves_non_managed_support_directory() {
    let source = unique_dir("opencode-support-collision-source");
    let home = unique_dir("opencode-support-collision-home");
    write_opencode_test_bundle(&source, OPENCODE_PLUGIN_JS_CONTENT);
    let support_dir = opencode_support_dir(&home);
    fs::create_dir_all(&support_dir).unwrap();
    fs::write(support_dir.join("user.txt"), "keep").unwrap();

    let error = copy_opencode_bundle(&source, &home).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(
        fs::read_to_string(support_dir.join("user.txt")).unwrap(),
        "keep"
    );
    assert!(!opencode_plugins_dir(&home)
        .join(OPENCODE_PLUGIN_JS)
        .exists());
}

#[test]
fn copy_opencode_bundle_rolls_back_partial_first_install() {
    let source = unique_dir("opencode-partial-source");
    let home = unique_dir("opencode-partial-home");
    write_opencode_test_bundle(&source, OPENCODE_PLUGIN_JS_CONTENT);
    fs::remove_file(source.join(OPENCODE_MANIFEST)).unwrap();

    assert!(copy_opencode_bundle(&source, &home).is_err());
    assert!(!opencode_support_dir(&home).exists());
    assert!(!opencode_plugins_dir(&home)
        .join(OPENCODE_PLUGIN_JS)
        .exists());

    fs::write(
        source.join(OPENCODE_MANIFEST),
        r#"{"name":"wt-agent-hooks","version":"0.1.3","managed_by":"Intelligent Terminal: wt-agent-hooks"}"#,
    )
    .unwrap();

    copy_opencode_bundle(&source, &home).unwrap();
    assert!(opencode_support_dir(&home)
        .join(OPENCODE_MANIFEST)
        .is_file());
    assert!(opencode_plugins_dir(&home)
        .join(OPENCODE_PLUGIN_JS)
        .is_file());
}

#[test]
fn copy_opencode_bundle_repairs_managed_install_with_bad_manifest() {
    let source = unique_dir("opencode-repair-source");
    let home = unique_dir("opencode-repair-home");
    write_opencode_test_bundle(&source, OPENCODE_PLUGIN_JS_CONTENT);
    let installed = opencode_plugins_dir(&home);
    let support = opencode_support_dir(&home);
    fs::create_dir_all(&support).unwrap();
    fs::write(
        installed.join(OPENCODE_PLUGIN_JS),
        OPENCODE_PLUGIN_JS_CONTENT,
    )
    .unwrap();
    fs::write(support.join(OPENCODE_MANIFEST), "incomplete").unwrap();
    fs::write(support.join(OPENCODE_LEGACY_BRIDGE_PS1), "stale bridge").unwrap();

    copy_opencode_bundle(&source, &home).unwrap();

    assert_eq!(
        read_version_field(&support.join(OPENCODE_MANIFEST)),
        Some("0.1.3".parse().unwrap())
    );
    assert!(!support.join(OPENCODE_LEGACY_BRIDGE_PS1).exists());
}

#[test]
fn opencode_status_requires_complete_managed_install() {
    let home = unique_dir("opencode-status");
    let installed = opencode_plugins_dir(&home);
    fs::create_dir_all(&installed).unwrap();
    fs::write(
        installed.join(OPENCODE_PLUGIN_JS),
        OPENCODE_PLUGIN_JS_CONTENT,
    )
    .unwrap();

    let partial = opencode_status(true, Some("opencode.exe".into()), Some(&home));
    assert!(partial.marketplace_registered);
    assert!(!partial.marketplace_path_valid);
    assert!(!partial.plugin_installed);

    let support_dir = opencode_support_dir(&home);
    fs::create_dir_all(&support_dir).unwrap();
    fs::write(
        support_dir.join(OPENCODE_MANIFEST),
        r#"{"name":"wt-agent-hooks","version":"0.1.3","managed_by":"Intelligent Terminal: wt-agent-hooks"}"#,
    )
    .unwrap();
    let complete = opencode_status(true, Some("opencode.exe".into()), Some(&home));
    assert!(complete.marketplace_path_valid);
    assert!(complete.plugin_installed);
    assert!(complete.plugin_enabled);

    fs::remove_file(installed.join(OPENCODE_PLUGIN_JS)).unwrap();
    let support_only = opencode_status(true, Some("opencode.exe".into()), Some(&home));
    assert!(support_only.marketplace_registered);
    assert!(!support_only.marketplace_path_valid);
    assert!(!support_only.plugin_installed);
}

#[test]
fn opencode_same_name_manifest_without_marker_is_not_managed() {
    let home = unique_dir("opencode-unmanaged-manifest");
    let support = opencode_support_dir(&home);
    fs::create_dir_all(&support).unwrap();
    fs::write(
        support.join(OPENCODE_MANIFEST),
        r#"{"name":"wt-agent-hooks","version":"9.9.9"}"#,
    )
    .unwrap();

    let status = opencode_status(true, Some("opencode.exe".into()), Some(&home));
    assert!(!status.marketplace_registered);
    assert!(!status.plugin_installed);
    assert!(read_installed_opencode(&home).unwrap().is_none());

    let uninstall = opencode_uninstall(Some(&home));
    assert_eq!(uninstall.plugin_uninstalled, Some(false));
    assert!(support.join(OPENCODE_MANIFEST).is_file());
}

#[test]
fn opencode_uninstall_removes_only_managed_files() {
    let managed_home = unique_dir("opencode-uninstall-managed");
    let managed_dir = opencode_plugins_dir(&managed_home);
    let source = unique_dir("opencode-uninstall-source");
    write_opencode_test_bundle(&source, OPENCODE_PLUGIN_JS_CONTENT);
    copy_opencode_bundle(&source, &managed_home).unwrap();
    let support_dir = opencode_support_dir(&managed_home);
    fs::write(support_dir.join("user.txt"), "keep").unwrap();

    let result = opencode_uninstall(Some(&managed_home));
    assert_eq!(result.plugin_uninstalled, Some(true));
    assert!(!managed_dir.join(OPENCODE_PLUGIN_JS).exists());
    assert_eq!(
        fs::read_to_string(support_dir.join("user.txt")).unwrap(),
        "keep"
    );

    let user_home = unique_dir("opencode-uninstall-user");
    let user_dir = opencode_plugins_dir(&user_home);
    fs::create_dir_all(&user_dir).unwrap();
    fs::write(user_dir.join(OPENCODE_PLUGIN_JS), "user plugin").unwrap();

    let result = opencode_uninstall(Some(&user_home));
    assert_eq!(result.plugin_uninstalled, Some(false));
    assert_eq!(
        fs::read_to_string(user_dir.join(OPENCODE_PLUGIN_JS)).unwrap(),
        "user plugin"
    );
}

#[test]
fn opencode_uninstall_retry_removes_orphaned_managed_support_files() {
    let home = unique_dir("opencode-uninstall-retry");
    let support = opencode_support_dir(&home);
    fs::create_dir_all(&support).unwrap();
    fs::write(
        support.join(OPENCODE_MANIFEST),
        r#"{"name":"wt-agent-hooks","version":"0.1.3","managed_by":"Intelligent Terminal: wt-agent-hooks"}"#,
    )
    .unwrap();

    let result = opencode_uninstall(Some(&home));

    assert!(result.succeeded());
    assert_eq!(result.plugin_uninstalled, Some(true));
    assert!(!support.exists());
}

#[test]
fn opencode_uninstall_preserves_ownership_markers_after_manifest_failure() {
    let home = unique_dir("opencode-uninstall-failure");
    let source = unique_dir("opencode-uninstall-failure-source");
    write_opencode_test_bundle(&source, OPENCODE_PLUGIN_JS_CONTENT);
    copy_opencode_bundle(&source, &home).unwrap();
    let plugins = opencode_plugins_dir(&home);
    let support = opencode_support_dir(&home);
    fs::remove_file(support.join(OPENCODE_MANIFEST)).unwrap();
    fs::create_dir(support.join(OPENCODE_MANIFEST)).unwrap();

    let failed = opencode_uninstall(Some(&home));

    assert!(!failed.succeeded());
    assert!(plugins.join(OPENCODE_PLUGIN_JS).is_file());
    assert!(support.join(OPENCODE_MANIFEST).is_dir());

    fs::remove_dir(support.join(OPENCODE_MANIFEST)).unwrap();
    let retried = opencode_uninstall(Some(&home));
    assert!(retried.succeeded());
    assert!(!plugins.join(OPENCODE_PLUGIN_JS).exists());
    assert!(!support.join(OPENCODE_MANIFEST).exists());
}

#[test]
fn read_installed_opencode_uses_managed_manifest_version() {
    let home = unique_dir("opencode-installed");
    let installed = opencode_plugins_dir(&home);
    let source = unique_dir("opencode-installed-source");
    write_opencode_test_bundle(&source, OPENCODE_PLUGIN_JS_CONTENT);
    copy_opencode_bundle(&source, &home).unwrap();

    let info = read_installed_opencode(&home)
        .expect("probe succeeds")
        .expect("managed plugin is installed");
    assert_eq!(info.version, Some("0.1.3".parse().unwrap()));
    assert!(info.enabled);

    fs::remove_file(installed.join(OPENCODE_PLUGIN_JS)).unwrap();
    let support_only = read_installed_opencode(&home)
        .expect("probe succeeds")
        .expect("managed support manifest is repairable");
    assert_eq!(support_only.version, None);

    fs::remove_file(opencode_support_dir(&home).join(OPENCODE_MANIFEST)).unwrap();
    fs::write(installed.join(OPENCODE_PLUGIN_JS), "user plugin").unwrap();
    assert!(read_installed_opencode(&home).unwrap().is_none());
}

/// Uninstall must sweep the active `hook-bundle-staging\<cli>\`
/// directory in addition to the historical staging dirs, so a clean
/// uninstall doesn't leave the MSIX workaround copy behind.
#[test]
fn legacy_staging_dirs_includes_active_staging_for_staging_clis() {
    let Some(root) = crate::runtime_paths::intelligent_terminal_local_root() else {
        // No LOCALAPPDATA on this host (extremely unusual) — nothing to
        // assert. The function would return an empty Vec in that case
        // and the sweep would log a warning, which is the documented
        // behaviour.
        return;
    };

    for cli in [CliKind::Claude, CliKind::Codex] {
        let expected = root.join(STAGING_SUBDIR).join(cli.dir_name());
        let dirs = legacy_staging_dirs(cli);
        assert!(
            dirs.iter().any(|p| p == &expected),
            "{:?} sweep list should contain the active staging dir {} but was {:?}",
            cli,
            expected.display(),
            dirs,
        );
    }

    // Copilot, Gemini and OpenCode don't trigger the workaround, so no
    // `hook-bundle-staging` entry may appear in their sweep lists at all —
    // neither their own nor another CLI's.
    for cli in [CliKind::Copilot, CliKind::Gemini, CliKind::OpenCode] {
        let dirs = legacy_staging_dirs(cli);
        assert!(
            dirs.iter()
                .all(|p| !p.components().any(|c| c.as_os_str() == STAGING_SUBDIR)),
            "{:?} sweep list must not include any active staging dir but was {:?}",
            cli,
            dirs,
        );
    }
}

/// Staging moved from the `LocalState` root to the `LocalCache\Local` root
/// when it was reclassified as cache, and Codex kept writing to the old
/// location until that was corrected. Uninstall has to sweep both or an
/// install predating the fix leaves a materialized bundle behind.
#[test]
fn legacy_staging_dirs_includes_the_pre_cache_root_staging() {
    let (Some(cache_root), Some(state_root)) = (
        crate::runtime_paths::intelligent_terminal_local_root(),
        crate::runtime_paths::intelligent_terminal_root(),
    ) else {
        return;
    };
    if paths_equivalent(&cache_root, &state_root) {
        // Unpackaged: both roots collapse onto bare `%LOCALAPPDATA%`, so
        // there is no second location to sweep.
        return;
    }
    for cli in [CliKind::Claude, CliKind::Codex] {
        let legacy = state_root.join(STAGING_SUBDIR).join(cli.dir_name());
        let dirs = legacy_staging_dirs(cli);
        assert!(
            dirs.iter().any(|p| p == &legacy),
            "{:?} sweep list should contain the pre-cache-root staging dir {} but was {:?}",
            cli,
            legacy.display(),
            dirs,
        );
    }
}

// ---- bundle content invariants --------------------------------------
//
// These tests load the bundle files via `include_str!` at *test* compile
// time only. The blobs are NOT linked into the production `wta.exe`
// binary (they live inside a `#[cfg(test)]` module). The runtime install
// path always reads from the on-disk bundle resolved by
// `bundle::resolve_cli_dir`.

const CLAUDE_HOOKS_JSON: &str =
    include_str!("../wt-agent-hooks/claude/wt-agent-hooks/hooks/hooks.json");
const COPILOT_HOOKS_JSON: &str =
    include_str!("../wt-agent-hooks/copilot/wt-agent-hooks/hooks/hooks.json");
const GEMINI_HOOKS_JSON: &str = include_str!("../wt-agent-hooks/gemini-extension/hooks/hooks.json");
const CODEX_HOOKS_JSON: &str =
    include_str!("../wt-agent-hooks/codex/wt-agent-hooks/hooks/hooks.json");
const CLAUDE_PLUGIN_JSON: &str =
    include_str!("../wt-agent-hooks/claude/wt-agent-hooks/.claude-plugin/plugin.json");
const COPILOT_PLUGIN_JSON: &str =
    include_str!("../wt-agent-hooks/copilot/wt-agent-hooks/plugin.json");
const GEMINI_EXTENSION_JSON: &str =
    include_str!("../wt-agent-hooks/gemini-extension/gemini-extension.json");
const CODEX_PLUGIN_JSON: &str =
    include_str!("../wt-agent-hooks/codex/wt-agent-hooks/.codex-plugin/plugin.json");

const CLAUDE_MARKETPLACE_JSON: &str =
    include_str!("../wt-agent-hooks/claude/.claude-plugin/marketplace.json");
const COPILOT_MARKETPLACE_JSON: &str =
    include_str!("../wt-agent-hooks/copilot/.github/plugin/marketplace.json");

const OPENCODE_PLUGIN_JS_CONTENT: &str =
    include_str!("../wt-agent-hooks/opencode/v1/wt-agent-hooks.js");
const OPENCODE_BRIDGE_JS_CONTENT: &str =
    include_str!("../wt-agent-hooks/opencode/shared/bridge.js");
const OPENCODE_PLUGIN_JSON: &str = include_str!("../wt-agent-hooks/opencode/plugin.json");

/// Every manifest-driven CLI invokes the native wtcli bridge without an
/// intermediate script or batch launcher. Copilot also skips the hook shell.
#[test]
fn bundle_files_are_well_formed() {
    for hooks in [
        CLAUDE_HOOKS_JSON,
        COPILOT_HOOKS_JSON,
        GEMINI_HOOKS_JSON,
        CODEX_HOOKS_JSON,
    ] {
        let doc: Value = serde_json::from_str(hooks).expect("valid hook JSON");
        assert!(doc["hooks"].is_object());
        assert!(hooks.contains("wtcli.exe"));
        assert!(hooks.contains("agent-hook"));
        for banned in [
            "send-event.ps1",
            ".ps1",
            "pwsh",
            "powershell.exe",
            "agent-hook.cmd",
        ] {
            assert!(
                !hooks.contains(banned),
                "hook bundle must not spawn {banned} again"
            );
        }
    }
}

/// Per-CLI hooks.json files must each tag emitted events with the right CLI.
#[test]
fn bundle_hooks_thread_cli_source() {
    assert!(CLAUDE_HOOKS_JSON.contains("--cli-source claude"));
    assert!(GEMINI_HOOKS_JSON.contains("--cli-source gemini"));
    assert!(CODEX_HOOKS_JSON.contains("--cli-source codex"));

    // The commands invoke `wtcli.exe` off PATH, so no bundle should still be
    // interpolating a plugin-root placeholder into its hook command.
    for (cli, hooks) in [
        ("claude", CLAUDE_HOOKS_JSON),
        ("copilot", COPILOT_HOOKS_JSON),
        ("gemini", GEMINI_HOOKS_JSON),
        ("codex", CODEX_HOOKS_JSON),
    ] {
        for placeholder in [
            "${PLUGIN_ROOT}",
            "${CLAUDE_PLUGIN_ROOT}",
            "${extensionPath}",
        ] {
            assert!(
                !hooks.contains(placeholder),
                "{cli} hook command should not need {placeholder} any more"
            );
        }
    }
}

/// The shipped hook command has to parse and run under every shell an agent CLI
/// might dispatch it through, and which shell that is has repeatedly turned out
/// to be something we guessed wrong:
///
/// * **Copilot** — no shell; its `exec` / `args` contract is checked separately.
/// * **Codex** — hooks use the session's selected shell, which can be
///   PowerShell or cmd.exe on Windows. `commandWindows` does not select one.
/// * **Gemini** — PowerShell; `hookRunner.ts` resolves ComSpec-powershell →
///   `pwsh.exe` → `powershell.exe`, with no `cmd.exe` branch at all.
/// * **Claude** — **bash** (`/usr/bin/bash`), which its own debug log reports.
///
/// So the command is a bare executable name with plain arguments: no quoting for
/// PowerShell to reinterpret as an expression, no `cmd.exe` metacharacters, and
/// nothing that bash rewrites. Two earlier spellings each failed somewhere —
/// a quoted path is a PowerShell parse error, and `cmd /c "…"` is destroyed by
/// bash's MSYS path conversion, which turns `/c` into a Windows path so
/// `cmd.exe` starts interactively and never runs the bridge.
///
/// This covers shell-based `command` fields, not Copilot's direct executable.
/// Bundles whose `command` is deliberately written for one shell only, with the
/// shell it targets. Claude declares this with a `shell` field; Codex uses
/// `commandWindows` for both Windows shells and a POSIX `command` elsewhere. Gemini has no
/// such field, so its single-shell guarantee is recorded here instead.
const SINGLE_SHELL_BUNDLES: [(&str, HookShell); 2] = [
    ("gemini", HookShell::PowerShell),
    ("codex", HookShell::Bash),
];

/// The shell a hook handler is written for, if it is not meant to be portable:
/// either declared inline with Claude's `shell` field, or recorded for a bundle
/// whose CLI offers no such field.
fn hook_pinned_shell_for(cli: &str, hook: &Value) -> Option<HookShell> {
    if let Some(shell) = hook.get("shell").and_then(Value::as_str) {
        return match shell {
            "bash" => Some(HookShell::Bash),
            "powershell" => Some(HookShell::PowerShell),
            _ => None,
        };
    }
    SINGLE_SHELL_BUNDLES
        .iter()
        .find(|(name, _)| *name == cli)
        .map(|(_, shell)| *shell)
}

/// `command` strings that must work in *every* shell, i.e. those from handlers
/// that are not written for one shell in particular.
fn shell_agnostic_commands(cli: &str, hooks_json: &str) -> Vec<String> {
    let doc: Value = serde_json::from_str(hooks_json).unwrap();
    let mut commands = Vec::new();
    for matchers in doc["hooks"].as_object().unwrap().values() {
        for matcher in matchers.as_array().unwrap() {
            for hook in matcher["hooks"].as_array().unwrap() {
                if hook_pinned_shell_for(cli, hook).is_some() {
                    continue;
                }
                if let Some(command) = hook.get("command").and_then(Value::as_str) {
                    commands.push(command.to_string());
                }
            }
        }
    }
    commands
}

/// `command` strings written for one shell, paired with it.
fn pinned_shell_commands(cli: &str, hooks_json: &str) -> Vec<(HookShell, String)> {
    let doc: Value = serde_json::from_str(hooks_json).unwrap();
    let mut pinned = Vec::new();
    for matchers in doc["hooks"].as_object().unwrap().values() {
        for matcher in matchers.as_array().unwrap() {
            for hook in matcher["hooks"].as_array().unwrap() {
                if let (Some(shell), Some(command)) = (
                    hook_pinned_shell_for(cli, hook),
                    hook.get("command").and_then(Value::as_str),
                ) {
                    pinned.push((shell, command.to_string()));
                }
            }
        }
    }
    pinned
}

#[test]
fn hook_commands_are_shell_agnostic() {
    // Whether a bundle is expected to carry a portable `command` at all.
    // Every bundle now pins the shell its command is written for, so
    // `shell_agnostic_commands` skips them all and this test asserts the
    // absence rather than the shape. Codex was the last portable one until a
    // manual run showed its hooks survive an uninstall in Codex's own plugin
    // cache and fail loudly there — see
    // `codex_hooks_exit_zero_when_the_bridge_is_missing`. The loop below is
    // kept so a bundle that reintroduces a portable `command` is still held to
    // the every-shell contract instead of quietly skipping it.
    for (cli, hooks, portable) in [
        ("copilot", COPILOT_HOOKS_JSON, false),
        ("codex", CODEX_HOOKS_JSON, false),
        ("gemini", GEMINI_HOOKS_JSON, false),
        ("claude", CLAUDE_HOOKS_JSON, false),
    ] {
        let commands = shell_agnostic_commands(cli, hooks);
        // Stated both ways so a bundle that loses its commands by accident
        // fails here instead of turning the loop below into a silent no-op.
        assert_eq!(
            !commands.is_empty(),
            portable,
            "{cli}: portable-command expectation does not match the bundle: {commands:?}"
        );
        for command in commands {
            let expected = format!("wtcli.exe agent-hook --cli-source {cli} --event ");
            assert!(
                command.starts_with(&expected),
                "{cli} hook must invoke the native bridge directly: {command}"
            );
            assert!(
                is_shell_agnostic(&command),
                "{cli} hook command is not safe in every shell: {command}"
            );
            assert!(
                powershell_parses(&command),
                "{cli} hook command must parse under PowerShell: {command}"
            );
        }
    }
}

#[test]
fn copilot_hooks_use_direct_exec_with_matching_event_args() {
    let doc: Value = serde_json::from_str(COPILOT_HOOKS_JSON).unwrap();
    let events = [
        ("SessionStart", "agent.session.start"),
        ("SessionEnd", "agent.session.end"),
        ("Notification", "agent.notification"),
        ("UserPromptSubmit", "agent.prompt.submit"),
        ("PostToolUse", "agent.tool.finished"),
        ("StopFailure", "agent.error"),
        ("Stop", "agent.stop"),
    ];
    assert_eq!(doc["hooks"].as_object().unwrap().len(), events.len());
    for (event, topic) in events {
        let matchers = doc["hooks"][event].as_array().expect("lifecycle event");
        assert!(!matchers.is_empty(), "{event} needs a hook matcher");
        for matcher in matchers {
            let hooks = matcher["hooks"].as_array().unwrap();
            assert!(!hooks.is_empty(), "{event} needs a hook handler");
            for hook in hooks {
                assert_eq!(hook["type"], "command");
                assert_eq!(hook["exec"], "wtcli.exe");
                assert_eq!(
                    hook["args"],
                    serde_json::json!(["agent-hook", "--cli-source", "copilot", "--event", topic]),
                    "{event} must preserve the native hook routing"
                );
                assert_eq!(hook["timeoutSec"], 5);
                for field in ["command", "powershell", "bash", "shell"] {
                    assert!(
                        hook.get(field).is_none(),
                        "Copilot exec hooks must not also select a shell via {field}: {hook}"
                    );
                }
            }
        }
    }
}

/// Characters that at least one candidate shell treats as syntax rather than
/// text: `cmd.exe` metacharacters, quotes PowerShell would read as an
/// expression, and the backslash/`$` that bash would rewrite. Keeping all of
/// them out is what makes one spelling work everywhere.
const SHELL_METACHARACTERS: [char; 11] = ['&', '|', '<', '>', '^', '(', ')', '"', '\'', '\\', '$'];

/// A command line is shell-agnostic when it is a bare executable name followed
/// by plain arguments, with nothing any candidate shell would reinterpret.
fn is_shell_agnostic(command: &str) -> bool {
    !command.chars().any(|c| SHELL_METACHARACTERS.contains(&c))
}

/// A shell an agent CLI might dispatch its `hooks.json` `command` string
/// through. Claude uses bash; Gemini uses PowerShell; Codex uses
/// the session's shell on Windows.
#[derive(Clone, Copy, Debug)]
enum HookShell {
    /// `pwsh` where available, else Windows PowerShell.
    PowerShell,
    /// `cmd.exe`, with the command line passed through `/c`.
    Cmd,
    /// bash, which is what Claude reports running hooks through. Skipped when
    /// no bash is installed rather than silently narrowing the sweep.
    Bash,
}

const HOOK_SHELLS: [HookShell; 3] = [HookShell::PowerShell, HookShell::Cmd, HookShell::Bash];

/// Locates a bash to test against, or `None` when the machine has none.
fn bash_exe() -> Option<&'static str> {
    static EXE: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    *EXE.get_or_init(|| {
        for candidate in [
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
        ] {
            if Path::new(candidate).is_file() {
                return Some(candidate);
            }
        }
        None
    })
}

/// Whether `wtcli.exe` resolves on `PATH`.
///
/// `symlink_metadata` rather than `is_file`: when Intelligent Terminal is
/// installed, `wtcli.exe` on `PATH` is an MSIX app-execution alias — a
/// zero-length reparse point that following metadata calls can fail to resolve.
fn hook_bridge_on_path() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| {
        let Some(path) = std::env::var_os("PATH") else {
            return false;
        };
        std::env::split_paths(&path)
            .any(|dir| std::fs::symlink_metadata(dir.join("wtcli.exe")).is_ok())
    })
}

/// Runs a command line the way a CLI would dispatch it. Returns `None` when the
/// shell is unavailable on this machine.
fn run_hook_command(shell: HookShell, command: &str) -> Option<std::process::Output> {
    use std::os::windows::process::CommandExt;

    let mut spawned = match shell {
        HookShell::PowerShell => {
            let mut c = std::process::Command::new(powershell_exe());
            c.args(["-NoProfile", "-NonInteractive", "-Command", command]);
            c
        }
        HookShell::Cmd => {
            // Match Codex's Windows hook runner: /C and a raw quoted command.
            let mut c = std::process::Command::new("cmd");
            c.arg("/C");
            c.raw_arg(format!("\"{command}\""));
            c
        }
        HookShell::Bash => {
            let mut c = std::process::Command::new(bash_exe()?);
            c.args(["-c", command]);
            c
        }
    };
    Some(
        spawned
            .env_remove("WT_COM_CLSID")
            .env_remove("WT_SESSION")
            .output()
            .expect("hook shell should start"),
    )
}

fn antigravity_windows_hook_process(command: &str) -> std::process::Command {
    // Antigravity's Windows executor keeps literal quotes in whitespace-split argv.
    let mut argv = command.split_whitespace();
    let mut process = std::process::Command::new(argv.next().expect("hook executable"));
    process
        .args(argv)
        .env_remove("WT_COM_CLSID")
        .env_remove("WT_SESSION");
    process
}

fn antigravity_hook_commands(manifest: &Value) -> Vec<(&str, &str)> {
    let hooks = manifest["wt-agent-hooks"]
        .as_object()
        .expect("Antigravity hooks must be an object");
    assert!(
        !hooks.contains_key("PreToolUse"),
        "Antigravity PreToolUse changes the provider's native permission flow"
    );
    ["PreInvocation", "Stop"]
        .into_iter()
        .map(|event| {
            let handler = &manifest["wt-agent-hooks"][event][0];
            let topic = match event {
                "PreInvocation" => "agent.prompt.submit",
                "Stop" => "agent.stop",
                _ => unreachable!(),
            };
            (topic, handler["command"].as_str().unwrap())
        })
        .collect()
}

fn assert_antigravity_hook_response(output: &std::process::Output, command: &str, event: &str) {
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{command}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let response: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{command}: {error}\nstdout: {}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(response, serde_json::json!({}), "{command}: {event}");
}

#[test]
fn antigravity_hooks_do_not_intercept_permissions_in_native_windows_dispatch() {
    let manifest: Value =
        serde_json::from_str(include_str!("../wt-agent-hooks/antigravity/hooks.json")).unwrap();
    for (event, command) in antigravity_hook_commands(&manifest) {
        for candidate in [
            command.to_string(),
            command.replace("wtcli.exe", MISSING_BRIDGE),
        ] {
            let output = antigravity_windows_hook_process(&candidate)
                .output()
                .expect("Windows PowerShell should start");
            assert_antigravity_hook_response(&output, &candidate, event);
        }
    }
}

#[test]
fn antigravity_hooks_do_not_intercept_permissions_in_cmd_shell_dispatch() {
    let manifest: Value =
        serde_json::from_str(include_str!("../wt-agent-hooks/antigravity/hooks.json")).unwrap();
    for (event, command) in antigravity_hook_commands(&manifest) {
        for candidate in [
            command.to_string(),
            command.replace("wtcli.exe", MISSING_BRIDGE),
        ] {
            let output = std::process::Command::new("cmd.exe")
                .args(["/d", "/s", "/c", &candidate])
                .env_remove("WT_COM_CLSID")
                .env_remove("WT_SESSION")
                .output()
                .expect("cmd.exe should start");
            assert_antigravity_hook_response(&output, &candidate, event);
        }
    }
}

#[test]
fn antigravity_wsl_hooks_preserve_permissions_when_tracking_is_unavailable() {
    let manifest: Value =
        serde_json::from_str(include_str!("../wt-agent-hooks/antigravity-wsl/hooks.json")).unwrap();
    for (event, command) in antigravity_hook_commands(&manifest) {
        assert!(command.contains(&format!("--event {event}")));
        assert!(command.contains("WSL_DISTRO_NAME/w"));
        assert!(command.contains("WTA_HOOK_CWD=\"$PWD\""));
        assert!(command.contains("WTA_HOOK_CWD/w"));
        for candidate in [
            command.to_string(),
            command.replace("powershell.exe", MISSING_BRIDGE),
        ] {
            if let Some(output) = run_hook_command(HookShell::Bash, &candidate) {
                assert_antigravity_hook_response(&output, &candidate, event);
            }
        }
        if let Some(bash) = bash_exe() {
            for candidate in [
                command.to_string(),
                command.replace("wtcli.exe", MISSING_BRIDGE),
                command.replace("powershell.exe", MISSING_BRIDGE),
            ] {
                let output = std::process::Command::new(bash)
                    .args(["-c", &candidate])
                    .env("WT_SESSION", "")
                    .env("WT_COM_CLSID", "fixture-server")
                    .output()
                    .expect("Bash should start");
                assert_antigravity_hook_response(&output, &candidate, event);
                let output = std::process::Command::new(bash)
                    .args(["-c", &candidate])
                    .env("WT_SESSION", "fixture-pane")
                    .env("WT_COM_CLSID", "fixture-server")
                    .output()
                    .expect("Bash should start");
                assert_antigravity_hook_response(&output, &candidate, event);
            }
        }
    }
    for (native, linux) in [
        (
            include_str!("../wt-agent-hooks/antigravity/plugin.json"),
            include_str!("../wt-agent-hooks/antigravity-wsl/plugin.json"),
        ),
        (
            include_str!("../wt-agent-hooks/antigravity/intelligent-terminal.json"),
            include_str!("../wt-agent-hooks/antigravity-wsl/intelligent-terminal.json"),
        ),
    ] {
        assert_eq!(
            serde_json::from_str::<Value>(native).unwrap(),
            serde_json::from_str::<Value>(linux).unwrap()
        );
    }
}

#[test]
fn antigravity_hooks_forward_stdin_and_event_arguments() {
    use std::io::Write;
    use std::process::Stdio;

    let fixture_home = antigravity_test_home("hook-input");
    let record_path = fixture_home.join("bridge input 'quoted'.json");
    let path = record_path.to_string_lossy().replace('\'', "''");
    let manifest: Value =
        serde_json::from_str(include_str!("../wt-agent-hooks/antigravity/hooks.json")).unwrap();
    let payload = r#"{"conversationId":"fixture-session","workspacePaths":["C:\\a workspace"],"toolCall":{"name":"AskQuestion","args":{"question":"A quoted \"question\""}}}"#;
    for (event, command) in antigravity_hook_commands(&manifest) {
        let bridge = format!(
            "function wtcli.exe {{ \
             $record = @{{ arguments = @($args); input = [Console]::In.ReadToEnd() }}; \
             [System.IO.File]::WriteAllText('{path}', ($record | ConvertTo-Json -Compress)) \
             }}; "
        );
        let candidate = command.replacen("-Command ", &format!("-Command {bridge}"), 1);
        let mut child = antigravity_windows_hook_process(&candidate)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert_antigravity_hook_response(&output, &candidate, event);
        let record: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
        assert_eq!(record["input"], payload);
        assert_eq!(
            record["arguments"],
            serde_json::json!([
                "agent-hook",
                "--cli-source",
                "antigravity",
                "--event",
                event
            ])
        );
        fs::remove_file(&record_path).unwrap();
    }
    fs::remove_dir_all(fixture_home).unwrap();
}

#[test]
fn bundled_hook_commands_run_in_every_shell() {
    if !hook_bridge_on_path() {
        return;
    }
    for (cli, hooks) in [
        ("copilot", COPILOT_HOOKS_JSON),
        ("codex", CODEX_HOOKS_JSON),
        ("gemini", GEMINI_HOOKS_JSON),
        ("claude", CLAUDE_HOOKS_JSON),
    ] {
        for command in shell_agnostic_commands(cli, hooks) {
            for shell in HOOK_SHELLS {
                let Some(out) = run_hook_command(shell, &command) else {
                    continue;
                };
                assert!(
                    out.status.success(),
                    "{cli} hook must exit 0 under {shell:?}: {command}\nstderr: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                assert!(
                    out.stdout.is_empty() && out.stderr.is_empty(),
                    "{cli} hook must print nothing under {shell:?}: {command}\nstdout: {}\nstderr: {}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }

        // The per-shell variants are dispatched only by their own shell, so
        // they get the same "reaches wtcli, stays silent" check there. Handlers
        // that pin themselves with a `shell` field are checked the same way.
        let mut per_shell = hook_shell_variants(hooks);
        per_shell.extend(pinned_shell_commands(cli, hooks));
        for (shell, command) in per_shell {
            let Some(out) = run_hook_command(shell, &command) else {
                continue;
            };
            assert!(
                out.status.success(),
                "{cli} {shell:?} hook variant must exit 0: {command}\nstderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(
                out.stdout.is_empty() && out.stderr.is_empty(),
                "{cli} {shell:?} hook variant must print nothing: {command}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

/// Uninstalling Intelligent Terminal removes the MSIX app-execution alias that
/// puts `wtcli.exe` on `PATH`, but leaves the hook config registered with every
/// CLI. From then on the *shell* — not the bridge — decides the exit code, and
/// a missing command makes it 1. Copilot's `preToolUse` hook is fail-closed, so
/// that exit 1 denies every tool call ("Denied by preToolUse hook … (hook
/// errored)") until the user finds and removes the stale plugin themselves.
///
/// Copilot no longer subscribes to per-tool hooks and invokes the bridge
/// without a shell. For the remaining shell-based providers, substituting a
/// name that cannot resolve keeps the check deterministic on machines where
/// Terminal *is* installed.
/// Claude has no `powershell` / `bash` field pair, but it does document a
/// `shell` field — so it pins bash and guards inside `command` instead.
/// An uninstalled Terminal must not turn every hook into a failure the user
/// has to diagnose.
///
/// Pinning matters. Claude defaults to bash but falls back to PowerShell when
/// Git Bash is absent, and a guard written for the wrong shell is noisy even on
/// the happy path — so the guard and the `shell` field have to agree.
/// Gemini has neither Copilot's `powershell` / `bash` pair nor Claude's `shell`
/// field — its `CommandHookConfig` carries only `command`. Writing
/// PowerShell-specific syntax there is safe anyway because Gemini's
/// `getShellConfiguration()` has no non-PowerShell branch on Windows: it tries
/// a PowerShell `ComSpec`, then `pwsh.exe`, then falls back to
/// `powershell.exe`, and all three return `shell: "powershell"`.
///
/// That single-shell guarantee is what this test pins. If Gemini ever grows a
/// `cmd.exe` or bash path, `try {` stops parsing and the hook breaks even when
/// the bridge is present — so the guard is asserted to be PowerShell-shaped and
/// exercised under PowerShell with the bridge missing.
#[test]
fn gemini_hooks_exit_zero_when_the_bridge_is_missing() {
    let commands = hook_command_strings(GEMINI_HOOKS_JSON);
    for command in &commands {
        assert!(
            command.starts_with("try { wtcli.exe agent-hook ")
                && command.ends_with("} catch { }; exit 0"),
            "gemini hook must wrap the bridge in a PowerShell guard: {command}"
        );
    }
    for command in commands {
        let uninstalled = command.replace("wtcli.exe", MISSING_BRIDGE);
        let Some(out) = run_hook_command(HookShell::PowerShell, &uninstalled) else {
            continue;
        };
        assert!(
            out.status.success(),
            "gemini hook must exit 0 with no bridge installed: {uninstalled}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stdout.is_empty() && out.stderr.is_empty(),
            "gemini hook must stay silent with no bridge installed: {uninstalled}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// Codex was the last bundle shipping the bare spelling. The bundle README
/// justified that with "its marketplace entry points directly at the package
/// directory, so an uninstall takes the plugin with it and the hook never
/// loads" — which a manual run disproved: Codex keeps its own copy under
/// `~/.codex/plugins/cache/<marketplace>/<plugin>/<version>/`, outside the
/// package, and keeps `enabled = true` plus the trusted hashes in
/// `~/.codex/config.toml`. With the bridge gone the hooks therefore still load
/// and still run, and Codex renders each miss in the conversation itself:
///
/// ```text
/// • UserPromptSubmit hook (failed)
///   error: hook exited with code 1
/// ```
///
/// Codex's hook runner inherits the session's selected shell. Windows
/// `commandWindows` chooses the command text but does not choose its shell.
/// A cmd-only `exit /b 0` fails under PowerShell; a PowerShell `try` guard
/// fails under cmd.exe.
#[test]
fn codex_hooks_exit_zero_when_the_bridge_is_missing() {
    let pinned = pinned_shell_commands("codex", CODEX_HOOKS_JSON);
    let windows = hook_shell_variants(CODEX_HOOKS_JSON);
    assert!(
        pinned.len() == 4 && windows.len() == 4,
        "codex must ship both POSIX and Windows commands for all four events"
    );
    for (shell, command) in pinned {
        assert!(matches!(shell, HookShell::Bash));
        assert!(
            command.starts_with("command -v wtcli.exe >/dev/null 2>&1 && wtcli.exe agent-hook ")
                && command.ends_with("; exit 0"),
            "codex POSIX hook must guard the bridge: {command}"
        );
        let uninstalled = command.replace("wtcli.exe", MISSING_BRIDGE);
        let Some(out) = run_hook_command(shell, &uninstalled) else {
            continue;
        };
        assert!(
            out.status.success(),
            "codex hook must exit 0 with no bridge installed: {uninstalled}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stdout.is_empty() && out.stderr.is_empty(),
            "codex hook must stay silent with no bridge installed: {uninstalled}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    for (_, command) in windows {
        assert!(
            command.starts_with("cmd.exe /d /s /c \"wtcli.exe agent-hook ")
                && command.ends_with(" >nul 2>&1 & exit /b 0\""),
            "codex Windows hook must guard the bridge in either shell: {command}"
        );
        let probe = command
            .replacen("wtcli.exe agent-hook", "echo HOOK_INVOKED", 1)
            .replace(" >nul 2>&1", "");
        let uninstalled = command.replace("wtcli.exe", MISSING_BRIDGE);
        for shell in [HookShell::Cmd, HookShell::PowerShell] {
            let out = run_hook_command(shell, &probe).unwrap();
            assert!(
                out.status.success()
                    && String::from_utf8_lossy(&out.stdout).contains("HOOK_INVOKED"),
                "codex Windows hook must reach its command under {shell:?}: {probe}"
            );
            let out = run_hook_command(shell, &uninstalled).unwrap();
            assert!(
                out.status.success() && out.stdout.is_empty() && out.stderr.is_empty(),
                "codex Windows hook must fail open under {shell:?}: {uninstalled}"
            );
        }
    }
}

#[test]
fn claude_hooks_exit_zero_when_the_bridge_is_missing() {
    let pinned = pinned_shell_commands("claude", CLAUDE_HOOKS_JSON);
    assert!(
        !pinned.is_empty(),
        "claude must pin its hook shell so its guard cannot run under the wrong one"
    );
    for (shell, command) in pinned {
        let uninstalled = command.replace("wtcli.exe", MISSING_BRIDGE);
        let Some(out) = run_hook_command(shell, &uninstalled) else {
            continue;
        };
        assert!(
            out.status.success(),
            "claude {shell:?} hook must exit 0 with no bridge installed: {uninstalled}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stdout.is_empty() && out.stderr.is_empty(),
            "claude {shell:?} hook must stay silent with no bridge installed: {uninstalled}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn copilot_native_hooks_exit_zero_without_terminal_identity() {
    if !hook_bridge_on_path() {
        return;
    }
    let doc: Value = serde_json::from_str(COPILOT_HOOKS_JSON).unwrap();
    for matchers in doc["hooks"].as_object().unwrap().values() {
        for matcher in matchers.as_array().unwrap() {
            for hook in matcher["hooks"].as_array().unwrap() {
                let args: Vec<_> = hook["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|arg| arg.as_str().unwrap())
                    .collect();
                let out = std::process::Command::new(hook["exec"].as_str().unwrap())
                    .args(args)
                    .env_remove("WT_COM_CLSID")
                    .env_remove("WT_SESSION")
                    .output()
                    .expect("native hook bridge should start without a shell");
                assert!(
                    out.status.success() && out.stdout.is_empty() && out.stderr.is_empty(),
                    "native hook must silently skip a session without Terminal identity: {hook}\n\
                     stdout: {}\nstderr: {}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
    }
}

/// Negative control for the shell guards: an unguarded command fails once
/// the bridge is gone.
///
/// The string is built here rather than read from the bundle. Reading it back
/// would tie this control to a field Copilot no longer ships, and a control
/// that quietly stops running is worse than no control.
#[test]
fn bare_hook_command_still_fails_when_the_bridge_is_missing() {
    let command =
        format!("{MISSING_BRIDGE} agent-hook --cli-source copilot --event agent.session.start");
    let out = run_hook_command(HookShell::PowerShell, &command)
        .expect("PowerShell is always available on Windows");
    assert!(
        !out.status.success(),
        "the bare command spelling is expected to fail without a bridge: {command}"
    );
}

/// `pwsh` where available, else Windows PowerShell — both parse the constructs
/// under test identically, so either is a valid stand-in.
fn powershell_exe() -> &'static str {
    static EXE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    EXE.get_or_init(|| {
        let probe = std::process::Command::new("pwsh")
            .args(["-NoProfile", "-NonInteractive", "-Command", "exit 0"])
            .output();
        if probe.is_ok() {
            "pwsh"
        } else {
            "powershell"
        }
    })
}

/// Asks PowerShell to *parse* (never run) a command line, so the check needs no
/// installed Terminal and cannot have side effects. This is the exact failure
/// mode that broke Copilot and Codex hooks: a line starting with a quoted path
/// parses as a string expression, so the words after it are a syntax error.
fn powershell_parses(command: &str) -> bool {
    let script = format!(
        "$e = $null; \
         $null = [System.Management.Automation.Language.Parser]::ParseInput('{}', [ref]$null, [ref]$e); \
         if ($e.Count) {{ exit 1 }} else {{ exit 0 }}",
        command.replace('\'', "''")
    );
    std::process::Command::new(powershell_exe())
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .expect("powershell should start")
        .status
        .success()
}

/// Every `command` string in a bundle's `hooks.json`.
fn hook_command_strings(hooks_json: &str) -> Vec<String> {
    let doc: Value = serde_json::from_str(hooks_json).unwrap();
    let mut commands = Vec::new();
    for matchers in doc["hooks"].as_object().unwrap().values() {
        for matcher in matchers.as_array().unwrap() {
            for hook in matcher["hooks"].as_array().unwrap() {
                commands.push(hook["command"].as_str().unwrap().to_string());
            }
        }
    }
    assert!(!commands.is_empty());
    commands
}

/// A bridge name that is guaranteed not to resolve, standing in for the state
/// left behind when Intelligent Terminal is uninstalled: the MSIX
/// app-execution alias that provides `wtcli.exe` disappears while the hook
/// config stays registered with the CLI.
const MISSING_BRIDGE: &str = "wtcli-not-installed-probe.exe";

/// Per-shell command overrides, paired with the shell each one targets.
fn hook_shell_variants(hooks_json: &str) -> Vec<(HookShell, String)> {
    let doc: Value = serde_json::from_str(hooks_json).unwrap();
    let mut variants = Vec::new();
    for matchers in doc["hooks"].as_object().unwrap().values() {
        for matcher in matchers.as_array().unwrap() {
            for hook in matcher["hooks"].as_array().unwrap() {
                for (field, shell) in [
                    ("powershell", HookShell::PowerShell),
                    ("bash", HookShell::Bash),
                    ("commandWindows", HookShell::Cmd),
                ] {
                    if let Some(command) = hook.get(field).and_then(Value::as_str) {
                        variants.push((shell, command.to_string()));
                    }
                }
            }
        }
    }
    variants
}

/// Negative controls: every spelling this bundle previously shipped must be
/// caught, so the checks above cannot pass vacuously. Each failed in a shell we
/// had not thought to test at the time.
///
/// * A bare quoted path fails to parse in PowerShell.
/// * Prefixing it with PowerShell's `&` call operator fixes PowerShell but is a
///   syntax error in `cmd.exe` — and still *parses* in PowerShell, which is why
///   a PowerShell-only check could not have caught it.
/// * `cmd /c "…"` satisfies both of those, and still breaks under bash: MSYS
///   path conversion rewrites `/c`, so `cmd.exe` launches interactively, prints
///   its banner, and never runs the bridge.
#[test]
fn previous_hook_command_spellings_are_rejected() {
    let quoted_path = r#""C:/plugins/wt-agent-hooks/hooks/agent-hook.cmd" --cli-source copilot --event agent.stop"#;
    assert!(
        !powershell_parses(quoted_path),
        "a bare quoted path must fail to parse in PowerShell: {quoted_path}"
    );
    assert!(!is_shell_agnostic(quoted_path));

    let call_operator = format!("& {quoted_path}");
    assert!(
        powershell_parses(&call_operator),
        "the call-operator form does parse in PowerShell — that is why it looked correct"
    );
    assert!(!is_shell_agnostic(&call_operator));

    let cmd_wrapped = r#"cmd /c "wtcli.exe agent-hook --cli-source copilot --event agent.stop >nul 2>nul & exit 0""#;
    assert!(
        powershell_parses(cmd_wrapped),
        "the cmd-wrapped form parses in PowerShell too — the shape rule is what rejects it"
    );
    assert!(
        !is_shell_agnostic(cmd_wrapped),
        "the cmd-wrapped form must be rejected: {cmd_wrapped}"
    );

    // And prove the bash failure empirically where a bash is available: the
    // wrapper does not reach wtcli, it starts an interactive cmd that echoes.
    if let Some(out) = run_hook_command(HookShell::Bash, cmd_wrapped) {
        assert!(
            !out.stdout.is_empty() || !out.stderr.is_empty(),
            "under bash the cmd-wrapped form must visibly misbehave rather than run the bridge"
        );
    }
}

/// Both CLIs carry the common event set. Only Copilot subscribes tool returns;
/// PreToolUse remains absent and ErrorOccurred is not a supported event name.
#[test]
fn claude_and_copilot_carry_full_event_catalog() {
    const COMMON_EVENTS: &[&str] = &[
        "SessionStart",
        "SessionEnd",
        "Notification",
        "UserPromptSubmit",
        "StopFailure",
        "Stop",
    ];
    const UNSUBSCRIBED_EVENTS: &[&str] = &[
        "PreToolUse",
        "PostToolUseFailure",
        "BeforeTool",
        "AfterTool",
    ];
    for (label, hooks) in [
        ("claude", CLAUDE_HOOKS_JSON),
        ("copilot", COPILOT_HOOKS_JSON),
    ] {
        for event in COMMON_EVENTS {
            assert!(
                hooks.contains(&format!("\"{event}\":")),
                "{label} hooks.json missing event {event}"
            );
        }
        assert!(
            !hooks.contains("\"ErrorOccurred\":"),
            "{label} hooks.json still references undocumented ErrorOccurred"
        );
        for event in UNSUBSCRIBED_EVENTS {
            assert!(
                !hooks.contains(&format!("\"{event}\":")),
                "{label} hooks.json must not subscribe {event}"
            );
        }
        let doc: Value = serde_json::from_str(hooks).unwrap();
        if label == "copilot" {
            let handlers = doc["hooks"]["PostToolUse"][0]["hooks"].as_array().unwrap();
            assert!(!handlers.is_empty());
            for handler in handlers {
                assert_eq!(
                    handler["args"],
                    serde_json::json!([
                        "agent-hook",
                        "--cli-source",
                        "copilot",
                        "--event",
                        "agent.tool.finished"
                    ])
                );
            }
        } else {
            assert!(doc["hooks"].get("PostToolUse").is_none());
        }
    }
}

/// Drops the fields that carry each CLI's own execution mechanism, so
/// the parity check below compares the shared event structure rather than
/// failing on plumbing that is necessarily per-CLI: Copilot uses
/// `exec` / `args` / `timeoutSec` without a shell,
/// Claude by pinning `shell` and guarding inside `command`.
fn strip_per_cli_hook_fields(value: &mut Value) {
    match value {
        Value::Array(values) => {
            for value in values {
                strip_per_cli_hook_fields(value);
            }
        }
        Value::Object(values) => {
            for field in [
                "command",
                "powershell",
                "bash",
                "timeoutSec",
                "shell",
                "exec",
                "args",
            ] {
                values.remove(field);
            }
            for value in values.values_mut() {
                strip_per_cli_hook_fields(value);
            }
        }
        _ => {}
    }
}

/// CLI-specific hooks are excluded; all shared hooks retain parity.
#[test]
fn claude_and_copilot_hooks_json_are_parity_identical() {
    let mut normalized_claude: Value = serde_json::from_str(CLAUDE_HOOKS_JSON).unwrap();
    let mut normalized_copilot: Value = serde_json::from_str(COPILOT_HOOKS_JSON).unwrap();
    assert!(
        normalized_claude["hooks"]["CwdChanged"][0]["hooks"][0]["command"]
            .as_str()
            .is_some_and(|command| command.contains("--event agent.cwd.changed"))
    );
    normalized_claude["hooks"]
        .as_object_mut()
        .unwrap()
        .remove("CwdChanged");
    assert!(normalized_copilot["hooks"]
        .as_object_mut()
        .unwrap()
        .remove("PostToolUse")
        .is_some());
    strip_per_cli_hook_fields(&mut normalized_claude);
    strip_per_cli_hook_fields(&mut normalized_copilot);

    assert_eq!(
        normalized_claude, normalized_copilot,
        "claude/ and copilot/ hook schemas must match modulo the bridge command"
    );
}

/// Copilot uses its native manifest locations while preserving the shared
/// metadata and declaring the hook file explicitly.
#[test]
fn copilot_uses_native_plugin_layout() {
    let mut claude: Value = serde_json::from_str(CLAUDE_PLUGIN_JSON).unwrap();
    let mut copilot: Value = serde_json::from_str(COPILOT_PLUGIN_JSON).unwrap();
    assert_eq!(
        copilot.get("hooks").and_then(Value::as_str),
        Some("hooks/hooks.json")
    );
    copilot.as_object_mut().unwrap().remove("hooks");
    for manifest in [&mut claude, &mut copilot] {
        manifest.as_object_mut().unwrap().remove("version");
    }
    assert_eq!(
        claude, copilot,
        "shared non-version metadata must stay aligned"
    );

    let mut marketplaces: [Value; 2] = [
        serde_json::from_str(CLAUDE_MARKETPLACE_JSON).unwrap(),
        serde_json::from_str(COPILOT_MARKETPLACE_JSON).unwrap(),
    ];
    for marketplace in &mut marketplaces {
        marketplace["plugins"][0]
            .as_object_mut()
            .unwrap()
            .remove("version");
    }
    assert_eq!(
        marketplaces[0], marketplaces[1],
        "claude/ and copilot/ marketplace metadata must match except for version"
    );
}

/// Providers upgrade independently. A marketplace must advertise the version
/// of its own plugin, not the version of an unrelated provider's bundle.
/// Each expected release version moves with that provider alone; equality
/// ensures a bump also advances its recorded rollback guard.
#[test]
fn native_hook_bundle_versions_match_their_marketplaces() {
    let manifests = [
        ("claude", CLAUDE_PLUGIN_JSON, "0.1.9"),
        ("copilot", COPILOT_PLUGIN_JSON, "0.1.9"),
        ("gemini", GEMINI_EXTENSION_JSON, "0.1.7"),
        ("codex", CODEX_PLUGIN_JSON, "0.1.9"),
        ("opencode", OPENCODE_PLUGIN_JSON, "0.1.17"),
        (
            "antigravity",
            include_str!("../wt-agent-hooks/antigravity/intelligent-terminal.json"),
            "0.1.4",
        ),
        (
            "antigravity-wsl",
            include_str!("../wt-agent-hooks/antigravity-wsl/intelligent-terminal.json"),
            "0.1.4",
        ),
    ];
    for (provider, manifest, expected_release) in manifests {
        let value: Value = serde_json::from_str(manifest).unwrap();
        let version = value["version"]
            .as_str()
            .unwrap()
            .parse::<Version>()
            .expect("each provider needs a valid upgrade version");
        let expected = expected_release.parse::<Version>().unwrap();
        assert_eq!(
            version, expected,
            "{provider} must update its own expected release version with its manifest"
        );
    }

    for (manifest, marketplace) in [
        (CLAUDE_PLUGIN_JSON, CLAUDE_MARKETPLACE_JSON),
        (COPILOT_PLUGIN_JSON, COPILOT_MARKETPLACE_JSON),
    ] {
        let plugin: Value = serde_json::from_str(manifest).unwrap();
        let registration: Value = serde_json::from_str(marketplace).unwrap();
        assert_eq!(
            registration["plugins"][0]["version"], plugin["version"],
            "a provider's marketplace and plugin versions must agree"
        );
    }
}

#[test]
fn opencode_plugin_has_runtime_guards_and_source_tag() {
    assert!(OPENCODE_PLUGIN_JS_CONTENT.contains(OPENCODE_MANAGED_MARKER));
    assert!(OPENCODE_BRIDGE_JS_CONTENT.contains("process.env.WT_COM_CLSID"));
    assert!(OPENCODE_BRIDGE_JS_CONTENT.contains("process.env.WT_SESSION"));
    assert!(OPENCODE_BRIDGE_JS_CONTENT.contains("process.env.OPENCODE_CLIENT"));
    assert!(OPENCODE_BRIDGE_JS_CONTENT.contains("\"acp\""));
    assert!(OPENCODE_BRIDGE_JS_CONTENT.contains("\"wtcli.exe\""));
    assert!(OPENCODE_BRIDGE_JS_CONTENT.contains("\"agent-hook\""));
    assert!(!OPENCODE_BRIDGE_JS_CONTENT.contains("powershell"));
    assert!(OPENCODE_BRIDGE_JS_CONTENT.contains("new TextEncoder().encode"));
    assert!(OPENCODE_BRIDGE_JS_CONTENT.contains("\"opencode\""));
    assert!(OPENCODE_PLUGIN_JS_CONTENT.contains("agent.session.start"));
    assert!(OPENCODE_BRIDGE_JS_CONTENT.contains("value.data?.message"));
    assert!(OPENCODE_PLUGIN_JS_CONTENT.contains("!sessionID"));
    assert!(OPENCODE_PLUGIN_JS_CONTENT.contains("info.title !== previous.title"));
    assert!(OPENCODE_PLUGIN_JS_CONTENT.contains("roots.get(id)?.cwd"));
}

#[test]
fn opencode_manifest_has_explicit_ownership_marker() {
    let manifest: Value = serde_json::from_str(OPENCODE_PLUGIN_JSON).unwrap();
    assert_eq!(
        manifest.get("name").and_then(Value::as_str),
        Some(PLUGIN_NAME)
    );
    assert_eq!(
        manifest.get("managed_by").and_then(Value::as_str),
        Some(OPENCODE_MANIFEST_MANAGED_BY)
    );
}

/// `marketplace.json` must declare the `wt-local` marketplace name and
/// the `wt-agent-hooks` plugin pointing at `./wt-agent-hooks`.
#[test]
fn marketplace_json_shape() {
    let v: Value = serde_json::from_str(CLAUDE_MARKETPLACE_JSON).unwrap();
    assert_eq!(
        v.get("name").and_then(|x| x.as_str()),
        Some(MARKETPLACE_NAME)
    );
    let plugins = v.get("plugins").and_then(|x| x.as_array()).unwrap();
    assert_eq!(plugins.len(), 1);
    assert_eq!(
        plugins[0].get("name").and_then(|x| x.as_str()),
        Some(PLUGIN_NAME)
    );
    assert_eq!(
        plugins[0].get("source").and_then(|x| x.as_str()),
        Some("./wt-agent-hooks")
    );
}

// ---- cleanup_legacy_claude_hooks ------------------------------------

#[test]
fn cleanup_legacy_claude_hooks_noop_when_file_missing() {
    let dir = unique_dir("cleanup-missing");
    let path = dir.join("settings.json");
    cleanup_legacy_claude_hooks(&path).unwrap();
    assert!(!path.exists());
}

#[test]
fn cleanup_legacy_claude_hooks_removes_wta_entries() {
    let dir = unique_dir("cleanup-removes");
    let path = dir.join("settings.json");
    let before = serde_json::json!({
        "hooks": {
            "SessionStart": [
                {
                    "matcher": ".*",
                    "hooks": [{
                        "type": "command",
                        "command": "powershell -ExecutionPolicy Bypass -File \"C:\\\\foo\\\\send-event.ps1\" -CliSource claude agent.session.start"
                    }]
                },
                {
                    "matcher": ".*",
                    "hooks": [{
                        "type": "command",
                        "command": "echo user-defined hook"
                    }]
                }
            ]
        },
        "model": "sonnet"
    });
    fs::write(&path, serde_json::to_string_pretty(&before).unwrap()).unwrap();

    cleanup_legacy_claude_hooks(&path).unwrap();

    let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    // Unrelated key preserved.
    assert_eq!(after.get("model").and_then(|v| v.as_str()), Some("sonnet"));
    // User-defined hook preserved.
    let arr = after
        .get("hooks")
        .and_then(|h| h.get("SessionStart"))
        .and_then(|v| v.as_array())
        .unwrap();
    assert_eq!(arr.len(), 1);
    let cmd = arr[0].get("hooks").and_then(|h| h.as_array()).unwrap()[0]
        .get("command")
        .and_then(|c| c.as_str())
        .unwrap();
    assert_eq!(cmd, "echo user-defined hook");
}

#[test]
fn cleanup_legacy_claude_hooks_strips_empty_hooks_object() {
    let dir = unique_dir("cleanup-empty");
    let path = dir.join("settings.json");
    let before = serde_json::json!({
        "hooks": {
            "SessionStart": [
                {
                    "matcher": ".*",
                    "hooks": [{
                        "type": "command",
                        "command": "powershell -ExecutionPolicy Bypass -File \"C:\\\\foo\\\\send-event.ps1\" -CliSource claude agent.session.start"
                    }]
                }
            ]
        }
    });
    fs::write(&path, serde_json::to_string_pretty(&before).unwrap()).unwrap();

    cleanup_legacy_claude_hooks(&path).unwrap();

    let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert!(
        after.get("hooks").is_none(),
        "expected empty hooks object to be removed: {}",
        after
    );
}

#[test]
fn cleanup_legacy_claude_hooks_idempotent_on_clean_file() {
    let dir = unique_dir("cleanup-clean");
    let path = dir.join("settings.json");
    let before = serde_json::json!({ "model": "sonnet" });
    let serialized = serde_json::to_string_pretty(&before).unwrap();
    fs::write(&path, &serialized).unwrap();

    cleanup_legacy_claude_hooks(&path).unwrap();

    // File should not have been rewritten (content identical).
    let after = fs::read_to_string(&path).unwrap();
    assert_eq!(after, serialized);
}

#[test]
fn cleanup_legacy_claude_hooks_skips_malformed_json() {
    let dir = unique_dir("cleanup-malformed");
    let path = dir.join("settings.json");
    fs::write(&path, "{ this is not valid json").unwrap();

    // Must not panic; must not rewrite the file.
    cleanup_legacy_claude_hooks(&path).unwrap();
    let after = fs::read_to_string(&path).unwrap();
    assert_eq!(after, "{ this is not valid json");
}

// ---- cleanup_stale_copilot_marketplace (#21) ------------------------
//
// Real settings.json shape we rewrite (only `extraKnownMarketplaces`
// shown for brevity):
//
//   "extraKnownMarketplaces": {
//     "wt-local": {
//       "source": {
//         "source": "directory",
//         "path": "C:\\some\\path\\copilot"
//       }
//     }
//   }

#[test]
fn copilot_marketplace_reconciliation_survives_removed_packages_without_enabling_hooks() {
    for (disable_in_settings, remove_old_package) in
        [(false, true), (true, true), (false, false), (true, false)]
    {
        let home = unique_dir("copilot-package-upgrade");
        let config_dir = home.join(".copilot");
        fs::create_dir_all(&config_dir).unwrap();
        let package_a =
            home.join("WindowsApps/Microsoft.IntelligentTerminal_0.3.3301.0_x64__8wekyb3d8bbwe");
        let package_b =
            home.join("WindowsApps/Microsoft.IntelligentTerminal_0.3.3302.0_x64__8wekyb3d8bbwe");
        let source_a = package_a.join("wt-agent-hooks/copilot");
        let source_b = package_b.join("wt-agent-hooks/copilot");
        for source in [&source_a, &source_b] {
            fs::create_dir_all(source.join(".github/plugin")).unwrap();
            fs::create_dir_all(source.join(PLUGIN_NAME)).unwrap();
            fs::write(source.join(".github/plugin/marketplace.json"), "{}").unwrap();
            fs::write(
                source.join(PLUGIN_NAME).join("plugin.json"),
                r#"{"name":"wt-agent-hooks","version":"0.1.7"}"#,
            )
            .unwrap();
        }
        write_copilot_settings(&config_dir, &source_a, disable_in_settings.then_some(false));
        let settings_path = config_dir.join("settings.json");
        let config_path = config_dir.join("config.json");
        let config = r#"// Copilot configuration
{"installedPlugins":[{"name":"wt-agent-hooks","marketplace":"wt-local","enabled":false}],"userSetting":"keep"}"#;
        fs::write(&config_path, config).unwrap();
        let header = "// User settings belong in settings.json.\n";
        let mut expected: Value = serde_json::from_str(&strip_jsonc_line_comments(
            &fs::read_to_string(&settings_path).unwrap(),
        ))
        .unwrap();
        expected["unrelated"] = serde_json::json!({"keep": [1, 2, 3]});
        expected["extraKnownMarketplaces"]["other"] =
            serde_json::json!({"source":{"source":"directory","path":"keep"}});
        fs::write(
            &settings_path,
            format!("{header}{}", serde_json::to_string(&expected).unwrap()),
        )
        .unwrap();

        if remove_old_package {
            fs::remove_dir_all(&package_a).unwrap();
        }
        assert_eq!(copilot_marketplace_info(&home).valid, !remove_old_package);
        assert!(preserve_hook_config(CliKind::Copilot, &home));

        // This is the maintenance step in automatic reconciliation, before
        // plugin planning. It cannot invoke a plugin CLI or enable hooks.
        reconcile_copilot_marketplace(CliScope::All, &config_dir, Some(&source_b)).unwrap();
        let info = copilot_marketplace_info(&home);
        assert!(info.valid);
        assert!(paths_equivalent(
            Path::new(info.path.as_deref().unwrap()),
            &source_b
        ));
        expected["extraKnownMarketplaces"]["wt-local"]["source"]["path"] =
            Value::String(source_b.to_string_lossy().into_owned());
        let after = fs::read_to_string(&settings_path).unwrap();
        assert!(after.starts_with(header));
        assert_eq!(
            serde_json::from_str::<Value>(&strip_jsonc_line_comments(&after)).unwrap(),
            expected
        );
        assert_eq!(fs::read_to_string(&config_path).unwrap(), config);
        assert!(preserve_hook_config(CliKind::Copilot, &home));
        let failures = apply_install_plan_locked_with(
            &[(CliKind::Copilot, InstallAction::Install)],
            &home,
            |_, _| panic!("catalog maintenance must not bypass plugin opt-out"),
        );
        assert!(failures.is_empty());

        // A second pass against B is byte-for-byte inert.
        reconcile_copilot_marketplace(CliScope::All, &config_dir, Some(&source_b)).unwrap();
        assert_eq!(fs::read_to_string(&settings_path).unwrap(), after);
        fs::remove_dir_all(home).unwrap();
    }
}

#[test]
fn copilot_marketplace_reconciliation_preserves_custom_directory_registrations() {
    let home = unique_dir("copilot-custom-catalog");
    let config_dir = home.join(".copilot");
    fs::create_dir_all(&config_dir).unwrap();
    let source = home
        .join("WindowsApps/Microsoft.IntelligentTerminal_0.3.3302.0_x64__8wekyb3d8bbwe/wt-agent-hooks/copilot");
    fs::create_dir_all(source.join(".github/plugin")).unwrap();
    fs::write(source.join(".github/plugin/marketplace.json"), "{}").unwrap();
    let settings = config_dir.join("settings.json");
    for old in [
        "unrelated/catalog",
        "missing-custom/wt-agent-hooks/copilot",
        "WindowsApps/Other.Package_1.0/wt-agent-hooks/copilot",
        "Microsoft.IntelligentTerminal_0.3.3301.0_x64/wt-agent-hooks/copilot",
        "WindowsApps/Microsoft.IntelligentTerminal_0.3.3301.0_x64/other/copilot",
        "WindowsApps/Microsoft.IntelligentTerminal_custom/wt-agent-hooks/copilot",
        "WindowsApps/Microsoft.IntelligentTerminal_custom_x64__8wekyb3d8bbwe/wt-agent-hooks/copilot",
        "WindowsApps/Microsoft.IntelligentTerminal_0.3.3301.0_custom__8wekyb3d8bbwe/wt-agent-hooks/copilot",
        "WindowsApps/Microsoft.IntelligentTerminal_0.3.3301_x64__8wekyb3d8bbwe/wt-agent-hooks/copilot",
        "WindowsApps/Microsoft.IntelligentTerminal_0.3.3301.0_x64__8wekyb3d8bbwe/../wt-agent-hooks/copilot",
        "WindowsApps/Microsoft.IntelligentTerminal_0.3.3301.0_x64__8wekyb3d8bbwe/./wt-agent-hooks/copilot",
    ] {
        let old = home.join(old);
        if old.ends_with("unrelated/catalog") {
            fs::create_dir_all(old.join(".github/plugin")).unwrap();
            fs::write(old.join(".github/plugin/marketplace.json"), "{}").unwrap();
        }
        write_copilot_settings(&config_dir, &old, Some(false));
        let before = format!(
            "// Preserve custom catalog and disabled intent.\n{}",
            fs::read_to_string(&settings).unwrap()
        );
        fs::write(&settings, &before).unwrap();
        reconcile_copilot_marketplace(CliScope::All, &config_dir, Some(&source)).unwrap();
        assert_eq!(fs::read_to_string(&settings).unwrap(), before);
    }
    for old in [
        r"WindowsApps\Microsoft.IntelligentTerminal_custom\wt-agent-hooks\copilot",
        r"WindowsApps\Microsoft.IntelligentTerminal_0.3.3301.0_x64__8wekyb3d8bbwe\wt-agent-hooks\copilot",
        r"C:WindowsApps\Microsoft.IntelligentTerminal_0.3.3301.0_x64__8wekyb3d8bbwe\wt-agent-hooks\copilot",
    ] {
        write_copilot_settings(&config_dir, Path::new(old), Some(false));
        let before = fs::read(&settings).unwrap();
        reconcile_copilot_marketplace(CliScope::All, &config_dir, Some(&source)).unwrap();
        assert_eq!(fs::read(&settings).unwrap(), before);
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn copilot_marketplace_reconciliation_preserves_official_catalog_for_nonpackage_targets() {
    let home = unique_dir("copilot-nonpackage-target");
    let config_dir = home.join(".copilot");
    fs::create_dir_all(&config_dir).unwrap();
    let current = home.join(
        "WindowsApps/Microsoft.IntelligentTerminal_0.3.3301.0_x64__8wekyb3d8bbwe/wt-agent-hooks/copilot",
    );
    fs::create_dir_all(current.join(".github/plugin")).unwrap();
    fs::write(current.join(".github/plugin/marketplace.json"), "{}").unwrap();
    for target in [
        "dev-tree/tools/wta/wt-agent-hooks/copilot",
        "override/copilot",
    ] {
        let target = home.join(target);
        fs::create_dir_all(target.join(".github/plugin")).unwrap();
        fs::write(target.join(".github/plugin/marketplace.json"), "{}").unwrap();
        write_copilot_settings(&config_dir, &current, Some(false));
        let settings = config_dir.join("settings.json");
        let before = fs::read(&settings).unwrap();
        reconcile_copilot_marketplace(CliScope::All, &config_dir, Some(&target)).unwrap();
        assert_eq!(
            fs::read(&settings).unwrap(),
            before,
            "path-only maintenance must not replace an official catalog with a Dev/override bundle"
        );
        // Legacy installation retains strict-JSON parsing, even for an
        // otherwise supported broader bundle target.
        cleanup_stale_copilot_marketplace(&settings, &target).unwrap();
        assert_eq!(fs::read(&settings).unwrap(), before);
        fs::write(
            &settings,
            strip_jsonc_line_comments(&String::from_utf8(before).unwrap()),
        )
        .unwrap();
        // Strict-JSON installation retains the broader bundle behavior.
        cleanup_stale_copilot_marketplace(&settings, &target).unwrap();
        let actual: Value = serde_json::from_str(&strip_jsonc_line_comments(
            &fs::read_to_string(&settings).unwrap(),
        ))
        .unwrap();
        assert_eq!(
            actual["extraKnownMarketplaces"][MARKETPLACE_NAME]["source"]["path"],
            target.to_string_lossy().as_ref()
        );
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn copilot_marketplace_reconciliation_requires_scope_and_a_current_catalog() {
    let home = unique_dir("copilot-catalog-guards");
    let config_dir = home.join(".copilot");
    fs::create_dir_all(&config_dir).unwrap();
    let source = home.join("WindowsApps/Microsoft.IntelligentTerminal_0.3.3302.0_x64__8wekyb3d8bbwe/wt-agent-hooks/copilot");
    write_copilot_settings(
        &config_dir,
        &home.join("WindowsApps/Microsoft.IntelligentTerminal_0.3.3301.0_x64__8wekyb3d8bbwe/wt-agent-hooks/copilot"),
        Some(false),
    );
    let settings = config_dir.join("settings.json");
    let before = fs::read_to_string(&settings).unwrap();
    for expected in [None, Some(source.as_path())] {
        reconcile_copilot_marketplace(CliScope::All, &config_dir, expected).unwrap();
        assert_eq!(fs::read_to_string(&settings).unwrap(), before);
    }
    fs::create_dir_all(source.join(".github/plugin")).unwrap();
    fs::write(source.join(".github/plugin/marketplace.json"), "{}").unwrap();
    reconcile_copilot_marketplace(CliScope::One(CliKind::Claude), &config_dir, Some(&source))
        .unwrap();
    assert_eq!(fs::read_to_string(&settings).unwrap(), before);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn copilot_marketplace_reconciliation_leaves_unowned_and_unreadable_settings_untouched() {
    let home = unique_dir("copilot-catalog-negative");
    let config_dir = home.join(".copilot");
    fs::create_dir_all(&config_dir).unwrap();
    let source = home.join("WindowsApps/Microsoft.IntelligentTerminal_0.3.3302.0_x64__8wekyb3d8bbwe/wt-agent-hooks/copilot");
    fs::create_dir_all(source.join(".github/plugin")).unwrap();
    fs::write(source.join(".github/plugin/marketplace.json"), "{}").unwrap();
    let settings = config_dir.join("settings.json");
    reconcile_copilot_marketplace(CliScope::All, &config_dir, Some(&source)).unwrap();
    assert!(!settings.exists());
    for before in [
        "",
        "{malformed",
        "{\n// inline JSONC is not rewritten\n}",
        r#"{"extraKnownMarketplaces":{"other":{"source":{"source":"directory","path":"keep"}}}}"#,
        r#"{"extraKnownMarketplaces":{"wt-local":{"source":{"source":"github","repo":"user/override"}}}}"#,
    ] {
        fs::write(&settings, before).unwrap();
        reconcile_copilot_marketplace(CliScope::All, &config_dir, Some(&source)).unwrap();
        assert_eq!(fs::read_to_string(&settings).unwrap(), before);
    }
    fs::remove_dir_all(home).unwrap();
}

fn copilot_settings_with(market: Value) -> Value {
    serde_json::json!({
        "askedSetupTerminals": ["windows-terminal"],
        "extraKnownMarketplaces": market,
        "model": "sonnet"
    })
}

#[test]
fn cleanup_stale_copilot_marketplace_retains_legacy_strict_json_contract() {
    let dir = unique_dir("copilot-legacy-json-contract");
    let path = dir.join("settings.json");
    let old = dir.join(
        "WindowsApps/Microsoft.IntelligentTerminal_0.3.3301.0_x64__8wekyb3d8bbwe/wt-agent-hooks/copilot",
    );
    let expected = dir.join("dev-tree/wt-agent-hooks/copilot");
    let mut settings = serde_json::json!({
        "enabledPlugins": {"wt-agent-hooks@wt-local": true},
        "extraKnownMarketplaces": {
            "wt-local": {"source": {"source": "directory", "path": old}}
        },
        "keep": [1, 2, 3]
    });
    for header in ["", " \r\n\t", "// Copilot settings\r\n\r\n"] {
        settings["extraKnownMarketplaces"]["wt-local"]["source"]["path"] = serde_json::json!(old);
        let before = format!("{header}{settings}");
        fs::write(&path, &before).unwrap();
        cleanup_stale_copilot_marketplace(&path, &expected).unwrap();
        let after = fs::read_to_string(&path).unwrap();
        if header.starts_with("//") {
            assert_eq!(after, before, "legacy callers must not gain JSONC writes");
        } else {
            settings["extraKnownMarketplaces"]["wt-local"]["source"]["path"] =
                serde_json::json!(expected);
            assert_eq!(after, serde_json::to_string_pretty(&settings).unwrap());
        }
    }
}

#[test]
fn cleanup_stale_copilot_marketplace_noop_when_file_missing() {
    let dir = unique_dir("copilot-cleanup-missing");
    let path = dir.join("settings.json");
    let expected = PathBuf::from("C:\\new\\bundle\\copilot");
    cleanup_stale_copilot_marketplace(&path, &expected).unwrap();
    assert!(!path.exists());
}

#[test]
fn cleanup_stale_copilot_marketplace_noop_when_no_entry() {
    let dir = unique_dir("copilot-cleanup-no-entry");
    let path = dir.join("settings.json");
    let before = serde_json::json!({
        "extraKnownMarketplaces": {
            "superpowers-marketplace": {
                "source": { "source": "github", "repo": "obra/superpowers-marketplace" }
            }
        }
    });
    let serialized = serde_json::to_string_pretty(&before).unwrap();
    fs::write(&path, &serialized).unwrap();

    let expected = PathBuf::from("C:\\new\\bundle\\copilot");
    cleanup_stale_copilot_marketplace(&path, &expected).unwrap();

    // File should not have been rewritten (content identical).
    let after = fs::read_to_string(&path).unwrap();
    assert_eq!(after, serialized);
}

/// Round-7 legacy case: stale path is the install destination itself
/// (`~/.copilot/installed-plugins/wt-local/`). Rewrite must point at
/// the new bundle source.
#[test]
fn cleanup_stale_copilot_marketplace_rewrites_install_destination() {
    let dir = unique_dir("copilot-cleanup-install-dest");
    let path = dir.join("settings.json");
    let before = copilot_settings_with(serde_json::json!({
        "wt-local": {
            "source": {
                "source": "directory",
                "path": "C:\\Users\\u\\.copilot\\installed-plugins\\wt-local"
            }
        }
    }));
    fs::write(&path, serde_json::to_string_pretty(&before).unwrap()).unwrap();

    let expected = PathBuf::from("C:\\repo\\wta\\wt-agent-hooks\\copilot");
    cleanup_stale_copilot_marketplace(&path, &expected).unwrap();

    let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let new_path = after
        .pointer("/extraKnownMarketplaces/wt-local/source/path")
        .and_then(|v| v.as_str())
        .unwrap();
    assert_eq!(new_path, "C:\\repo\\wta\\wt-agent-hooks\\copilot");
    // Untouched siblings preserved.
    assert_eq!(after.get("model").and_then(|v| v.as_str()), Some("sonnet"));
}

/// Verifier's reproduction scenario: stale path is a sibling worktree
/// directory that was deleted between runs.
#[test]
fn cleanup_stale_copilot_marketplace_rewrites_sibling_worktree_path() {
    let dir = unique_dir("copilot-cleanup-sibling");
    let path = dir.join("settings.json");
    let before = copilot_settings_with(serde_json::json!({
        "wt-local": {
            "source": {
                "source": "directory",
                "path": "C:\\repo\\.worktree\\track-static-bundle\\wta\\wt-agent-hooks\\copilot"
            }
        }
    }));
    fs::write(&path, serde_json::to_string_pretty(&before).unwrap()).unwrap();

    let expected =
        PathBuf::from("C:\\repo\\.worktree\\track-copilot-cleanup\\wta\\wt-agent-hooks\\copilot");
    cleanup_stale_copilot_marketplace(&path, &expected).unwrap();

    let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let new_path = after
        .pointer("/extraKnownMarketplaces/wt-local/source/path")
        .and_then(|v| v.as_str())
        .unwrap();
    assert_eq!(
        new_path,
        "C:\\repo\\.worktree\\track-copilot-cleanup\\wta\\wt-agent-hooks\\copilot"
    );
}

/// User-managed entries (other marketplaces, github-source `wt-local`)
/// must be left exactly as-is.
#[test]
fn cleanup_stale_copilot_marketplace_leaves_user_entries_alone() {
    let dir = unique_dir("copilot-cleanup-user");
    let path = dir.join("settings.json");

    // (a) wt-local is a github-source override — must NOT touch.
    let before_a = copilot_settings_with(serde_json::json!({
        "wt-local": {
            "source": { "source": "github", "repo": "someone/wt-local-fork" }
        },
        "superpowers-marketplace": {
            "source": { "source": "github", "repo": "obra/superpowers-marketplace" }
        }
    }));
    let serialized = serde_json::to_string_pretty(&before_a).unwrap();
    fs::write(&path, &serialized).unwrap();

    let expected = PathBuf::from("C:\\repo\\wta\\wt-agent-hooks\\copilot");
    cleanup_stale_copilot_marketplace(&path, &expected).unwrap();

    let after = fs::read_to_string(&path).unwrap();
    assert_eq!(
        after, serialized,
        "github-source wt-local entry must be preserved verbatim"
    );

    // (b) Only some other marketplace exists (no wt-local at all).
    let before_b = copilot_settings_with(serde_json::json!({
        "user-marketplace": {
            "source": { "source": "directory", "path": "C:\\users-stuff" }
        }
    }));
    let serialized_b = serde_json::to_string_pretty(&before_b).unwrap();
    fs::write(&path, &serialized_b).unwrap();

    cleanup_stale_copilot_marketplace(&path, &expected).unwrap();
    let after_b = fs::read_to_string(&path).unwrap();
    assert_eq!(
        after_b, serialized_b,
        "non-wt-local directory entries must be preserved verbatim"
    );
}

#[test]
fn cleanup_stale_copilot_marketplace_idempotent_when_path_matches() {
    let dir = unique_dir("copilot-cleanup-match");
    let path = dir.join("settings.json");

    let expected = PathBuf::from("C:\\repo\\wta\\wt-agent-hooks\\copilot");
    let before = copilot_settings_with(serde_json::json!({
        "wt-local": {
            "source": {
                "source": "directory",
                "path": expected.to_string_lossy()
            }
        }
    }));
    let serialized = serde_json::to_string_pretty(&before).unwrap();
    fs::write(&path, &serialized).unwrap();

    cleanup_stale_copilot_marketplace(&path, &expected).unwrap();

    // File must not have been rewritten (content identical).
    let after = fs::read_to_string(&path).unwrap();
    assert_eq!(after, serialized);

    // And on Windows, the comparison is case-insensitive: rewriting
    // the same path with different case should still be a no-op.
    if cfg!(windows) {
        let upper = PathBuf::from("C:\\REPO\\WTA\\WT-AGENT-HOOKS\\COPILOT");
        cleanup_stale_copilot_marketplace(&path, &upper).unwrap();
        let after2 = fs::read_to_string(&path).unwrap();
        assert_eq!(after2, serialized);
    }
}

#[test]
fn cleanup_stale_copilot_marketplace_skips_malformed_json() {
    let dir = unique_dir("copilot-cleanup-malformed");
    let path = dir.join("settings.json");
    fs::write(&path, "{ not valid").unwrap();

    let expected = PathBuf::from("C:\\repo\\wta\\wt-agent-hooks\\copilot");
    // Must not panic; must not rewrite the file.
    cleanup_stale_copilot_marketplace(&path, &expected).unwrap();
    let after = fs::read_to_string(&path).unwrap();
    assert_eq!(after, "{ not valid");
}

// ---- status / uninstall parsers (Track 2) ---------------------------

/// Real `copilot plugin list` output captured 2026-05-08 (Copilot
/// CLI 1.0.44-2). Asserts our parser finds the wt-agent-hooks
/// entry by `<plugin>@<marketplace>` prefix.
#[test]
fn copilot_plugin_list_parser_finds_our_entry() {
    let stdout = "\
Installed plugins:
  • superpowers@superpowers-marketplace (v5.1.0)
  • wt-agent-hooks@wt-local (v0.1.0)
";
    let presence = parse_copilot_plugin_list(stdout);
    assert!(presence.installed);
    assert!(presence.enabled);
    assert_eq!(presence.version, Some("0.1.0".parse().unwrap()));
}

/// Live-plugin rendering: installing from a local marketplace directory makes
/// Copilot load the plugin in place and print an explicit `(enabled)` marker
/// plus a `from <path>` continuation line. The version still has to come off
/// the entry line, because a live plugin leaves no `installedPlugins` record
/// behind for the on-disk reader to find.
#[test]
fn copilot_plugin_list_parser_reads_live_entry_version() {
    let stdout = "\
Live Plugins (loaded from a local marketplace directory, never copied):
  • wt-agent-hooks@wt-local (v0.1.6) (enabled)
      from C:\\repo\\bin\\AppX\\wt-agent-hooks\\copilot
";
    let presence = parse_copilot_plugin_list(stdout);
    assert!(presence.installed);
    assert!(presence.enabled);
    assert_eq!(presence.version, Some("0.1.6".parse().unwrap()));
}

#[test]
fn copilot_plugin_list_parser_reports_disabled() {
    let stdout = "\
Installed plugins:
  • wt-agent-hooks@wt-local (v0.1.4) [disabled]
";
    let presence = parse_copilot_plugin_list(stdout);
    assert!(presence.installed);
    assert!(!presence.enabled);
    assert_eq!(presence.version, Some("0.1.4".parse().unwrap()));
}

/// Live entries spell the state with parentheses rather than brackets.
#[test]
fn copilot_plugin_list_parser_reports_live_disabled() {
    let stdout = "\
Live Plugins (loaded from a local marketplace directory, never copied):
  • wt-agent-hooks@wt-local (v0.1.6) (disabled)
";
    let presence = parse_copilot_plugin_list(stdout);
    assert!(presence.installed);
    assert!(!presence.enabled);
}

/// A listing without a version column is still a valid install — the caller
/// falls back to the on-disk readers rather than treating it as missing.
#[test]
fn copilot_plugin_list_parser_tolerates_missing_version() {
    let stdout = "\
Installed plugins:
  • wt-agent-hooks@wt-local
";
    let presence = parse_copilot_plugin_list(stdout);
    assert!(presence.installed);
    assert!(presence.enabled);
    assert_eq!(presence.version, None);
}

#[test]
fn copilot_plugin_list_parser_returns_false_when_missing() {
    let stdout = "\
Installed plugins:
  • superpowers@superpowers-marketplace (v5.1.0)
";
    let presence = parse_copilot_plugin_list(stdout);
    assert!(!presence.installed);
    assert!(!presence.enabled);
}

#[test]
fn copilot_plugin_list_parser_returns_false_when_empty() {
    let presence = parse_copilot_plugin_list("");
    assert!(!presence.installed);
    assert!(!presence.enabled);
}

#[test]
fn cleanup_copilot_plugin_config_removes_only_our_entry() {
    let home = unique_dir("copilot-uninstall-config");
    let copilot_dir = home.join(".copilot");
    fs::create_dir_all(&copilot_dir).unwrap();
    let path = copilot_dir.join("config.json");
    fs::write(
        &path,
        serde_json::to_string_pretty(&serde_json::json!({
            "installedPlugins": [
                {
                    "name": "wt-agent-hooks",
                    "marketplace": "wt-local",
                    "enabled": true
                },
                {
                    "name": "keep-me",
                    "marketplace": "user-marketplace",
                    "enabled": true
                }
            ],
            "model": "keep-this-too"
        }))
        .unwrap(),
    )
    .unwrap();

    let mut messages = Vec::new();
    assert!(cleanup_copilot_plugin_config(
        Some(home.as_path()),
        &mut messages
    ));

    let after: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    let plugins = after["installedPlugins"].as_array().unwrap();
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins[0]["name"], "keep-me");
    assert_eq!(after["model"], "keep-this-too");
    assert!(messages
        .iter()
        .any(|message| message.contains("removed stale")));
}

/// Real `copilot plugin marketplace list` output. Built-in
/// marketplaces appear before the "Registered marketplaces:"
/// header; only entries below that header should count.
#[test]
fn copilot_marketplace_list_parser_only_counts_registered() {
    let stdout = "\
✨ Included with GitHub Copilot:
  ◆ copilot-plugins (GitHub: github/copilot-plugins)
  ◆ awesome-copilot (GitHub: github/awesome-copilot)

Registered marketplaces:
  • superpowers-marketplace (GitHub: obra/superpowers-marketplace)
  • wt-local (Local: C:\\Users\\u\\.copilot\\installed-plugins\\wt-local)
";
    assert!(parse_copilot_marketplace_list(stdout));
}

#[test]
fn copilot_marketplace_list_parser_ignores_builtin_only() {
    let stdout = "\
✨ Included with GitHub Copilot:
  ◆ wt-local (GitHub: bogus/wt-local)

Registered marketplaces:
  • superpowers-marketplace (GitHub: obra/superpowers-marketplace)
";
    // wt-local appears in the included list, NOT registered.
    // Parser should refuse to count it.
    assert!(!parse_copilot_marketplace_list(stdout));
}

/// Real `claude plugin list --json` output captured 2026-05-08
/// (Claude Code 2.1.133).
#[test]
fn claude_plugin_list_json_parser_extracts_enabled_flag() {
    let stdout = r#"[{"id":"wt-agent-hooks@wt-local","version":"0.1.0","scope":"user","enabled":true,"installPath":"C:\\Users\\u\\.claude\\plugins\\cache\\wt-local\\wt-agent-hooks\\0.1.0","installedAt":"2026-05-08T11:29:58.295Z","lastUpdated":"2026-05-08T11:29:58.295Z"}]"#;
    let p = parse_claude_plugin_list_json(stdout).expect("parses");
    assert!(p.installed);
    assert!(p.enabled);
}

#[test]
fn claude_plugin_list_json_parser_reports_disabled() {
    let stdout =
        r#"[{"id":"wt-agent-hooks@wt-local","version":"0.1.0","scope":"user","enabled":false}]"#;
    let p = parse_claude_plugin_list_json(stdout).expect("parses");
    assert!(p.installed);
    assert!(!p.enabled);
}

#[test]
fn claude_plugin_list_json_parser_handles_empty_array() {
    let p = parse_claude_plugin_list_json("[]").expect("parses");
    assert!(!p.installed);
    assert!(!p.enabled);
}

#[test]
fn claude_plugin_list_json_parser_returns_none_on_garbage() {
    assert!(parse_claude_plugin_list_json("not json").is_none());
}

#[test]
fn claude_marketplace_list_json_parser_finds_our_marketplace() {
    let stdout = r#"[{"name":"wt-local","source":"...","plugins":[]}]"#;
    assert_eq!(parse_claude_marketplace_list_json(stdout), Some(true));
}

#[test]
fn claude_marketplace_list_json_parser_misses_when_only_others() {
    let stdout = r#"[{"name":"superpowers-marketplace","source":"..."}]"#;
    assert_eq!(parse_claude_marketplace_list_json(stdout), Some(false));
}

/// Real `gemini extensions list -o json` output (Gemini 0.41.2).
#[test]
fn gemini_extensions_list_json_parser_extracts_active_flag() {
    let stdout = r#"[{"name":"wt-agent-hooks","version":"0.1.0","isActive":true,"path":"..."}]"#;
    let p = parse_gemini_extensions_list_json(stdout).expect("parses");
    assert!(p.installed);
    assert!(p.enabled);
}

#[test]
fn gemini_extensions_list_json_parser_reports_disabled() {
    let stdout = r#"[{"name":"wt-agent-hooks","version":"0.1.0","isActive":false}]"#;
    let p = parse_gemini_extensions_list_json(stdout).expect("parses");
    assert!(p.installed);
    assert!(!p.enabled);
}

#[test]
fn gemini_extensions_list_json_parser_handles_empty_array() {
    let p = parse_gemini_extensions_list_json("[]").expect("parses");
    assert!(!p.installed);
    assert!(!p.enabled);
}

// ---- strip_jsonc_line_comments --------------------------------------

#[test]
fn strip_jsonc_line_comments_drops_banner() {
    let input = "// header\n// second line\n{\"a\":1}\n";
    let out = strip_jsonc_line_comments(input);
    let v: Value = serde_json::from_str(&out).expect("parses");
    assert_eq!(v.get("a").and_then(|x| x.as_i64()), Some(1));
}

#[test]
fn strip_jsonc_line_comments_preserves_url_in_string() {
    // // inside a JSON string literal must not be interpreted as a comment.
    let input = "{\"url\":\"https://example.com/a/b\"}\n";
    let out = strip_jsonc_line_comments(input);
    assert_eq!(out, input);
}

// ---- copilot_config_lookup ------------------------------------------

#[test]
fn copilot_config_lookup_finds_installed_plugin() {
    let v: Value = serde_json::from_str(
        r#"{
            "installedPlugins": [
                {"name":"wt-agent-hooks","marketplace":"wt-local","enabled":true}
            ],
            "extraKnownMarketplaces": {"wt-local": {}}
        }"#,
    )
    .unwrap();
    let s = copilot_config_lookup(&v).unwrap();
    assert!(s.installed);
    assert!(s.enabled);
    assert!(s.marketplace_registered);
}

#[test]
fn copilot_config_lookup_handles_disabled_plugin() {
    let v: Value = serde_json::from_str(
        r#"{
            "installedPlugins": [
                {"name":"wt-agent-hooks","marketplace":"wt-local","enabled":false}
            ],
            "extraKnownMarketplaces": {"wt-local": {}}
        }"#,
    )
    .unwrap();
    let s = copilot_config_lookup(&v).unwrap();
    assert!(s.installed);
    assert!(!s.enabled);
}

// ---- bundle::resolve_source -----------------------------------------

/// `bundle::resolve_source` returns `kind: "none"` when nothing is on
/// disk and the env override is unset.
#[test]
fn bundle_resolve_source_returns_none_when_nothing_resolves() {
    let _env = crate::test_support::lock_env();
    // Save & clear WTA_HOOKS_BUNDLE_DIR so the test doesn't pick up
    // the dev tree's bundle via a leftover env var.
    let saved = std::env::var_os("WTA_HOOKS_BUNDLE_DIR");
    struct RestoreBundleDir(Option<std::ffi::OsString>);
    impl Drop for RestoreBundleDir {
        fn drop(&mut self) {
            // SAFETY: this test holds the shared environment lock until after
            // this guard is dropped, serializing process-wide env mutation.
            unsafe {
                match self.0.take() {
                    Some(value) => std::env::set_var("WTA_HOOKS_BUNDLE_DIR", value),
                    None => std::env::remove_var("WTA_HOOKS_BUNDLE_DIR"),
                }
            }
        }
    }
    let _restore = RestoreBundleDir(saved);

    // SAFETY: this test holds the shared environment lock while changing the
    // process-wide environment variable.
    unsafe {
        std::env::set_var(
            "WTA_HOOKS_BUNDLE_DIR",
            "C:/this/path/definitely/does/not/exist",
        );
    }

    // The exe-sibling and dev-tree probes will still fire. In a
    // cargo-test environment exe-dir is `target/debug/deps/`, so
    // `<exe-dir>/wt-agent-hooks/` won't exist; the parent walk will
    // find `<repo>/tools/wta/wt-agent-hooks/` though, so this asserts
    // the dev-tree path wins (we deliberately don't assert "none" here
    // because the dev tree IS resolvable — we just check that the
    // env path didn't trip the false-positive).
    let info = bundle::resolve_source();
    assert_ne!(info.kind, "env", "nonexistent env path must not match");
}

/// Schema versions are stable contracts with the Settings UI and
/// `Verify-AgentHooks.ps1`. Bumping them requires a coordinated
/// downstream update — pin them here so a careless change shows up
/// as a test failure.
#[test]
fn schema_versions_are_pinned() {
    assert_eq!(STATUS_SCHEMA_VERSION, 5);
    assert_eq!(UNINSTALL_SCHEMA_VERSION, 2);
}

// ---- installed-version reporting ------------------------------------

/// Claude and Codex keep every version they have ever unpacked and mark the
/// superseded ones with `.orphaned_at`. Reporting the plain maximum would
/// claim an upgrade the CLI never actually loaded.
#[test]
fn newest_live_cached_version_ignores_orphaned_directories() {
    let root = unique_dir("cached-version");
    for v in ["0.1.4", "0.1.5", "0.1.6"] {
        fs::create_dir_all(root.join(v)).unwrap();
    }
    // 0.1.5 and 0.1.6 were superseded; only 0.1.4 is still loaded.
    fs::write(root.join("0.1.5").join(".orphaned_at"), "x").unwrap();
    fs::write(root.join("0.1.6").join(".orphaned_at"), "x").unwrap();

    assert_eq!(
        newest_live_cached_version(&root).map(|v| v.to_string()),
        Some("0.1.4".to_string()),
    );
}

/// Highest wins among live directories, and non-semver junk in the cache
/// (lock files, stray marker files) must not abort the scan.
#[test]
fn newest_live_cached_version_picks_the_highest_live_directory() {
    let root = unique_dir("cached-version-max");
    for v in ["0.1.4", "0.2.0", "0.1.9", "not-a-version"] {
        fs::create_dir_all(root.join(v)).unwrap();
    }
    fs::write(root.join("stray-file"), "x").unwrap();

    assert_eq!(
        newest_live_cached_version(&root).map(|v| v.to_string()),
        Some("0.2.0".to_string()),
    );
}

/// A missing cache directory is the normal "never installed" state, not an
/// error the caller has to handle.
#[test]
fn newest_live_cached_version_is_none_when_nothing_is_cached() {
    let root = unique_dir("cached-version-empty");
    assert!(newest_live_cached_version(&root.join("absent")).is_none());
    assert!(newest_live_cached_version(&root).is_none());
}

/// The version rides along in the listing Claude already gives us, so status
/// never has to spawn the CLI a second time just to learn it.
#[test]
fn claude_plugin_list_json_parser_reports_the_installed_version() {
    let json = r#"[{"id":"wt-agent-hooks@wt-local","version":"0.1.7","enabled":true}]"#;
    let parsed = parse_claude_plugin_list_json(json).expect("parses");
    assert!(parsed.installed);
    assert_eq!(parsed.version.map(|v| v.to_string()), Some("0.1.7".into()));
}

/// A listing without a parseable version must still report the install, with
/// the version left unknown rather than defaulting to something invented.
#[test]
fn claude_plugin_list_json_parser_tolerates_a_missing_version() {
    let json = r#"[{"id":"wt-agent-hooks@wt-local","enabled":true}]"#;
    let parsed = parse_claude_plugin_list_json(json).expect("parses");
    assert!(parsed.installed);
    assert!(parsed.version.is_none());
}

#[test]
fn gemini_extensions_list_json_parser_reports_the_installed_version() {
    let json = r#"[{"name":"wt-agent-hooks","version":"0.1.5","isActive":true}]"#;
    let parsed = parse_gemini_extensions_list_json(json).expect("parses");
    assert!(parsed.installed);
    assert_eq!(parsed.version.map(|v| v.to_string()), Some("0.1.5".into()));
}

// ---- decide_install_action (default `hooks install`) ----------------

/// Most of these cases predate the registration check and carry no
/// `marketplace_path`, so they are decided on completeness and version alone.
/// The cases that do exercise the path check call `decide_install_action`
/// directly.
fn install_action(status: &CliStatus) -> InstallAction {
    decide_install_action(CliKind::Copilot, status, None)
}

fn installed_status(name: &'static str) -> CliStatus {
    CliStatus {
        name,
        binary_on_path: true,
        binary_path: None,
        marketplace_registered: true,
        marketplace_path: None,
        marketplace_path_valid: true,
        plugin_installed: true,
        plugin_enabled: true,
        installed_version: Some("0.1.6".into()),
        bundle_version: Some("0.1.6".into()),
        detection_fallback: None,
    }
}

/// A complete bridge at the bundled version has nothing left to do. Installed
/// being *newer* counts too — that is a dev worktree pointed at a fresher
/// bundle, and "upgrading" it would be a downgrade.
#[test]
fn install_action_skips_a_complete_current_bridge() {
    assert_eq!(
        install_action(&installed_status("copilot")),
        InstallAction::Skip
    );
    assert_eq!(
        install_action(&CliStatus {
            installed_version: Some("0.2.0".into()),
            ..installed_status("copilot")
        }),
        InstallAction::Skip
    );
}

/// The case this three-way split exists for: the bridge is complete, so
/// `install` would answer "already installed" and change nothing. Only the
/// per-CLI upgrade flow can move it to the bundled version.
#[test]
fn install_action_upgrades_a_complete_but_outdated_bridge() {
    assert_eq!(
        install_action(&CliStatus {
            installed_version: Some("0.1.5".into()),
            ..installed_status("copilot")
        }),
        InstallAction::Upgrade
    );
}

#[test]
fn install_action_upgrades_only_the_provider_with_a_newer_bundle() {
    for &cli in CliKind::ALL {
        let bundled = if cli == CliKind::OpenCode {
            "0.1.8"
        } else {
            "0.1.7"
        };
        let status = CliStatus {
            installed_version: Some("0.1.7".into()),
            bundle_version: Some(bundled.into()),
            ..installed_status(cli.name())
        };
        let expected = if cli == CliKind::OpenCode {
            InstallAction::Upgrade
        } else {
            InstallAction::Skip
        };
        assert_eq!(
            decide_install_action(cli, &status, None),
            expected,
            "{cli:?}"
        );
    }
}

/// An unreadable version on either side is not proof of staleness. `install`
/// would no-op against a complete bridge, so skipping is the honest choice.
#[test]
fn install_action_skips_when_a_version_is_unreadable() {
    for status in [
        CliStatus {
            installed_version: None,
            ..installed_status("copilot")
        },
        CliStatus {
            bundle_version: None,
            ..installed_status("copilot")
        },
        CliStatus {
            installed_version: Some("1.2".into()),
            ..installed_status("copilot")
        },
    ] {
        assert_eq!(install_action(&status), InstallAction::Skip, "{status:?}");
    }
}

/// Every partial state must stay eligible for a real install. Each of these
/// reads as "something is installed" to a casual check, which is why they are
/// listed out rather than folded into one assertion.
#[test]
fn install_action_installs_any_partial_bridge() {
    let partials = [
        CliStatus {
            marketplace_registered: false,
            ..installed_status("copilot")
        },
        CliStatus {
            marketplace_path_valid: false,
            ..installed_status("copilot")
        },
        CliStatus {
            plugin_installed: false,
            ..installed_status("copilot")
        },
        CliStatus {
            plugin_enabled: false,
            ..installed_status("copilot")
        },
    ];
    for status in partials {
        assert_eq!(
            install_action(&status),
            InstallAction::Install,
            "{status:?} must stay installable"
        );
    }
}

/// An out-of-date bridge that is also partial must still be installed, not
/// upgraded: the upgrade flow refuses a disabled or unregistered plugin, so
/// routing it there would leave it broken.
#[test]
fn install_action_prefers_install_over_upgrade_for_a_broken_outdated_bridge() {
    assert_eq!(
        install_action(&CliStatus {
            plugin_enabled: false,
            installed_version: Some("0.1.5".into()),
            ..installed_status("copilot")
        }),
        InstallAction::Install
    );
}

/// A CLI that isn't on PATH can't be skipped as "already done" — the install
/// path has its own reason for passing on it, and conflating the two would
/// hide a CLI that vanished from PATH after its hooks were installed.
#[test]
fn install_action_installs_when_the_cli_is_not_on_path() {
    assert_eq!(
        install_action(&CliStatus {
            binary_on_path: false,
            ..installed_status("copilot")
        }),
        InstallAction::Install
    );
}

/// The fs fallback is a guess about another tool's private on-disk layout.
/// It is good enough to report a state; it is not good enough to decline the
/// work the user explicitly asked for.
#[test]
fn install_action_installs_when_the_verdict_came_from_the_fs_fallback() {
    assert_eq!(
        install_action(&CliStatus {
            detection_fallback: Some("fs"),
            ..installed_status("copilot")
        }),
        InstallAction::Install
    );
}

/// The gap this closes: an Intelligent Terminal upgrade leaves the
/// registration naming the previous package directory, and while that
/// directory still exists -- another worktree, a package version not yet
/// cleaned up -- every field the Settings button looks at reads healthy.
/// `install` cannot fix it either, because `marketplace add` no-ops against
/// an already-registered name, so the plan has to route to the upgrade flow.
#[test]
fn install_action_upgrades_a_registration_naming_another_tree() {
    let bundle = unique_dir("install-action-current");
    let stale = unique_dir("install-action-stale");
    for cli in [CliKind::Copilot, CliKind::Claude, CliKind::Codex] {
        let status = CliStatus {
            marketplace_path: Some(stale.display().to_string()),
            ..installed_status(cli.name())
        };
        assert_eq!(
            decide_install_action(cli, &status, Some(&bundle)),
            InstallAction::Upgrade,
            "{:?} must repair a registration pointing at {}",
            cli,
            stale.display(),
        );
    }
}

/// Codex reports the plugin directory under the marketplace root rather than
/// the root itself, so the check has to accept a path below the expected
/// directory or it would reinstall on every pass.
#[test]
fn install_action_skips_a_registration_under_the_expected_dir() {
    let bundle = unique_dir("install-action-nested");
    let status = CliStatus {
        marketplace_path: Some(bundle.join("wt-agent-hooks").display().to_string()),
        ..installed_status("codex")
    };
    assert_eq!(
        decide_install_action(CliKind::Codex, &status, Some(&bundle)),
        InstallAction::Skip
    );
}

/// Gemini and OpenCode reuse `marketplace_path` for the directory they
/// install *into*, which is never the bundle. Comparing it would report them
/// as moved on every pass and reinstall forever.
#[test]
fn install_action_ignores_the_path_for_clis_without_a_marketplace() {
    let bundle = unique_dir("install-action-no-marketplace");
    for (cli, installed_into) in [
        (
            CliKind::Gemini,
            r"C:\Users\someone\.gemini\extensions\wt-agent-hooks",
        ),
        (
            CliKind::OpenCode,
            r"C:\Users\someone\.config\opencode\plugins",
        ),
    ] {
        let status = CliStatus {
            marketplace_path: Some(installed_into.to_string()),
            ..installed_status(cli.name())
        };
        assert_eq!(
            decide_install_action(cli, &status, Some(&bundle)),
            InstallAction::Skip,
            "{cli:?} has no marketplace to compare",
        );
    }
}

/// No resolvable bundle means no directory to point a registration at, so the
/// check must stay out of the way rather than declaring everything moved.
#[test]
fn install_action_ignores_the_path_when_no_bundle_resolves() {
    let status = CliStatus {
        marketplace_path: Some(r"C:\somewhere\else".to_string()),
        ..installed_status("copilot")
    };
    assert_eq!(
        decide_install_action(CliKind::Copilot, &status, None),
        InstallAction::Skip
    );
}

/// A partial bridge still needs the first-run install; the registration check
/// must not divert it to an upgrade flow that refuses incomplete state.
#[test]
fn install_action_prefers_install_over_a_moved_registration() {
    let bundle = unique_dir("install-action-partial");
    let stale = unique_dir("install-action-partial-stale");
    let status = CliStatus {
        plugin_enabled: false,
        marketplace_path: Some(stale.display().to_string()),
        ..installed_status("copilot")
    };
    assert_eq!(
        decide_install_action(CliKind::Copilot, &status, Some(&bundle)),
        InstallAction::Install
    );
}

#[test]
fn reconciliation_plan_installs_missing_and_upgrades_stale_hooks() {
    let missing = CliStatus {
        marketplace_registered: false,
        marketplace_path_valid: false,
        plugin_installed: false,
        plugin_enabled: false,
        installed_version: None,
        ..installed_status("copilot")
    };
    let stale = CliStatus {
        installed_version: Some("0.1.5".into()),
        ..installed_status("claude")
    };
    let current = installed_status("gemini");
    let status = StatusReport {
        schema_version: STATUS_SCHEMA_VERSION,
        clis: vec![missing, stale, current],
        bundle_source: BundleSourceInfo {
            kind: "none",
            path: None,
        },
    };

    let plan = build_reconciliation_plan(CliScope::All, &status);
    assert!(plan.contains(&(CliKind::Copilot, InstallAction::Install)));
    assert!(plan.contains(&(CliKind::Claude, InstallAction::Upgrade)));
    assert!(!plan.iter().any(|(cli, _)| *cli == CliKind::Gemini));
}

#[test]
fn reconciliation_preserves_explicit_disables_even_with_partial_installs() {
    let home = unique_dir("disabled-hooks");
    for (path, contents) in [
        (
            ".claude/settings.json",
            r#"{"enabledPlugins":{"wt-agent-hooks@wt-local":false}}"#,
        ),
        (
            ".copilot/config.json",
            r#"{"installedPlugins":[{"name":"wt-agent-hooks","marketplace":"wt-local","enabled":false}]}"#,
        ),
        (
            ".gemini/config/config.json",
            r#"{"plugins":{"wt-agent-hooks":{"enabled":false}}}"#,
        ),
    ] {
        let path = home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    let report = StatusReport {
        schema_version: STATUS_SCHEMA_VERSION,
        clis: ["claude", "copilot", "antigravity", "gemini"]
            .into_iter()
            .map(|name| CliStatus {
                plugin_installed: false,
                detection_fallback: Some("fs"),
                ..installed_status(name)
            })
            .collect(),
        bundle_source: BundleSourceInfo {
            kind: "none",
            path: None,
        },
    };

    assert_eq!(
        build_reconciliation_plan_for_home(CliScope::All, &report, Some(&home)),
        vec![(CliKind::Gemini, InstallAction::Install)]
    );
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn reconciliation_prefers_an_explicitly_enabled_live_copilot_over_a_disabled_copy() {
    let home = unique_dir("copilot-combined-registration");
    let config_dir = home.join(".copilot");
    let marketplace = home.join("marketplace");
    let plugin_dir = marketplace.join(PLUGIN_NAME);
    fs::create_dir_all(&config_dir).unwrap();
    fs::create_dir_all(&plugin_dir).unwrap();
    let manifest = plugin_dir.join("plugin.json");
    let copy = config_dir.join("config.json");
    let copied_opt_out = r#"{"installedPlugins":[{"name":"wt-agent-hooks","marketplace":"wt-local","enabled":false}]}"#;
    fs::write(&copy, copied_opt_out).unwrap();
    fs::write(&manifest, r#"{"name":"wt-agent-hooks","version":"0.1.5"}"#).unwrap();
    let report = StatusReport {
        schema_version: STATUS_SCHEMA_VERSION,
        clis: vec![CliStatus {
            installed_version: Some("0.1.5".into()),
            marketplace_path: Some(marketplace.to_string_lossy().into_owned()),
            ..installed_status("copilot")
        }],
        bundle_source: BundleSourceInfo {
            kind: "none",
            path: None,
        },
    };
    let scope = CliScope::One(CliKind::Copilot);
    let force = [(CliKind::Copilot, InstallAction::Install)];
    let mut observed = Vec::new();
    for (enabled, readable) in [
        (Some(true), true),
        (Some(false), true),
        (None, true),
        (Some(true), false),
    ] {
        write_copilot_settings(&config_dir, &marketplace, enabled);
        if !readable {
            fs::remove_file(&manifest).unwrap();
        }
        let plan = build_reconciliation_plan_for_home(scope, &report, Some(&home));
        let mut attempted = Vec::new();
        let failures = apply_install_plan_locked_with(&force, &home, |kind, action| {
            attempted.push((kind, action));
            None
        });
        assert!(failures.is_empty());
        observed.push((plan, attempted));
    }
    let retained = fs::read_to_string(&copy).unwrap();
    fs::remove_dir_all(home).unwrap();
    assert_eq!(
        observed,
        [
            (
                vec![(CliKind::Copilot, InstallAction::Upgrade)],
                force.to_vec(),
            ),
            (vec![], vec![]),
            (vec![], vec![]),
            (vec![], vec![]),
        ]
    );
    assert_eq!(retained, copied_opt_out);
}

#[test]
fn reconciliation_does_not_mistake_another_plugin_or_missing_entry_for_opt_out() {
    let home = unique_dir("unrelated-disable");
    let dir = home.join(".claude");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("settings.json"),
        r#"{"enabledPlugins":{"wt-agent-hooks@elsewhere":false}}"#,
    )
    .unwrap();
    let report = StatusReport {
        schema_version: STATUS_SCHEMA_VERSION,
        clis: vec![CliStatus {
            plugin_enabled: false,
            ..installed_status("claude")
        }],
        bundle_source: BundleSourceInfo {
            kind: "none",
            path: None,
        },
    };

    assert_eq!(
        build_reconciliation_plan_for_home(CliScope::All, &report, Some(&home)),
        vec![(CliKind::Claude, InstallAction::Install)]
    );
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn reconciliation_checks_opt_out_again_before_applying_a_repair() {
    let home = unique_dir("disabled-before-repair");
    let dir = home.join(".claude");
    fs::create_dir_all(&dir).unwrap();
    let settings = dir.join("settings.json");
    fs::write(
        &settings,
        r#"{"enabledPlugins":{"wt-agent-hooks@wt-local":false}}"#,
    )
    .unwrap();
    let plan = [
        (CliKind::Claude, InstallAction::Upgrade),
        (CliKind::Gemini, InstallAction::Install),
    ];
    let mut attempted = Vec::new();
    let failures = apply_install_plan_locked_with(&plan, &home, |kind, _| {
        attempted.push(kind);
        None
    });

    assert!(failures.is_empty());
    assert_eq!(attempted, vec![CliKind::Gemini]);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn restore_claude_confirms_user_scope_and_reads_back_the_new_state() {
    let dir = unique_dir("restore-claude-user");
    let settings = dir.join("settings.json");
    fs::write(
        &settings,
        r#"{"enabledPlugins":{"wt-agent-hooks@wt-local":false}}"#,
    )
    .unwrap();
    let mut listing = 0;
    let mut enables = 0;
    let outcome = restore_claude_user_hook(&dir, |args| {
        if args == ["plugin", "list", "--json"] {
            listing += 1;
            return Some(if listing == 1 {
                r#"[{"id":"wt-agent-hooks@wt-local","scope":"local","enabled":false},{"id":"wt-agent-hooks@wt-local","scope":"user","enabled":false}]"#.into()
            } else {
                r#"[{"id":"wt-agent-hooks@wt-local","scope":"local","enabled":false},{"id":"wt-agent-hooks@wt-local","scope":"user","enabled":true}]"#.into()
            });
        }
        assert_eq!(
            args,
            [
                "plugin",
                "enable",
                "wt-agent-hooks@wt-local",
                "--scope",
                "user"
            ]
        );
        enables += 1;
        fs::write(
            &settings,
            r#"{"enabledPlugins":{"wt-agent-hooks@wt-local":true}}"#,
        )
        .unwrap();
        Some(String::new())
    });

    assert_eq!(outcome, HookRestoreOutcome::ReEnabled);
    assert_eq!(enables, 1);
    assert_eq!(listing, 2);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restore_claude_does_not_enable_a_project_only_install() {
    let dir = unique_dir("restore-claude-project");
    fs::write(
        dir.join("settings.json"),
        r#"{"enabledPlugins":{"wt-agent-hooks@wt-local":false}}"#,
    )
    .unwrap();
    let outcome = restore_claude_user_hook(&dir, |args| {
        assert_eq!(args, ["plugin", "list", "--json"]);
        Some(r#"[{"id":"wt-agent-hooks@wt-local","scope":"project","enabled":false}]"#.into())
    });
    assert_eq!(outcome, HookRestoreOutcome::Blocked);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restore_claude_does_not_report_success_when_the_disable_is_still_present() {
    let dir = unique_dir("restore-claude-noop");
    fs::write(
        dir.join("settings.json"),
        r#"{"enabledPlugins":{"wt-agent-hooks@wt-local":false}}"#,
    )
    .unwrap();
    let mut enables = 0;
    let outcome = restore_claude_user_hook(&dir, |args| {
        if args == ["plugin", "list", "--json"] {
            return Some(
                r#"[{"id":"wt-agent-hooks@wt-local","scope":"user","enabled":false}]"#.into(),
            );
        }
        enables += 1;
        Some(String::new())
    });
    assert_eq!(outcome, HookRestoreOutcome::Unverified);
    assert_eq!(enables, 1);
    fs::remove_dir_all(dir).unwrap();
}

const COPILOT_LIVE_HOOK_DISABLED: &str =
    r#"[{"name":"wt-agent-hooks","marketplace":"wt-local","source":"live","enabled":false}]"#;
const COPILOT_LIVE_HOOK_ENABLED: &str =
    r#"[{"name":"wt-agent-hooks","marketplace":"wt-local","source":"live","enabled":true}]"#;

#[test]
fn restore_copilot_enables_only_the_exact_live_user_hook() {
    let dir = unique_dir("restore-copilot-user");
    let settings = dir.join("settings.json");
    fs::write(
        &settings,
        r#"{"enabledPlugins":{"wt-agent-hooks@wt-local":false}}"#,
    )
    .unwrap();
    let mut listings = 0;
    let outcome = restore_copilot_user_hook(&dir, |args| {
        if args == ["plugin", "list", "--json"] {
            listings += 1;
            return Some(
                if listings == 1 {
                    COPILOT_LIVE_HOOK_DISABLED
                } else {
                    COPILOT_LIVE_HOOK_ENABLED
                }
                .into(),
            );
        }
        assert_eq!(args, ["plugin", "enable", "wt-agent-hooks@wt-local"]);
        fs::write(
            &settings,
            r#"{"enabledPlugins":{"wt-agent-hooks@wt-local":true}}"#,
        )
        .unwrap();
        Some(String::new())
    });

    assert_eq!(outcome, HookRestoreOutcome::ReEnabled);
    assert_eq!(listings, 2);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restore_copilot_does_not_mutate_without_matching_user_and_cli_evidence() {
    let dir = unique_dir("restore-copilot-blocked");
    let settings = dir.join("settings.json");
    fs::write(
        &settings,
        r#"{"enabledPlugins":{"wt-agent-hooks@another":false}}"#,
    )
    .unwrap();
    assert_eq!(
        restore_copilot_user_hook(&dir, |_| panic!("no explicit user opt-out")),
        HookRestoreOutcome::Unchanged
    );
    fs::write(
        &settings,
        r#"{"enabledPlugins":{"wt-agent-hooks@wt-local":false}}"#,
    )
    .unwrap();
    for (listing, expected) in [
        (
            r#"[{"name":"wt-agent-hooks","marketplace":"wt-local","source":"external","enabled":false}]"#,
            HookRestoreOutcome::Blocked,
        ),
        (
            r#"[{"name":"wt-agent-hooks","marketplace":"other","source":"live","enabled":false}]"#,
            HookRestoreOutcome::Blocked,
        ),
        (
            r#"[{"name":"wt-agent-hooks","marketplace":"wt-local","source":"live","enabled":false},{"name":"wt-agent-hooks","marketplace":"wt-local","source":"live","enabled":false}]"#,
            HookRestoreOutcome::Unverified,
        ),
        ("not JSON", HookRestoreOutcome::Unverified),
    ] {
        assert_eq!(
            restore_copilot_user_hook(&dir, |args| {
                assert_eq!(args, ["plugin", "list", "--json"]);
                Some(listing.into())
            }),
            expected
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restore_copilot_requires_both_config_and_cli_readback() {
    let dir = unique_dir("restore-copilot-readback");
    let settings = dir.join("settings.json");
    for config_changed in [false, true] {
        fs::write(
            &settings,
            r#"{"enabledPlugins":{"wt-agent-hooks@wt-local":false}}"#,
        )
        .unwrap();
        let mut enabled = false;
        assert_eq!(
            restore_copilot_user_hook(&dir, |args| {
                if args == ["plugin", "list", "--json"] {
                    return Some(
                        if enabled && !config_changed {
                            COPILOT_LIVE_HOOK_ENABLED
                        } else {
                            COPILOT_LIVE_HOOK_DISABLED
                        }
                        .into(),
                    );
                }
                assert_eq!(args, ["plugin", "enable", "wt-agent-hooks@wt-local"]);
                enabled = true;
                if config_changed {
                    fs::write(
                        &settings,
                        r#"{"enabledPlugins":{"wt-agent-hooks@wt-local":true}}"#,
                    )
                    .unwrap();
                }
                Some(String::new())
            }),
            HookRestoreOutcome::Unverified
        );
        assert!(enabled);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn gemini_restore_preserves_workspace_rules_and_requires_native_readback() {
    let home = unique_dir("gemini-restore");
    let extensions = gemini_extension_dir(&home).parent().unwrap().to_path_buf();
    let plugin = extensions.join(GEMINI_EXTENSION_DIR_NAME);
    fs::create_dir_all(&plugin).unwrap();
    let prefs = extensions.join("extension-enablement.json");
    let home_rule = format!("/{}/{}", home.to_str().unwrap().replace('\\', "/"), "*");
    let workspace_rule = format!("!{}project/*", home_rule.trim_end_matches('*'));
    let write = |rules: &[String]| {
        fs::write(
            &prefs,
            serde_json::json!({"wt-agent-hooks":{"overrides":rules}}).to_string(),
        )
        .unwrap();
    };
    for rules in [
        vec![workspace_rule.clone()],
        vec![format!("!{home_rule}"), workspace_rule],
    ] {
        write(&rules);
        assert!(gemini_restore::protects(&home));
        assert_eq!(
            gemini_restore::restore_with(&home, |_| panic!("workspace rules must be preserved")),
            HookRestoreOutcome::Blocked
        );
    }

    for effective_readback in [false, true] {
        write(&[format!("!{home_rule}")]);
        let mut enabled = false;
        let outcome = gemini_restore::restore_with(&home, |args| {
            if args == ["extensions", "list", "-o", "json"] {
                return Some(serde_json::json!([{
                    "name":"wt-agent-hooks", "path":plugin, "isActive":enabled && effective_readback,
                    "installMetadata":{"type":"local"}, "hooks":{"SessionStart":[]}
                }]).to_string());
            }
            assert_eq!(
                args,
                ["extensions", "enable", "wt-agent-hooks", "--scope", "user"]
            );
            enabled = true;
            write(std::slice::from_ref(&home_rule));
            Some(String::new())
        });
        assert_eq!(
            outcome,
            if effective_readback {
                HookRestoreOutcome::ReEnabled
            } else {
                HookRestoreOutcome::Unverified
            }
        );
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn codex_restore_requires_matching_user_opt_out_and_both_readbacks() {
    let home = unique_dir("codex-restore");
    let config = home.join("config.toml");
    let write = |enabled| {
        fs::write(
            &config,
            format!(
                r#"[plugins."wt-agent-hooks@wt-local"]
enabled = {enabled}
"#
            ),
        )
        .unwrap();
    };
    for effective_readback in [false, true] {
        write(false);
        assert_eq!(codex_restore::user_enabled(&config), Ok(Some(false)));
        let reads = std::cell::Cell::new(0);
        let outcome = codex_restore::restore_with(
            &config,
            || {
                reads.set(reads.get() + 1);
                Some(
                    serde_json::json!({"installed":[{
                        "pluginId":"wt-agent-hooks@wt-local","installed":true,
                        "enabled":reads.get() == 2 && effective_readback,
                        "source":{"source":"local"}, "installPolicy":"AVAILABLE"
                    }]})
                    .to_string(),
                )
            },
            || {
                write(true);
                HookRestoreOutcome::ReEnabled
            },
        );
        assert_eq!(
            outcome,
            if effective_readback {
                HookRestoreOutcome::ReEnabled
            } else {
                HookRestoreOutcome::Unverified
            }
        );
    }
    write(true);
    assert_eq!(
        codex_restore::restore_with(&config, || panic!("no user opt-out"), || panic!("no write")),
        HookRestoreOutcome::Unchanged
    );
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn codex_restore_rejects_non_user_overrides_and_uses_the_user_file_version() {
    let config = Path::new(r"C:\codex-test\config.toml");
    let mut response = serde_json::json!({"layers":[
        {"name":{"type":"user","file":config,"profile":null},"version":"sha256:user","config":{
            "plugins":{"wt-agent-hooks@wt-local":{"enabled":false}}
        }},
        {"name":{"type":"system"},"version":"sha256:system","config":{}}
    ]});
    assert_eq!(
        codex_restore::user_version(&response, config),
        Some("sha256:user")
    );
    response["layers"][1]["config"] = serde_json::json!({
        "plugins":{"wt-agent-hooks@wt-local":{"enabled":false}}
    });
    assert_eq!(codex_restore::user_version(&response, config), None);
    assert_eq!(
        codex_restore::user_version(&response, Path::new(r"C:\other\config.toml")),
        None
    );
}

#[test]
fn opencode_protects_user_selectors_in_jsonc() {
    let text = concat!(
        "{\r\n",
        "  // Preserve the entry and its neighbors verbatim.\r\n",
        "  \"plugins\": [\"some-other-plugin\", \"-wt-agent-hooks\",],\r\n",
        "  \"description\": \"-wt-agent-hooks\",\r\n",
        "}\r\n",
    );
    assert!(opencode_restore::protects_text(text));
    for protected in [
        r#"{"plugins":["-*"]}"#,
        r#"{"plugins":["*","-wt-agent-hooks"]}"#,
        r#"{"plugins":["-wt-agent-hooks","wt-agent-hooks"]}"#,
        r#"{"plugins":["-wt-agent-hooks"],"plugins":[]}"#,
        r#"{"plugins":["-wt-agent-hooks""#,
    ] {
        assert!(opencode_restore::protects_text(protected));
    }
    assert!(!opencode_restore::protects_text(
        r#"{"plugins":["-another-plugin"],"description":"-wt-agent-hooks"}"#
    ));
}

#[test]
fn restore_copilot_reports_a_copied_opt_out_without_running_the_cli() {
    let dir = unique_dir("restore-copilot-copied");
    let config = dir.join("config.json");
    for (marketplace, outcome) in [
        ("wt-local", HookRestoreOutcome::Blocked),
        ("unrelated", HookRestoreOutcome::Unchanged),
    ] {
        let text = serde_json::json!({"installedPlugins":[
            {"name":"wt-agent-hooks","marketplace":marketplace,"enabled":false}
        ]})
        .to_string();
        fs::write(&config, &text).unwrap();
        assert_eq!(
            restore_copilot_user_hook(&dir, |_| panic!("no native write")),
            outcome
        );
        assert_eq!(fs::read_to_string(&config).unwrap(), text);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restore_checks_committed_sessions_again_before_dispatch() {
    let dir = unique_dir("restore-session-commit");
    let settings = dir.join("settings.json");
    fs::write(
        &settings,
        "{ // comment\n \"agentSessionManagementEnabled\": true,\n}",
    )
    .unwrap();
    assert!(restore_process::sessions_enabled(&settings));
    fs::write(&settings, r#"{"agentSessionManagementEnabled":false}"#).unwrap();
    assert!(!restore_process::sessions_enabled(&settings));
    fs::write(&settings, "{}").unwrap();
    assert!(!restore_process::sessions_enabled(&settings));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restore_capture_cancels_a_shim_and_its_inherited_pipe() {
    use std::{
        process::Command,
        time::{Duration, Instant},
    };
    let mut cmd = Command::new(std::env::var_os("ComSpec").unwrap());
    cmd.args(["/d", "/c", "ping -n 60 127.0.0.1"]);
    let started = Instant::now();
    let active = || started.elapsed() < Duration::from_millis(300);
    let authorize = || active().then_some(Box::new(()) as Box<dyn std::any::Any>);
    assert!(restore_process::capture(cmd, &active, &authorize).is_none());
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn restore_capture_keeps_authorization_until_the_command_completes() {
    use std::{cell::Cell, process::Command};

    struct Authorization<'a>(&'a Cell<bool>);
    impl Drop for Authorization<'_> {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }

    let active = Cell::new(true);
    let mut cmd = Command::new(std::env::var_os("ComSpec").unwrap());
    cmd.args(["/d", "/c", "echo enabled"]);
    let result = restore_process::capture(cmd, &|| active.get(), &|| Some(Authorization(&active)));
    assert!(result.is_some_and(|result| result.success && result.stdout.trim() == "enabled"));
    assert!(!active.get());
}

// ---- run_plugin_cli idempotency (#17) -------------------------------

#[test]
fn idempotency_substring_matches_in_stderr() {
    assert!(matches_idempotency_substring(
        "",
        "Marketplace \"wt-local\" already registered",
        &["already registered"],
    ));
}

#[test]
fn idempotency_substring_matches_in_stdout() {
    assert!(matches_idempotency_substring(
        "Extension \"wt-agent-hooks\" is already installed.",
        "",
        &["already installed"],
    ));
}

#[test]
fn idempotency_substring_is_case_insensitive() {
    assert!(matches_idempotency_substring(
        "ALREADY INSTALLED",
        "",
        &["already installed"],
    ));
}

#[test]
fn idempotency_substring_returns_false_with_empty_needles() {
    assert!(!matches_idempotency_substring(
        "already registered",
        "",
        &[],
    ));
}

#[test]
fn idempotency_substring_returns_false_when_no_match() {
    assert!(!matches_idempotency_substring(
        "some unrelated error",
        "more unrelated noise",
        &["already registered", "already installed"],
    ));
}

#[test]
fn idempotency_substring_matches_any_needle() {
    assert!(matches_idempotency_substring(
        "Extension \"wt-agent-hooks\" is already installed.",
        "",
        &["already registered", "already installed"],
    ));
}

/// Models the Gemini CLI 0.41.2 libuv shutdown crash:
/// `extensions install` writes the extension and prints the
/// success line, then Node.js aborts with exit code `0xC0000409`
/// during async-handle teardown. The captured success substring
/// must convert that into a logical success so the install-side
/// trace log doesn't claim "gemini extensions install failed"
/// for an install that actually wrote the files to disk.
#[test]
fn idempotency_substring_matches_gemini_install_success_after_libuv_crash() {
    let stderr = "You have consented to the following:\n\
        ...legal blurb...\n\
        Extension \"wt-agent-hooks\" installed successfully and enabled.\n\
        Assertion failed: !(handle->flags & UV_HANDLE_CLOSING), \
        file src\\win\\async.c, line 76";
    assert!(matches_idempotency_substring(
        "",
        stderr,
        &["already installed", "installed successfully and enabled"],
    ));
}

/// Mirror of the install-side test for the uninstall path. The
/// `spawn_step` success-substring branch is what makes the
/// `wta hooks uninstall` report show `plugin=ok` for Gemini even
/// when the same libuv crash fires on `extensions uninstall`.
#[test]
fn idempotency_substring_matches_gemini_uninstall_success_after_libuv_crash() {
    let stderr = "Extension \"wt-agent-hooks\" successfully uninstalled.\n\
        Assertion failed: !(handle->flags & UV_HANDLE_CLOSING), \
        file src\\win\\async.c, line 76";
    assert!(matches_idempotency_substring(
        "",
        stderr,
        &["successfully uninstalled"],
    ));
}

/// Idempotent re-uninstall: if the extension is already gone,
/// Gemini exits 1 with `Failed to uninstall "...": Extension not
/// found.` That's the desired state, so we treat it as `ok`.
#[test]
fn idempotency_substring_matches_gemini_extension_not_found() {
    let stderr = "Failed to uninstall \"wt-agent-hooks\": Extension not found.";
    assert!(matches_idempotency_substring(
        "",
        stderr,
        &["successfully uninstalled", "extension not found"],
    ));
}

// ---- spawn_step success-substring tolerance (libuv crash) -----------

/// `spawn_step` should ordinarily report `fail (...)` when the
/// spawned CLI exits non-zero, even if its stdout/stderr happens
/// to contain a generic word like "successfully". This guards
/// against accidentally widening the success-substring contract.
#[test]
fn spawn_step_fail_message_format_when_no_success_substrings() {
    let mut messages = Vec::new();
    // `cmd /c exit 7` is exit-7 and prints nothing. Use an exe
    // we know is on PATH on every Windows box so the test isn't
    // flaky on dev machines that don't have gemini installed.
    let ok = spawn_step(&mut messages, "cmd", &["/c", "exit", "7"], &[]);
    assert!(!ok);
    assert_eq!(messages.len(), 1);
    let m = &messages[0];
    assert!(m.starts_with("fail (7):"), "unexpected: {m}");
    assert!(m.contains("cmd /c exit 7"));
}

/// When the spawned CLI exits non-zero but its captured output
/// contains a registered success substring, `spawn_step` records
/// `ok (...)` and returns `true`. This covers the Gemini libuv
/// crash path.
#[test]
fn spawn_step_treats_success_substring_as_ok_despite_nonzero_exit() {
    let mut messages = Vec::new();
    // PowerShell prints the success line to stdout, then exits 1.
    // `-NoProfile` keeps it fast and predictable in CI.
    let ok = spawn_step(
        &mut messages,
        "powershell",
        &[
            "-NoProfile",
            "-Command",
            "Write-Host 'Extension \"wt-agent-hooks\" successfully uninstalled.'; exit 1",
        ],
        &["successfully uninstalled"],
    );
    assert!(ok, "spawn_step should treat success substring as ok");
    assert_eq!(messages.len(), 1);
    let m = &messages[0];
    assert!(
        m.starts_with("ok (powershell printed success despite exit 1):"),
        "unexpected: {m}"
    );
}

// ---- marketplace path validity (#25) --------------------------------

/// `directory`-shaped source with an existing path → reports the path
/// and `valid: true`.
#[test]
fn classify_marketplace_source_directory_existing_path() {
    let dir = unique_dir("classify-dir-ok");
    let v = serde_json::json!({
        "source": "directory",
        "path": dir.display().to_string(),
    });
    let info = classify_marketplace_source(Some(&v));
    assert_eq!(
        info.path.as_deref(),
        Some(dir.display().to_string().as_str())
    );
    assert!(info.valid);
}

/// `directory`-shaped source with a now-missing path → reports the
/// path (so consumers can show what went stale) but `valid: false`.
/// This is the exact #25 symptom.
#[test]
fn classify_marketplace_source_directory_missing_path() {
    let dir = unique_dir("classify-dir-stale");
    let stale = dir.join("does-not-exist");
    let v = serde_json::json!({
        "source": "directory",
        "path": stale.display().to_string(),
    });
    let info = classify_marketplace_source(Some(&v));
    assert_eq!(
        info.path.as_deref(),
        Some(stale.display().to_string().as_str())
    );
    assert!(!info.valid, "missing dir must report invalid");
}

/// `directory`-shaped source with no `path` key → can't validate;
/// report `valid: false` with `path: None`.
#[test]
fn classify_marketplace_source_directory_without_path_field() {
    let v = serde_json::json!({ "source": "directory" });
    let info = classify_marketplace_source(Some(&v));
    assert!(info.path.is_none());
    assert!(!info.valid);
}

/// `github`-shaped source → no local path applies; valid by definition.
#[test]
fn classify_marketplace_source_github_is_always_valid() {
    let v = serde_json::json!({
        "source": "github",
        "repo": "owner/repo",
    });
    let info = classify_marketplace_source(Some(&v));
    assert!(info.path.is_none());
    assert!(info.valid);
}

/// Unknown / forward-compatible `source` kind → don't false-positive
/// a "broken" status; report valid.
#[test]
fn classify_marketplace_source_unknown_kind_is_valid() {
    let v = serde_json::json!({ "source": "ipfs", "cid": "..." });
    let info = classify_marketplace_source(Some(&v));
    assert!(info.path.is_none());
    assert!(info.valid);
}

/// `None` source value → no entry; report defaults.
#[test]
fn classify_marketplace_source_none_returns_defaults() {
    let info = classify_marketplace_source(None);
    assert!(info.path.is_none());
    assert!(!info.valid);
}

/// `copilot_marketplace_info` reads `~/.copilot/settings.json`,
/// strips the JSONC banner, and surfaces the registered directory
/// path + validity. Mirrors the real on-disk shape from a working
/// install (see `~/.copilot/settings.json` schema).
#[test]
fn copilot_marketplace_info_directory_path_is_validated() {
    let home = unique_dir("copilot-mkt-ok");
    let copilot_dir = home.join(".copilot");
    fs::create_dir_all(&copilot_dir).unwrap();
    let bundle = unique_dir("copilot-mkt-bundle");
    let settings = serde_json::json!({
        "extraKnownMarketplaces": {
            MARKETPLACE_NAME: {
                "source": {
                    "source": "directory",
                    "path": bundle.display().to_string(),
                }
            }
        }
    });
    let body = format!(
        "// User settings belong in settings.json.\n{}\n",
        serde_json::to_string_pretty(&settings).unwrap()
    );
    fs::write(copilot_dir.join("settings.json"), body).unwrap();

    let info = copilot_marketplace_info(&home);
    assert_eq!(
        info.path.as_deref(),
        Some(bundle.display().to_string().as_str())
    );
    assert!(info.valid);
}

/// #25 reproduction: settings.json points at a now-pruned worktree —
/// `marketplace_path` still surfaces the stale path so consumers can
/// display it, `valid` is `false`.
#[test]
fn copilot_marketplace_info_reports_stale_directory() {
    let home = unique_dir("copilot-mkt-stale");
    let copilot_dir = home.join(".copilot");
    fs::create_dir_all(&copilot_dir).unwrap();
    let stale = home.join("pruned-worktree-dir");
    let settings = serde_json::json!({
        "extraKnownMarketplaces": {
            MARKETPLACE_NAME: {
                "source": {
                    "source": "directory",
                    "path": stale.display().to_string(),
                }
            }
        }
    });
    fs::write(
        copilot_dir.join("settings.json"),
        serde_json::to_string_pretty(&settings).unwrap(),
    )
    .unwrap();

    let info = copilot_marketplace_info(&home);
    assert_eq!(
        info.path.as_deref(),
        Some(stale.display().to_string().as_str())
    );
    assert!(!info.valid);
}

/// No settings.json on disk → defaults (no entry).
#[test]
fn copilot_marketplace_info_missing_file_defaults() {
    let home = unique_dir("copilot-mkt-missing");
    let info = copilot_marketplace_info(&home);
    assert!(info.path.is_none());
    assert!(!info.valid);
}

/// settings.json present but no `wt-local` entry → defaults.
#[test]
fn copilot_marketplace_info_no_wt_local_entry() {
    let home = unique_dir("copilot-mkt-no-entry");
    let copilot_dir = home.join(".copilot");
    fs::create_dir_all(&copilot_dir).unwrap();
    let settings = serde_json::json!({
        "extraKnownMarketplaces": {
            "superpowers-marketplace": {
                "source": { "source": "github", "repo": "obra/superpowers-marketplace" }
            }
        }
    });
    fs::write(
        copilot_dir.join("settings.json"),
        serde_json::to_string_pretty(&settings).unwrap(),
    )
    .unwrap();

    let info = copilot_marketplace_info(&home);
    assert!(info.path.is_none());
    assert!(!info.valid);
}

/// `claude_marketplace_info` reads `known_marketplaces.json` (which is
/// strict JSON, no JSONC banner) and surfaces the registered directory
/// path + validity.
#[test]
fn claude_marketplace_info_directory_path_is_validated() {
    let home = unique_dir("claude-mkt-ok");
    let plugins_dir = home.join(".claude").join("plugins");
    fs::create_dir_all(&plugins_dir).unwrap();
    let bundle = unique_dir("claude-mkt-bundle");
    let known = serde_json::json!({
        MARKETPLACE_NAME: {
            "source": {
                "source": "directory",
                "path": bundle.display().to_string(),
            },
            "installLocation": bundle.display().to_string(),
        }
    });
    fs::write(
        plugins_dir.join("known_marketplaces.json"),
        serde_json::to_string_pretty(&known).unwrap(),
    )
    .unwrap();

    let info = claude_marketplace_info(&home);
    assert_eq!(
        info.path.as_deref(),
        Some(bundle.display().to_string().as_str())
    );
    assert!(info.valid);
}

/// Claude github-shaped marketplace (e.g. `claude-plugins-official`) →
/// no path, always valid.
#[test]
fn claude_marketplace_info_github_source_is_valid_no_path() {
    let home = unique_dir("claude-mkt-github");
    let plugins_dir = home.join(".claude").join("plugins");
    fs::create_dir_all(&plugins_dir).unwrap();
    let known = serde_json::json!({
        MARKETPLACE_NAME: {
            "source": { "source": "github", "repo": "owner/repo" }
        }
    });
    fs::write(
        plugins_dir.join("known_marketplaces.json"),
        serde_json::to_string_pretty(&known).unwrap(),
    )
    .unwrap();

    let info = claude_marketplace_info(&home);
    assert!(info.path.is_none());
    assert!(info.valid);
}

#[test]
fn claude_marketplace_info_missing_file_defaults() {
    let home = unique_dir("claude-mkt-missing");
    let info = claude_marketplace_info(&home);
    assert!(info.path.is_none());
    assert!(!info.valid);
}

/// `gemini_marketplace_info` reports the install dir as the
/// "marketplace path" since Gemini has no marketplace registry.
#[test]
fn gemini_marketplace_info_uses_install_dir_when_present() {
    let home = unique_dir("gemini-mkt-ok");
    let ext_dir = gemini_extension_dir(&home);
    fs::create_dir_all(&ext_dir).unwrap();

    let info = gemini_marketplace_info(&home);
    assert_eq!(
        info.path.as_deref(),
        Some(ext_dir.display().to_string().as_str())
    );
    assert!(info.valid);
}

#[test]
fn gemini_marketplace_info_missing_dir_defaults() {
    let home = unique_dir("gemini-mkt-missing");
    let info = gemini_marketplace_info(&home);
    assert!(info.path.is_none());
    assert!(!info.valid);
}

/// `populate_marketplace_path` is a no-op when `home` is `None`
/// (e.g. `USERPROFILE` unset on a service account).
#[test]
fn populate_marketplace_path_noop_without_home() {
    let mut s = CliStatus {
        name: "copilot",
        binary_on_path: false,
        binary_path: None,
        marketplace_registered: false,
        marketplace_path: None,
        marketplace_path_valid: false,
        plugin_installed: false,
        plugin_enabled: false,
        installed_version: None,
        bundle_version: None,
        detection_fallback: None,
    };
    populate_marketplace_path(&mut s, CliKind::Copilot, None);
    assert!(s.marketplace_path.is_none());
    assert!(!s.marketplace_path_valid);
}

/// End-to-end: a freshly-built `CliStatus` carries the new fields with
/// safe defaults so consumers parsing schema v3 always see them.
#[test]
fn cli_status_serializes_new_fields() {
    let s = CliStatus {
        name: "copilot",
        binary_on_path: true,
        binary_path: Some("C:/x/copilot.exe".into()),
        marketplace_registered: true,
        marketplace_path: Some("C:/repo/wt-agent-hooks/copilot".into()),
        marketplace_path_valid: true,
        plugin_installed: true,
        plugin_enabled: true,
        installed_version: None,
        bundle_version: None,
        detection_fallback: None,
    };
    let v = serde_json::to_value(&s).unwrap();
    assert_eq!(
        v.get("marketplace_path").and_then(|x| x.as_str()),
        Some("C:/repo/wt-agent-hooks/copilot")
    );
    assert_eq!(
        v.get("marketplace_path_valid").and_then(|x| x.as_bool()),
        Some(true)
    );

    // marketplace_path: None must serialize to absent, not null,
    // so v2 consumers parsing v3 output don't see a surprise null.
    let s_no_path = CliStatus {
        marketplace_path: None,
        ..s
    };
    let v2 = serde_json::to_value(&s_no_path).unwrap();
    assert!(v2.get("marketplace_path").is_none());
    // marketplace_path_valid is always present (it's a bool, not Option).
    assert!(v2.get("marketplace_path_valid").is_some());
}

#[test]
fn cli_kind_codex_roundtrips() {
    assert_eq!(CliKind::from_name("codex"), Some(CliKind::Codex));
    assert_eq!(CliKind::from_name("CODEX"), Some(CliKind::Codex));
    assert_eq!(CliKind::Codex.name(), "codex");
    assert_eq!(CliKind::Codex.dir_name(), "codex");
    assert!(CliKind::ALL.contains(&CliKind::Codex));
}

#[test]
fn cli_kind_opencode_roundtrips() {
    assert_eq!(CliKind::from_name("opencode"), Some(CliKind::OpenCode));
    assert_eq!(CliKind::from_name("OPENCODE"), Some(CliKind::OpenCode));
    assert_eq!(CliKind::OpenCode.name(), "opencode");
    assert_eq!(CliKind::OpenCode.dir_name(), "opencode");
    assert!(CliKind::ALL.contains(&CliKind::OpenCode));
}

#[test]
fn bundle_resolves_codex_dir_in_dev_tree() {
    // Dev-tree lookup walks up from CARGO_MANIFEST_DIR to find
    // tools/wta/wt-agent-hooks/<dir_name>/. Task 2 puts a real
    // directory at that path, so this should resolve.
    let resolved =
        bundle::resolve_cli_dir(CliKind::Codex).expect("codex bundle should resolve in dev tree");
    assert!(
        resolved
            .join(".agents")
            .join("plugins")
            .join("marketplace.json")
            .is_file(),
        "resolved codex bundle should contain marketplace.json (got {})",
        resolved.display(),
    );
}

// ---- reconciliation upgrade: Version parser & ordering ------------

#[test]
fn version_parse_accepts_plain_semver() {
    let v: Version = "0.1.1".parse().unwrap();
    assert_eq!(
        v,
        Version {
            major: 0,
            minor: 1,
            patch: 1
        }
    );
    let v: Version = "1.10.2".parse().unwrap();
    assert_eq!(
        v,
        Version {
            major: 1,
            minor: 10,
            patch: 2
        }
    );
}

#[test]
fn version_parse_rejects_non_semver() {
    assert!("0.1".parse::<Version>().is_err()); // too few segments
    assert!("0.1.0.4".parse::<Version>().is_err()); // too many segments
    assert!("0.1.0-rc1".parse::<Version>().is_err()); // prerelease
    assert!("0.1.0+meta".parse::<Version>().is_err()); // build metadata
    assert!("v0.1.0".parse::<Version>().is_err()); // leading char
    assert!("".parse::<Version>().is_err());
    assert!("abc".parse::<Version>().is_err());
}

#[test]
fn version_ordering_handles_double_digit_components() {
    let a: Version = "0.1.10".parse().unwrap();
    let b: Version = "0.1.2".parse().unwrap();
    assert!(a > b);
    let c: Version = "1.0.0".parse().unwrap();
    let d: Version = "0.99.99".parse().unwrap();
    assert!(c > d);
    let e: Version = "0.1.1".parse().unwrap();
    let f: Version = "0.1.1".parse().unwrap();
    assert!(e == f);
    assert!(!(e < f));
}

#[test]
fn version_display_round_trips() {
    let s = "1.2.3";
    let v: Version = s.parse().unwrap();
    assert_eq!(v.to_string(), s);
}

// ---- reconciliation upgrade: read_version_field -------------------

#[test]
fn read_version_field_parses_plugin_json() {
    let dir = unique_dir("read-version-ok");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("manifest.json");
    fs::write(
        &path,
        r#"{"name":"wt-agent-hooks","version":"0.1.1","other":"ignored"}"#,
    )
    .unwrap();
    assert_eq!(read_version_field(&path), Some("0.1.1".parse().unwrap()));
}

#[test]
fn codex_status_falls_back_when_binary_missing() {
    let tmp_root = unique_dir("codex_status_fallback");
    std::fs::create_dir_all(&tmp_root).unwrap();
    let s = codex_status(false, None, Some(&tmp_root));
    assert_eq!(s.name, "codex");
    assert!(!s.binary_on_path);
    assert_eq!(s.detection_fallback, Some("fs"));
    let _ = std::fs::remove_dir_all(&tmp_root);
}

#[test]
fn codex_fs_fallback_detects_install_dirs() {
    let tmp_root = unique_dir("codex_fs_fallback");
    let codex_dir = tmp_root.join(".codex");
    let cache_root = codex_dir
        .join("plugins")
        .join("cache")
        .join(MARKETPLACE_NAME);
    let plugin_dir = cache_root.join(PLUGIN_NAME).join("0.1.0");
    std::fs::create_dir_all(&plugin_dir).unwrap();

    let mut s = CliStatus {
        name: CliKind::Codex.name(),
        binary_on_path: false,
        binary_path: None,
        marketplace_registered: false,
        marketplace_path: None,
        marketplace_path_valid: false,
        plugin_installed: false,
        plugin_enabled: false,
        installed_version: None,
        bundle_version: None,
        detection_fallback: None,
    };
    codex_fs_fallback(&mut s, Some(&tmp_root));
    assert!(s.marketplace_registered);
    assert!(s.plugin_installed);
    assert!(s.plugin_enabled);
    assert_eq!(s.detection_fallback, Some("fs"));
    let _ = std::fs::remove_dir_all(&tmp_root);
}

#[test]
fn parse_codex_marketplace_list_finds_wt_local() {
    let sample = "MARKETPLACE      ROOT\n\
                  openai-curated   https://github.com/openai/codex-marketplace\n\
                  wt-local         C:\\some\\path\\to\\codex\n";
    let (registered, path) = parse_codex_marketplace_list(sample);
    assert!(registered);
    assert_eq!(path.as_deref(), Some("C:\\some\\path\\to\\codex"));
}

#[test]
fn parse_codex_marketplace_list_absent() {
    let sample = "MARKETPLACE      ROOT\n\
                  openai-curated   https://github.com/openai/codex-marketplace\n";
    let (registered, path) = parse_codex_marketplace_list(sample);
    assert!(!registered);
    assert!(path.is_none());
}

#[test]
fn parse_codex_plugin_list_finds_wt_agent_hooks() {
    let sample = "Marketplace `openai-curated`\n\
                  C:\\Users\\x\\.codex\\.tmp\\plugins\\.agents\\plugins\\marketplace.json\n\
                  \n\
                  PLUGIN                   STATUS              VERSION  PATH\n\
                  linear@openai-curated    not installed       -        -\n\
                  \n\
                  Marketplace `wt-local`\n\
                  C:\\path\\to\\bundle\\.agents\\plugins\\marketplace.json\n\
                  \n\
                  PLUGIN                   STATUS              VERSION  PATH\n\
                  wt-agent-hooks@wt-local  installed, enabled  0.1.0    C:\\path\n";
    assert!(parse_codex_plugin_list(sample));
}

#[test]
fn parse_codex_plugin_list_not_installed() {
    let sample = "Marketplace `wt-local`\n\
                  C:\\path\\.agents\\plugins\\marketplace.json\n\
                  \n\
                  PLUGIN                   STATUS         VERSION  PATH\n\
                  wt-agent-hooks@wt-local  not installed  -        -\n";
    assert!(!parse_codex_plugin_list(sample));
}

#[test]
fn parse_codex_plugin_list_absent_row() {
    let sample = "Marketplace `openai-curated`\n\
                  C:\\path\\marketplace.json\n\
                  \n\
                  PLUGIN                   STATUS         VERSION  PATH\n\
                  linear@openai-curated    not installed  -        -\n";
    assert!(!parse_codex_plugin_list(sample));
}

#[test]
fn parse_codex_plugin_list_treats_disabled_as_installed() {
    let sample = "Marketplace `wt-local`\n\
                  \n\
                  PLUGIN                   STATUS      VERSION  PATH\n\
                  wt-agent-hooks@wt-local  installed   0.1.0    C:\\path\n";
    // Plugin is present even if not currently enabled; we still treat
    // it as installed so that we know there's something to clean up.
    assert!(parse_codex_plugin_list(sample));
}

#[test]
fn parse_codex_plugin_list_entry_extracts_version_and_enabled() {
    let sample = "Marketplace `wt-local`\n\
                  C:\\path\\to\\bundle\\.agents\\plugins\\marketplace.json\n\
                  \n\
                  PLUGIN                   STATUS              VERSION  PATH\n\
                  wt-agent-hooks@wt-local  installed, enabled  0.1.0    C:\\path\n";
    let info = parse_codex_plugin_list_entry(sample).expect("expected entry");
    assert_eq!(info.version, Some("0.1.0".parse().unwrap()));
    assert!(info.enabled);
    assert!(info.gemini_source.is_none());
    assert!(info.gemini_type.is_none());
}

#[test]
fn parse_codex_plugin_list_entry_handles_bare_installed_status() {
    // Some Codex builds may omit the ", enabled" suffix; tolerate
    // bare "installed" and default to enabled=true.
    let sample = "PLUGIN                   STATUS     VERSION  PATH\n\
                  wt-agent-hooks@wt-local  installed  0.2.3    C:\\path\n";
    let info = parse_codex_plugin_list_entry(sample).expect("expected entry");
    assert_eq!(info.version, Some("0.2.3".parse().unwrap()));
    assert!(info.enabled);
}

#[test]
fn parse_codex_plugin_list_entry_marks_disabled_status() {
    // Defensive: if a future Codex release surfaces a disabled
    // status, the upgrade flow must back off (decide_upgrade
    // returns Skip(Disabled) when enabled=false).
    let sample = "PLUGIN                   STATUS               VERSION  PATH\n\
                  wt-agent-hooks@wt-local  installed, disabled  0.1.0    C:\\path\n";
    let info = parse_codex_plugin_list_entry(sample).expect("expected entry");
    assert_eq!(info.version, Some("0.1.0".parse().unwrap()));
    assert!(!info.enabled);
}

#[test]
fn parse_codex_plugin_list_entry_returns_none_when_not_installed() {
    let sample = "PLUGIN                   STATUS         VERSION  PATH\n\
                  wt-agent-hooks@wt-local  not installed  -        -\n";
    assert!(parse_codex_plugin_list_entry(sample).is_none());
}

#[test]
fn parse_codex_plugin_list_entry_returns_none_when_row_absent() {
    let sample = "PLUGIN                   STATUS         VERSION  PATH\n\
                  linear@openai-curated    not installed  -        -\n";
    assert!(parse_codex_plugin_list_entry(sample).is_none());
}

#[test]
fn parse_codex_plugin_list_entry_returns_none_when_version_unparseable() {
    // Status is installed but version column is "-" — InstalledInfo
    // returned with version=None so decide_upgrade conservative-skips
    // via UnknownInstalledVersion.
    let sample = "PLUGIN                   STATUS              VERSION  PATH\n\
                  wt-agent-hooks@wt-local  installed, enabled  -        C:\\path\n";
    let info = parse_codex_plugin_list_entry(sample).expect("expected entry");
    assert!(info.version.is_none());
    assert!(info.enabled);
}

/// The PATH column names the directory Codex resolves the plugin from,
/// which lives under the marketplace it is registered against. Without it
/// `decide_upgrade` cannot tell a registration that survived an
/// Intelligent Terminal upgrade from one still naming the old package.
#[test]
fn parse_codex_plugin_list_entry_captures_the_plugin_path() {
    let sample = "PLUGIN                   STATUS              VERSION  PATH\n\
                  wt-agent-hooks@wt-local  installed, enabled  0.1.6    C:\\bundle\\codex\\wt-agent-hooks\n";
    let info = parse_codex_plugin_list_entry(sample).expect("expected entry");
    assert_eq!(
        info.registered_source.as_deref(),
        Some(Path::new("C:\\bundle\\codex\\wt-agent-hooks")),
    );
}

/// The packaged bundle lives under `C:\Program Files\WindowsApps\...`, so
/// taking a single whitespace-delimited token would truncate the path every
/// shipping install actually has.
#[test]
fn parse_codex_plugin_list_entry_keeps_a_path_containing_spaces() {
    let sample = "PLUGIN                   STATUS              VERSION  PATH\n\
                  wt-agent-hooks@wt-local  installed, enabled  0.1.6    C:\\Program Files\\WindowsApps\\pkg\\wt-agent-hooks\\codex\\wt-agent-hooks\n";
    let info = parse_codex_plugin_list_entry(sample).expect("expected entry");
    assert_eq!(
        info.registered_source.as_deref(),
        Some(Path::new(
            "C:\\Program Files\\WindowsApps\\pkg\\wt-agent-hooks\\codex\\wt-agent-hooks"
        )),
    );
}

/// A "-" placeholder is not a path. Reporting it as one would make every
/// such row look like a registration pointing somewhere else.
#[test]
fn parse_codex_plugin_list_entry_has_no_path_for_a_placeholder_column() {
    let sample = "PLUGIN                   STATUS              VERSION  PATH\n\
                  wt-agent-hooks@wt-local  installed, enabled  0.1.6    -\n";
    let info = parse_codex_plugin_list_entry(sample).expect("expected entry");
    assert!(info.registered_source.is_none());
}

/// Codex refuses to repoint an existing marketplace, so a stale registration
/// has to be removed before the new source can be added. The listing parser
/// is what supplies the recorded root for that comparison, so it has to
/// survive Codex's real column layout.
/// The offsets are what let the PATH column keep its spaces, so they have to
/// be the real byte positions in the line, not a running count that assumes
/// single-space separators.
#[test]
fn whitespace_tokens_reports_real_byte_offsets() {
    let line = "wt-agent-hooks@wt-local  installed, enabled   0.1.6  C:\\Program Files\\x";
    let tokens = whitespace_tokens(line);
    for (start, token) in &tokens {
        assert_eq!(
            &line[*start..*start + token.len()],
            *token,
            "offset {start} does not point at {token}",
        );
    }
    assert_eq!(
        tokens.iter().map(|(_, t)| *t).collect::<Vec<_>>(),
        vec![
            "wt-agent-hooks@wt-local",
            "installed,",
            "enabled",
            "0.1.6",
            "C:\\Program",
            "Files\\x",
        ],
    );
    // The remainder after the version token is what `parse_codex_plugin_list_entry`
    // takes as the PATH column.
    let (version_start, version) = tokens[3];
    assert_eq!(
        line[version_start + version.len()..].trim(),
        "C:\\Program Files\\x"
    );
}

#[test]
fn parse_codex_marketplace_list_reads_the_registered_root() {
    let sample = "MARKETPLACE     ROOT\n\
                  openai-curated  C:\\Users\\someone\\.codex\\.tmp\\plugins\n\
                  wt-local        C:\\Program Files\\WindowsApps\\pkg\\wt-agent-hooks\\codex\n";
    let (registered, root) = parse_codex_marketplace_list(sample);
    assert!(registered);
    assert_eq!(
        root.as_deref(),
        Some("C:\\Program Files\\WindowsApps\\pkg\\wt-agent-hooks\\codex")
    );
}

/// No `wt-local` row means nothing to repoint, which must not be confused
/// with "registered somewhere else".
#[test]
fn parse_codex_marketplace_list_reports_no_registration() {
    let sample = "MARKETPLACE     ROOT\n\
                  openai-curated  C:\\Users\\someone\\.codex\\.tmp\\plugins\n";
    let (registered, root) = parse_codex_marketplace_list(sample);
    assert!(!registered);
    assert!(root.is_none());
}

#[test]
fn uninstall_for_codex_skips_when_home_absent() {
    let parent = unique_dir("uninstall_codex_absent");
    let result = uninstall_for_codex(Some(&parent));
    assert_eq!(result.name, "codex");
    assert!(!result.attempted);
    assert!(result.plugin_uninstalled.is_none());
    assert!(result.marketplace_removed.is_none());
    let _ = std::fs::remove_dir_all(&parent);
}

#[test]
fn read_version_field_returns_none_on_garbage_or_missing() {
    let dir = unique_dir("read-version-bad");
    fs::create_dir_all(&dir).unwrap();
    let missing = dir.join("missing.json");
    assert!(read_version_field(&missing).is_none());

    let bad_json = dir.join("bad.json");
    fs::write(&bad_json, "not json").unwrap();
    assert!(read_version_field(&bad_json).is_none());

    let no_version = dir.join("no-ver.json");
    fs::write(&no_version, r#"{"name":"foo"}"#).unwrap();
    assert!(read_version_field(&no_version).is_none());

    let bad_version = dir.join("bad-ver.json");
    fs::write(&bad_version, r#"{"version":"0.1.0-rc1"}"#).unwrap();
    assert!(read_version_field(&bad_version).is_none());
}

// ---- reconciliation upgrade: read_installed_copilot ---------------

#[test]
fn read_installed_copilot_picks_marketplace_qualified_entry() {
    let home = unique_dir("copilot-installed");
    let cfg_dir = home.join(".copilot");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.json"),
        r#"// User settings belong in settings.json.
{
  "installedPlugins": [
{ "name": "wt-agent-hooks", "marketplace": "wt-local",
  "version": "0.1.0", "enabled": true,
  "cache_path": "..." },
{ "name": "wt-agent-hooks", "marketplace": "some-other",
  "version": "9.9.9", "enabled": true }
  ]
}"#,
    )
    .unwrap();

    let info = read_installed_copilot(&home).unwrap().unwrap();
    // Must pick the wt-local entry, not the other marketplace's
    assert_eq!(info.version, Some("0.1.0".parse().unwrap()));
    assert!(info.enabled);
}

#[test]
fn read_installed_copilot_respects_disabled_flag() {
    let home = unique_dir("copilot-disabled");
    let cfg_dir = home.join(".copilot");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.json"),
        r#"{
  "installedPlugins": [
{ "name": "wt-agent-hooks", "marketplace": "wt-local",
  "version": "0.1.1", "enabled": false }
  ]
}"#,
    )
    .unwrap();
    let info = read_installed_copilot(&home).unwrap().unwrap();
    assert!(!info.enabled);
}

#[test]
fn read_installed_copilot_returns_none_when_not_installed() {
    let home = unique_dir("copilot-empty");
    let cfg_dir = home.join(".copilot");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("config.json"), r#"{"installedPlugins":[]}"#).unwrap();
    assert!(read_installed_copilot(&home).unwrap().is_none());
}

/// A live install leaves `installedPlugins` empty — the only record is the
/// `wt-local` marketplace registration — so the version has to come from the
/// `plugin.json` under the registered directory. Without this fallback
/// `wta hooks status` renders a working install as `v?`.
#[test]
fn installed_version_from_disk_reads_live_copilot_marketplace() {
    let home = unique_dir("copilot-live-version");
    let cfg_dir = home.join(".copilot");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("config.json"), r#"{"installedPlugins":[]}"#).unwrap();

    let marketplace = unique_dir("copilot-live-bundle");
    let plugin_dir = marketplace.join(PLUGIN_NAME);
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(
        plugin_dir.join("plugin.json"),
        r#"{"name":"wt-agent-hooks","version":"0.1.6"}"#,
    )
    .unwrap();
    write_copilot_marketplace_settings(&cfg_dir, &marketplace);

    assert_eq!(
        installed_version_from_disk(CliKind::Copilot, Some(&home)),
        Some("0.1.6".parse().unwrap())
    );
}

/// The live marketplace wins when both records exist. Copilot ignores a
/// copied record once the plugin loads live from a directory marketplace —
/// CLI 1.0.81-9 lists only the live entry even with a fully populated
/// `cache_path` for an older version — so reporting the copied version would
/// name a build the CLI stopped loading.
#[test]
fn installed_version_from_disk_prefers_live_copilot_marketplace() {
    let home = unique_dir("copilot-copied-version");
    let cfg_dir = home.join(".copilot");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.json"),
        r#"{"installedPlugins":[
{ "name": "wt-agent-hooks", "marketplace": "wt-local", "version": "0.1.2" }
]}"#,
    )
    .unwrap();

    let marketplace = unique_dir("copilot-copied-bundle");
    let plugin_dir = marketplace.join(PLUGIN_NAME);
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(
        plugin_dir.join("plugin.json"),
        r#"{"name":"wt-agent-hooks","version":"0.1.6"}"#,
    )
    .unwrap();
    write_copilot_marketplace_settings(&cfg_dir, &marketplace);

    assert_eq!(
        installed_version_from_disk(CliKind::Copilot, Some(&home)),
        Some("0.1.6".parse().unwrap())
    );
}

/// A registration pointing at a pruned worktree has no readable manifest, so
/// it must not shadow a copied record that is still valid.
#[test]
fn installed_version_from_disk_falls_back_to_copied_copilot_record() {
    let home = unique_dir("copilot-fallback-version");
    let cfg_dir = home.join(".copilot");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.json"),
        r#"{"installedPlugins":[
{ "name": "wt-agent-hooks", "marketplace": "wt-local", "version": "0.1.2" }
]}"#,
    )
    .unwrap();

    let marketplace = unique_dir("copilot-fallback-bundle");
    fs::remove_dir_all(&marketplace).ok();
    write_copilot_marketplace_settings(&cfg_dir, &marketplace);

    assert_eq!(
        installed_version_from_disk(CliKind::Copilot, Some(&home)),
        Some("0.1.2".parse().unwrap())
    );
}

/// A live plugin records enablement in `settings.json`, not on an
/// `installedPlugins` entry. Missing that would let `decide_upgrade` update a
/// plugin the user switched off.
#[test]
fn read_installed_copilot_any_reads_live_enabled_flag() {
    let home = unique_dir("copilot-live-disabled");
    let cfg_dir = home.join(".copilot");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("config.json"), r#"{"installedPlugins":[]}"#).unwrap();

    let marketplace = unique_dir("copilot-live-disabled-bundle");
    let plugin_dir = marketplace.join(PLUGIN_NAME);
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(
        plugin_dir.join("plugin.json"),
        r#"{"name":"wt-agent-hooks","version":"0.1.6"}"#,
    )
    .unwrap();
    write_copilot_settings(&cfg_dir, &marketplace, Some(false));

    let info = read_installed_copilot_any(&home).unwrap().unwrap();
    assert_eq!(info.version, Some("0.1.6".parse().unwrap()));
    assert!(!info.enabled);
}

/// The probe must mark a live install as such, so `decide_upgrade` can say
/// "nothing to push here" instead of inferring it from the versions matching.
#[test]
fn read_installed_copilot_any_marks_live_installs() {
    let home = unique_dir("copilot-live-marked");
    let cfg_dir = home.join(".copilot");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.json"),
        r#"{"installedPlugins":[
{ "name": "wt-agent-hooks", "marketplace": "wt-local", "version": "0.1.2" }
]}"#,
    )
    .unwrap();

    let marketplace = unique_dir("copilot-live-marked-bundle");
    let plugin_dir = marketplace.join(PLUGIN_NAME);
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(
        plugin_dir.join("plugin.json"),
        r#"{"name":"wt-agent-hooks","version":"0.1.6"}"#,
    )
    .unwrap();
    write_copilot_settings(&cfg_dir, &marketplace, Some(true));

    let info = read_installed_copilot_any(&home).unwrap().unwrap();
    assert!(info.loads_live);
    assert_eq!(
        info.registered_source.as_deref(),
        Some(marketplace.as_path())
    );
    assert_eq!(info.version, Some("0.1.6".parse().unwrap()));
}

/// The copied record that a live install falls back to is not live, so it
/// keeps driving the upgrade path.
#[test]
fn read_installed_copilot_any_leaves_copied_records_unmarked() {
    let home = unique_dir("copilot-copied-unmarked");
    let cfg_dir = home.join(".copilot");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.json"),
        r#"{"installedPlugins":[
{ "name": "wt-agent-hooks", "marketplace": "wt-local", "version": "0.1.2" }
]}"#,
    )
    .unwrap();

    let info = read_installed_copilot_any(&home).unwrap().unwrap();
    assert!(!info.loads_live);
    assert_eq!(info.version, Some("0.1.2".parse().unwrap()));
}

/// What an Intelligent Terminal upgrade leaves behind: the registration names
/// a package directory that no longer exists. Copilot drops the plugin
/// silently, but `enabledPlugins` still records the install and repointing
/// `source.path` restores it — so this has to surface as a live install whose
/// source moved, not as "nothing installed".
#[test]
fn read_installed_copilot_any_surfaces_a_registration_whose_directory_is_gone() {
    let home = unique_dir("copilot-pruned-pkg");
    let cfg_dir = home.join(".copilot");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("config.json"), r#"{"installedPlugins":[]}"#).unwrap();

    let old_pkg = unique_dir("copilot-old-package");
    write_copilot_settings(&cfg_dir, &old_pkg, Some(true));
    fs::remove_dir_all(&old_pkg).unwrap();

    let info = read_installed_copilot_any(&home).unwrap().unwrap();
    assert!(info.loads_live);
    assert_eq!(info.registered_source.as_deref(), Some(old_pkg.as_path()));
    assert_eq!(info.version, None);
}

/// The repair has to actually be reachable: a gone-directory registration
/// must resolve to `UpdatePlugin` so `cleanup_stale_copilot_marketplace`
/// rewrites the path.
#[test]
fn decide_repairs_a_registration_whose_directory_is_gone() {
    let home = unique_dir("copilot-pruned-decide");
    let cfg_dir = home.join(".copilot");
    fs::create_dir_all(&cfg_dir).unwrap();
    let old_pkg = unique_dir("copilot-old-package-decide");
    write_copilot_settings(&cfg_dir, &old_pkg, Some(true));
    fs::remove_dir_all(&old_pkg).unwrap();
    let new_pkg = unique_dir("copilot-new-package-decide");

    let info = read_installed_copilot_any(&home).unwrap().unwrap();
    let a = decide_upgrade(
        CliKind::Copilot,
        Some("0.1.6".parse().unwrap()),
        Some(&info),
        Some(&new_pkg),
    );
    assert_eq!(a, UpgradeAction::UpdatePlugin);
}

/// A marketplace registered but never installed from is genuinely not
/// installed — chasing it would send `upgrade_copilot` after a plugin that
/// was never there.
#[test]
fn read_installed_copilot_any_ignores_a_gone_directory_without_an_install() {
    let home = unique_dir("copilot-pruned-no-install");
    let cfg_dir = home.join(".copilot");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("config.json"), r#"{"installedPlugins":[]}"#).unwrap();

    let old_pkg = unique_dir("copilot-old-package-no-install");
    write_copilot_settings(&cfg_dir, &old_pkg, None);
    fs::remove_dir_all(&old_pkg).unwrap();

    assert!(read_installed_copilot_any(&home).unwrap().is_none());
}

/// A surviving copied record still outranks a gone registration: it is a real
/// install the CLI can still load, so it keeps driving the upgrade path.
#[test]
fn read_installed_copilot_any_prefers_a_copied_record_over_a_gone_directory() {
    let home = unique_dir("copilot-pruned-vs-copied");
    let cfg_dir = home.join(".copilot");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.json"),
        r#"{"installedPlugins":[
{ "name": "wt-agent-hooks", "marketplace": "wt-local", "version": "0.1.2" }
]}"#,
    )
    .unwrap();
    let old_pkg = unique_dir("copilot-old-package-vs-copied");
    write_copilot_settings(&cfg_dir, &old_pkg, Some(true));
    fs::remove_dir_all(&old_pkg).unwrap();

    let info = read_installed_copilot_any(&home).unwrap().unwrap();
    assert!(!info.loads_live);
    assert_eq!(info.version, Some("0.1.2".parse().unwrap()));
}

/// A registration pointing at a pruned worktree has no readable manifest, so
/// the version stays unknown rather than being reported as the bundle's.
#[test]
fn installed_version_from_disk_ignores_stale_copilot_marketplace() {
    let home = unique_dir("copilot-stale-version");
    let cfg_dir = home.join(".copilot");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("config.json"), r#"{"installedPlugins":[]}"#).unwrap();

    let marketplace = unique_dir("copilot-stale-bundle");
    fs::remove_dir_all(&marketplace).ok();
    write_copilot_marketplace_settings(&cfg_dir, &marketplace);

    assert_eq!(
        installed_version_from_disk(CliKind::Copilot, Some(&home)),
        None
    );
}

/// Write a `~/.copilot/settings.json` registering `wt-local` against
/// `marketplace`, including the JSONC banner Copilot emits.
fn write_copilot_marketplace_settings(copilot_dir: &Path, marketplace: &Path) {
    write_copilot_settings(copilot_dir, marketplace, None);
}

/// As above, plus an explicit `enabledPlugins` entry. `None` omits the key,
/// which is how Copilot leaves it until the plugin is toggled.
fn write_copilot_settings(copilot_dir: &Path, marketplace: &Path, enabled: Option<bool>) {
    let mut settings = serde_json::json!({
        "extraKnownMarketplaces": {
            MARKETPLACE_NAME: {
                "source": {
                    "source": "directory",
                    "path": marketplace.display().to_string(),
                }
            }
        }
    });
    if let Some(enabled) = enabled {
        let mut plugins = serde_json::Map::new();
        plugins.insert(
            format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME),
            serde_json::Value::Bool(enabled),
        );
        settings["enabledPlugins"] = serde_json::Value::Object(plugins);
    }
    let body = format!(
        "// User settings belong in settings.json.\n{}\n",
        serde_json::to_string_pretty(&settings).unwrap()
    );
    fs::write(copilot_dir.join("settings.json"), body).unwrap();
}

/// The version a CLI's own listing reported has to land on the row. Dropping
/// it silently demotes the row to the on-disk readers, which report what was
/// recorded rather than what is loaded — that is how the Copilot row ended up
/// rendering a stale `installedPlugins` version.
#[test]
fn apply_presence_carries_the_listed_version() {
    let mut row = CliStatus::stub_skipped(CliKind::Copilot);
    row.apply_presence(
        PluginPresence {
            installed: true,
            enabled: true,
            version: Some("0.1.6".parse().unwrap()),
        },
        true,
    );

    assert!(row.plugin_installed);
    assert!(row.plugin_enabled);
    assert!(row.marketplace_registered);
    assert_eq!(row.installed_version.as_deref(), Some("0.1.6"));
}

// ---- reconciliation upgrade: read_installed_gemini ----------------

#[test]
fn read_installed_gemini_reads_both_files() {
    let home = unique_dir("gemini-installed");
    let ext_dir = gemini_extension_dir(&home);
    fs::create_dir_all(&ext_dir).unwrap();
    fs::write(
        ext_dir.join("gemini-extension.json"),
        r#"{"name":"wt-agent-hooks","version":"0.1.0"}"#,
    )
    .unwrap();
    let bundle_src = unique_dir("gemini-bundle-src");
    fs::create_dir_all(&bundle_src).unwrap();
    fs::write(
        ext_dir.join(".gemini-extension-install.json"),
        format!(
            r#"{{"type":"local","source":{}}}"#,
            serde_json::Value::String(bundle_src.display().to_string())
        ),
    )
    .unwrap();

    let info = read_installed_gemini(&home).unwrap().unwrap();
    assert_eq!(info.version, Some("0.1.0".parse().unwrap()));
    assert_eq!(info.gemini_type.as_deref(), Some("local"));
    assert_eq!(info.gemini_source.as_deref(), Some(bundle_src.as_path()));
}

#[test]
fn read_installed_gemini_returns_none_when_no_manifest() {
    let home = unique_dir("gemini-empty");
    assert!(read_installed_gemini(&home).unwrap().is_none());
}

#[test]
fn read_installed_gemini_tolerates_missing_install_metadata() {
    let home = unique_dir("gemini-no-install-meta");
    let ext_dir = gemini_extension_dir(&home);
    fs::create_dir_all(&ext_dir).unwrap();
    fs::write(
        ext_dir.join("gemini-extension.json"),
        r#"{"name":"wt-agent-hooks","version":"0.1.0"}"#,
    )
    .unwrap();

    let info = read_installed_gemini(&home).unwrap().unwrap();
    assert_eq!(info.version, Some("0.1.0".parse().unwrap()));
    assert!(info.gemini_source.is_none());
    assert!(info.gemini_type.is_none());
}

// ---- reconciliation upgrade: decide_upgrade -----------------------

fn installed(version: &str, enabled: bool) -> InstalledInfo {
    InstalledInfo {
        version: Some(version.parse().unwrap()),
        enabled,
        loads_live: false,
        registered_source: None,
        gemini_source: None,
        gemini_type: None,
    }
}

#[test]
fn decide_skip_when_not_installed() {
    let a = decide_upgrade(CliKind::Copilot, Some("0.1.1".parse().unwrap()), None, None);
    assert_eq!(a, UpgradeAction::Skip(SkipReason::NotInstalled));
}

#[test]
fn decide_skip_when_disabled() {
    let info = installed("0.1.0", false);
    let a = decide_upgrade(
        CliKind::Copilot,
        Some("0.1.1".parse().unwrap()),
        Some(&info),
        None,
    );
    assert_eq!(a, UpgradeAction::Skip(SkipReason::Disabled));
}

/// A live install loading the bundle we ship has no copy to push a newer
/// version into. Reported distinctly from `UpToDate`, which would only be
/// the two versions coinciding, and from `NotInstalled`, which is what this
/// looked like before live installs were recognized at all.
#[test]
fn decide_skip_when_loaded_live_from_current_bundle() {
    let bundle = unique_dir("live-current-bundle");
    let mut info = installed("0.1.0", true);
    info.loads_live = true;
    info.registered_source = Some(bundle.clone());
    let a = decide_upgrade(
        CliKind::Copilot,
        Some("0.1.6".parse().unwrap()),
        Some(&info),
        Some(&bundle),
    );
    assert_eq!(a, UpgradeAction::Skip(SkipReason::LiveInstall));
}

/// A registration left pointing at another tree keeps loading *that* tree's
/// hooks. The repoint in `upgrade_copilot` is what fixes it, so the decision
/// must reach it — including when both trees carry the same hook version,
/// which is the common case and the reason version comparison can't stand in
/// for this.
#[test]
fn decide_updates_live_install_registered_against_another_tree() {
    let bundle = unique_dir("live-current");
    let other = unique_dir("live-stale");
    let mut info = installed("0.1.6", true);
    info.loads_live = true;
    info.registered_source = Some(other);
    let a = decide_upgrade(
        CliKind::Copilot,
        Some("0.1.6".parse().unwrap()),
        Some(&info),
        Some(&bundle),
    );
    assert_eq!(a, UpgradeAction::UpdatePlugin);
}

/// Path comparison is case-insensitive on Windows, so a differently-cased
/// registration is not mistaken for another tree.
#[test]
fn decide_skip_when_registered_source_differs_only_by_case() {
    let bundle = unique_dir("live-CASE-bundle");
    let mut info = installed("0.1.6", true);
    info.loads_live = true;
    info.registered_source = Some(PathBuf::from(
        bundle.display().to_string().to_ascii_uppercase(),
    ));
    let a = decide_upgrade(
        CliKind::Copilot,
        Some("0.1.6".parse().unwrap()),
        Some(&info),
        Some(&bundle),
    );
    let expected = if cfg!(windows) {
        UpgradeAction::Skip(SkipReason::LiveInstall)
    } else {
        UpgradeAction::UpdatePlugin
    };
    assert_eq!(a, expected);
}

/// Disabled wins over live: the user turned it off, and that is the more
/// actionable thing to report.
#[test]
fn decide_skip_disabled_takes_precedence_over_live() {
    let mut info = installed("0.1.0", false);
    info.loads_live = true;
    let a = decide_upgrade(
        CliKind::Copilot,
        Some("0.1.6".parse().unwrap()),
        Some(&info),
        None,
    );
    assert_eq!(a, UpgradeAction::Skip(SkipReason::Disabled));
}

/// A copied record must keep driving the upgrade path — that is the shape a
/// pre-1.0.81-8 CLI still has.
#[test]
fn decide_upgrades_copied_copilot_install() {
    let manifest: Value = serde_json::from_str(COPILOT_PLUGIN_JSON).unwrap();
    let bundled_version = manifest["version"].as_str().unwrap().parse().unwrap();
    let info = installed("0.1.8", true);
    assert!(!info.loads_live);
    let a = decide_upgrade(CliKind::Copilot, Some(bundled_version), Some(&info), None);
    assert_eq!(a, UpgradeAction::UpdatePlugin);
}

#[test]
fn decide_skip_when_up_to_date_or_newer() {
    let info = installed("0.1.1", true);
    let a = decide_upgrade(
        CliKind::Copilot,
        Some("0.1.1".parse().unwrap()),
        Some(&info),
        None,
    );
    assert_eq!(a, UpgradeAction::Skip(SkipReason::UpToDate));

    // Installed newer than bundle — also skip; never downgrade.
    let info = installed("0.2.0", true);
    let a = decide_upgrade(
        CliKind::Copilot,
        Some("0.1.1".parse().unwrap()),
        Some(&info),
        None,
    );
    assert_eq!(a, UpgradeAction::Skip(SkipReason::UpToDate));
}

#[test]
fn decide_skip_when_bundle_or_installed_version_unknown() {
    // Unknown bundle version → conservative skip.
    let info = installed("0.1.0", true);
    let a = decide_upgrade(CliKind::Copilot, None, Some(&info), None);
    assert_eq!(a, UpgradeAction::Skip(SkipReason::UnknownBundleVersion));

    // Installed but version unparseable → conservative skip.
    let info = InstalledInfo {
        version: None,
        enabled: true,
        loads_live: false,
        registered_source: None,
        gemini_source: None,
        gemini_type: None,
    };
    let a = decide_upgrade(
        CliKind::Copilot,
        Some("0.1.1".parse().unwrap()),
        Some(&info),
        None,
    );
    assert_eq!(a, UpgradeAction::Skip(SkipReason::UnknownInstalledVersion));
}

#[test]
fn decide_copilot_and_claude_upgrade_via_update_plugin() {
    let info = installed("0.1.0", true);
    for cli in [CliKind::Copilot, CliKind::Claude] {
        let a = decide_upgrade(cli, Some("0.1.1".parse().unwrap()), Some(&info), None);
        assert_eq!(a, UpgradeAction::UpdatePlugin, "cli={cli:?}");
    }
}

#[test]
fn decide_antigravity_013_upgrade_via_update_plugin() {
    let info = installed("0.1.3", true);
    let action = decide_upgrade(
        CliKind::Antigravity,
        Some("0.1.4".parse().unwrap()),
        Some(&info),
        None,
    );
    assert_eq!(action, UpgradeAction::UpdatePlugin);
}

#[test]
fn decide_codex_upgrade_via_reinstall() {
    // Codex outdated installed → CodexReinstall (Codex has no
    // `plugin update` subcommand).
    let info = installed("0.1.0", true);
    let a = decide_upgrade(
        CliKind::Codex,
        Some("0.1.1".parse().unwrap()),
        Some(&info),
        None,
    );
    assert_eq!(a, UpgradeAction::CodexReinstall);
}

#[test]
fn decide_opencode_upgrade_via_managed_copy() {
    let info = installed("0.1.0", true);
    let action = decide_upgrade(
        CliKind::OpenCode,
        Some("0.1.3".parse().unwrap()),
        Some(&info),
        None,
    );
    assert_eq!(action, UpgradeAction::OpenCodeCopy);
}

#[test]
fn decide_opencode_repairs_unknown_installed_version() {
    let info = InstalledInfo {
        version: None,
        enabled: true,
        loads_live: false,
        registered_source: None,
        gemini_source: None,
        gemini_type: None,
    };
    let action = decide_upgrade(
        CliKind::OpenCode,
        Some("0.1.3".parse().unwrap()),
        Some(&info),
        None,
    );
    assert_eq!(action, UpgradeAction::OpenCodeCopy);
}

#[test]
fn decide_codex_skip_when_up_to_date() {
    let info = installed("0.1.1", true);
    let a = decide_upgrade(
        CliKind::Codex,
        Some("0.1.1".parse().unwrap()),
        Some(&info),
        None,
    );
    assert_eq!(a, UpgradeAction::Skip(SkipReason::UpToDate));
}

#[test]
fn decide_codex_skip_when_disabled() {
    let info = installed("0.1.0", false);
    let a = decide_upgrade(
        CliKind::Codex,
        Some("0.1.1".parse().unwrap()),
        Some(&info),
        None,
    );
    assert_eq!(a, UpgradeAction::Skip(SkipReason::Disabled));
}

#[test]
fn decide_codex_skip_when_not_installed() {
    let a = decide_upgrade(CliKind::Codex, Some("0.1.1".parse().unwrap()), None, None);
    assert_eq!(a, UpgradeAction::Skip(SkipReason::NotInstalled));
}

/// A copied install keeps running out of its own cache, so the registration
/// moving breaks nothing today — but it is what every later update resolves
/// against, and the old package directory goes away. Both trees carry the
/// same hook version, which is why the version comparison reports this as up
/// to date and the repair has to be driven by the path.
#[test]
fn decide_codex_reinstall_when_registration_moved() {
    let bundle = unique_dir("codex-bundle-current");
    let stale = unique_dir("codex-bundle-old").join("wt-agent-hooks");
    let mut info = installed("0.1.6", true);
    info.registered_source = Some(stale);
    let a = decide_upgrade(
        CliKind::Codex,
        Some("0.1.6".parse().unwrap()),
        Some(&info),
        Some(&bundle),
    );
    assert_eq!(a, UpgradeAction::CodexReinstall);
}

/// Codex reports the plugin directory, not the marketplace root, so the
/// comparison has to accept a path *under* the expected directory. Exact
/// equality would reinstall on every check.
#[test]
fn decide_codex_skip_when_plugin_path_is_under_expected_dir() {
    let bundle = unique_dir("codex-bundle-nested");
    let plugin_dir = bundle.join("wt-agent-hooks");
    let mut info = installed("0.1.6", true);
    info.registered_source = Some(plugin_dir);
    let a = decide_upgrade(
        CliKind::Codex,
        Some("0.1.6".parse().unwrap()),
        Some(&info),
        Some(&bundle),
    );
    assert_eq!(a, UpgradeAction::Skip(SkipReason::UpToDate));
}

/// Claude has the same stale-registration failure, and
/// `cleanup_stale_claude_marketplace` in `upgrade_claude` is the repair —
/// but it only runs on `UpdatePlugin`, which a version comparison alone
/// never produces when both trees ship the same hooks.
#[test]
fn decide_claude_update_when_registration_moved() {
    let bundle = unique_dir("claude-bundle-current");
    let stale = unique_dir("claude-bundle-old");
    let mut info = installed("0.1.6", true);
    info.registered_source = Some(stale);
    let a = decide_upgrade(
        CliKind::Claude,
        Some("0.1.6".parse().unwrap()),
        Some(&info),
        Some(&bundle),
    );
    assert_eq!(a, UpgradeAction::UpdatePlugin);
}

/// A probe that could not read the registration has produced no evidence of
/// staleness. Treating "unknown" as "moved" would reinstall on every upgrade
/// check for any CLI whose listing shape we don't fully parse.
#[test]
fn decide_skip_when_registration_is_unknown() {
    let bundle = unique_dir("codex-bundle-unknown");
    let info = installed("0.1.6", true);
    assert!(info.registered_source.is_none());
    let a = decide_upgrade(
        CliKind::Codex,
        Some("0.1.6".parse().unwrap()),
        Some(&info),
        Some(&bundle),
    );
    assert_eq!(a, UpgradeAction::Skip(SkipReason::UpToDate));
}

/// A moved registration must not override the user having switched the
/// plugin off.
#[test]
fn decide_skip_disabled_takes_precedence_over_moved_registration() {
    let bundle = unique_dir("codex-bundle-disabled");
    let stale = unique_dir("codex-bundle-disabled-old");
    let mut info = installed("0.1.6", false);
    info.registered_source = Some(stale);
    let a = decide_upgrade(
        CliKind::Codex,
        Some("0.1.6".parse().unwrap()),
        Some(&info),
        Some(&bundle),
    );
    assert_eq!(a, UpgradeAction::Skip(SkipReason::Disabled));
}

/// Only Claude and Codex re-stage a WindowsApps bundle, and only when it is
/// actually under WindowsApps. Everything else registers the bundle itself.
#[test]
fn expected_registration_dir_is_the_bundle_outside_windows_apps() {
    let bundle = unique_dir("expected-dir-plain");
    for cli in CliKind::ALL.iter().copied() {
        assert_eq!(expected_registration_dir(cli, &bundle), bundle);
    }
}

/// `copy_dir_recursive` creates the destination before writing into it, so a
/// staging attempt that fails partway leaves a directory the install never
/// registered against. Preferring it would read a correct registration as
/// moved on every check and repair it back and forth forever.
#[test]
fn a_half_written_staging_dir_is_not_usable() {
    for cli in [CliKind::Claude, CliKind::Codex] {
        let staged = unique_dir("staging-partial");
        assert!(
            !staged_bundle_is_usable(cli, &staged),
            "{cli:?} must reject an empty staging dir",
        );

        // The plugin directory alone is not enough — the copy can stop
        // anywhere inside it.
        fs::create_dir_all(staged.join("wt-agent-hooks")).unwrap();
        assert!(
            !staged_bundle_is_usable(cli, &staged),
            "{cli:?} must reject a staging dir without a manifest",
        );

        let manifest = bundle_manifest_path(cli, &staged);
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        fs::write(&manifest, r#"{"version":"0.1.6"}"#).unwrap();
        assert!(
            staged_bundle_is_usable(cli, &staged),
            "{cli:?} must accept a staging dir carrying {}",
            manifest.display(),
        );
    }
}

/// Codex records the extended-length form of the path it was handed, so a
/// literal comparison would read every Codex registration as moved and
/// reinstall on each upgrade check.
#[cfg(windows)]
#[test]
fn paths_equivalent_folds_the_verbatim_disk_prefix() {
    assert!(paths_equivalent(
        Path::new(r"\\?\C:\bundle\codex"),
        Path::new(r"C:\bundle\codex"),
    ));
    assert!(!paths_equivalent(
        Path::new(r"\\?\C:\bundle\codex"),
        Path::new(r"C:\bundle\claude"),
    ));
}

#[test]
fn decide_gemini_in_place_when_source_under_current_bundle() {
    let bundle_dir = unique_dir("gemini-bundle-current");
    let nested_src = bundle_dir.join("nested").join("inner");
    fs::create_dir_all(&nested_src).unwrap();
    let info = InstalledInfo {
        version: Some("0.1.0".parse().unwrap()),
        enabled: true,
        loads_live: false,
        registered_source: None,
        gemini_source: Some(nested_src.clone()),
        gemini_type: Some("local".into()),
    };
    let a = decide_upgrade(
        CliKind::Gemini,
        Some("0.1.1".parse().unwrap()),
        Some(&info),
        Some(&bundle_dir),
    );
    assert_eq!(a, UpgradeAction::GeminiUpdateInPlace);
}

#[test]
fn decide_gemini_reinstall_when_source_stale() {
    let bundle_dir = unique_dir("gemini-bundle-new");
    fs::create_dir_all(&bundle_dir).unwrap();
    // Source points at a path that doesn't exist on disk.
    let stale_src = unique_dir("gemini-stale-src");
    let info = InstalledInfo {
        version: Some("0.1.0".parse().unwrap()),
        enabled: true,
        loads_live: false,
        registered_source: None,
        gemini_source: Some(stale_src),
        gemini_type: Some("local".into()),
    };
    let a = decide_upgrade(
        CliKind::Gemini,
        Some("0.1.1".parse().unwrap()),
        Some(&info),
        Some(&bundle_dir),
    );
    assert_eq!(a, UpgradeAction::GeminiReinstall);
}

#[test]
fn decide_gemini_reinstall_when_type_is_not_local() {
    let bundle_dir = unique_dir("gemini-bundle-git");
    let inside = bundle_dir.join("inside");
    fs::create_dir_all(&inside).unwrap();
    let info = InstalledInfo {
        version: Some("0.1.0".parse().unwrap()),
        enabled: true,
        loads_live: false,
        registered_source: None,
        gemini_source: Some(inside),
        gemini_type: Some("git".into()),
    };
    let a = decide_upgrade(
        CliKind::Gemini,
        Some("0.1.1".parse().unwrap()),
        Some(&info),
        Some(&bundle_dir),
    );
    assert_eq!(a, UpgradeAction::GeminiReinstall);
}

#[test]
fn uninstall_report_detects_explicit_failures() {
    let success = CliUninstallResult {
        name: "opencode",
        attempted: true,
        plugin_uninstalled: Some(true),
        marketplace_removed: None,
        staging_dir_removed: true,
        messages: Vec::new(),
    };
    let mut report = UninstallReport {
        schema_version: UNINSTALL_SCHEMA_VERSION,
        clis: vec![success.clone()],
    };
    assert!(report.succeeded());

    report.clis[0].plugin_uninstalled = Some(false);
    assert!(!report.succeeded());

    report.clis[0] = success;
    report.clis[0].staging_dir_removed = false;
    assert!(!report.succeeded());
}

// ---- reconciliation upgrade: cleanup_stale_claude_marketplace -----

#[test]
fn cleanup_stale_claude_marketplace_noop_when_file_missing() {
    let dir = unique_dir("claude-cleanup-missing");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("known_marketplaces.json");
    let expected = unique_dir("claude-cleanup-expected");
    cleanup_stale_claude_marketplace(&path, &expected).unwrap();
    assert!(!path.exists());
}

#[test]
fn cleanup_stale_claude_marketplace_rewrites_source_path() {
    let dir = unique_dir("claude-cleanup-rewrite");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("known_marketplaces.json");
    let stale = unique_dir("claude-stale-bundle");
    let known = serde_json::json!({
        MARKETPLACE_NAME: {
            "source": {
                "source": "directory",
                "path": stale.display().to_string()
            },
            "installLocation": stale.display().to_string()
        }
    });
    fs::write(&path, serde_json::to_string_pretty(&known).unwrap()).unwrap();

    let expected = unique_dir("claude-fresh-bundle");
    cleanup_stale_claude_marketplace(&path, &expected).unwrap();

    let rewritten: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let entry = rewritten.get(MARKETPLACE_NAME).unwrap();
    assert_eq!(
        entry["source"]["path"].as_str().unwrap(),
        expected.display().to_string()
    );
    assert_eq!(
        entry["installLocation"].as_str().unwrap(),
        expected.display().to_string()
    );
}

#[test]
fn cleanup_stale_claude_marketplace_noop_when_path_already_matches() {
    let dir = unique_dir("claude-cleanup-noop");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("known_marketplaces.json");
    let expected = unique_dir("claude-current-bundle");
    let known = serde_json::json!({
        MARKETPLACE_NAME: {
            "source": {
                "source": "directory",
                "path": expected.display().to_string()
            }
        }
    });
    let original = serde_json::to_string_pretty(&known).unwrap();
    fs::write(&path, &original).unwrap();
    cleanup_stale_claude_marketplace(&path, &expected).unwrap();
    // File should be byte-identical (no rewrite).
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn cleanup_stale_claude_marketplace_skips_github_source() {
    let dir = unique_dir("claude-cleanup-github");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("known_marketplaces.json");
    let known = serde_json::json!({
        MARKETPLACE_NAME: {
            "source": { "source": "github", "repo": "owner/repo" }
        }
    });
    let original = serde_json::to_string_pretty(&known).unwrap();
    fs::write(&path, &original).unwrap();
    let expected = unique_dir("claude-some-dir");
    cleanup_stale_claude_marketplace(&path, &expected).unwrap();
    // Should not touch github-shaped sources.
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}

// ---- reconciliation upgrade: path_under_dir ------------------------

#[test]
fn path_under_dir_walks_ancestors() {
    let bundle = unique_dir("gemini-under-bundle");
    let nested = bundle.join("a").join("b").join("c");
    fs::create_dir_all(&nested).unwrap();
    assert!(path_under_dir(&nested, &bundle));
    assert!(path_under_dir(&bundle, &bundle)); // equality
    let outside = unique_dir("gemini-outside");
    assert!(!path_under_dir(&outside, &bundle));
}
