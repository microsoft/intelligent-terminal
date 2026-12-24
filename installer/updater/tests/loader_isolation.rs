// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::{
    fs,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::PathBuf,
    process::Command,
};
use terminal_update::{
    isolation::create_private_directory, process::spawn_with_handles, windows_adapter::wide,
};
use windows::{
    core::{w, BOOL, PCWSTR, PWSTR},
    Win32::{
        Foundation::*,
        Security::{Authorization::*, *},
        Storage::FileSystem::{CreateDirectoryW, GetFileVersionInfoSizeW},
        System::{LibraryLoader::*, Threading::*},
    },
};

fn root(name: &str) -> PathBuf {
    let output = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("Generated Files\\self-update\\engine\\target")
        });
    let path = output.join(format!("isolation-{}-{name}", std::process::id()));
    fs::create_dir_all(&path).unwrap();
    path
}

fn process_token(access: TOKEN_ACCESS_MASK) -> OwnedHandle {
    // SAFETY: this test queries/duplicates only its own process token.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), access, &mut token).unwrap();
        OwnedHandle::from_raw_handle(token.0)
    }
}

fn integrity_alias() -> String {
    let token = process_token(TOKEN_QUERY);
    // SAFETY: the aligned buffer is sized by Windows and retained through SID reads.
    unsafe {
        let mut length = 0;
        let _ = GetTokenInformation(
            HANDLE(token.as_raw_handle()),
            TokenIntegrityLevel,
            None,
            0,
            &mut length,
        );
        let mut buffer = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
        GetTokenInformation(
            HANDLE(token.as_raw_handle()),
            TokenIntegrityLevel,
            Some(buffer.as_mut_ptr() as _),
            length,
            &mut length,
        )
        .unwrap();
        let sid = (*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL))
            .Label
            .Sid;
        let rid = *GetSidSubAuthority(sid, (*GetSidSubAuthorityCount(sid) - 1) as u32);
        match rid {
            0 => "UN".into(),
            4096 => "LW".into(),
            8192 => "ME".into(),
            12288 => "HI".into(),
            16384 => "SI".into(),
            20480 => "PP".into(),
            _ => format!("S-1-16-{rid}"),
        }
    }
}

#[test]
#[ignore]
fn loader_probe() {
    // SAFETY: this fixture observes only a loader-resolved module and attempts
    // to load our harmless unsigned fixture DLL; no updater action is invoked.
    unsafe {
        std::hint::black_box(GetFileVersionInfoSizeW(w!("missing-test-fixture"), None));
        let module = GetModuleHandleW(w!("version.dll")).unwrap();
        let mut path = [0u16; 32768];
        let count = GetModuleFileNameW(Some(module), &mut path);
        assert!(count > 0);
        let unsigned = wide(std::env::var_os("ITU_UNSIGNED_DLL").unwrap());
        let loaded = LoadLibraryExW(
            PCWSTR(unsigned.as_ptr()),
            None,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        let allowed = loaded.is_ok();
        if let Ok(module) = loaded {
            FreeLibrary(module).unwrap();
        }
        fs::write(
            std::env::var_os("ITU_LOADER_MARKER").unwrap(),
            format!(
                "{}\n{allowed}",
                String::from_utf16(&path[..count as usize]).unwrap()
            ),
        )
        .unwrap();
    }
}

#[test]
fn u5_preloader_ignores_planted_import_and_blocks_unsigned_images() {
    let root = root("loader");
    let dll = root.join("version.dll");
    let target = if cfg!(target_arch = "x86") {
        "i686-pc-windows-msvc"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64-pc-windows-msvc"
    } else {
        "x86_64-pc-windows-msvc"
    };
    let status = Command::new("rustc")
        .args([
            "--crate-type",
            "cdylib",
            "--crate-name",
            "version",
            "--target",
            target,
            "-C",
            "target-feature=+crt-static",
            "-C",
            "panic=abort",
            "-O",
        ])
        .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests\\fixtures\\version.rs"))
        .arg("-o")
        .arg(&dll)
        .status()
        .unwrap();
    assert!(status.success());
    let unsigned = root.join("unsigned.dll");
    fs::copy(&dll, &unsigned).unwrap();
    let probe = root.join("probe.exe");
    fs::copy(std::env::current_exe().unwrap(), &probe).unwrap();
    std::env::set_var("ITU_UNSIGNED_DLL", &unsigned);
    let baseline = root.join("baseline.txt");
    std::env::set_var("ITU_LOADER_MARKER", &baseline);
    let output = Command::new(&probe)
        .args(["--exact", "loader_probe", "--ignored"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "baseline: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let before = fs::read_to_string(&baseline).unwrap();
    assert!(
        before
            .to_lowercase()
            .starts_with(&dll.to_string_lossy().to_lowercase()),
        "baseline must actually preload our harmless sibling: {before}"
    );
    assert!(
        before.ends_with("\ntrue"),
        "baseline must allow the unsigned fixture: {before}"
    );
    let protected = root.join("protected.txt");
    std::env::set_var("ITU_LOADER_MARKER", &protected);
    // SAFETY: only this harmless owned probe and inheritable event are launched.
    unsafe {
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            bInheritHandle: BOOL(1),
            ..Default::default()
        };
        let event =
            OwnedHandle::from_raw_handle(CreateEventW(Some(&attrs), true, false, None).unwrap().0);
        let child = spawn_with_handles(
            &probe,
            "--exact loader_probe --ignored",
            &[HANDLE(event.as_raw_handle())],
        )
        .unwrap();
        assert_eq!(
            WaitForSingleObject(HANDLE(child.as_raw_handle()), 15000),
            WAIT_OBJECT_0
        );
        let mut exit = 0;
        GetExitCodeProcess(HANDLE(child.as_raw_handle()), &mut exit).unwrap();
        assert_eq!(exit, 0, "protected probe failed before main");
    }
    let after = fs::read_to_string(&protected).unwrap();
    assert!(
        !after
            .to_lowercase()
            .starts_with(&root.to_string_lossy().to_lowercase()),
        "vulnerable loader executed a planted import before main: {after}"
    );
    assert!(
        after.to_lowercase().contains("\\system32\\version.dll")
            || after.to_lowercase().contains("\\syswow64\\version.dll"),
        "{after}"
    );
    assert!(
        after.ends_with("\nfalse"),
        "creation-time signature policy did not block unsigned image: {after}"
    );
    println!("Actual pre-loader baseline:\n{before}\nActual hardened loader:\n{after}");
    std::env::remove_var("ITU_LOADER_MARKER");
    std::env::remove_var("ITU_UNSIGNED_DLL");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn u6_stage_descriptor_is_protected_even_below_existing_low_integrity_root() {
    let root = root("acl");
    let untrusted = root.join("existing-root");
    // SAFETY: security descriptors are local allocations; the intentionally
    // permissive/low label applies solely to this empty isolated fixture root.
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;OICI;FA;;;WD)S:(ML;OICI;NW;;;LW)"),
            1,
            &mut descriptor,
            None,
        )
        .unwrap();
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            ..Default::default()
        };
        CreateDirectoryW(PCWSTR(wide(&untrusted).as_ptr()), Some(&attrs)).unwrap();
        LocalFree(Some(HLOCAL(descriptor.0)));
        let path = untrusted.join("stage");
        let guards = create_private_directory(&path).unwrap();
        fs::write(path.join("canary"), b"unchanged").unwrap();
        assert!(
            create_private_directory(&path).is_err(),
            "an existing stage must never be adopted or relabelled"
        );
        assert_eq!(fs::read(path.join("canary")).unwrap(), b"unchanged");
        fs::remove_file(path.join("canary")).unwrap();
        let mut actual = PSECURITY_DESCRIPTOR::default();
        GetNamedSecurityInfoW(
            PCWSTR(wide(&path).as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            &mut actual,
        )
        .ok()
        .unwrap();
        let mut text = PWSTR::null();
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            actual,
            1,
            DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
            &mut text,
            None,
        )
        .unwrap();
        let text_value = text.to_string().unwrap();
        LocalFree(Some(HLOCAL(text.0 as _)));
        LocalFree(Some(HLOCAL(actual.0)));
        assert!(
            text_value.starts_with("D:P"),
            "must not inherit caller-controlled root DACL: {text_value}"
        );
        assert!(
            !text_value.contains(";;;WD)"),
            "Everyone must not inherit stage access: {text_value}"
        );
        assert!(
            text_value.contains(&format!("(ML;OICI;NW;;;{})", integrity_alias())),
            "stage and children must retain the current token boundary: {text_value}"
        );
        drop(guards);
        fs::remove_dir(&path).unwrap();
    }

    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore]
fn low_integrity_probe() {
    let root = PathBuf::from(std::env::var_os("ITU_LOW_ROOT").unwrap());
    let stage = root.join("stage");
    let ordinary = fs::write(root.join("ordinary-canary"), b"harmless").is_ok();
    let private = fs::write(stage.join("injected.dll"), b"harmless-not-a-DLL").is_ok();
    fs::write(
        root.join("low-result"),
        format!("{ordinary} {private} {}", integrity_alias()),
    )
    .unwrap();
}

#[test]
#[ignore = "optional restricted-low-token process support; never elevates"]
fn u6_actual_low_integrity_child_cannot_inject_into_current_integrity_stage() {
    let root = root("low-token");
    let untrusted = root.join("existing-root");
    // SAFETY: this fixture creates only a lower-integrity restricted copy of its
    // own token, never requests/changes privileges or invokes UAC.
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;OICI;FA;;;WD)S:(ML;OICI;NW;;;LW)"),
            1,
            &mut sd,
            None,
        )
        .unwrap();
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            ..Default::default()
        };
        CreateDirectoryW(PCWSTR(wide(&untrusted).as_ptr()), Some(&attrs)).unwrap();
        LocalFree(Some(HLOCAL(sd.0)));
        let guards = create_private_directory(&untrusted.join("stage")).unwrap();
        let token = process_token(
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
        );
        let mut restricted = HANDLE::default();
        CreateRestrictedToken(
            HANDLE(token.as_raw_handle()),
            DISABLE_MAX_PRIVILEGE,
            None,
            None,
            None,
            &mut restricted,
        )
        .unwrap();
        let restricted = OwnedHandle::from_raw_handle(restricted.0);
        let mut sid = PSID::default();
        ConvertStringSidToSidW(w!("S-1-16-4096"), &mut sid).unwrap();
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: sid,
                Attributes: 0x20, // SE_GROUP_INTEGRITY
            },
        };
        SetTokenInformation(
            HANDLE(restricted.as_raw_handle()),
            TokenIntegrityLevel,
            &label as *const _ as _,
            size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(sid),
        )
        .unwrap();
        LocalFree(Some(HLOCAL(sid.0)));
        std::env::set_var("ITU_LOW_ROOT", &untrusted);
        let executable = std::env::current_exe().unwrap();
        let mut command = wide(format!(
            "\"{}\" --exact low_integrity_probe --ignored",
            executable.display()
        ));
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        CreateProcessAsUserW(
            Some(HANDLE(restricted.as_raw_handle())),
            PCWSTR(wide(&executable).as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW,
            None,
            PCWSTR(wide(&untrusted).as_ptr()),
            &startup,
            &mut process,
        )
        .expect("restricted low-token launch unavailable; do not request elevation");
        let child = OwnedHandle::from_raw_handle(process.hProcess.0);
        let thread = OwnedHandle::from_raw_handle(process.hThread.0);
        drop(thread);
        assert_eq!(
            WaitForSingleObject(HANDLE(child.as_raw_handle()), 10000),
            WAIT_OBJECT_0
        );
        let observed = fs::read_to_string(untrusted.join("low-result")).unwrap();
        println!("Actual restricted Low-child write results: {observed}");
        assert_eq!(
            observed, "true false LW",
            "low token must write permissive root but not the protected stage"
        );
        assert!(!untrusted.join("stage\\injected.dll").exists());
        drop(guards);
        drop(child);
        std::env::remove_var("ITU_LOW_ROOT");
    }
    fs::remove_dir_all(root).unwrap();
}
