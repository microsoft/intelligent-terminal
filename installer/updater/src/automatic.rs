// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use jsonc_parser::{ast::Value, parse_to_ast, CollectOptions, ParseOptions};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::GUID,
    Win32::{
        Foundation::ERROR_SHARING_VIOLATION,
        Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT},
        System::Com::CoCreateGuid,
    },
};

use crate::{
    package,
    policy::Version,
    windows_adapter::{pin_ancestors, LockedArtifact},
    Result,
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Pending {
    pub(crate) parent_full_name: String,
    pub(crate) directory: String,
    pub(crate) version: Version,
    state: PendingState,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum PendingState {
    Verified,
    Ready,
    Consumed,
}

impl Pending {
    pub(crate) fn verified(
        parent_full_name: String,
        directory: String,
        version: Version,
        trust: Result<()>,
    ) -> Result<Self> {
        trust?;
        Ok(Self {
            parent_full_name,
            directory,
            version,
            state: PendingState::Verified,
        })
    }

    pub(crate) fn arm(&mut self, consent: bool) {
        if self.state != PendingState::Consumed {
            self.state = if consent {
                PendingState::Ready
            } else {
                PendingState::Verified
            };
        }
    }

    pub(crate) fn consume(&mut self) {
        self.state = PendingState::Consumed;
    }

    pub(crate) fn is_consumed(&self) -> bool {
        self.state == PendingState::Consumed
    }

    pub(crate) fn reusable(&self, full_name: &str, version: Version) -> bool {
        self.parent_full_name == full_name && self.version == version
    }

    pub(crate) fn claim(&mut self, consent: bool, full_name: &str, installed: Version) -> bool {
        if !consent {
            self.arm(false);
            return false;
        }
        if self.state != PendingState::Ready
            || self.parent_full_name != full_name
            || self.version <= installed
        {
            return false;
        }
        self.consume();
        true
    }
}

const RECORD: &str = "verified-update.json";

/// Serializes stage producers and changes to the single, untrusted cache record.
pub(crate) struct PendingStore {
    pub(crate) root: PathBuf,
    _lock: File,
    _guards: Vec<File>,
}

impl PendingStore {
    pub(crate) fn acquire(timeout: Duration) -> Result<Option<Self>> {
        Self::acquire_in(package::cache()?, timeout)
    }

    pub(crate) fn existing(timeout: Duration) -> Result<Option<Self>> {
        let root = package::cache()?;
        match fs::symlink_metadata(&root) {
            Ok(_) => Self::acquire_in(root, timeout),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("update cache: {error}")),
        }
    }

    fn acquire_in(root: PathBuf, timeout: Duration) -> Result<Option<Self>> {
        fs::create_dir_all(&root).map_err(|e| format!("update cache: {e}"))?;
        let guards = pin_ancestors(&root)?;
        let started = Instant::now();
        let lock = loop {
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(root.join("verified-update.lock"))
            {
                Ok(file) => break file,
                Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32) => {
                    if started.elapsed() >= timeout {
                        return Ok(None);
                    }

                    thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(format!("update cache lock: {e}")),
            }
        };
        let metadata = lock.metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err("invalid update cache lock".into());
        }
        Ok(Some(Self {
            root,
            _lock: lock,
            _guards: guards,
        }))
    }

    pub(crate) fn load(&self) -> Result<Option<Pending>> {
        let path = self.root.join(RECORD);
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("update cache record: {e}")),
            Ok(_) => {}
        }
        let artifact = LockedArtifact::open(&path)?;
        let mut bytes = Vec::new();
        artifact
            .file
            .take(4097)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("update cache record: {e}"))?;
        if bytes.len() > 4096 {
            return Err("oversized update cache record".into());
        }
        let record: Pending = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if !GUID::try_from(record.directory.as_str())
            .is_ok_and(|id| format!("{id:?}").eq_ignore_ascii_case(&record.directory))
        {
            return Err("invalid update cache directory".into());
        }
        Ok(Some(record))
    }

    pub(crate) fn disarm_if_opted_out(&self, settings_path: &Path) -> Result<()> {
        // The caller's preliminary observation may predate a newer refresh.
        // Re-read consent while this store owns the publication lock.
        if consent_file(settings_path).ok().flatten().is_some() {
            return Ok(());
        }
        if let Some(mut pending) = self
            .load()?
            .filter(|pending| pending.state == PendingState::Ready)
        {
            pending.arm(false);
            self.save(&pending)?;
        }
        Ok(())
    }

    pub(crate) fn save(&self, record: &Pending) -> Result<()> {
        // SAFETY: CoCreateGuid returns an owned value, retaining no arguments.
        let id = unsafe { CoCreateGuid().map_err(|e| e.to_string())? };
        let tmp = self.root.join(format!("{id:?}.json"));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("create update cache record: {e}"))?;
        let result = (|| {
            serde_json::to_writer(&mut file, record).map_err(|e| e.to_string())?;
            file.flush().map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            drop(file);
            fs::rename(&tmp, self.root.join(RECORD))
                .map_err(|e| format!("publish update cache: {e}"))
        })();
        if result.is_err() {
            // Best-effort cleanup of this uniquely created temporary record.
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

/// Denies writes and replacement until publication or the deployment decision.
pub(crate) fn consent_file(path: &Path) -> Result<Option<LockedArtifact>> {
    let file = LockedArtifact::open(path)?;
    let mut settings = String::new();
    (&file.file)
        .take(8 * 1024 * 1024 + 1)
        .read_to_string(&mut settings)
        .map_err(|e| format!("read update consent: {e}"))?;
    Ok((settings.len() <= 8 * 1024 * 1024 && opted_in(&settings)).then_some(file))
}

pub(crate) fn deploy_then_relaunch(
    deploy: impl FnOnce() -> Result<()>,
    relaunch: impl FnOnce(bool) -> Result<()>,
) -> Result<()> {
    let deployment = deploy();
    let launch = relaunch(deployment.is_ok());
    match (deployment, launch) {
        (Err(deployment), Err(launch)) => Err(format!("{deployment}; relaunch: {launch}")),
        (Err(error), _) | (_, Err(error)) => Err(error),
        _ => Ok(()),
    }
}

pub(crate) fn settle_bootstrap(
    gate: Result<bool>,
    committed: impl FnOnce() -> bool,
    wait_for_exit: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    if matches!(gate, Ok(true)) {
        return Ok(true);
    }
    if !committed() {
        return Err(gate
            .err()
            .unwrap_or_else(|| "invocation was not handed off".into()));
    }
    // The deploy deadline is not a replay deadline. Once committed, this
    // helper owns the invocation but must not replay while the bootstrap lives.
    wait_for_exit()?;
    Ok(false)
}

pub(crate) fn commit_manual(
    invalidate_cache: impl FnOnce() -> Result<()>,
    commit: impl FnOnce() -> Result<()>,
) -> Result<()> {
    // Cache maintenance is optional for Manual Install. The helper owns the
    // servicing lease, so cache failure must not undo the user's confirmation.
    let _ = invalidate_cache();
    commit()
}

pub fn opted_in(settings: &str) -> bool {
    let options = ParseOptions {
        allow_comments: true,
        allow_trailing_commas: true,
        allow_loose_object_property_names: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        allow_bare_decimal_point_numbers: false,
        allow_non_finite_numbers: false,
        allow_extended_string_escapes: false,
    };
    let settings = settings.strip_prefix('\u{feff}').unwrap_or(settings);
    let Ok(result) = parse_to_ast(settings, &CollectOptions::default(), &options) else {
        return false;
    };
    let Some(Value::Object(root)) = result.value else {
        return false;
    };
    let mut keys = root
        .properties
        .iter()
        .filter(|prop| prop.name.as_str() == "automaticallyInstallUpdates");
    matches!(keys.next().map(|prop| &prop.value), Some(Value::BooleanLit(value)) if value.value)
        && keys.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_opt_out_cannot_demote_a_newer_opt_in_publication() {
        // SAFETY: CoCreateGuid returns an owned identifier for this private fixture.
        let id = unsafe { CoCreateGuid().unwrap() };
        let root = std::env::temp_dir().join(format!("itu-auto-consent-{id:?}"));
        let settings = root.join("settings.json");
        let older = Version([1, 0, 0, 0]);
        let newer = Version([1, 1, 0, 0]);

        let newer_refresh = PendingStore::acquire_in(root.clone(), Duration::ZERO)
            .unwrap()
            .unwrap();
        fs::write(&settings, r#"{"automaticallyInstallUpdates":false}"#).unwrap();
        // The older refresh observes opt-out while the newer refresh owns
        // the cache lock, so the former cannot act on its observation yet.
        assert!(consent_file(&settings).unwrap().is_none());
        assert!(PendingStore::acquire_in(root.clone(), Duration::ZERO)
            .unwrap()
            .is_none());

        fs::write(&settings, r#"{"automaticallyInstallUpdates":true}"#).unwrap();
        let mut pending =
            Pending::verified("installed".into(), format!("{id:?}"), newer, Ok(())).unwrap();
        pending.arm(true);
        newer_refresh.save(&pending).unwrap();
        drop(newer_refresh);

        let older_refresh = PendingStore::acquire_in(root.clone(), Duration::ZERO)
            .unwrap()
            .unwrap();
        older_refresh.disarm_if_opted_out(&settings).unwrap();
        assert!(older_refresh
            .load()
            .unwrap()
            .unwrap()
            .claim(true, "installed", older));

        fs::write(&settings, r#"{"automaticallyInstallUpdates":false}"#).unwrap();
        older_refresh.disarm_if_opted_out(&settings).unwrap();
        assert!(!older_refresh
            .load()
            .unwrap()
            .unwrap()
            .claim(true, "installed", older));
        pending.consume();
        older_refresh.save(&pending).unwrap();
        older_refresh.disarm_if_opted_out(&settings).unwrap();
        assert!(older_refresh.load().unwrap().unwrap().is_consumed());
        drop(older_refresh);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn publication_and_claim_survive_restart_under_exclusive_lock() {
        let id = unsafe { CoCreateGuid().unwrap() };
        let root = std::env::temp_dir().join(format!("itu-auto-{id:?}"));
        let store = PendingStore::acquire_in(root.clone(), Duration::ZERO)
            .unwrap()
            .expect("first updater must acquire fresh fixture");
        let contender = PendingStore::acquire_in(root.clone(), Duration::ZERO).unwrap();
        assert!(contender.is_none(), "must not have two cache producers");

        let installed = Version([1, 0, 0, 0]);
        let mut pending = Pending::verified(
            "installed".into(),
            format!("{id:?}"),
            Version([1, 1, 0, 0]),
            Ok(()),
        )
        .unwrap();
        pending.arm(true);
        store.save(&pending).unwrap();
        drop(store);

        let store = PendingStore::acquire_in(root.clone(), Duration::ZERO)
            .unwrap()
            .unwrap();
        let mut reopened = store.load().unwrap().unwrap();
        assert!(reopened.claim(true, "installed", installed));
        store.save(&reopened).unwrap();
        drop(store);

        let store = PendingStore::acquire_in(root.clone(), Duration::ZERO)
            .unwrap()
            .unwrap();
        assert!(!store
            .load()
            .unwrap()
            .unwrap()
            .claim(true, "installed", installed));
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pending_stage_requires_verification_and_fresh_consent_for_one_claim() {
        let installed = Version([1, 0, 0, 0]);
        let newer = Version([1, 1, 0, 0]);
        let make = |trust| Pending::verified("installed".into(), "stage".into(), newer, trust);
        assert!(make(Err("signature rejected".into())).is_err());
        let mut pending = make(Ok(())).unwrap();
        assert!(!pending.claim(true, "installed", installed), "unarmed");

        pending.arm(true);
        assert!(!pending.claim(true, "different installation", installed));
        assert!(!pending.claim(true, "installed", newer), "not newer");
        assert!(!pending.claim(false, "installed", installed), "opted out");
        assert!(!pending.claim(true, "installed", installed), "not rearmed");

        pending.arm(true);
        assert!(pending.claim(true, "installed", installed));
        pending.arm(true);
        assert!(!pending.claim(true, "installed", installed), "already used");
        assert_eq!(pending.version, newer, "still reusable by manual update");
    }

    #[test]
    fn manual_can_reuse_same_verified_download_in_both_states() {
        let version = Version([1, 1, 0, 0]);
        let mut pending =
            Pending::verified("installed".into(), "stage".into(), version, Ok(())).unwrap();
        for setting in [false, true] {
            pending.arm(setting);
            assert!(pending.reusable("installed", version));
            assert!(!pending.reusable("other install", version));
            assert!(!pending.reusable("installed", Version([1, 2, 0, 0])));
        }
        pending.consume();
        assert!(pending.reusable("installed", version));
    }

    #[test]
    fn after_handoff_both_deployment_outcomes_replay_exactly_once() {
        use std::cell::RefCell;

        for succeeds in [false, true] {
            let calls = RefCell::new(Vec::new());
            let result = deploy_then_relaunch(
                || {
                    calls.borrow_mut().push("deploy");
                    if succeeds {
                        Ok(())
                    } else {
                        Err("busy".into())
                    }
                },
                |deployed| {
                    assert_eq!(deployed, succeeds);
                    calls.borrow_mut().push("relaunch");
                    Ok(())
                },
            );
            assert_eq!(calls.into_inner(), ["deploy", "relaunch"]);
            assert_eq!(result.is_ok(), succeeds);
        }
    }

    #[test]
    fn cache_invalidation_failure_does_not_break_confirmed_manual_update() {
        let mut committed = false;
        assert!(commit_manual(
            || Err("cache busy".into()),
            || {
                committed = true;
                Ok(())
            },
        )
        .is_ok());
        assert!(committed);
    }

    #[test]
    fn committed_timeout_waits_for_exact_bootstrap_exit_but_disallows_deployment() {
        let mut waited = false;
        let deploy = settle_bootstrap(
            Ok(false),
            || true,
            || {
                waited = true;
                Ok(())
            },
        )
        .unwrap();
        assert!(!deploy);
        assert!(waited);
        assert!(settle_bootstrap(Ok(false), || false, || panic!("not owned")).is_err());
        assert!(settle_bootstrap(
            Ok(true),
            || panic!("already allowed"),
            || panic!("already exited")
        )
        .unwrap());
    }

    #[test]
    fn only_a_single_explicit_root_boolean_grants_consent() {
        assert!(opted_in(
            "\u{feff}{ // Settings is JSON with comments\n \"automaticallyInstallUpdates\": true, }"
        ));
        for settings in [
            "",
            "{}",
            r#"{"checkForUpdates": true}"#,
            r#"{"automaticallyInstallUpdates": false}"#,
            r#"{"automaticallyInstallUpdates": "true"}"#,
            r#"{"automaticallyInstallUpdates": 1}"#,
            r#"{"profiles": {"defaults": {"automaticallyInstallUpdates": true}}}"#,
            r#"{"automaticallyInstallUpdates": false, "automaticallyInstallUpdates": true}"#,
            r#"{"automaticallyInstallUpdates": true, "\u0061utomaticallyInstallUpdates": true}"#,
            r#"{"automaticallyInstallUpdates": true} {}"#,
            r#"{"automaticallyInstallUpdates": true, broken"#,
        ] {
            assert!(
                !opted_in(settings),
                "incorrectly granted consent: {settings}"
            );
        }
    }
}
