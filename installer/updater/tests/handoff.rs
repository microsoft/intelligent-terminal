// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::{
    fs,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::PathBuf,
    time::Duration,
};
use terminal_update::process::{spawn_with_handles, wait_ready};
use windows::{
    core::BOOL,
    Win32::{
        Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE, WAIT_OBJECT_0},
        Security::SECURITY_ATTRIBUTES,
        System::Threading::*,
    },
};

fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}
fn event() -> OwnedHandle {
    // SAFETY: this test uniquely owns the newly-created inheritable event.
    unsafe {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            bInheritHandle: BOOL(1),
            ..Default::default()
        };
        OwnedHandle::from_raw_handle(
            CreateEventW(Some(&attributes), true, false, None)
                .unwrap()
                .0,
        )
    }
}
fn inherit(h: HANDLE) -> OwnedHandle {
    // SAFETY: this test retains the source and adopts its distinct duplicate exactly once.
    unsafe {
        let mut duplicate = HANDLE::default();
        DuplicateHandle(
            GetCurrentProcess(),
            h,
            GetCurrentProcess(),
            &mut duplicate,
            0,
            true,
            DUPLICATE_SAME_ACCESS,
        )
        .unwrap();
        OwnedHandle::from_raw_handle(duplicate.0)
    }
}
fn number(name: &str) -> HANDLE {
    HANDLE(std::env::var(name).unwrap().parse::<usize>().unwrap() as _)
}

#[test]
#[ignore]
fn isolated_parent() {
    // SAFETY: the test launcher explicitly inherited this event into the fixture.
    unsafe {
        WaitForSingleObject(number("ITU_TEST_RELEASE"), 5000);
    }
}

#[test]
#[ignore]
fn isolated_helper() {
    if std::env::var("ITU_TEST_FAILED_READY").as_deref() == Ok("1") {
        return;
    }
    terminal_update::process::assert_external_runtime().unwrap();
    // SAFETY: this test performs only identity and synchronization calls, never deployment.
    unsafe {
        SetEvent(number("ITU_TEST_READY")).unwrap();
    }
    let allowed = terminal_update::windows_adapter::wait_for_shutdown(
        number("ITU_TEST_PARENT"),
        number("ITU_TEST_COMMIT"),
        number("ITU_TEST_CANCEL"),
        Duration::from_millis(std::env::var("ITU_TEST_TIMEOUT").unwrap().parse().unwrap()),
    )
    .unwrap();
    if allowed {
        fs::write(
            std::env::var("ITU_TEST_MARKER").unwrap(),
            b"isolated deployment seam invoked",
        )
        .unwrap();
    }
}

#[test]
fn u7_real_external_helper_survives_exact_parent_normal_and_abrupt_exit() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("Generated Files\\self-update\\engine\\fixtures");
    fs::create_dir_all(&root).unwrap();
    let executable = std::env::current_exe().unwrap();
    for (index, (commit, exit, abrupt, cancel, failed_ready, expected)) in [
        (true, false, false, false, false, false),
        (false, true, true, false, false, false),
        (true, true, false, false, false, true),
        (true, true, true, false, false, true),
        (true, true, true, true, false, false),
        (false, false, false, false, true, false),
    ]
    .into_iter()
    .enumerate()
    {
        let release = event();
        let committed = event();
        let cancelled = event();
        let ready = event();
        let marker = root.join(format!("{}-handoff-{index}.txt", std::process::id()));
        let _ = fs::remove_file(&marker);
        std::env::set_var("ITU_TEST_RELEASE", (raw(&release).0 as usize).to_string());
        let parent = spawn_with_handles(
            &executable,
            "--exact isolated_parent --ignored",
            &[raw(&release)],
        )
        .unwrap();
        let parent_inherited = inherit(raw(&parent));
        for (name, value) in [
            ("ITU_TEST_PARENT", raw(&parent_inherited)),
            ("ITU_TEST_COMMIT", raw(&committed)),
            ("ITU_TEST_CANCEL", raw(&cancelled)),
            ("ITU_TEST_READY", raw(&ready)),
        ] {
            std::env::set_var(name, (value.0 as usize).to_string());
        }
        std::env::set_var("ITU_TEST_MARKER", &marker);
        std::env::set_var("ITU_TEST_TIMEOUT", "350");
        std::env::set_var(
            "ITU_TEST_FAILED_READY",
            if failed_ready { "1" } else { "0" },
        );
        let helper = spawn_with_handles(
            &executable,
            "--exact isolated_helper --ignored",
            &[
                raw(&parent_inherited),
                raw(&committed),
                raw(&cancelled),
                raw(&ready),
            ],
        )
        .unwrap();
        let ready_result = wait_ready(raw(&helper), raw(&ready), Duration::from_secs(3));
        if failed_ready {
            assert!(ready_result.is_err());
        } else {
            ready_result.unwrap();
        }
        // SAFETY: only these isolated, exactly owned fixture processes/events are affected.
        unsafe {
            if commit {
                SetEvent(raw(&committed)).unwrap();
            }
            if cancel {
                SetEvent(raw(&cancelled)).unwrap();
            }
            if exit {
                if abrupt {
                    TerminateProcess(raw(&parent), 7).unwrap();
                } else {
                    SetEvent(raw(&release)).unwrap();
                }
            }
            assert_eq!(WaitForSingleObject(raw(&helper), 5000), WAIT_OBJECT_0);
            assert_eq!(marker.exists(), expected, "scenario {index}");
            SetEvent(raw(&release)).unwrap();
            assert_eq!(WaitForSingleObject(raw(&parent), 5000), WAIT_OBJECT_0);
        }
        let _ = fs::remove_file(marker);
    }
    for name in [
        "ITU_TEST_RELEASE",
        "ITU_TEST_PARENT",
        "ITU_TEST_COMMIT",
        "ITU_TEST_CANCEL",
        "ITU_TEST_READY",
        "ITU_TEST_MARKER",
        "ITU_TEST_TIMEOUT",
        "ITU_TEST_FAILED_READY",
    ] {
        std::env::remove_var(name);
    }
}
