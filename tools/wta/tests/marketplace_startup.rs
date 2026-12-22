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
    let id = uuid::Uuid::new_v4();
    let mut fixture = Fixture {
        child: None,
        root: std::env::temp_dir().join(format!("wta-marketplace-startup-{id}")),
    };
    let root = &fixture.root;
    let copilot = root.join(".copilot");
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
    fixture.child = Some(
        Command::new(env!("CARGO_BIN_EXE_wta"))
            .args([
                "--master",
                &format!(r"\\.\pipe\wta-marketplace-startup-{id}"),
                "--agent",
                "fixture-agent-unavailable",
                "--agent-id",
                "custom:marketplace-test",
                "--allowed-agent-ids",
                "__none__",
                "--no-session-management",
            ])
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
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    expected["extraKnownMarketplaces"]["wt-local"]["source"]["path"] = json!(new_source);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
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
    assert_eq!(
        std::fs::read_to_string(copilot.join("config.json")).unwrap(),
        config
    );
    assert!(
        !cli_log.exists(),
        "path-only maintenance must not invoke Copilot"
    );
}
