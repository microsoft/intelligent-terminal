#![cfg(windows)]

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

struct Fixture {
    child: Option<Child>,
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn master_refreshes_removed_package_catalog_with_sessions_and_hooks_disabled() {
    assert_catalog_repair(false, false);
}

#[test]
fn master_refreshes_configured_copilot_home_without_changing_default_profile() {
    assert_catalog_repair(true, false);
}

#[test]
fn reconciliation_refreshes_configured_copilot_home_without_changing_default_profile() {
    assert_catalog_repair(true, true);
}

#[test]
fn enabled_reconciliation_preserves_legacy_cleanup_boundary() {
    for query_success in [false, true] {
        for relocated in [false, true] {
            for banner in [false, true] {
                assert_enabled_cleanup_boundary(query_success, relocated, banner);
            }
        }
    }
}

fn assert_enabled_cleanup_boundary(query_success: bool, relocated: bool, banner: bool) {
    let fixture = Fixture {
        child: None,
        root: std::env::temp_dir()
            .join(format!("wta-marketplace-enabled-{}", uuid::Uuid::new_v4())),
    };
    let root = &fixture.root;
    let default = root.join(".copilot");
    let active = if relocated {
        root.join("active-copilot")
    } else {
        default.clone()
    };
    let old = root.join(
        "WindowsApps/Microsoft.IntelligentTerminal_0.3.3301.0_x64__8wekyb3d8bbwe/wt-agent-hooks/copilot",
    );
    let resolved = root.join(if relocated {
        "WindowsApps/Microsoft.IntelligentTerminal_0.3.3302.0_x64__8wekyb3d8bbwe/wt-agent-hooks"
    } else {
        "dev-tree/wt-agent-hooks"
    });
    let target = resolved.join("copilot");
    let shipped = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("wt-agent-hooks/copilot");
    for source in [&old, &target] {
        for relative in [
            ".github/plugin/marketplace.json",
            "wt-agent-hooks/plugin.json",
        ] {
            let destination = source.join(relative);
            std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
            std::fs::copy(shipped.join(relative), destination).unwrap();
        }
    }
    let plugin: Value =
        serde_json::from_slice(&std::fs::read(shipped.join("wt-agent-hooks/plugin.json")).unwrap())
            .unwrap();
    let version = plugin["version"].as_str().unwrap();
    let mut expected = json!({
        "enabledPlugins": {"wt-agent-hooks@wt-local": true},
        "extraKnownMarketplaces": {
            "wt-local": {"source": {"source": "directory", "path": old}}
        },
        "keep": [1, 2, 3]
    });
    let header = if banner {
        "// Enabled fixture\r\n\r\n"
    } else {
        ""
    };
    let before = format!("{header}{expected}");
    for profile in [&default, &active] {
        std::fs::create_dir_all(profile).unwrap();
        std::fs::write(profile.join("settings.json"), &before).unwrap();
        std::fs::write(profile.join("config.json"), "{\"keep\":\"config\"}").unwrap();
    }
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exit = if query_success { 0 } else { 1 };
    let mutations = root.join("mutations.txt");
    std::fs::write(
        bin.join("copilot.cmd"),
        format!(
            "@echo off\r\n\
             if \"%*\"==\"plugin list\" goto plugins\r\n\
             if \"%*\"==\"plugin marketplace list\" goto marketplaces\r\n\
             echo %*>>\"%IT_MARKETPLACE_CLI_LOG%\"\r\n\
             exit /b 0\r\n\
             :plugins\r\n\
             echo wt-agent-hooks@wt-local ^(v{version}^) ^(enabled^)\r\n\
             exit /b {exit}\r\n\
             :marketplaces\r\n\
             echo Registered marketplaces:\r\n\
             echo wt-local ^(directory^)\r\n\
             exit /b {exit}\r\n"
        ),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wta"))
        .args(["--json", "hooks", "install", "--cli", "copilot"])
        .current_dir(root)
        .env("USERPROFILE", root)
        .env("HOME", root)
        .env("COPILOT_HOME", &active)
        .env("LOCALAPPDATA", root)
        .env("APPDATA", root)
        .env("PATH", &bin)
        .env("WTA_HOOKS_BUNDLE_DIR", &resolved)
        .env("IT_MARKETPLACE_CLI_LOG", &mutations)
        .env("WT_WTCLI_PATH", bin.join("missing-wtcli.exe"))
        .env_remove("WT_COM_CLSID")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    // Failed queries deliberately select Install; successful queries select
    // Upgrade. A preserved banner registration can remain stale to legacy
    // verification, so CLI success is not the no-write oracle.
    assert_eq!(
        output.status.success(),
        query_success && !banner,
        "queries={query_success}, relocated={relocated}, banner={banner}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let calls = std::fs::read_to_string(mutations).unwrap();
    assert!(
        if query_success {
            calls.contains("plugin update wt-agent-hooks@wt-local")
        } else {
            calls.contains("plugin marketplace add ") && calls.contains("plugin install ")
        },
        "legacy writer must actually be reached: {calls}"
    );
    expected["extraKnownMarketplaces"]["wt-local"]["source"]["path"] = json!(target);
    let updated = serde_json::to_string_pretty(&expected).unwrap();
    let default_expected = if banner { &before } else { &updated };
    assert_eq!(
        std::fs::read_to_string(default.join("settings.json")).unwrap(),
        *default_expected,
        "legacy default-profile parsing changed"
    );
    if relocated {
        assert_eq!(
            std::fs::read_to_string(active.join("settings.json")).unwrap(),
            format!("{header}{updated}"),
            "narrow maintenance must still repair the configured profile"
        );
    }
    for profile in [&default, &active] {
        assert_eq!(
            std::fs::read_to_string(profile.join("config.json")).unwrap(),
            "{\"keep\":\"config\"}"
        );
    }
}

fn assert_catalog_repair(relocated: bool, reconcile_cli: bool) {
    let id = uuid::Uuid::new_v4();
    let mut fixture = Fixture {
        child: None,
        root: std::env::temp_dir().join(format!("wta-marketplace-startup-{id}")),
    };
    let root = &fixture.root;
    let default_copilot = root.join(".copilot");
    let copilot = if relocated {
        root.join("configured-copilot")
    } else {
        default_copilot.clone()
    };
    let old_package =
        root.join("WindowsApps/Microsoft.IntelligentTerminal_0.3.3301.0_x64__8wekyb3d8bbwe");
    let new_package =
        root.join("WindowsApps/Microsoft.IntelligentTerminal_0.3.3302.0_x64__8wekyb3d8bbwe");
    let old_source = old_package.join("wt-agent-hooks/copilot");
    let new_bundle = new_package.join("wt-agent-hooks");
    let new_source = new_bundle.join("copilot");
    let bin = root.join("bin");
    for path in [
        &copilot,
        &bin,
        &old_source,
        &new_source.join(".github/plugin"),
    ] {
        std::fs::create_dir_all(path).unwrap();
    }
    // A real shipped catalog and plugin, not a catalog-shaped placeholder.
    let bundle = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("wt-agent-hooks/copilot");
    std::fs::copy(
        bundle.join(".github/plugin/marketplace.json"),
        new_source.join(".github/plugin/marketplace.json"),
    )
    .unwrap();
    let plugin_dir = new_source.join("wt-agent-hooks");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    std::fs::copy(
        bundle.join("wt-agent-hooks/plugin.json"),
        plugin_dir.join("plugin.json"),
    )
    .unwrap();
    let mut expected = json!({
        "enabledPlugins": {"wt-agent-hooks@wt-local": false},
        "extraKnownMarketplaces": {
            "wt-local": {"source": {"source": "directory", "path": old_source}},
            "other": {"source": {"source": "github", "repo": "user/keep"}}
        },
        "userSetting": {"keep": [1, 2, 3]}
    });
    let settings = copilot.join("settings.json");
    let header = "// Copilot settings\r\n\r\n";
    std::fs::write(&settings, format!("{header}{expected}")).unwrap();
    let config = "// Copilot config\r\n{\"userSetting\":\"keep\"}";
    std::fs::write(copilot.join("config.json"), config).unwrap();
    let default_before = if relocated {
        std::fs::create_dir_all(&default_copilot).unwrap();
        // The inactive default profile also has an official stale registration.
        // It must not be repaired when COPILOT_HOME selects a different profile.
        std::fs::write(
            default_copilot.join("settings.json"),
            format!("// Inactive default profile\r\n{expected}"),
        )
        .unwrap();
        std::fs::write(default_copilot.join("config.json"), config).unwrap();
        Some(std::fs::read(default_copilot.join("settings.json")).unwrap())
    } else {
        None
    };
    std::fs::remove_dir_all(&old_package).unwrap();
    assert!(!old_source.exists());

    // Any accidental plugin command is recorded by a local stub, never the
    // user's real Copilot. No native agents or terminal COM are available.
    let cli_log = root.join("copilot-calls.txt");
    std::fs::write(
        bin.join("copilot.cmd"),
        "@echo off\r\necho %*>>\"%IT_MARKETPLACE_CLI_LOG%\"\r\nexit /b 1\r\n",
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_wta"));
    if reconcile_cli {
        command.args(["--json", "hooks", "install", "--cli", "copilot"]);
    } else {
        command.args([
            "--master",
            &format!(r"\\.\pipe\wta-marketplace-startup-{id}"),
            "--agent",
            "fixture-agent-unavailable",
            "--agent-id",
            "custom:marketplace-test",
            "--allowed-agent-ids",
            "__none__",
            "--no-session-management",
        ]);
    }
    command
        .current_dir(root)
        .env("USERPROFILE", root)
        .env("HOME", root)
        .env("COPILOT_HOME", &copilot)
        .env("LOCALAPPDATA", root)
        .env("APPDATA", root)
        .env("PATH", &bin)
        .env("WTA_HOOKS_BUNDLE_DIR", &new_bundle)
        .env("IT_MARKETPLACE_CLI_LOG", &cli_log)
        .env("WT_WTCLI_PATH", bin.join("missing-wtcli.exe"))
        .env_remove("WT_COM_CLSID")
        .env_remove("WTA_MASTER_GENERATION")
        .env_remove("WTA_SHUTDOWN_EVENT")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    fixture.child = Some(command.spawn().unwrap());
    expected["extraKnownMarketplaces"]["wt-local"]["source"]["path"] = json!(new_source);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(before) = &default_before {
            assert_eq!(
                &std::fs::read(default_copilot.join("settings.json")).unwrap(),
                before,
                "COPILOT_HOME must leave the inactive default profile byte-identical"
            );
        }
        let after = std::fs::read_to_string(&settings).unwrap();
        if let Some(body) = after.strip_prefix(header) {
            if serde_json::from_str::<Value>(body).ok().as_ref() == Some(&expected) {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "startup did not refresh the catalog: {after}"
        );
        assert!(
            fixture
                .child
                .as_mut()
                .unwrap()
                .try_wait()
                .unwrap()
                .is_none(),
            "master exited before marketplace maintenance"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    if reconcile_cli {
        loop {
            if let Some(status) = fixture.child.as_mut().unwrap().try_wait().unwrap() {
                assert!(status.success(), "reconciliation failed: {status}");
                break;
            }
            assert!(Instant::now() < deadline, "reconciliation did not finish");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    assert_eq!(
        std::fs::read_to_string(copilot.join("config.json")).unwrap(),
        config
    );
    if let Some(before) = &default_before {
        assert_eq!(
            &std::fs::read(default_copilot.join("settings.json")).unwrap(),
            before
        );
        assert_eq!(
            std::fs::read_to_string(default_copilot.join("config.json")).unwrap(),
            config
        );
    }
    if reconcile_cli {
        let calls = std::fs::read_to_string(&cli_log).unwrap_or_default();
        assert!(
            calls
                .lines()
                .all(|line| matches!(line.trim(), "plugin list" | "plugin marketplace list")),
            "reconciliation must not invoke mutating Copilot commands: {calls}"
        );
    } else {
        assert!(
            !cli_log.exists(),
            "path-only maintenance must not invoke Copilot"
        );
    }
}
