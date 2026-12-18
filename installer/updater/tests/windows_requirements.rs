// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::{
    fs,
    io::{Seek, SeekFrom, Write},
    os::windows::io::AsRawHandle,
    path::PathBuf,
    process::Command,
    time::Duration,
};
use terminal_update::windows_adapter::*;
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::Threading::{CreateEventW, SetEvent},
};

fn fixture(name: &str) -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("Generated Files\\self-update\\engine\\fixtures");
    fs::create_dir_all(&root).unwrap();
    root.join(format!("{}-{name}", std::process::id()))
}

#[test]
fn u6_real_file_and_ancestor_locks_block_write_delete_rename_replacement() {
    let dir = fixture("guards");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("artifact.bin");
    fs::write(&path, b"immutable").unwrap();
    let held = LockedArtifact::open(&path).unwrap();
    assert!(fs::write(&path, b"changed").is_err());
    assert!(fs::remove_file(&path).is_err());
    assert!(fs::rename(&path, dir.join("replaced")).is_err());
    assert!(fs::rename(&dir, fixture("renamed")).is_err());
    let replacement = dir.join("replacement.bin");
    fs::write(&replacement, b"replacement").unwrap();
    assert!(fs::rename(&replacement, &path).is_err());
    drop(held);
    fs::rename(&replacement, &path).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"replacement");
    let renamed = fixture("renamed");
    fs::rename(&dir, &renamed).unwrap();
    fs::remove_dir_all(&renamed).unwrap();
}

#[test]
fn u5_real_trusted_signature_wrong_product_unsigned_and_tamper_controls() {
    let sdk =
        PathBuf::from(std::env::var_os("ProgramFiles(x86)").unwrap()).join("Windows Kits\\10\\bin");
    let mut versions = fs::read_dir(&sdk)
        .unwrap()
        .filter_map(|p| p.ok().map(|p| p.path()))
        .collect::<Vec<_>>();
    versions.sort();
    versions.reverse();
    let original = versions
        .into_iter()
        .map(|p| p.join("x64\\signtool.exe"))
        .find(|p| p.is_file())
        .expect("Windows SDK signed signtool fixture");
    let copy = fixture("signed.exe");
    fs::copy(&original, &copy).unwrap();
    {
        let held = LockedArtifact::open(&copy).unwrap();
        verify_signature(&held, None, false).unwrap();
        assert!(verify_signature(&held, Some("Intelligent Terminal Updater"), false).is_err());
        assert!(verify_signature(&held, None, true).is_err());
    }
    let mut file = fs::OpenOptions::new().write(true).open(&copy).unwrap();
    file.seek(SeekFrom::Start(1024)).unwrap();
    file.write_all(b"tampered").unwrap();
    drop(file);
    assert!(verify_signature(&LockedArtifact::open(&copy).unwrap(), None, false).is_err());
    fs::copy(&original, &copy).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&copy)
        .unwrap()
        .set_len(64)
        .unwrap();
    assert!(verify_signature(&LockedArtifact::open(&copy).unwrap(), None, false).is_err());
    fs::remove_file(&copy).unwrap();
    let unsigned = fixture("unsigned.exe");
    fs::write(&unsigned, b"MZ unsigned").unwrap();
    assert!(verify_signature(&LockedArtifact::open(&unsigned).unwrap(), None, false).is_err());
    fs::remove_file(unsigned).unwrap();
    let wrong = PathBuf::from(std::env::var_os("ITU_WRONG_SIGNER").unwrap_or_else(|| {
        PathBuf::from(
            std::env::var_os("ProgramW6432")
                .or_else(|| std::env::var_os("ProgramFiles"))
                .unwrap(),
        )
        .join("Git\\cmd\\git.exe")
        .into_os_string()
    }));
    let wrong_copy = fixture("wrong-signer.exe");
    fs::copy(wrong, &wrong_copy).unwrap();
    let error =
        verify_signature(&LockedArtifact::open(&wrong_copy).unwrap(), None, false).unwrap_err();
    assert!(
        error.contains("wrong publisher"),
        "expected trusted wrong signer, got {error}"
    );
    fs::remove_file(wrong_copy).unwrap();
}

#[test]
fn u6_reparse_ancestor_is_rejected_without_following_it() {
    let root = fixture("reparse");
    let target = root.join("target");
    let link = root.join("link");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("artifact.bin"), b"unchanged").unwrap();
    let quote = |p: &std::path::Path| p.to_string_lossy().replace('\'', "''");
    let command = format!(
        "New-Item -ItemType Junction -Path '{}' -Target '{}' -ErrorAction Stop | Out-Null",
        quote(&link),
        quote(&target)
    );
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &command])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(LockedArtifact::open(&link.join("artifact.bin")).is_err());
    assert_eq!(fs::read(target.join("artifact.bin")).unwrap(), b"unchanged");
    fs::remove_dir(&link).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "requires downloaded official release; never deploys"]
fn u2_u5_official_store_signed_bundle_independent_wrapper_and_payload_versions() {
    let path =
        PathBuf::from(std::env::var_os("ITU_OFFICIAL_BUNDLE").expect("set ITU_OFFICIAL_BUNDLE"));
    let _apartment = terminal_update::package::Apartment::new().unwrap();
    let held = LockedArtifact::open(&path).unwrap();
    verify_signature(&held, None, true).unwrap();
    // The real v0.3.3301 wrapper is 3000.3.3301.0; applicable payload is 0.3.3301.0.
    terminal_update::package::verify_bundle(
        &held,
        terminal_update::policy::Version([0, 3, 3301, 0]),
    )
    .unwrap();
    assert!(terminal_update::package::verify_bundle(
        &held,
        terminal_update::policy::Version([0, 3, 3302, 0])
    )
    .is_err());
}

#[test]
#[ignore]
fn isolated_parent_fixture() {
    std::thread::sleep(Duration::from_millis(180));
}

#[test]
fn u7_real_exact_child_handle_commit_exit_cancel_timeout_gate() {
    for (committed, cancel, timeout, expected) in [
        (true, false, 1000, true),
        (false, false, 1000, false),
        (true, true, 1000, false),
        (true, false, 10, false),
    ] {
        let mut parent = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "isolated_parent_fixture", "--ignored"])
            .spawn()
            .unwrap();
        // SAFETY: unnamed manual-reset events are owned by this test; the child handle is borrowed.
        unsafe {
            let commit = CreateEventW(None, true, committed, None).unwrap();
            let cancelled = CreateEventW(None, true, cancel, None).unwrap();
            if committed {
                SetEvent(commit).unwrap();
            }
            assert_eq!(
                wait_for_shutdown(
                    HANDLE(parent.as_raw_handle()),
                    commit,
                    cancelled,
                    Duration::from_millis(timeout)
                )
                .unwrap(),
                expected
            );
            CloseHandle(commit).unwrap();
            CloseHandle(cancelled).unwrap();
        }
        parent.wait().unwrap();
    }
}
