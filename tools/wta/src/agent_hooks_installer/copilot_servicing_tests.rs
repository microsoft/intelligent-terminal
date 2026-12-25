// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::super::copilot_package::read_value;
use super::*;

#[tokio::test]
async fn copied_opt_out_without_live_enablement_never_starts_provider() {
    let fixture = Fixture(
        std::env::current_exe()
            .unwrap()
            .with_file_name(format!("wta-copilot-legacy-{}", uuid::Uuid::new_v4())),
    );
    fs::create_dir_all(&fixture.0).unwrap();
    let settings = fixture.0.join("settings.json");
    let prior = fixture.0.join("deleted-a");
    let replacement = fixture.0.join("b");
    fs::write(fixture.0.join("config.json"), json!({"installedPlugins":[{"name":PLUGIN_NAME,"marketplace":MARKETPLACE_NAME,"enabled":false}]}).to_string()).unwrap();
    for enabled in [None, Some(true)] {
        let mut raw = json!({"extraKnownMarketplaces":{"wt-local":{"source":{"source":"directory","path":prior}}}});
        if let Some(enabled) = enabled {
            raw["enabledPlugins"] = json!({"wt-agent-hooks@wt-local": enabled});
        }
        fs::write(&settings, format!("// Copilot settings\n{raw}")).unwrap();
        let old = read_user_map(&settings).unwrap();
        assert!(!repair_with_provider(
            Command::new(fixture.0.join("must-not-start.exe")),
            &settings,
            &replacement,
            &old,
            |_| true,
            || true
        )
        .await
        .unwrap());
        assert_eq!(read_copilot_settings(&settings).unwrap(), Some(raw));
        assert_eq!(read_value(&settings), None);
    }
}
use std::{fs, path::PathBuf, process::Stdio, time::Duration};
use tokio::process::Command;

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    fn command(&self, exe: &Path) -> Command {
        let mut command = Command::new(exe);
        let system_root = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let system32 = system_root.join("System32");
        command
            .env_clear()
            .env("SystemRoot", &system_root)
            .env("ComSpec", std::env::var_os("ComSpec").unwrap())
            .env(
                "PATH",
                std::env::join_paths([system32.as_path(), exe.parent().unwrap()]).unwrap(),
            )
            .env("GIT_CEILING_DIRECTORIES", &self.0)
            .env("CI", "true")
            .env("COPILOT_AUTO_UPDATE", "false")
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        for key in [
            "HOME",
            "USERPROFILE",
            "LOCALAPPDATA",
            "APPDATA",
            "COPILOT_HOME",
            "COPILOT_CACHE_HOME",
            "TEMP",
            "TMP",
            "GH_CONFIG_DIR",
        ] {
            let path = self.0.join(key);
            fs::create_dir_all(&path).unwrap();
            command.env(key, path);
        }
        command
    }

    async fn cli(&self, exe: &Path, args: &[&str]) -> Vec<u8> {
        let output = tokio::time::timeout(
            Duration::from_secs(15),
            self.command(exe)
                .args(["--no-auto-update", "--disable-client-telemetry"])
                .args(args)
                .output(),
        )
        .await
        .expect("fixture CLI deadline")
        .unwrap();
        assert!(
            output.status.success(),
            "fixture CLI {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn catalog(&self, directory: &str, name: &str) -> PathBuf {
        let root = self.0.join(directory);
        fs::create_dir_all(root.join(".github/plugin")).unwrap();
        fs::create_dir_all(root.join(PLUGIN_NAME)).unwrap();
        fs::write(root.join(".github/plugin/marketplace.json"), json!({
            "name": name, "owner": {"name": "WTA fixture"},
            "plugins": [{"name": PLUGIN_NAME, "description": "Inert", "version": "1.0.0", "source": format!("./{PLUGIN_NAME}")}]
        }).to_string()).unwrap();
        fs::write(
            root.join(PLUGIN_NAME).join("plugin.json"),
            json!({
                "name": PLUGIN_NAME, "description": "No hooks", "version": "1.0.0"
            })
            .to_string(),
        )
        .unwrap();
        root
    }
}

// Speak SDK v4 over the actual child pipes. Record each request before replying:
// the client tears down the process as soon as it receives the last response.
const MOCK_PROVIDER: &str = r#"
$ErrorActionPreference = 'Stop'
$reader = [IO.BinaryReader]::new([Console]::OpenStandardInput())
$writer = [Console]::OpenStandardOutput()
$utf8 = [Text.Encoding]::UTF8
$profileSettings = [IO.File]::ReadAllText($env:WTA_SETTINGS) | ConvertFrom-Json
$map = $profileSettings.extraKnownMarketplaces
while ($true) {
    $header = ''
    do { $header += $reader.ReadChar() } until ($header.EndsWith("`r`n`r`n"))
    $body = $utf8.GetString($reader.ReadBytes([int]$header.Split(':')[1]))
    [IO.File]::AppendAllText($env:WTA_REQUESTS, $body + "`n")
    $request = $body | ConvertFrom-Json
    $result = switch ($request.method) {
        'ping' { @{protocolVersion=4} }
        'user.settings.getPaths' { @{userSettings=$env:WTA_REPORTED_PATH} }
        'managedSettings.resolve' { @{resolved=@{settings=@{}}} }
        'user.settings.get' {
            if ($env:WTA_CASE -eq 'observation') { $map.other = $null }
            @{settings=@{extraKnownMarketplaces=@{value=$map}}}
        }
        'user.settings.update' {
            if ($env:WTA_CASE -eq 'stale') { @{applied=$false} }
            else {
                $map.'wt-local' = $request.params.value.'wt-local'
                [IO.File]::WriteAllText($env:WTA_SETTINGS, ($profileSettings | ConvertTo-Json -Depth 10))
                @{applied=$true; value=$map}
            }
        }
        'plugins.marketplaces.browse' { @{plugins=@(@{name='wt-agent-hooks'})} }
        'plugins.list' { @{plugins=@(@{name='wt-agent-hooks'; marketplace='wt-local';
            enabled=$profileSettings.enabledPlugins.'wt-agent-hooks@wt-local'})} }
        default { throw $request.method }
    }
    $reply = @{jsonrpc='2.0'; id=$request.id; result=$result} | ConvertTo-Json -Depth 10 -Compress
    $frame = $utf8.GetBytes("Content-Length: $($utf8.GetByteCount($reply))`r`n`r`n$reply")
    $writer.Write($frame, 0, $frame.Length)
    $writer.Flush()
}
# Ignore the provider switches appended by CopilotRpc."#;

async fn check_provider(case: &str, enabled: bool) {
    let fixture = Fixture(
        std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("wta-mock-{}", uuid::Uuid::new_v4())),
    );
    fs::create_dir(&fixture.0).unwrap();
    let settings = fixture.0.join("settings.json");
    let requests = fixture.0.join("requests.jsonl");
    let copied = matches!(case, "copied-opt-out" | "copied-unowned");
    let old = if copied {
        fixture.catalog("old", MARKETPLACE_NAME)
    } else {
        fixture.0.join("deleted")
    };
    let config = fixture.0.join("config.json");
    let copied_record = json!({"installedPlugins":[{"name":PLUGIN_NAME,"marketplace":MARKETPLACE_NAME,"enabled":false}]});
    if copied {
        fs::write(&config, copied_record.to_string()).unwrap();
    }
    let new = fixture.0.join("current");
    let mut expected = json!({
        "extraKnownMarketplaces": {
            "wt-local": {"source":{"source":"directory","path":old}, "lastUpdated":"fixture"},
            "other": {"source":{"source":"github","repo":"fixture/other"}}
        },
        "enabledPlugins": {"wt-agent-hooks@wt-local":enabled, "another@other":true}
    });
    fs::write(&settings, expected.to_string()).unwrap();
    let before = read_user_map(&settings).unwrap();
    let mut command =
        Command::new(which::which("pwsh.exe").unwrap_or_else(|_| "powershell.exe".into()));
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", MOCK_PROVIDER])
        .env("WTA_SETTINGS", &settings)
        .env("WTA_REQUESTS", &requests)
        .env("WTA_CASE", case)
        .env(
            "WTA_REPORTED_PATH",
            if case == "profile" {
                fixture.0.join("inactive.json")
            } else {
                settings.clone()
            },
        );
    let repaired = repair_with_provider(
        command,
        &settings,
        &new,
        &before,
        |path| case != "copied-unowned" && path == old,
        || true,
    )
    .await
    .unwrap();
    let should_repair = matches!(case, "apply" | "copied-opt-out");
    assert_eq!(repaired, should_repair, "{case}, enabled={enabled}");

    let calls: Vec<Value> = fs::read_to_string(requests)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let mut methods = vec!["ping", "user.settings.getPaths"];
    if case != "profile" {
        methods.extend(["managedSettings.resolve", "user.settings.get"]);
    }
    if should_repair || case == "stale" {
        methods.push("user.settings.update");
        let mut updated = before["wt-local"].clone();
        updated["source"]["path"] = json!(new);
        assert_eq!(
            calls[4]["params"],
            json!({
                "key":"extraKnownMarketplaces",
                "value":{"wt-local":updated},
                "ifFieldsMatch":{"wt-local":before["wt-local"]}
            })
        );
        if should_repair {
            methods.extend(["plugins.marketplaces.browse", "plugins.list"]);
            expected["extraKnownMarketplaces"]["wt-local"] = updated;
        }
    }
    assert_eq!(
        calls
            .iter()
            .map(|call| call["method"].as_str().unwrap())
            .collect::<Vec<_>>(),
        methods
    );
    assert_eq!(read_value(&settings), Some(expected));
    if copied {
        assert_eq!(read_value(&config), Some(copied_record));
    }
}

#[tokio::test]
async fn provider_updates_only_the_owned_entry_and_preserves_enablement() {
    for enabled in [true, false] {
        check_provider("apply", enabled).await;
    }
}

#[tokio::test]
async fn provider_repairs_owned_live_registration_without_touching_copied_opt_out() {
    for enabled in [true, false] {
        check_provider("copied-opt-out", enabled).await;
    }
    check_provider("copied-unowned", true).await;
}

#[tokio::test]
async fn provider_declining_a_stale_update_stops_repair() {
    check_provider("stale", true).await;
}

#[tokio::test]
async fn provider_profile_or_observation_mismatch_skips_update() {
    for case in ["profile", "observation"] {
        check_provider(case, true).await;
    }
}

#[test]
fn policy_allows_only_a_known_unrelated_default() {
    assert!(unmanaged(
        &json!({"resolved": {"settings": {"remoteControl": {}}}})
    ));
    for policy in [
        json!({}),
        json!({"resolved":{"settings":{"extraKnownMarketplaces":{}}}}),
        json!({"resolved":{"settings":{"enabledPlugins":{}}}}),
        json!({"resolved":{"settings":{},"failClosed":true}}),
        json!({"resolved":{"settings":{},"managedKeys":["extraKnownMarketplaces"]}}),
        json!({"resolved":{"settings":{},"policyHelperConfigured":true}}),
        json!({"resolved":{"settings":{}},"permissionsContext":{"failClosed":true}}),
    ] {
        assert!(!unmanaged(&policy));
    }
}

#[test]
fn browse_success_is_insufficient_without_unchanged_install_state() {
    let destination = Path::new(r"Q:\current\catalog");
    let row = json!({"name":PLUGIN_NAME,"marketplace":MARKETPLACE_NAME,"enabled":false});
    assert!(matching_plugin_state(
        &json!({"plugins":[&row]}),
        &json!(false),
        destination
    ));
    assert!(!matching_plugin_state(
        &json!({"plugins":[&row]}),
        &json!(true),
        destination
    ));
    assert!(!matching_plugin_state(
        &json!({"plugins":[]}),
        &json!(false),
        destination
    ));
    let mut wrong_source = row;
    wrong_source["rootPath"] = json!(r"Q:\older\catalog\wt-agent-hooks");
    assert!(!matching_plugin_state(
        &json!({"plugins":[wrong_source]}),
        &json!(false),
        destination
    ));
}

#[tokio::test]
async fn closing_master_lifetime_drops_a_stalled_repair() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    struct DropSignal(Arc<AtomicBool>);
    impl Drop for DropSignal {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let (lifetime, cancel) = tokio::sync::watch::channel(());
    let dropped = Arc::new(AtomicBool::new(false));
    let signal = DropSignal(dropped.clone());
    let (started, ready) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(until_cancelled(Some(cancel), async move {
        let _owned_provider = signal;
        started.send(()).unwrap();
        std::future::pending::<io::Result<bool>>().await
    }));
    ready.await.unwrap();
    drop(lifetime);
    assert!(!tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap());
    assert!(dropped.load(Ordering::SeqCst));
}

/// Run explicitly with an absolute release Copilot CLI executable path.
/// The test never changes the process environment or uses a real profile.
#[tokio::test]
#[ignore = "requires WTA_FIXTURE_COPILOT_EXE pointing at a release executable"]
async fn real_cli_migrates_a_deleted_catalog_and_preserves_plugin_state() {
    let exe = PathBuf::from(std::env::var_os("WTA_FIXTURE_COPILOT_EXE").unwrap());
    assert!(exe.is_absolute() && exe.is_file());
    for disabled in [false, true] {
        let fixture =
            Fixture(std::env::temp_dir().join(format!("wta-copilot-{}", uuid::Uuid::new_v4())));
        let old = fixture.catalog("a", MARKETPLACE_NAME);
        let new = fixture.catalog("b", MARKETPLACE_NAME);
        let sibling = fixture.catalog("c", "wta-unrelated");
        let settings = fixture.0.join("COPILOT_HOME/settings.json");
        let plugin = format!("{PLUGIN_NAME}@{MARKETPLACE_NAME}");
        for directory in [&old, &sibling] {
            fixture
                .cli(
                    &exe,
                    &["plugin", "marketplace", "add", directory.to_str().unwrap()],
                )
                .await;
        }
        fixture.cli(&exe, &["plugin", "install", &plugin]).await;
        if disabled {
            fixture.cli(&exe, &["plugin", "disable", &plugin]).await;
        }
        fs::rename(&old, fixture.0.join("removed")).unwrap();
        let before = read_user_map(&settings).unwrap();
        let unchanged = fs::read(&settings).unwrap();

        assert!(!repair_with_provider(
            fixture.command(&exe),
            &fixture.0.join("inactive/settings.json"),
            &new,
            &before,
            |_| panic!("different profile"),
            || true,
        )
        .await
        .unwrap());
        assert_eq!(fs::read(&settings).unwrap(), unchanged);

        assert!(
            repair_with_provider(
                fixture.command(&exe),
                &settings,
                &new,
                &before,
                |prior| prior == old,
                || true
            )
            .await
            .unwrap(),
            "repair of deleted A must complete"
        );

        let after = read_user_map(&settings).unwrap();
        assert_eq!(before["wta-unrelated"], after["wta-unrelated"]);
        assert_eq!(
            after[MARKETPLACE_NAME]["source"]["path"],
            new.to_str().unwrap()
        );
        let installed: Value =
            serde_json::from_slice(&fixture.cli(&exe, &["plugin", "list", "--json"]).await)
                .unwrap();
        assert!(installed.as_array().unwrap().iter().any(|entry| {
            entry["name"] == PLUGIN_NAME
                && entry["marketplace"] == MARKETPLACE_NAME
                && entry["enabled"].as_bool() == Some(!disabled)
        }));

        let bytes = fs::read(&settings).unwrap();
        assert!(!repair_with_provider(
            fixture.command(&exe),
            &settings,
            &new,
            &after,
            |_| panic!("already current"),
            || true
        )
        .await
        .unwrap());
        assert_eq!(fs::read(&settings).unwrap(), bytes);
    }
}
