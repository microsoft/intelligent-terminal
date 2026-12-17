// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::{
    policy::{self, Installation, Origin, Version},
    windows_adapter::{wide, LockedArtifact},
    Result,
};
use std::{
    ffi::OsString,
    mem::{size_of, zeroed},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, HSTRING, PCWSTR, PWSTR},
    ApplicationModel::{AppInstallerInfo, Package},
    Foundation::Uri,
    Management::Deployment::{DeploymentOptions, DeploymentResult, PackageManager},
    Storage::ApplicationData,
    Win32::{
        Foundation::S_OK,
        Storage::Packaging::Appx::*,
        System::{Com::*, SystemInformation::*},
        UI::Shell::{
            FOLDERID_LocalAppData, SHCreateStreamOnFileEx, SHGetKnownFolderPath,
            KF_FLAG_FORCE_APP_DATA_REDIRECTION,
        },
    },
};
use windows_future::AsyncStatus;

pub struct Apartment;
impl Apartment {
    pub fn new() -> Result<Self> {
        // SAFETY: each successful call is balanced on the same thread by Drop.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(|e| e.to_string())?;
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: balances this thread's successful initialization.
        unsafe {
            CoUninitialize();
        }
    }
}

pub fn installation() -> Result<Option<Installation>> {
    let package = match Package::Current() {
        Ok(p) => p,
        Err(_) => return Ok(None),
    };
    from_package(&package).map(Some)
}

fn from_package(package: &Package) -> Result<Installation> {
    let id = package.Id().map_err(|e| e.to_string())?;
    let version = id.Version().map_err(|e| e.to_string())?;
    let full = wide(id.FullName().map_err(|e| e.to_string())?.to_string());
    let mut origin = PackageOrigin_Unknown;
    // SAFETY: origin and the null-terminated full name remain live across the call.
    unsafe {
        GetStagedPackageOrigin(PCWSTR(full.as_ptr()), &mut origin)
            .ok()
            .map_err(|e| e.to_string())?;
    }
    let origin = match origin.0 {
        3 => Origin::Store,
        6 => Origin::LineOfBusiness,
        5 => Origin::DeveloperSigned,
        4 => Origin::DeveloperUnsigned,
        1 => Origin::Unsigned,
        2 => Origin::Inbox,
        _ => Origin::Unknown,
    };
    let app_installer = has_app_installer(package.GetAppInstallerInfo())?;
    Ok(Installation {
        name: id.Name().map_err(|e| e.to_string())?.to_string(),
        publisher: id.Publisher().map_err(|e| e.to_string())?.to_string(),
        family: id.FamilyName().map_err(|e| e.to_string())?.to_string(),
        version: Version([
            version.Major,
            version.Minor,
            version.Build,
            version.Revision,
        ]),
        origin,
        development: package.IsDevelopmentMode().map_err(|e| e.to_string())?,
        app_installer,
    })
}

fn has_app_installer(info: windows::core::Result<AppInstallerInfo>) -> Result<bool> {
    match info {
        Ok(info) => Ok(!info
            .Uri()
            .map_err(|e| e.to_string())?
            .AbsoluteUri()
            .map_err(|e| e.to_string())?
            .is_empty()),
        // windows-rs projects a successful null interface as Error::empty() with code S_OK.
        Err(e) if e.code() == S_OK => Ok(false),
        Err(e) => Err(format!("App Installer association unavailable: {e}")),
    }
}

pub fn cache() -> Result<PathBuf> {
    let root = ApplicationData::Current()
        .and_then(|d| d.LocalCacheFolder())
        .and_then(|f| f.Path())
        .map_err(|e| e.to_string())?;
    Ok(PathBuf::from(root.to_string()).join("Local\\IntelligentTerminal\\updates"))
}

pub(crate) fn settings_path() -> Result<PathBuf> {
    // Same package-private path as TerminalSettingsModel::GetBaseSettingsPath.
    // SAFETY: the shell returns a NUL-terminated COM allocation, freed below.
    unsafe {
        let value = SHGetKnownFolderPath(
            &FOLDERID_LocalAppData,
            KF_FLAG_FORCE_APP_DATA_REDIRECTION,
            None,
        )
        .map_err(|e| format!("automatic update settings path: {e}"))?;
        if value.is_null() {
            return Err("empty automatic update settings path".into());
        }
        let path = PathBuf::from(OsString::from_wide(value.as_wide()));
        CoTaskMemFree(Some(value.0 as _));
        if !path.is_absolute() {
            return Err("invalid automatic update settings path".into());
        }
        Ok(path.join("settings.json"))
    }
}

unsafe fn take_string(value: PWSTR) -> Result<String> {
    // SAFETY: Appx Get* string methods return CoTaskMem-owned null-terminated strings.
    unsafe {
        let result = value.to_string().map_err(|e| e.to_string());
        CoTaskMemFree(Some(value.0 as _));
        result
    }
}

fn check_id(id: &IAppxManifestPackageId, version: Option<Version>) -> Result<()> {
    // SAFETY: COM object is live and initialized on the calling thread.
    unsafe {
        let name = take_string(id.GetName().map_err(|e| e.to_string())?)?;
        let publisher = take_string(id.GetPublisher().map_err(|e| e.to_string())?)?;
        let actual = id.GetVersion().map_err(|e| e.to_string())?;
        let expected = version.map(|v| {
            let [a, b, c, d] = v.0;
            ((a as u64) << 48) | ((b as u64) << 32) | ((c as u64) << 16) | (d as u64)
        });
        if name != policy::NAME
            || publisher != policy::PUBLISHER
            || expected.is_some_and(|v| actual != v)
        {
            return Err("bundle/package identity or version mismatch".into());
        }
    }
    Ok(())
}

pub fn verify_bundle(artifact: &LockedArtifact, version: Version) -> Result<()> {
    artifact.check_path()?;
    let path = wide(&artifact.path);
    // SAFETY: guarded immutable paths and COM interfaces remain alive throughout inspection.
    unsafe {
        let stream = SHCreateStreamOnFileEx(
            PCWSTR(path.as_ptr()),
            (STGM_READ | STGM_SHARE_DENY_WRITE).0,
            0,
            false,
            None,
        )
        .map_err(|e| e.to_string())?;
        let factory: IAppxBundleFactory =
            CoCreateInstance(&AppxBundleFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| e.to_string())?;
        let bundle = factory
            .CreateBundleReader(&stream)
            .map_err(|e| e.to_string())?;
        let manifest = bundle.GetManifest().map_err(|e| e.to_string())?;
        // Store bundle wrapper versions are independent of their application payload version.
        check_id(&manifest.GetPackageId().map_err(|e| e.to_string())?, None)?;
        let packages = manifest.GetPackageInfoItems().map_err(|e| e.to_string())?;
        let appx: IAppxFactory = CoCreateInstance(&AppxFactory, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| e.to_string())?;
        let mut applicable = 0;
        while packages
            .GetHasCurrent()
            .map_err(|e| e.to_string())?
            .as_bool()
        {
            let info = packages.GetCurrent().map_err(|e| e.to_string())?;
            if info.GetPackageType().map_err(|e| e.to_string())?
                == APPX_BUNDLE_PAYLOAD_PACKAGE_TYPE_APPLICATION
            {
                let id = info.GetPackageId().map_err(|e| e.to_string())?;
                check_id(&id, Some(version))?;
                let arch = id.GetArchitecture().map_err(|e| e.to_string())?;
                let mut system = SYSTEM_INFO::default();
                GetNativeSystemInfo(&mut system);
                let expected = match system.Anonymous.Anonymous.wProcessorArchitecture {
                    PROCESSOR_ARCHITECTURE_AMD64 => APPX_PACKAGE_ARCHITECTURE_X64,
                    PROCESSOR_ARCHITECTURE_ARM64 => APPX_PACKAGE_ARCHITECTURE_ARM64,
                    PROCESSOR_ARCHITECTURE_INTEL => APPX_PACKAGE_ARCHITECTURE_X86,
                    _ => return Err("unsupported native OS architecture".into()),
                };
                if arch == expected {
                    let filename = info.GetFileName().map_err(|e| e.to_string())?;
                    let payload = bundle
                        .GetPayloadPackage(PCWSTR(filename.0))
                        .map_err(|e| e.to_string());
                    CoTaskMemFree(Some(filename.0 as _));
                    let reader = appx
                        .CreatePackageReader(&payload?.GetStream().map_err(|e| e.to_string())?)
                        .map_err(|e| e.to_string())?;
                    let app_manifest = reader.GetManifest().map_err(|e| e.to_string())?;
                    check_id(
                        &app_manifest.GetPackageId().map_err(|e| e.to_string())?,
                        Some(version),
                    )?;
                    let v3: IAppxManifestReader3 =
                        app_manifest.cast().map_err(|e| e.to_string())?;
                    let families = v3.GetTargetDeviceFamilies().map_err(|e| e.to_string())?;
                    let os = os_version()?;
                    let mut supported = false;
                    while families
                        .GetHasCurrent()
                        .map_err(|e| e.to_string())?
                        .as_bool()
                    {
                        let f = families.GetCurrent().map_err(|e| e.to_string())?;
                        let name = take_string(f.GetName().map_err(|e| e.to_string())?)?;
                        if ["Windows.Desktop", "Windows.Universal"].contains(&name.as_str())
                            && f.GetMinVersion().map_err(|e| e.to_string())? <= os
                        {
                            supported = true;
                        }
                        let _ = families.MoveNext().map_err(|e| e.to_string())?;
                    }
                    if !supported {
                        return Err("bundle requires a newer or unsupported Windows version".into());
                    }
                    applicable += 1;
                }
            }
            let _ = packages.MoveNext().map_err(|e| e.to_string())?;
        }
        if applicable != 1 {
            return Err("missing or ambiguous applicable bundle payload".into());
        }
    }
    artifact.check_path()
}

fn os_version() -> Result<u64> {
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
    }
    // SAFETY: the documented OSVERSIONINFOW buffer is initialized to its exact size.
    unsafe {
        let mut info: OSVERSIONINFOW = zeroed();
        info.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
        if RtlGetVersion(&mut info) != 0 {
            return Err("Windows version unavailable".into());
        }
        Ok(((info.dwMajorVersion as u64) << 48)
            | ((info.dwMinorVersion as u64) << 32)
            | ((info.dwBuildNumber as u64) << 16))
    }
}

pub fn deploy(path: &Path) -> Result<()> {
    deploy_with_timeout(path, None)
}

pub(crate) fn deploy_automatic(path: &Path) -> Result<()> {
    deploy_with_timeout(path, Some(Duration::from_secs(120)))
}

#[derive(Debug, PartialEq, Eq)]
enum Deadline {
    Poll,
    Cancel,
    FallBack,
}

fn deployment_deadline(
    operation_age: Duration,
    time_since_cancel: Option<Duration>,
    timeout: Duration,
) -> Deadline {
    match time_since_cancel {
        Some(age) if age >= Duration::from_secs(15) => Deadline::FallBack,
        Some(_) => Deadline::Poll,
        None if operation_age >= timeout => Deadline::Cancel,
        None => Deadline::Poll,
    }
}

fn deploy_with_timeout(path: &Path, timeout: Option<Duration>) -> Result<()> {
    let path = wide(path);
    let mut url = vec![0u16; 32768];
    let mut length = url.len() as u32;
    // SAFETY: conversion writes only into the caller-sized buffer.
    unsafe {
        windows::Win32::UI::Shell::UrlCreateFromPathW(
            PCWSTR(path.as_ptr()),
            PWSTR(url.as_mut_ptr()),
            &mut length,
            0,
        )
        .map_err(|e| e.to_string())?;
    }
    let url =
        Uri::CreateUri(&HSTRING::from_wide(&url[..length as usize])).map_err(|e| e.to_string())?;
    let operation = PackageManager::new()
        .and_then(|p| p.AddPackageAsync(&url, None, DeploymentOptions::None))
        .map_err(|e| e.to_string())?;
    let result = if let Some(timeout) = timeout {
        let started = Instant::now();
        let mut cancellation: Option<(Instant, windows::core::Result<()>)> = None;
        while operation
            .Status()
            .map_err(|e| format!("package deployment: {e}"))?
            == AsyncStatus::Started
        {
            let since_cancel = cancellation.as_ref().map(|(time, _)| time.elapsed());
            match deployment_deadline(started.elapsed(), since_cancel, timeout) {
                Deadline::Poll => {}
                Deadline::Cancel => cancellation = Some((Instant::now(), operation.Cancel())),
                Deadline::FallBack => {
                    return Err(match cancellation.and_then(|(_, result)| result.err()) {
                        None => "automatic deployment did not settle after cancellation".into(),
                        Some(error) => format!("automatic deployment cancellation failed: {error}"),
                    });
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        operation.GetResults()
    } else {
        operation.join()
    }
    .map_err(|e| format!("package deployment: {e}"))?;
    deployment_result(result)
}

fn deployment_result(result: DeploymentResult) -> Result<()> {
    let error = result.ExtendedErrorCode().map_err(|e| e.to_string())?;
    error.ok().map_err(|e| {
        format!(
            "{}: {}",
            e,
            result
                .ErrorText()
                .map(|s| s.to_string())
                .unwrap_or_default()
        )
    })
}

pub fn find_installed(full_name: &str) -> Result<Installation> {
    let package = PackageManager::new()
        .and_then(|p| {
            p.FindPackageByUserSecurityIdPackageFullName(&HSTRING::new(), &HSTRING::from(full_name))
        })
        .map_err(|e| e.to_string())?;
    from_package(&package)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::{
        core::{Error, Type},
        Win32::Foundation::E_POINTER,
    };

    #[test]
    fn deployment_timeout_requests_cancel_once_and_allows_settlement_before_fallback() {
        let timeout = Duration::from_secs(120);
        assert_eq!(
            deployment_deadline(timeout - Duration::from_millis(1), None, timeout),
            Deadline::Poll
        );
        assert_eq!(
            deployment_deadline(timeout, None, timeout),
            Deadline::Cancel
        );
        assert_eq!(
            deployment_deadline(timeout, Some(Duration::ZERO), timeout),
            Deadline::Poll
        );
        assert_eq!(
            deployment_deadline(timeout, Some(Duration::from_secs(14)), timeout),
            Deadline::Poll
        );
        assert_eq!(
            deployment_deadline(timeout, Some(Duration::from_secs(15)), timeout),
            Deadline::FallBack
        );
    }

    #[test]
    fn app_installer_successful_null_is_absent() {
        // SAFETY: null is a valid absent interface ABI value; no object is dereferenced.
        let info = S_OK.and_then(|| unsafe { Type::from_abi(std::ptr::null_mut()) });
        assert_eq!(has_app_installer(info), Ok(false));
    }

    #[test]
    fn app_installer_pointer_failure_is_not_absence() {
        assert!(has_app_installer(Err(Error::from_hresult(E_POINTER))).is_err());
    }
}
