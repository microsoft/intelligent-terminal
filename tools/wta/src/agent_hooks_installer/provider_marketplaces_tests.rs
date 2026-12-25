// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::*;
use std::fs;

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_json(path: &Path, value: Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, value.to_string()).unwrap();
}

fn catalog(root: &Path, kind: CliKind, name: &str, version: &str) {
    let marketplace = match kind {
        CliKind::Claude => {
            write_json(
                &root.join(r"wt-agent-hooks\.claude-plugin\plugin.json"),
                json!({"name":"wt-agent-hooks","version":version,"description":"No hooks"}),
            );
            (
                r".claude-plugin\marketplace.json",
                json!({"name":name,"owner":{"name":"Fixture"},"plugins":[{"name":"wt-agent-hooks","description":"No hooks","version":version,"source":"./wt-agent-hooks"}]}),
            )
        }
        CliKind::Codex => {
            write_json(
                &root.join(r"wt-agent-hooks\.codex-plugin\plugin.json"),
                json!({"name":"wt-agent-hooks","version":version,"description":"No hooks"}),
            );
            (
                r".agents\plugins\marketplace.json",
                json!({"name":name,"interface":{"displayName":"Fixture"},"plugins":[{"name":"wt-agent-hooks","source":{"source":"local","path":"./wt-agent-hooks"},"policy":{"installation":"AVAILABLE","authentication":"ON_INSTALL"}}]}),
            )
        }
        _ => unreachable!(),
    };
    write_json(&root.join(marketplace.0), marketplace.1);
}

fn fixture() -> Fixture {
    let root = std::env::current_exe()
        .unwrap()
        .with_file_name(format!("wta-marketplace-{}", uuid::Uuid::new_v4()));
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "profile",
    ] {
        fs::create_dir_all(root.join(key)).unwrap();
    }
    Fixture(root)
}

fn exe(key: &str) -> PathBuf {
    let exe = PathBuf::from(std::env::var_os(key).expect(key));
    assert!(exe.is_absolute() && exe.is_file());
    exe
}

async fn invoke(endpoint: &Endpoint<'_>, args: &[&str]) -> Vec<u8> {
    tokio::time::timeout(Duration::from_secs(20), run(endpoint, args))
        .await
        .unwrap_or_else(|_| panic!("timed out: {args:?}"))
        .unwrap_or_else(|e| panic!("provider rejected {args:?}: {e}"))
}

fn mock_provider(fixture: &Fixture, script: &str, case: &str) -> PathBuf {
    let command = fixture.0.join("provider.cmd");
    fs::write(
        &command,
        "@echo off\r\n\"%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"%~dp0provider.ps1\" %*\r\n",
    )
    .unwrap();
    fs::write(
        fixture.0.join("provider.ps1"),
        format!(
            "$ErrorActionPreference = 'Stop'\n$case = '{case}'\n\
             [Console]::InputEncoding = [Text.UTF8Encoding]::new($false)\n\
             [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)\n\
             function record($call) {{\n\
                 [IO.File]::AppendAllText(\"$PSScriptRoot\\calls.jsonl\", \
                    (($call | ConvertTo-Json -Depth 12 -Compress) + \"`n\"))\n\
             }}\n{script}"
        ),
    )
    .unwrap();
    command
}

fn mock_calls(fixture: &Fixture) -> Vec<Value> {
    fs::read_to_string(fixture.0.join("calls.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

const MOCK_CLAUDE: &str = r#"
$settingsPath = "$env:CLAUDE_CONFIG_DIR\settings.json"
$registryPath = "$env:CLAUDE_CONFIG_DIR\plugins\known_marketplaces.json"
$registration = 'wt-local'
$settings = [IO.File]::ReadAllText($settingsPath) | ConvertFrom-Json
$registry = [IO.File]::ReadAllText($registryPath) | ConvertFrom-Json
record @{args=$args}
switch ($args[2]) {
    'list' {
        $source = $registry.$registration.source.path
        $row = @{name=$registration; source='directory'; path=$source; installLocation=$source}
        $rows = @($row)
        if ($case -eq 'ambiguous') { $rows += $row }
        [Console]::WriteLine((ConvertTo-Json -InputObject $rows -Compress))
    }
    'add' {
        $settings.extraKnownMarketplaces.$registration.source.path = $args[3]
        if ($case -eq 'readback') { $settings.enabledPlugins.'wt-agent-hooks@wt-local' = $true }
        $registry.$registration.source.path = $args[3]
        [IO.File]::WriteAllText($settingsPath, (ConvertTo-Json -InputObject $settings -Depth 10))
        [IO.File]::WriteAllText($registryPath, (ConvertTo-Json -InputObject $registry -Depth 10))
    }
    default { throw "unexpected command: $args" }
}
"#;

#[tokio::test]
async fn mock_claude_repairs_only_an_unambiguous_unchanged_registration() {
    let list = json!({"args":["plugin", "marketplace", "list", "--json"]});
    for case in ["changed", "ambiguous", "readback", "apply"] {
        let fixture = fixture();
        let profile = fixture.0.join("profile");
        let prior = fixture.0.join("old");
        let target = fixture.0.join("new");
        let sibling = fixture.0.join("sibling");
        let settings_path = profile.join("settings.json");
        let registry_path = profile.join(r"plugins\known_marketplaces.json");
        let installed_path = profile.join(r"plugins\installed_plugins.json");
        let mut registry = json!({
            "wt-local":{"source":{"source":"directory","path":prior}},
            "sibling":{"source":{"source":"directory","path":sibling}},
        });
        let mut expected = json!({
            "extraKnownMarketplaces": registry,
            "enabledPlugins":{"wt-agent-hooks@wt-local":false,"other@sibling":true},
        });
        let installed =
            json!({"version":2,"plugins":{"wt-agent-hooks@wt-local":[{"version":"1.0.0"}]}});
        write_json(&settings_path, expected.clone());
        write_json(&registry_path, registry.clone());
        write_json(&installed_path, installed.clone());
        if case == "changed" {
            expected["extraKnownMarketplaces"]["wt-local"]["source"]["path"] = json!(sibling);
        }
        let endpoint = Endpoint {
            exe: &mock_provider(&fixture, MOCK_CLAUDE, case),
            cwd: &fixture.0,
            profile: &profile,
            kind: CliKind::Claude,
            fixture: Some(&fixture.0),
        };
        let result = tokio::time::timeout(
            Duration::from_secs(30),
            refresh_claude(
                &endpoint,
                &target,
                &prior,
                || {
                    if case == "changed" {
                        write_json(&settings_path, expected.clone());
                    }
                    true
                },
                || true,
            ),
        )
        .await
        .unwrap();
        let mut calls = vec![list.clone()];
        match case {
            "changed" => assert!(!result.unwrap()),
            "ambiguous" => assert!(result.is_err()),
            _ => {
                calls.push(
                    json!({"args":["plugin", "marketplace", "add", target, "--scope", "user"]}),
                );
                calls.push(list.clone());
                registry["wt-local"]["source"]["path"] = json!(target);
                expected["extraKnownMarketplaces"]["wt-local"]["source"]["path"] = json!(target);
                if case == "readback" {
                    assert!(result.is_err());
                    expected["enabledPlugins"]["wt-agent-hooks@wt-local"] = json!(true);
                } else {
                    assert!(result.unwrap());
                }
            }
        }
        assert_eq!(mock_calls(&fixture), calls, "{case}");
        assert_eq!(read_value(&settings_path), Some(expected), "{case}");
        assert_eq!(read_value(&registry_path), Some(registry), "{case}");
        assert_eq!(read_value(&installed_path), Some(installed), "{case}");
    }
}

const MOCK_CODEX: &str = r#"
$configPath = "$env:CODEX_HOME\mock-config.json"
$config = [IO.File]::ReadAllText($configPath) | ConvertFrom-Json
if ($args[0] -eq 'plugin') {
    record @{method='marketplace list'; args=$args}
    [Console]::WriteLine("wt-local " + $config.marketplaces.'wt-local'.source)
    exit
}
if (($args -join ' ') -ne 'app-server --listen stdio://') { throw "unexpected command: $args" }
$version = 'fixture-v1'
while ($line = [Console]::ReadLine()) {
    $request = ConvertFrom-Json $line
    record $request
    if ($request.method -eq 'initialized') { continue }
    if ($request.method -eq 'config/value/write' -and $request.params.expectedVersion -cne $version) {
        [Console]::WriteLine((@{id=$request.id; error=@{code=-32000; message='stale version'}} | ConvertTo-Json -Compress))
        continue
    }
    $result = switch ($request.method) {
        'initialize' { @{codexHome=$env:CODEX_HOME} }
        'config/read' {
            $layer = @{name=@{type='user'; file="$env:CODEX_HOME\config.toml"}; version=$version; config=$config}
            $layers = @($layer)
            if ($case -eq 'ambiguous') { $layers += $layer }
            @{layers=$layers}
        }
        'plugin/read' {
            if ($case -eq 'stale') { $version = 'fixture-concurrent' }
            @{plugin=@{name='wt-agent-hooks'}}
        }
        'config/value/write' {
            $config.marketplaces.'wt-local'.source = $request.params.value
            if ($case -eq 'readback') { $config.plugins.'wt-agent-hooks@wt-local'.enabled = $false }
            [IO.File]::WriteAllText($configPath, (ConvertTo-Json -InputObject $config -Depth 10))
            $version = 'fixture-v2'
            @{status='ok'; filePath="$env:CODEX_HOME\config.toml"}
        }
        default { throw $request.method }
    }
    [Console]::WriteLine((@{id=$request.id; result=$result} | ConvertTo-Json -Depth 12 -Compress))
}
"#;

#[tokio::test]
async fn mock_codex_repairs_only_the_observed_user_config_version() {
    for case in ["changed", "ambiguous", "stale", "readback", "apply"] {
        let fixture = fixture();
        let profile = fixture.0.join("profile");
        let prior = fixture.0.join("old");
        let target = fixture.0.join("new");
        let config = profile.join("mock-config.json");
        let mut expected = json!({
            "marketplaces":{
                "wt-local":{"source_type":"local","source":prior},
                "sibling":{"source_type":"local","source":fixture.0.join("sibling")},
            },
            "plugins":{"wt-agent-hooks@wt-local":{"enabled":true},"other@sibling":{"enabled":false}},
        });
        write_json(&config, expected.clone());
        let endpoint = Endpoint {
            exe: &mock_provider(&fixture, MOCK_CODEX, case),
            cwd: &fixture.0,
            profile: &profile,
            kind: CliKind::Codex,
            fixture: Some(&fixture.0),
        };
        let result = tokio::time::timeout(
            Duration::from_secs(30),
            refresh_codex(&endpoint, &target, &prior, || case != "changed"),
        )
        .await
        .unwrap();
        let calls = mock_calls(&fixture);
        let mut methods = vec!["initialize", "initialized", "config/read"];
        if case != "ambiguous" {
            methods.push("plugin/read");
            assert_eq!(
                calls[3]["params"],
                json!({"marketplacePath":target.join(r".agents\plugins\marketplace.json"),
                       "pluginName":PLUGIN_NAME})
            );
        }
        match case {
            "changed" | "ambiguous" => assert!(!result.unwrap()),
            _ => {
                methods.push("config/value/write");
                assert_eq!(
                    calls[4]["params"],
                    json!({"keyPath":"marketplaces.wt-local.source","value":target,
                           "mergeStrategy":"replace","expectedVersion":"fixture-v1"})
                );
                if case == "stale" {
                    assert!(result.is_err());
                } else {
                    methods.extend(["config/read", "marketplace list"]);
                    assert_eq!(calls[6]["args"], json!(["plugin", "marketplace", "list"]));
                    expected["marketplaces"]["wt-local"]["source"] = json!(target);
                    if case == "readback" {
                        assert!(result.is_err());
                        expected["plugins"]["wt-agent-hooks@wt-local"]["enabled"] = json!(false);
                    } else {
                        assert!(result.unwrap());
                    }
                }
            }
        }
        assert_eq!(
            calls
                .iter()
                .map(|call| call["method"].as_str().unwrap())
                .collect::<Vec<_>>(),
            methods,
            "{case}"
        );
        assert_eq!(read_value(&config), Some(expected), "{case}");
    }
}

#[test]
fn only_missing_or_older_owned_claude_staging_needs_repair() {
    let fixture = fixture();
    let old = fixture.0.join(r"hook-bundle-staging\claude");
    let fallback = fixture.0.join("hook-bundle-fallback").join("claude");
    let owned = [old.clone(), fallback.clone()];
    let destination = fixture.0.join("B");
    let eligible = |source: &Path| retired_source(CliKind::Claude, source, &owned, &destination);
    catalog(&destination, CliKind::Claude, MARKETPLACE_NAME, "1.10.0");
    assert!(eligible(&old));
    assert!(eligible(&fallback));
    let custom = old.join("custom");
    catalog(&custom, CliKind::Claude, MARKETPLACE_NAME, "1.0.0");
    assert!(!eligible(&custom));
    for (version, expected) in [
        ("1.9.0", true),
        ("1.10.0", false),
        ("1.11.0", false),
        ("1.0", false),
        ("1.01.0", false),
    ] {
        catalog(&old, CliKind::Claude, MARKETPLACE_NAME, version);
        assert_eq!(eligible(&old), expected, "{version}");
    }
    catalog(&old, CliKind::Claude, "custom", "1.0.0");
    assert!(!eligible(&old));
    catalog(&old, CliKind::Claude, MARKETPLACE_NAME, "1.0.0");
    let plugin = bundle_manifest_path(CliKind::Claude, &old);
    write_json(&plugin, json!({"name":PLUGIN_NAME,"version":"1.0.1"}));
    assert!(!eligible(&old));
    write_json(&plugin, json!({"name":"custom","version":"1.0.0"}));
    assert!(!eligible(&old));
    fs::remove_file(plugin).unwrap();
    assert!(!eligible(&old));
    catalog(&old, CliKind::Claude, MARKETPLACE_NAME, "1.0.0");
    fs::write(old.join(CLAUDE_MARKETPLACE), "{").unwrap();
    assert!(!eligible(&old));
    catalog(&destination, CliKind::Claude, MARKETPLACE_NAME, "bad");
    assert!(!eligible(&fallback));
}

#[test]
fn current_and_unowned_sources_do_not_enter_repair() {
    let destination = Path::new(r"Q:\protected\B");
    assert!(!is_stale(destination, destination, |_| panic!(
        "already current"
    )));
    assert!(!is_stale(Path::new(r"Q:\custom\A"), destination, |_| false));
    assert!(is_stale(Path::new(r"Q:\owned\staged"), destination, |_| {
        true
    }));
}

#[test]
fn only_absent_profile_overrides_use_the_default() {
    let home = Path::new(r"Q:\home");
    for name in [".claude", ".codex"] {
        assert_eq!(
            selected_profile(None, Some(home), name),
            Some(home.join(name))
        );
        for invalid in ["", "relative"] {
            assert_eq!(
                selected_profile(Some(std::ffi::OsStr::new(invalid)), Some(home), name),
                None
            );
        }
    }
}

#[test]
fn alternate_profiles_use_their_own_opt_outs_and_registry() {
    let fixture = fixture();
    let selected = fixture.0.join("profile");
    let default_claude = fixture.0.join(".claude");
    let default_codex = fixture.0.join(".codex");
    let a = fixture.0.join("A");
    let b = fixture.0.join("B");
    fs::create_dir_all(&b).unwrap();
    for (profile, source, enabled) in [(&default_claude, &a, false), (&selected, &b, true)] {
        write_json(
            &profile.join("settings.json"),
            json!({"enabledPlugins":{"wt-agent-hooks@wt-local":enabled}}),
        );
        write_json(
            &profile.join(r"plugins\known_marketplaces.json"),
            json!({
                "wt-local":{"source":{"source":"directory","path":source}}
            }),
        );
    }
    let active = selected_profile(Some(selected.as_os_str()), Some(&fixture.0), ".claude").unwrap();
    let disabled = |settings: &Value| {
        settings["enabledPlugins"]["wt-agent-hooks@wt-local"].as_bool() == Some(false)
    };
    assert!(super::super::protect_hook_setting(
        &default_claude.join("settings.json"),
        disabled
    ));
    assert!(!super::super::protect_hook_setting(
        &active.join("settings.json"),
        disabled
    ));
    assert_eq!(
        super::super::claude_marketplace_info_at(&active)
            .path
            .as_deref(),
        b.to_str()
    );

    fs::create_dir_all(&default_codex).unwrap();
    fs::write(
        default_codex.join("config.toml"),
        "[plugins.\"wt-agent-hooks@wt-local\"]\nenabled = false\n",
    )
    .unwrap();
    fs::write(
        selected.join("config.toml"),
        "[plugins.\"wt-agent-hooks@wt-local\"]\nenabled = true\n",
    )
    .unwrap();
    let active = selected_profile(Some(selected.as_os_str()), Some(&fixture.0), ".codex").unwrap();
    assert_eq!(
        super::super::codex_restore::user_enabled(&default_codex.join("config.toml")),
        Ok(Some(false))
    );
    assert_eq!(
        super::super::codex_restore::user_enabled(&active.join("config.toml")),
        Ok(Some(true))
    );
}

#[tokio::test]
#[ignore = "requires a native Claude CLI at WTA_FIXTURE_CLAUDE_EXE"]
async fn real_claude_repairs_existing_staging_and_missing_package() {
    let exe = exe("WTA_FIXTURE_CLAUDE_EXE");
    for missing in [false, true] {
        let fixture = fixture();
        let profile = fixture.0.join("profile");
        let a = fixture.0.join(r"hook-bundle-staging\claude");
        let b = fixture.0.join("B");
        let eligible = || {
            is_stale(&a, &b, |source| {
                retired_source(CliKind::Claude, source, std::slice::from_ref(&a), &b)
            })
        };
        let sibling = fixture.0.join("sibling");
        for (root, name, version) in [
            (&a, MARKETPLACE_NAME, "1.0.0"),
            (&b, MARKETPLACE_NAME, "2.0.0"),
            (&sibling, "sibling", "1.0.0"),
        ] {
            catalog(root, CliKind::Claude, name, version);
        }
        let endpoint = Endpoint {
            exe: &exe,
            cwd: &fixture.0,
            profile: &profile,
            kind: CliKind::Claude,
            fixture: Some(&fixture.0),
        };
        for root in [&a, &sibling] {
            invoke(
                &endpoint,
                &[
                    "plugin",
                    "marketplace",
                    "add",
                    root.to_str().unwrap(),
                    "--scope",
                    "user",
                ],
            )
            .await;
        }
        invoke(
            &endpoint,
            &[
                "plugin",
                "install",
                "wt-agent-hooks@wt-local",
                "--scope",
                "user",
            ],
        )
        .await;
        if missing {
            invoke(
                &endpoint,
                &[
                    "plugin",
                    "disable",
                    "wt-agent-hooks@wt-local",
                    "--scope",
                    "user",
                ],
            )
            .await;
            fs::rename(&a, fixture.0.join("removed")).unwrap();
        }
        assert!(eligible());
        // Simulate a concurrent registry replacement during the provider query.
        let registry = profile.join(r"plugins\known_marketplaces.json");
        let moved = fixture.0.join("saved-registry");
        let initial = fs::read(profile.join("settings.json")).unwrap();
        let changed = refresh_claude(
            &endpoint,
            &b,
            &a,
            || {
                fs::rename(&registry, &moved).unwrap();
                true
            },
            eligible,
        )
        .await
        .unwrap();
        assert!(!changed);
        assert_eq!(fs::read(profile.join("settings.json")).unwrap(), initial);
        fs::rename(&moved, &registry).unwrap();
        if !missing {
            let changed = refresh_claude(
                &endpoint,
                &b,
                &a,
                || {
                    catalog(&a, CliKind::Claude, MARKETPLACE_NAME, "2.0.0");
                    true
                },
                eligible,
            )
            .await
            .unwrap();
            assert!(!changed);
            assert_eq!(fs::read(profile.join("settings.json")).unwrap(), initial);
            catalog(&a, CliKind::Claude, MARKETPLACE_NAME, "1.0.0");
        }
        assert!(tokio::time::timeout(
            DEADLINE,
            refresh_claude(&endpoint, &b, &a, || true, eligible)
        )
        .await
        .unwrap()
        .unwrap());
        let rows: Vec<Value> =
            serde_json::from_slice(&invoke(&endpoint, &["plugin", "list", "--json"]).await)
                .unwrap();
        assert!(rows.iter().any(|row| row["id"] == "wt-agent-hooks@wt-local"
            && row["version"] == "1.0.0"
            && row["enabled"] == !missing));
        assert!(!is_stale(
            &read_source(CliKind::Claude, &profile).unwrap(),
            &b,
            |_| panic!("current")
        ));
        assert_eq!(
            read_value(&profile.join("settings.json")).unwrap()["extraKnownMarketplaces"]
                ["sibling"]["source"]["path"],
            sibling.to_str().unwrap()
        );
    }
}

#[tokio::test]
#[ignore = "requires a native Codex CLI at WTA_FIXTURE_CODEX_EXE"]
async fn real_codex_cas_repairs_existing_staging_and_missing_package() {
    let exe = exe("WTA_FIXTURE_CODEX_EXE");
    for missing in [false, true] {
        let fixture = fixture();
        let profile = fixture.0.join("profile");
        let a = fixture.0.join("A");
        let b = fixture.0.join("B");
        let sibling = fixture.0.join("sibling");
        for (root, name, version) in [
            (&a, MARKETPLACE_NAME, "1.0.0"),
            (&b, MARKETPLACE_NAME, "2.0.0"),
            (&sibling, "sibling", "1.0.0"),
        ] {
            catalog(root, CliKind::Codex, name, version);
        }
        let endpoint = Endpoint {
            exe: &exe,
            cwd: &fixture.0,
            profile: &profile,
            kind: CliKind::Codex,
            fixture: Some(&fixture.0),
        };
        for root in [&a, &sibling] {
            invoke(
                &endpoint,
                &["plugin", "marketplace", "add", root.to_str().unwrap()],
            )
            .await;
        }
        invoke(&endpoint, &["plugin", "add", "wt-agent-hooks@wt-local"]).await;
        let file = profile.join("config.toml");
        let before = fs::read(&file).unwrap();
        let mut rpc = CodexRpc::connect(&endpoint).await.unwrap();
        assert!(rpc
            .call(
                "config/value/write",
                json!({
                    "keyPath":"marketplaces.wt-local.source","mergeStrategy":"replace",
                    "value":b,"expectedVersion":"stale-fixture-version"
                })
            )
            .await
            .is_err());
        assert_eq!(before, fs::read(&file).unwrap());
        if missing {
            let layers = rpc
                .call("config/read", json!({"includeLayers":true}))
                .await
                .unwrap();
            let layer = codex_user_layer(&layers, &file).unwrap();
            let reply = rpc.call("config/value/write", json!({
                "keyPath":"plugins.\"wt-agent-hooks@wt-local\".enabled","mergeStrategy":"replace",
                "value":false,"expectedVersion":layer["version"]
            })).await.unwrap();
            assert_eq!(reply["status"], "ok");
            fs::rename(&a, fixture.0.join("removed")).unwrap();
        }
        drop(rpc);
        assert!(
            tokio::time::timeout(DEADLINE, refresh_codex(&endpoint, &b, &a, || true))
                .await
                .unwrap()
                .unwrap()
        );
        let rows: Value = serde_json::from_slice(
            &invoke(
                &endpoint,
                &["plugin", "list", "--marketplace", "wt-local", "--json"],
            )
            .await,
        )
        .unwrap();
        assert!(rows["installed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["pluginId"] == "wt-agent-hooks@wt-local"
                && row["version"] == "1.0.0"
                && row["enabled"] == !missing));
        assert!(!is_stale(
            &read_source(CliKind::Codex, &profile).unwrap(),
            &b,
            |_| panic!("current")
        ));
        let config = read_codex_config(&file).unwrap();
        let other = config["marketplaces"]["sibling"]["source"]
            .as_str()
            .unwrap();
        assert!(paths_equivalent(Path::new(other), &sibling));
    }
}
