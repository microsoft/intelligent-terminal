// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::{
    windows_adapter::{pin_ancestors, wide},
    Result,
};
use std::{
    fs::{File, OpenOptions},
    mem::size_of,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
};
use windows::{
    core::{BOOL, PCWSTR, PWSTR},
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
    let directory = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0 | 0x00020000 /* READ_CONTROL */)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .map_err(|e| e.to_string())?;
    use std::os::windows::fs::MetadataExt;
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
    verify_descriptor(&directory, &descriptor)?;
    guards.push(directory);
    Ok(guards)
}
