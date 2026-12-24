// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::{
    windows_adapter::{pin_ancestors, wide},
    Result,
};
use std::{
    fs::{self, File, OpenOptions},
    mem::size_of,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    time::{Duration, SystemTime},
};
use windows::{
    core::{BOOL, GUID, PCWSTR, PWSTR},
    Win32::{
        Foundation::*,
        Security::{Authorization::*, *},
        Storage::FileSystem::*,
        System::Threading::*,
    },
};

struct Descriptor(PSECURITY_DESCRIPTOR);
impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: conversion/security-query APIs transferred this local allocation.
        unsafe {
            LocalFree(Some(HLOCAL(self.0 .0)));
        }
    }
}

fn token_info(token: HANDLE, kind: TOKEN_INFORMATION_CLASS) -> Result<Vec<usize>> {
    // SAFETY: aligned buffers remain owned; sizes are obtained from Windows.
    unsafe {
        let mut bytes = 0;
        let _ = GetTokenInformation(token, kind, None, 0, &mut bytes);
        if bytes < size_of::<TOKEN_USER>() as u32 || bytes > 65536 {
            return Err("invalid token information size".into());
        }
        let mut buffer = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        GetTokenInformation(
            token,
            kind,
            Some(buffer.as_mut_ptr() as _),
            bytes,
            &mut bytes,
        )
        .map_err(|e| e.to_string())?;
        Ok(buffer)
    }
}

fn sid_text(sid: PSID) -> Result<String> {
    // SAFETY: SID lives in retained token information; conversion allocates output.
    unsafe {
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(sid, &mut text).map_err(|e| e.to_string())?;
        let result = text.to_string().map_err(|e| e.to_string());
        LocalFree(Some(HLOCAL(text.0 as _)));
        result
    }
}

fn private_descriptor() -> Result<Descriptor> {
    // SAFETY: the real process token is uniquely owned; typed token data is aligned.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
            .map_err(|e| e.to_string())?;
        let token = OwnedHandle::from_raw_handle(token.0);
        let user = token_info(HANDLE(token.as_raw_handle()), TokenUser)?;
        let integrity = token_info(HANDLE(token.as_raw_handle()), TokenIntegrityLevel)?;
        let user = sid_text((*(user.as_ptr() as *const TOKEN_USER)).User.Sid)?;
        let integrity = sid_text(
            (*(integrity.as_ptr() as *const TOKEN_MANDATORY_LABEL))
                .Label
                .Sid,
        )?;
        // Set these at CREATE, never inherit a cache root created by an attacker.
        // Owner/System only; child files inherit the caller's no-write-up label.
        let sddl = wide(format!(
            "O:{user}D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{user})S:(ML;OICI;NW;;;{integrity})"
        ));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            1,
            &mut descriptor,
            None,
        )
        .map_err(|e| e.to_string())?;
        Ok(Descriptor(descriptor))
    }
}

fn verify_descriptor(file: &File, expected: &Descriptor) -> Result<()> {
    // SAFETY: OS-owned security descriptors remain live; ACL byte ranges are
    // bounded by their Windows-validated headers, not input file contents.
    unsafe {
        let mut actual = PSECURITY_DESCRIPTOR::default();
        GetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            Some(&mut actual),
        )
        .ok()
        .map_err(|e| e.to_string())?;
        let actual = Descriptor(actual);
        let mut control = 0;
        let mut revision = 0;
        GetSecurityDescriptorControl(actual.0, &mut control, &mut revision)
            .map_err(|e| e.to_string())?;
        if control & SE_DACL_PROTECTED.0 == 0 {
            return Err("staging DACL is not protected".into());
        }
        let mut first = PSID::default();
        let mut second = PSID::default();
        let mut defaulted = BOOL(0);
        GetSecurityDescriptorOwner(actual.0, &mut first, &mut defaulted)
            .map_err(|e| e.to_string())?;
        GetSecurityDescriptorOwner(expected.0, &mut second, &mut defaulted)
            .map_err(|e| e.to_string())?;
        EqualSid(first, second).map_err(|_| "staging owner changed")?;
        for sacl in [false, true] {
            let mut first = std::ptr::null_mut();
            let mut second = std::ptr::null_mut();
            let mut present = BOOL(0);
            for (descriptor, out) in [(actual.0, &mut first), (expected.0, &mut second)] {
                if sacl {
                    GetSecurityDescriptorSacl(descriptor, &mut present, out, &mut defaulted)
                } else {
                    GetSecurityDescriptorDacl(descriptor, &mut present, out, &mut defaulted)
                }
                .map_err(|e| e.to_string())?;
                if !present.as_bool() || (*out).is_null() {
                    return Err("missing staging access/integrity ACL".into());
                }
            }
            let bytes = |acl: *mut ACL| {
                std::slice::from_raw_parts(acl as *const u8, (*acl).AclSize as usize)
            };
            if bytes(first) != bytes(second) {
                return Err("staging access/integrity boundary changed".into());
            }
        }
        Ok(())
    }
}

pub fn create_private_directory(path: &Path) -> Result<Vec<File>> {
    if !path.is_absolute() {
        return Err("staging path must be absolute".into());
    }
    let mut guards = pin_ancestors(path.parent().ok_or("missing staging parent")?)?;
    let descriptor = private_descriptor()?;
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0 .0,
        ..Default::default()
    };
    // SAFETY: the full protected descriptor is retained through atomic creation.
    unsafe {
        CreateDirectoryW(PCWSTR(wide(path).as_ptr()), Some(&attrs)).map_err(|e| e.to_string())?;
    }
    guards.push(pin_private_directory(path)?);
    Ok(guards)
}

pub(crate) fn pin_private_directory(path: &Path) -> Result<File> {
    let directory = OpenOptions::new()
        .access_mode(
            FILE_LIST_DIRECTORY.0 | FILE_READ_ATTRIBUTES.0 | 0x00020000, /* READ_CONTROL */
        )
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .map_err(|e| e.to_string())?;
    let attributes = directory
        .metadata()
        .map_err(|e| e.to_string())?
        .file_attributes();
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || attributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0
    {
        return Err("unsafe staging directory".into());
    }
    // A lower-integrity replacement between create/open cannot supply the
    // expected caller label/owner/DACL. Retain the checked no-delete guard.
    verify_descriptor(&directory, &private_descriptor()?)?;
    Ok(directory)
}

pub(crate) const STAGED_FILES: [&str; 4] = [
    "TerminalUpdater.exe",
    "update.msixbundle",
    "handoff.json",
    "result.log",
];
const STALE_ATTEMPT_AGE: Duration = Duration::from_secs(60 * 60);
const MAX_ATTEMPTS_TO_SCAN: usize = 32;

pub(crate) fn reclaim_attempts(root: &Path, keep: Option<&Path>) {
    let Ok(_root_guards) = pin_ancestors(root) else {
        return;
    };
    // Attribute-only handles validate path components but do not participate
    // in the Windows sharing check. Pin the enumerated root with list access.
    let Ok(root_directory) = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY.0 | FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(root)
    else {
        return;
    };
    if !root_directory.metadata().is_ok_and(|info| {
        info.is_dir() && info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
    }) {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.take(MAX_ATTEMPTS_TO_SCAN).flatten() {
        let path = entry.path();
        if Some(path.as_path()) != keep {
            let _ = reclaim_attempt(&path, now);
        }
    }
}

fn reclaim_attempt(path: &Path, now: SystemTime) -> Result<()> {
    if !path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| GUID::try_from(name).is_ok())
    {
        return Ok(());
    }

    // The pinned root cannot move. DELETE access is incompatible with the
    // non-delete-sharing directory guards held throughout staging and handoff.
    // Holding this handle also prevents another sweep or a rename of the target.
    let directory = OpenOptions::new()
        .access_mode(
            DELETE.0 | FILE_READ_ATTRIBUTES.0 | 0x00020000, /* READ_CONTROL */
        )
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .map_err(|e| e.to_string())?;
    let info = directory.metadata().map_err(|e| e.to_string())?;
    if !info.is_dir() || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Ok(());
    }
    verify_descriptor(&directory, &private_descriptor()?)?;

    let mut paths = Vec::new();
    let mut marked = false;
    for entry in fs::read_dir(path)
        .map_err(|e| e.to_string())?
        .take(STAGED_FILES.len() + 1)
    {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let child = fs::symlink_metadata(entry.path()).map_err(|e| e.to_string())?;
        if !STAGED_FILES.iter().any(|known| name == *known)
            || !child.is_file()
            || child.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        {
            return Ok(());
        }
        marked |= name == "result.log";
        paths.push(entry.path());
    }
    // Completed attempts can be reclaimed immediately. An interrupted attempt
    // without a helper receipt gets a grace period before any files are removed.
    if !marked
        && !info
            .created()
            .ok()
            .and_then(|created| now.duration_since(created).ok())
            .is_some_and(|age| age >= STALE_ATTEMPT_AGE)
    {
        return Ok(());
    }
    // Reserve all children before deleting any. This also protects live file
    // handles from versions that did not retain the directory guard.
    let mut files = Vec::new();
    for path in paths {
        let file = OpenOptions::new()
            .access_mode(DELETE.0 | FILE_READ_DATA.0 | FILE_READ_ATTRIBUTES.0)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)
            .map_err(|e| e.to_string())?;
        let info = file.metadata().map_err(|e| e.to_string())?;
        if !info.is_file() || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Ok(());
        }
        files.push(file);
    }
    for file in files {
        delete_by_handle(&file)?;
    }
    delete_by_handle(&directory)
}

fn delete_by_handle(file: &File) -> Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the checked, live non-reparse handle and the disposition buffer
    // remain valid throughout the synchronous call.
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            &disposition as *const _ as _,
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
        .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use windows::Win32::System::Com::CoCreateGuid;

    fn new_name() -> String {
        // SAFETY: CoCreateGuid returns a new GUID without retained pointers.
        format!("{:?}", unsafe { CoCreateGuid().unwrap() })
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("terminal-cache-test-{}", new_name()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn attempt(&self, marked: bool) -> (PathBuf, Vec<File>) {
            let path = self.0.join(new_name());
            let guards = create_private_directory(&path).unwrap();
            fs::write(path.join("update.msixbundle"), b"small fixture").unwrap();
            if marked {
                fs::write(path.join("result.log"), b"finished").unwrap();
            }
            (path, guards)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn unmarked_cache_attempt_needs_age_and_exclusive_access() {
        let fixture = Fixture::new();
        let (attempt, guards) = fixture.attempt(false);
        let old = SystemTime::now() + STALE_ATTEMPT_AGE;
        assert!(reclaim_attempt(&attempt, old).is_err());
        assert!(attempt.join("update.msixbundle").is_file());
        drop(guards);

        reclaim_attempt(&attempt, SystemTime::now()).unwrap();
        assert!(attempt.join("update.msixbundle").is_file());
        reclaim_attempt(&attempt, old).unwrap();
        assert!(!attempt.exists());
    }

    #[test]
    fn cache_sweep_leaves_unknown_names_and_contents_alone() {
        let fixture = Fixture::new();
        let (finished, guards) = fixture.attempt(true);
        drop(guards);
        let (unexpected, guards) = fixture.attempt(true);
        drop(guards);
        fs::write(unexpected.join("keep.txt"), b"unrelated").unwrap();
        let unrelated = fixture.0.join("not-an-attempt");
        fs::create_dir(&unrelated).unwrap();
        fs::write(unrelated.join("result.log"), b"unrelated").unwrap();
        let unrelated_guid = fixture.0.join(new_name());
        fs::create_dir(&unrelated_guid).unwrap();
        fs::write(unrelated_guid.join("result.log"), b"unrelated").unwrap();

        reclaim_attempts(&fixture.0, None);
        assert!(!finished.exists());
        assert!(unexpected.join("update.msixbundle").is_file());
        assert!(unexpected.join("keep.txt").is_file());
        assert!(unrelated.join("result.log").is_file());
        assert!(unrelated_guid.join("result.log").is_file());
    }

    #[test]
    fn cache_sweep_leaves_every_file_if_one_is_still_open() {
        let fixture = Fixture::new();
        let (attempt, guards) = fixture.attempt(true);
        drop(guards);
        let held = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(attempt.join("update.msixbundle"))
            .unwrap();
        reclaim_attempts(&fixture.0, None);
        assert!(attempt.join("result.log").is_file());
        assert!(attempt.join("update.msixbundle").is_file());
        drop(held);
        reclaim_attempts(&fixture.0, None);
        assert!(!attempt.exists());
    }

    #[test]
    fn cache_sweep_bounds_each_pass() {
        let fixture = Fixture::new();
        for _ in 0..=MAX_ATTEMPTS_TO_SCAN {
            let (_, guards) = fixture.attempt(true);
            drop(guards);
        }
        reclaim_attempts(&fixture.0, None);
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
        reclaim_attempts(&fixture.0, None);
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 0);
    }
}
