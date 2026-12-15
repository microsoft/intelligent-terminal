// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::sync::{Arc, Mutex};
use terminal_update::{
    engine::{Artifact, Engine, Platform},
    policy::*,
    Result,
};

fn installed() -> Installation {
    Installation {
        name: NAME.into(),
        publisher: PUBLISHER.into(),
        family: FAMILY.into(),
        version: Version([0, 3, 3300, 0]),
        origin: Origin::LineOfBusiness,
        development: false,
        app_installer: false,
    }
}
fn release() -> Release {
    Release {
        tag_name: "v0.3.3301".into(), draft: false, prerelease: false,
        assets: vec![Asset {
            name: "Microsoft.IntelligentTerminal_0.3.3301.0_8wekyb3d8bbwe.msixbundle".into(),
            browser_download_url: "https://github.com/microsoft/intelligent-terminal/releases/download/v0.3.3301/Microsoft.IntelligentTerminal_0.3.3301.0_8wekyb3d8bbwe.msixbundle".into(),
            size: 1024,
        }],
    }
}

#[test]
fn u1_preserves_origin_identity_and_appinstaller_channels() {
    assert!(eligible(&installed()));
    let mut store = installed();
    store.origin = Origin::Store;
    assert!(eligible(&store));
    for origin in [
        Origin::Unknown,
        Origin::Unsigned,
        Origin::Inbox,
        Origin::DeveloperUnsigned,
        Origin::DeveloperSigned,
    ] {
        let mut i = installed();
        i.origin = origin;
        assert!(!eligible(&i), "{origin:?}");
    }
    let mut i = installed();
    i.development = true;
    assert!(!eligible(&i));
    let mut i = installed();
    i.app_installer = true;
    assert!(!eligible(&i));
    for name in [
        "IntelligentTerminal",
        "Microsoft.IntelligentTerminalPreview",
        "Microsoft.WindowsTerminal",
    ] {
        let mut i = installed();
        i.name = name.into();
        assert!(!eligible(&i));
    }
    let mut i = installed();
    i.publisher = "CN=Attacker".into();
    assert!(!eligible(&i));
    let mut i = installed();
    i.family.push_str(".other");
    assert!(!eligible(&i));
}

#[test]
fn u2_numeric_version_and_exact_stable_official_bundle_selection() {
    assert_eq!(
        Version::parse("v0.3.3301").unwrap(),
        Version([0, 3, 3301, 0])
    );
    assert!(Version::parse("1.2.10.0").unwrap() > Version::parse("1.2.9.9").unwrap());
    for text in [
        "",
        "1.2",
        "1.2.3.4.5",
        "-1.2.3",
        "1.2.65536",
        "1.02.3",
        "1.2.3-beta",
        " 1.2.3",
        "1.2.3\n",
    ] {
        assert!(Version::parse(text).is_err(), "{text:?}");
    }
    assert_eq!(
        select(&release(), &installed()).unwrap().unwrap().version,
        Version([0, 3, 3301, 0])
    );
    for mutate in 0..7 {
        let mut r = release();
        match mutate {
            0 => r.draft = true,
            1 => r.prerelease = true,
            2 => r.assets.push(r.assets[0].clone()),
            3 => {
                r.assets[0].browser_download_url = r.assets[0]
                    .browser_download_url
                    .replace("github.com", "evil.test")
            }
            4 => {
                r.assets[0].browser_download_url = r.assets[0]
                    .browser_download_url
                    .replace("/microsoft/", "/attacker/")
            }
            5 => r.assets[0].name = "Setup.exe".into(),
            _ => r.assets[0].size = 0,
        }
        assert!(
            select(&r, &installed()).ok().flatten().is_none(),
            "{mutate}"
        );
    }
    let mut i = installed();
    i.version = Version([0, 3, 3301, 0]);
    assert!(select(&release(), &i).unwrap().is_none());
    i.version = Version([0, 3, 3302, 0]);
    assert!(select(&release(), &i).unwrap().is_none());
}

struct Fake {
    calls: Arc<Mutex<Vec<&'static str>>>,
    fail: Option<&'static str>,
    changed_release: bool,
    latest_calls: usize,
}
impl Fake {
    fn call(&self, name: &'static str) -> Result<()> {
        self.calls.lock().unwrap().push(name);
        if self.fail == Some(name) {
            Err(format!("{name} rejected"))
        } else {
            Ok(())
        }
    }
}
impl Platform for Fake {
    fn installation(&mut self) -> Result<Option<Installation>> {
        Ok(Some(installed()))
    }
    fn latest(&mut self) -> Result<Release> {
        self.latest_calls += 1;
        let mut r = release();
        if self.changed_release && self.latest_calls > 1 {
            r.assets[0].size += 1;
        }
        Ok(r)
    }
    fn stage(&mut self, _: &Update) -> Result<()> {
        self.call("stage")
    }
    fn verify(&mut self, a: Artifact, _: &Update) -> Result<()> {
        self.call(if a == Artifact::Helper {
            "helper-trust"
        } else {
            "bundle-trust"
        })
    }
    fn start(&mut self, _: &Update) -> Result<()> {
        self.call("ready")
    }
    fn commit(&mut self) -> Result<()> {
        self.call("commit")
    }
    fn cancel(&mut self) {
        let _ = self.call("cancel");
    }
}
fn engine(fail: Option<&'static str>) -> (Engine<Fake>, Arc<Mutex<Vec<&'static str>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    (
        Engine::new(Fake {
            calls: calls.clone(),
            fail,
            changed_release: false,
            latest_calls: 0,
        }),
        calls,
    )
}

#[test]
fn u4_u5_both_trust_checks_before_ready_and_failure_never_commits() {
    for failure in ["stage", "helper-trust", "bundle-trust", "ready"] {
        let (mut e, calls) = engine(Some(failure));
        e.check().unwrap();
        let result = e.prepare().and_then(|_| e.start());
        assert!(result.is_err());
        assert!(e.commit().is_err());
        drop(e);
        let c = calls.lock().unwrap();
        assert!(!c.contains(&"commit"));
        assert_eq!(c.last(), Some(&"cancel"));
        if failure != "ready" {
            assert!(!c.contains(&"ready"));
        }
    }
    let (mut e, calls) = engine(None);
    e.check().unwrap();
    e.prepare().unwrap();
    e.start().unwrap();
    e.commit().unwrap();
    drop(e);
    assert_eq!(
        *calls.lock().unwrap(),
        ["stage", "helper-trust", "bundle-trust", "ready", "commit"]
    );
}

#[test]
fn u4_preparation_checks_selection_again_and_cancel_is_terminal() {
    let (mut e, calls) = engine(None);
    e.platform.changed_release = true;
    e.check().unwrap();
    assert!(e.prepare().is_err());
    assert!(!calls.lock().unwrap().contains(&"stage"));
    let (mut e, _) = engine(None);
    e.check().unwrap();
    e.cancel();
    assert!(e.prepare().is_err());
    assert!(e.start().is_err());
    assert!(e.commit().is_err());
}

#[test]
fn u7_u8_exit_and_commit_are_both_required_with_cancel_timeout_priority() {
    assert_eq!(gate(false, false, false, false), Gate::Wait);
    assert_eq!(gate(true, false, false, false), Gate::Wait);
    assert_eq!(gate(false, true, false, false), Gate::Abort);
    assert_eq!(gate(true, true, false, false), Gate::Deploy);
    assert_eq!(gate(true, true, true, false), Gate::Abort);
    assert_eq!(gate(true, true, false, true), Gate::Abort);
}

#[test]
fn u9_abi_version_and_wrong_version_are_explicit() {
    use terminal_update::ffi::*;
    assert_eq!(itu_abi_version(), ABI_VERSION);
    let mut ctx = std::ptr::null_mut();
    // SAFETY: out points to a valid caller-owned pointer slot.
    assert_eq!(unsafe { itu_create(999, &mut ctx) }, INVALID_ARGUMENT);
    assert!(ctx.is_null());
    // SAFETY: null output must be rejected without dereferencing.
    assert_eq!(
        unsafe { itu_create(ABI_VERSION, std::ptr::null_mut()) },
        INVALID_ARGUMENT
    );
}

#[test]
fn u9_opaque_context_ownership_no_candidate_buffer_and_idempotent_cancel() {
    use terminal_update::ffi::*;
    // SAFETY: this test exclusively owns the opaque context and caller buffers.
    unsafe {
        let mut context = std::ptr::null_mut();
        assert_eq!(itu_create(ABI_VERSION, &mut context), OK);
        assert!(!context.is_null());
        let mut required = usize::MAX;
        assert_eq!(
            itu_version(context, std::ptr::null_mut(), 0, &mut required),
            NO_UPDATE
        );
        assert_eq!(required, 0);
        assert_eq!(
            itu_version(context, std::ptr::null_mut(), 1, &mut required),
            INVALID_ARGUMENT
        );
        assert_eq!(itu_prepare(context), FAILED);
        assert_eq!(itu_start(context), FAILED);
        assert_eq!(itu_commit(context), FAILED);
        assert_eq!(itu_cancel(context), OK);
        assert_eq!(itu_cancel(context), OK);
        itu_destroy(context);
        itu_destroy(std::ptr::null_mut());
        assert_eq!(itu_check(std::ptr::null_mut()), INVALID_ARGUMENT);
    }
}

#[test]
fn u8_deployment_only_receives_selected_bundle_and_preserves_real_failure() {
    use std::path::{Path, PathBuf};
    use terminal_update::deployment::{self, Deployment};
    struct Recorder(Vec<PathBuf>);
    impl Deployment for Recorder {
        fn add(&mut self, bundle: &Path) -> Result<()> {
            self.0.push(bundle.into());
            Err("Windows policy rejected deployment".into())
        }
    }
    let path = Path::new("C:\\isolated\\selected.msixbundle");
    let mut recorder = Recorder(Vec::new());
    assert!(deployment::finish(false, path, &mut recorder).is_err());
    assert!(recorder.0.is_empty());
    assert_eq!(
        deployment::finish(true, path, &mut recorder).unwrap_err(),
        "Windows policy rejected deployment"
    );
    assert_eq!(recorder.0, [path.to_path_buf()]);
}
