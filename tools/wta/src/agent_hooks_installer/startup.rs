// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! A successful CLI verification can suppress a redundant *startup* probe.
//! A stamp can never authorize a mutation or become a user-visible status row.

use std::io::{ErrorKind, Write};
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};

use super::*;

// Some providers have state outside their published files (including npm
// shims). Revalidate periodically even if every observed input is unchanged.
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

pub(crate) fn reconcile() -> Result<(), String> {
    let _guard = acquire_hook_mutation_mutex()?;
    let home = home_dir().ok_or("no home directory for hook reconciliation")?;
    let cache = crate::runtime_paths::intelligent_terminal_local_root();
    for &cli in CliKind::ALL {
        let (true, Some(binary)) = locate_binary(cli) else {
            continue;
        };
        if preserve_hook_config(cli, &home) {
            continue;
        }
        let capture = || {
            let config_var = match cli {
                CliKind::Copilot => "COPILOT_HOME",
                CliKind::Claude => "CLAUDE_CONFIG_DIR",
                CliKind::Codex => "CODEX_HOME",
                CliKind::Gemini => "GEMINI_CLI_HOME",
                CliKind::Antigravity | CliKind::OpenCode => return None,
            };
            Stamp::capture(
                cli,
                &home,
                Path::new(&binary),
                &bundle::resolve_cli_dir(cli)?,
                cache.as_deref()?,
                std::env::var_os(config_var).as_deref().map(Path::new),
            )
        };
        let mut stamp = capture();
        if stamp.as_ref().is_some_and(|s| s.current(SystemTime::now())) {
            tracing::info!(target: "agent_hooks", cli = cli.name(), "startup hook verification reused");
            continue;
        }

        // Verify just this CLI after repairs, not every other healthy provider.
        let scope = CliScope::One(cli);
        let probe = || probe_scope(scope, ProbeMode::Startup);
        let outcome = reconcile_locked(scope, probe(), || {
            stamp = capture();
            probe()
        });
        if !outcome.succeeded() {
            for failure in outcome.spawn_failures {
                tracing::warn!(target: "agent_hooks", cli = failure.cli, reason = %failure.reason, "hook reconciliation command failed");
            }
            for missing in outcome.missing {
                tracing::warn!(target: "agent_hooks", cli = missing, "hooks remain incomplete or stale after reconciliation");
            }
            continue;
        }
        // A plugin manager or user may have changed the inputs during the probe.
        if let Some(stamp) = stamp {
            if outcome
                .status
                .clis
                .iter()
                .any(|row| stamp.verified(cli, row))
                && capture().as_ref() == Some(&stamp)
            {
                if let Err(error) = stamp.store() {
                    tracing::debug!(target: "agent_hooks", cli = cli.name(), kind = ?error.kind(), "could not cache startup verification");
                }
            }
        }
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    digest: [u8; 32],
    version: String,
    binary: PathBuf,
    registration: PathBuf,
}

impl Stamp {
    fn capture(
        cli: CliKind,
        home: &Path,
        binary: &Path,
        bundle: &Path,
        cache: &Path,
        config_root: Option<&Path>,
    ) -> Option<Self> {
        // Do not guess the active installation layout. OpenCode must check its
        // CLI API variant; Antigravity already checks its local files directly.
        let (default_root, marketplace) = match cli {
            CliKind::Copilot => (home.join(".copilot"), ".github/plugin/marketplace.json"),
            CliKind::Claude => (home.join(".claude"), ".claude-plugin/marketplace.json"),
            CliKind::Codex => (home.join(".codex"), ".agents/plugins/marketplace.json"),
            CliKind::Gemini => (home.to_owned(), ""),
            CliKind::Antigravity | CliKind::OpenCode => return None,
        };
        if !home.is_absolute()
            || !binary.is_absolute()
            || !bundle.is_absolute()
            || config_root.is_some_and(|root| {
                !root.as_os_str().is_empty() && !paths_equivalent(root, &default_root)
            })
        {
            return None;
        }
        let mut key = Sha256::new();
        key.update(b"hook-startup-v1");
        // Only file identities and metadata enter the stamp. Never persist
        // config contents, local paths, environment values or CLI output.
        let mut file = |path: &Path, required: bool| -> Option<()> {
            let bytes = path.as_os_str().as_encoded_bytes();
            key.update((bytes.len() as u64).to_le_bytes());
            key.update(bytes);
            match fs::metadata(path) {
                Ok(metadata) if metadata.is_file() => {
                    key.update([1]);
                    key.update(metadata.len().to_le_bytes());
                    let mtime = metadata
                        .modified()
                        .ok()?
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .ok()?;
                    key.update(mtime.as_nanos().to_le_bytes());
                }
                Err(e) if !required && e.kind() == ErrorKind::NotFound => key.update([0]),
                _ => return None,
            }
            Some(())
        };
        file(&std::env::current_exe().ok()?, true)?;
        file(binary, true)?;
        let registration = expected_registration_dir(cli, bundle);
        let manifest = bundle_manifest_path(cli, bundle);
        let version = read_version_field(&manifest)?.to_string();
        file(&manifest, true)?;
        if cli != CliKind::Gemini {
            file(&registration.join(marketplace), true)?;
            file(
                &registration.join(PLUGIN_NAME).join("hooks/hooks.json"),
                true,
            )?;
            if registration != bundle {
                file(&bundle_manifest_path(cli, &registration), true)?;
                file(&bundle.join(marketplace), true)?;
                file(&bundle.join(PLUGIN_NAME).join("hooks/hooks.json"), true)?;
            }
        }
        match cli {
            CliKind::Copilot => {
                // Only reuse an explicitly enabled, live directory registration.
                // Legacy copied installs still require the CLI's own verdict.
                let settings = default_root.join("settings.json");
                file(&settings, true)?;
                file(&default_root.join("config.json"), false)?;
                let value = read_hook_config(&settings).ok()??;
                let enabled =
                    value["enabledPlugins"][format!("{PLUGIN_NAME}@{MARKETPLACE_NAME}")].as_bool();
                let source = copilot_marketplace_from_settings(&value).path?;
                if enabled != Some(true) || !paths_equivalent(Path::new(&source), bundle) {
                    return None;
                }
            }
            CliKind::Claude | CliKind::Codex => {
                let (installed, descriptor) = if cli == CliKind::Claude {
                    file(&default_root.join("settings.json"), true)?;
                    file(&default_root.join("plugins/known_marketplaces.json"), true)?;
                    file(&default_root.join("plugins/installed_plugins.json"), true)?;
                    (claude_plugin_cache_dir(home), ".claude-plugin/plugin.json")
                } else {
                    file(&default_root.join("config.toml"), true)?;
                    (codex_plugin_cache_dir(home), ".codex-plugin/plugin.json")
                };
                let installed = installed.join(&version);
                if installed.join(".orphaned_at").try_exists().ok()? {
                    return None;
                }
                file(&installed.join(descriptor), true)?;
                file(&installed.join("hooks/hooks.json"), true)?;
            }
            CliKind::Gemini => {
                let installed = gemini_extension_dir(home);
                file(&bundle.join("hooks/hooks.json"), true)?;
                file(&installed.join("gemini-extension.json"), true)?;
                file(&installed.join("hooks/hooks.json"), true)?;
                file(&installed.join(".gemini-extension-install.json"), true)?;
                file(
                    &home.join(".gemini/extensions/extension-enablement.json"),
                    false,
                )?;
                file(&home.join(".gemini/settings.json"), false)?;
            }
            CliKind::Antigravity | CliKind::OpenCode => return None,
        }
        key.update(version.as_bytes());
        Some(Self {
            path: cache
                .join("hook-verification")
                .join(format!("{}.stamp", cli.name())),
            digest: key.finalize().into(),
            version,
            binary: binary.to_owned(),
            registration,
        })
    }

    fn verified(&self, cli: CliKind, row: &CliStatus) -> bool {
        row.name == cli.name()
            && row.binary_path.as_deref().map(Path::new) == Some(&self.binary)
            && row.installed_version.as_ref() == Some(&self.version)
            && row.bundle_version.as_ref() == Some(&self.version)
            && row.marketplace_path.is_some()
            && decide_install_action(cli, row, Some(&self.registration)) == InstallAction::Skip
    }

    fn current(&self, now: SystemTime) -> bool {
        let Ok(meta) = fs::symlink_metadata(&self.path) else {
            return false;
        };
        meta.is_file()
            && meta.len() == self.digest.len() as u64
            && meta
                .modified()
                .ok()
                .and_then(|time| now.duration_since(time).ok())
                .is_some_and(|age| age < MAX_AGE)
            && fs::read(&self.path).is_ok_and(|value| value == self.digest)
    }

    fn store(&self) -> std::io::Result<()> {
        fs::create_dir_all(self.path.parent().ok_or(ErrorKind::InvalidInput)?)?;
        // Serialized by the existing mutation mutex. A crash or partial write
        // is a cache miss, and create_new never writes through an existing link.
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        fs::File::create_new(&self.path)?.write_all(&self.digest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        home: PathBuf,
        binary: PathBuf,
        bundle: PathBuf,
        cache: PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.home);
        }
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    impl Fixture {
        fn new(cli: CliKind) -> Self {
            let home = super::super::tests::unique_dir("startup-verification");
            let bundle = home.join("bundle").join(cli.dir_name());
            let binary = home.join("bin").join(cli.executable());
            let cache = home.join("cache");
            write(&binary, "fixture");
            copy_dir_recursive(
                &Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("wt-agent-hooks")
                    .join(cli.dir_name()),
                &bundle,
            )
            .unwrap();
            let fixture = Self {
                home,
                binary,
                bundle,
                cache,
            };
            if cli == CliKind::Copilot {
                fixture.register(&fixture.bundle, true);
            }
            fixture
        }

        fn register(&self, dir: &Path, enabled: bool) {
            let value = serde_json::json!({
                "enabledPlugins": {"wt-agent-hooks@wt-local": enabled},
                "extraKnownMarketplaces": {"wt-local": {"source": {"source":"directory", "path":dir}}}
            });
            write(
                &self.home.join(".copilot/settings.json"),
                &value.to_string(),
            );
        }

        fn capture(&self, cli: CliKind) -> Option<Stamp> {
            Stamp::capture(
                cli,
                &self.home,
                &self.binary,
                &self.bundle,
                &self.cache,
                None,
            )
        }
    }

    #[test]
    fn only_authoritative_current_success_is_reusable() {
        let cli = CliKind::Copilot;
        let f = Fixture::new(cli);
        let stamp = f.capture(cli).unwrap();
        let ok = CliStatus {
            binary_path: Some(f.binary.display().to_string()),
            marketplace_path: Some(f.bundle.display().to_string()),
            installed_version: Some(stamp.version.clone()),
            bundle_version: Some(stamp.version.clone()),
            ..super::super::tests::installed_status(cli.name())
        };
        assert!(stamp.verified(cli, &ok));
        for invalid in [
            CliStatus {
                plugin_enabled: false,
                ..ok.clone()
            },
            CliStatus {
                detection_fallback: Some("fs"),
                ..ok.clone()
            },
            CliStatus {
                marketplace_path: Some(f.home.display().to_string()),
                ..ok.clone()
            },
            CliStatus {
                installed_version: None,
                ..ok.clone()
            },
            CliStatus {
                bundle_version: Some("99.0.0".into()),
                ..ok.clone()
            },
            CliStatus {
                binary_path: None,
                ..ok.clone()
            },
        ] {
            assert!(!stamp.verified(cli, &invalid));
        }
    }

    #[test]
    fn receipt_is_bounded_expires_and_does_not_slide_on_read() {
        let f = Fixture::new(CliKind::Copilot);
        let stamp = f.capture(CliKind::Copilot).unwrap();
        assert!(!stamp.current(SystemTime::now()));
        stamp.store().unwrap();
        let meta = fs::metadata(&stamp.path).unwrap();
        let written = meta.modified().unwrap();
        assert_eq!(meta.len(), 32);
        assert!(stamp.current(written));
        assert!(stamp.current(written + MAX_AGE / 2));
        assert!(!stamp.current(written + MAX_AGE));
        assert!(!stamp.current(written - Duration::from_secs(1)));
        assert_eq!(
            fs::metadata(&stamp.path).unwrap().modified().unwrap(),
            written
        );
        fs::write(&stamp.path, b"partial").unwrap();
        assert!(!stamp.current(SystemTime::now()));
        fs::write(&stamp.path, [0; 32]).unwrap();
        assert!(!stamp.current(SystemTime::now()));
    }

    #[test]
    fn live_copilot_changes_require_new_verification() {
        let cli = CliKind::Copilot;
        let f = Fixture::new(cli);
        let initial = f.capture(cli).unwrap();
        initial.store().unwrap();
        assert!(f.capture(cli).unwrap().current(SystemTime::now()));
        assert!(Stamp::capture(
            cli,
            &f.home,
            &f.binary,
            &f.bundle,
            &f.cache,
            Some(&f.home.join("other"))
        )
        .is_none());
        f.register(&f.bundle, false);
        assert!(f.capture(cli).is_none());
        f.register(&f.home, true);
        assert!(f.capture(cli).is_none());
        write(&f.home.join(".copilot/settings.json"), "{");
        assert!(f.capture(cli).is_none());
        f.register(&f.bundle, true);
        let registered = f.capture(cli).unwrap();
        write(&f.binary, "changed CLI");
        let upgraded = f.capture(cli).unwrap();
        assert!(upgraded != registered);
        write(&f.home.join(".copilot/config.json"), "{}");
        let changed = f.capture(cli).unwrap();
        assert!(changed != upgraded);
        write(
            &bundle_manifest_path(cli, &f.bundle),
            r#"{"version":"99.0.0"}"#,
        );
        assert!(f.capture(cli).unwrap() != changed);
        fs::remove_file(f.bundle.join("wt-agent-hooks/hooks/hooks.json")).unwrap();
        assert!(f.capture(cli).is_none());
    }

    #[test]
    fn copied_plugins_require_the_installed_payload_and_provider_records() {
        for cli in [CliKind::Claude, CliKind::Codex, CliKind::Gemini] {
            let f = Fixture::new(cli);
            let version = read_version_field(&bundle_manifest_path(cli, &f.bundle))
                .unwrap()
                .to_string();
            let installed = match cli {
                CliKind::Claude => {
                    for name in [
                        "settings.json",
                        "plugins/known_marketplaces.json",
                        "plugins/installed_plugins.json",
                    ] {
                        write(&f.home.join(".claude").join(name), "{}");
                    }
                    claude_plugin_cache_dir(&f.home).join(&version)
                }
                CliKind::Codex => {
                    write(&f.home.join(".codex/config.toml"), "");
                    codex_plugin_cache_dir(&f.home).join(&version)
                }
                CliKind::Gemini => {
                    let ext = gemini_extension_dir(&f.home);
                    write(&ext.join(".gemini-extension-install.json"), "{}");
                    ext
                }
                _ => unreachable!(),
            };
            assert!(f.capture(cli).is_none());
            let source = if cli == CliKind::Gemini {
                f.bundle.clone()
            } else {
                f.bundle.join(PLUGIN_NAME)
            };
            copy_dir_recursive(&source, &installed).unwrap();
            let current = f.capture(cli).unwrap();
            if cli == CliKind::Gemini {
                write(
                    &f.home.join(".gemini/extensions/extension-enablement.json"),
                    "{}",
                );
                assert!(f.capture(cli).unwrap() != current);
            } else {
                write(&installed.join(".orphaned_at"), "1");
                assert!(f.capture(cli).is_none());
                fs::remove_file(installed.join(".orphaned_at")).unwrap();
            }
            fs::remove_file(installed.join("hooks/hooks.json")).unwrap();
            assert!(f.capture(cli).is_none());
        }
    }
}
