// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::{
    policy::{Version, FAMILY},
    windows_adapter::{pin_ancestors, wide},
    Result,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsString,
    fs::{File, OpenOptions},
    mem::{size_of, MaybeUninit},
    os::windows::{
        ffi::OsStringExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{PCWSTR, PWSTR},
    Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE},
        Storage::{
            FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ},
            Packaging::Appx::*,
        },
        System::{Com::CoTaskMemFree, Threading::*, IO::DeviceIoControl},
        UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath, KNOWN_FOLDER_FLAG},
    },
};

const ALIAS: &str = "wtai.exe";
const AUMID: &str = "Microsoft.IntelligentTerminal_8wekyb3d8bbwe!App";
const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00a8;
const IO_REPARSE_TAG_APPEXECLINK: u32 = 0x8000_001b;
const MAX_COMMAND: usize = 32767;
const ALIAS_SETTLE_TIME: Duration = Duration::from_secs(3);
const ALIAS_POLL_INTERVAL: Duration = Duration::from_millis(100);

// These Kernel32 APIs live behind a windows-rs feature not used elsewhere in this crate.
#[link(name = "kernel32")]
extern "system" {
    fn GetCommandLineW() -> PCWSTR;
    fn GetEnvironmentStringsW() -> PWSTR;
    fn FreeEnvironmentStringsW(block: PWSTR) -> i32;
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Relaunch {
    arguments: Vec<u16>,
    directory: Vec<u16>,
    environment_digest: [u8; 32],
    show: u16,
}

impl Relaunch {
    pub(crate) fn capture(show: i32) -> Result<Self> {
        if query_text(256, |size, buffer| {
            // SAFETY: query_text supplies a writable, correctly sized buffer.
            unsafe { GetCurrentPackageFamilyName(size, Some(buffer)) }
        })? != FAMILY
        {
            return Err("caller is not the stable Terminal package".into());
        }
        let directory =
            env::current_dir().map_err(|e| format!("relaunch working directory: {e}"))?;
        let result = Self {
            arguments: argument_tail(command_line()?)?.to_vec(),
            directory: wide(directory),
            environment_digest: environment_digest()?,
            show: u16::try_from(show).map_err(|_| "invalid relaunch show mode")?,
        };
        result.validate_context()?;
        Ok(result)
    }

    fn validate_context(&self) -> Result<()> {
        if self.show > 11
            || self.arguments.len() >= MAX_COMMAND
            || self.arguments.contains(&0)
            || self.arguments.first().is_some_and(|c| *c <= 0x20)
            || self.directory.len() >= MAX_COMMAND
        {
            return Err("invalid relaunch context".into());
        }
        let directory = self
            .directory
            .strip_suffix(&[0])
            .filter(|value| !value.contains(&0))
            .map(OsString::from_wide)
            .map(PathBuf::from)
            .ok_or("invalid relaunch working directory")?;
        if !directory.is_absolute() || !directory.is_dir() {
            return Err("original relaunch working directory is unavailable".into());
        }
        if self.environment_digest != environment_digest()? {
            return Err("original relaunch environment was not inherited".into());
        }
        Ok(())
    }

    pub(crate) fn validate(&self) -> Result<()> {
        self.validate_context()?;
        self.checked_alias().map(drop)
    }

    pub(crate) fn launch_at_least(&self, minimum: Option<Version>) -> Result<()> {
        self.validate_context()?;
        let deadline = Instant::now() + ALIAS_SETTLE_TIME;
        // Registration and its execution alias can become visible separately.
        // Retry only discovery; never repeat process creation.
        let target = wait_for_target(
            minimum,
            || self.checked_alias(),
            || {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return false;
                }
                thread::sleep(remaining.min(ALIAS_POLL_INTERVAL));
                true
            },
        )?;
        self.validate_context()?;
        self.spawn(&target.alias, |process| target.verify_child(process))?;
        Ok(())
    }

    fn checked_alias(&self) -> Result<(Version, AliasTarget)> {
        let (version, package, image) = registered_target()?;
        // The per-family alias is independent of the user-configurable alias on PATH.
        // https://devblogs.microsoft.com/insidemsix/activation-via-command-line/
        let directory = local_app_data()?
            .join(r"Microsoft\WindowsApps")
            .join(FAMILY);
        let guards = pin_ancestors(&directory)?;
        let alias = directory.join(ALIAS);
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(&alias)
            .map_err(|e| format!("open stable Terminal execution alias: {e}"))?;
        let mut reparse = [0u8; 16 * 1024];
        let mut count = 0;
        // SAFETY: the retained file and the bounded output buffer remain valid throughout the call.
        unsafe {
            DeviceIoControl(
                HANDLE(file.as_raw_handle()),
                FSCTL_GET_REPARSE_POINT,
                None,
                0,
                Some(reparse.as_mut_ptr().cast()),
                reparse.len() as u32,
                Some(&mut count),
                None,
            )
        }
        .map_err(|e| format!("inspect stable Terminal execution alias: {e}"))?;
        validate_reparse(&reparse[..count as usize], &image)?;
        self.launch_command(&alias)?;
        Ok((
            version,
            AliasTarget {
                alias,
                package,
                image,
                _file: file,
                _guards: guards,
            },
        ))
    }

    fn launch_command(&self, application: &Path) -> Result<Vec<u16>> {
        let mut application = wide(application);
        application.pop();
        // CreateProcessW limits the module-name portion to MAX_PATH when
        // lpApplicationName is NULL.
        if application.len() >= 260 || application.iter().any(|c| matches!(*c, 0 | 34)) {
            return Err("invalid relaunch executable path".into());
        }
        let mut command = vec![b'"' as u16];
        command.extend(application);
        command.push(b'"' as u16);
        if !self.arguments.is_empty() {
            command.push(b' ' as u16);
            command.extend_from_slice(&self.arguments);
        }
        command.push(0);
        if command.len() > MAX_COMMAND {
            return Err("original arguments do not fit the relaunch command line".into());
        }
        Ok(command)
    }

    fn spawn(
        &self,
        application: &Path,
        verify: impl FnOnce(HANDLE) -> Result<()>,
    ) -> Result<OwnedHandle> {
        let mut command = self.launch_command(application)?;
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            dwFlags: STARTF_USESHOWWINDOW,
            wShowWindow: self.show,
            ..Default::default()
        };
        let mut child = PROCESS_INFORMATION::default();
        // SAFETY: mutable command, NUL-terminated directory, and startup/output structures
        // remain live through creation. Both returned handles are adopted exactly once.
        let (process, thread) = unsafe {
            // An absolute, quoted alias as argv[0] uses the ordinary Win32 alias activation
            // path without a shell or executable search. The environment is inherited.
            CreateProcessW(
                PCWSTR::null(),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_SUSPENDED,
                None,
                PCWSTR(self.directory.as_ptr()),
                &startup,
                &mut child,
            )
            .map_err(|e| format!("create suspended Terminal relaunch: {e}"))?;
            (
                OwnedHandle::from_raw_handle(child.hProcess.0),
                OwnedHandle::from_raw_handle(child.hThread.0),
            )
        };
        let handle = HANDLE(process.as_raw_handle());
        let result = verify(handle).and_then(|()| {
            // SAFETY: the primary thread remains owned and suspended until this call.
            if unsafe { ResumeThread(HANDLE(thread.as_raw_handle())) } != 1 {
                return Err("could not resume verified Terminal relaunch".into());
            }
            Ok(())
        });
        if let Err(error) = result {
            // SAFETY: only the process just created by this invocation is terminated.
            unsafe { TerminateProcess(handle, 1) }
                .map_err(|e| format!("{error}; terminate suspended process: {e}"))?;
            return Err(error);
        }
        Ok(process)
    }
}

struct AliasTarget {
    alias: PathBuf,
    package: OsString,
    image: PathBuf,
    _file: File,
    _guards: Vec<File>,
}

impl AliasTarget {
    fn verify_child(&self, child: HANDLE) -> Result<()> {
        // SAFETY: the child is retained and both query buffers are writable.
        let (package, aumid) = unsafe {
            (
                query_text(256, |size, buffer| {
                    GetPackageFullName(child, size, Some(buffer))
                })?,
                query_text(256, |size, buffer| {
                    GetApplicationUserModelId(child, size, Some(buffer))
                })?,
            )
        };
        let mut image = vec![0u16; MAX_COMMAND];
        let mut size = image.len() as u32;
        // SAFETY: the exact child and the bounded output buffer remain live.
        unsafe {
            QueryFullProcessImageNameW(
                child,
                PROCESS_NAME_WIN32,
                PWSTR(image.as_mut_ptr()),
                &mut size,
            )
        }
        .map_err(|e| format!("query suspended relaunch image: {e}"))?;
        if package != self.package
            || aumid != AUMID
            || OsString::from_wide(&image[..size as usize]) != self.image.as_os_str()
        {
            return Err(
                "suspended relaunch does not match the registered Terminal application".into(),
            );
        }
        Ok(())
    }
}

fn query_text(
    capacity: usize,
    get: impl FnOnce(&mut u32, PWSTR) -> windows::Win32::Foundation::WIN32_ERROR,
) -> Result<OsString> {
    let mut buffer = vec![0u16; capacity];
    let mut size = capacity as u32;
    get(&mut size, PWSTR(buffer.as_mut_ptr()))
        .ok()
        .map_err(|e| format!("query relaunch package identity: {e}"))?;
    let text = buffer
        .get(..size as usize)
        .and_then(|value| value.strip_suffix(&[0]))
        .filter(|value| !value.is_empty() && !value.contains(&0))
        .ok_or("invalid relaunch package identity")?;
    Ok(OsString::from_wide(text))
}

pub(crate) fn registered_target() -> Result<(Version, OsString, PathBuf)> {
    let family = wide(FAMILY);
    let mut count = 1;
    let mut name = PWSTR::null();
    let mut buffer = [0u16; 256];
    let mut size = buffer.len() as u32;
    let mut properties = 0;
    // SAFETY: the output arrays and the NUL-terminated family are sized by the supplied counts.
    unsafe {
        FindPackagesByPackageFamily(
            PCWSTR(family.as_ptr()),
            PACKAGE_FILTER_HEAD,
            &mut count,
            Some(&mut name),
            &mut size,
            Some(PWSTR(buffer.as_mut_ptr())),
            Some(&mut properties),
        )
    }
    .ok()
    .map_err(|e| format!("find stable Terminal registration for this user: {e}"))?;
    if count != 1
        || name.as_ptr() != buffer.as_mut_ptr()
        || properties & PACKAGE_PROPERTY_DEVELOPMENT_MODE != 0
    {
        return Err("no unique production Terminal package is registered for this user".into());
    }
    let full = buffer
        .get(..size as usize)
        .and_then(|value| value.strip_suffix(&[0]))
        .filter(|value| !value.is_empty() && !value.contains(&0))
        .ok_or("invalid registered Terminal package name")?;
    let root = query_text(MAX_COMMAND, |size, path| {
        // SAFETY: name points to the still-live NUL-terminated full name in buffer.
        unsafe { GetPackagePathByFullName(PCWSTR(name.as_ptr()), size, Some(path)) }
    })?;
    let image = PathBuf::from(root).join(ALIAS);
    if !image.is_absolute() {
        return Err("registered Terminal image path is not absolute".into());
    }
    let version = registered_version(&buffer[..size as usize])?;
    Ok((version, OsString::from_wide(full), image))
}

fn registered_version(name: &[u16]) -> Result<Version> {
    if name.last() != Some(&0) {
        return Err("invalid registered Terminal package name".into());
    }
    let name = PCWSTR(name.as_ptr());
    let mut size = 0;
    // SAFETY: name points to the still-live NUL-terminated registered full name.
    let sizing = unsafe { PackageIdFromFullName(name, PACKAGE_INFORMATION_BASIC, &mut size, None) };
    if sizing != ERROR_INSUFFICIENT_BUFFER
        || !(size_of::<PACKAGE_ID>()..=32768).contains(&(size as usize))
    {
        return Err("could not size registered Terminal package identity".into());
    }
    let mut buffer = vec![
        MaybeUninit::<PACKAGE_ID>::uninit();
        (size as usize).div_ceil(size_of::<PACKAGE_ID>())
    ];
    // SAFETY: the aligned output storage is writable for the requested byte count. On
    // success Windows stores a PACKAGE_ID at the start, followed by its string data.
    let fields = unsafe {
        PackageIdFromFullName(
            name,
            PACKAGE_INFORMATION_BASIC,
            &mut size,
            Some(buffer.as_mut_ptr().cast()),
        )
        .ok()
        .map_err(|e| format!("read registered Terminal package version: {e}"))?;
        let package = buffer[0].as_ptr();
        std::ptr::addr_of!((*package).version)
            .read_unaligned()
            .Anonymous
            .Anonymous
    };
    Ok(Version([
        fields.Major,
        fields.Minor,
        fields.Build,
        fields.Revision,
    ]))
}

fn local_app_data() -> Result<PathBuf> {
    // SAFETY: Windows allocates the NUL-terminated result with its COM allocator.
    unsafe {
        let value = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KNOWN_FOLDER_FLAG(0), None)
            .map_err(|e| format!("resolve local app data for execution alias: {e}"))?;
        if value.is_null() {
            return Err("known folder returned no LocalAppData path".into());
        }
        let path = PathBuf::from(OsString::from_wide(value.as_wide()));
        CoTaskMemFree(Some(value.as_ptr().cast()));
        if !path.is_absolute() {
            return Err("LocalAppData path is not absolute".into());
        }
        Ok(path)
    }
}

fn validate_reparse(bytes: &[u8], image: &Path) -> Result<()> {
    // Only accept the observed APPEXECLINK layout (DWORD 3, then four UTF-16
    // strings); this payload format is not a public API. The kernel-created
    // process is checked independently before resuming.
    let [t0, t1, t2, t3, l0, l1, _, _, 3, 0, 0, 0, fields @ ..] = bytes else {
        return Err("unsupported Terminal execution alias layout".into());
    };
    if u32::from_le_bytes([*t0, *t1, *t2, *t3]) != IO_REPARSE_TAG_APPEXECLINK
        || usize::from(u16::from_le_bytes([*l0, *l1])) + 8 != bytes.len()
        || fields.len() % 2 != 0
    {
        return Err("invalid Terminal execution alias reparse data".into());
    }
    let fields = fields
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect::<Vec<_>>();
    let mut fields = fields.split(|unit| *unit == 0);
    if fields.next().map(OsString::from_wide).as_deref() != Some(FAMILY.as_ref())
        || fields.next().map(OsString::from_wide).as_deref() != Some(AUMID.as_ref())
        || fields.next().map(OsString::from_wide).as_deref() != Some(image.as_os_str())
        || fields.next() != Some(&[b'0' as u16])
        || fields.next() != Some(&[])
        || fields.next().is_some()
    {
        return Err("execution alias is not bound to the registered Terminal application".into());
    }
    Ok(())
}

fn command_line() -> Result<&'static [u16]> {
    // SAFETY: Windows owns the immutable command-line string for the process lifetime.
    let command = unsafe { GetCommandLineW() };
    if command.is_null() {
        return Err("original command line is unavailable".into());
    }
    Ok(unsafe { std::slice::from_raw_parts(command.as_ptr(), command.len()) })
}

fn wait_for_target<T>(
    minimum: Option<Version>,
    mut resolve: impl FnMut() -> Result<(Version, T)>,
    mut retry: impl FnMut() -> bool,
) -> Result<T> {
    loop {
        let error = match resolve() {
            Ok((version, target)) if minimum.is_none_or(|minimum| version >= minimum) => {
                return Ok(target);
            }
            Ok((version, _)) => format!(
                "registered Terminal version {} is older than the deployed update",
                version.full()
            ),
            Err(error) => error,
        };
        if !retry() {
            return Err(error);
        }
    }
}

fn argument_tail(command: &[u16]) -> Result<&[u16]> {
    if command.first().is_none_or(|c| *c <= 0x20) {
        return Err("original command line has no executable".into());
    }
    // Skip only argv[0] and its separators, matching the WinMain shim. Interior
    // and trailing argument text must never be parsed or quoted again.
    let mut quoted = false;
    let mut tail = command;
    while let Some((&c, rest)) = tail.split_first() {
        if !quoted && c <= 0x20 {
            break;
        }
        if c == b'"' as u16 {
            quoted = !quoted;
        }
        tail = rest;
    }
    if quoted {
        return Err("original executable name has unbalanced quotes".into());
    }
    Ok(&tail[tail.iter().position(|c| *c > 0x20).unwrap_or(tail.len())..])
}

fn environment_digest() -> Result<[u8; 32]> {
    // SAFETY: Windows supplies a copy of the complete double-NUL-terminated environment.
    unsafe {
        let block = GetEnvironmentStringsW();
        if block.is_null() {
            return Err("original relaunch environment is unavailable".into());
        }
        let mut digest = Sha256::new();
        let mut ptr = block.as_ptr();
        let mut previous = 1;
        loop {
            let current = *ptr;
            digest.update(current.to_le_bytes());
            if current == 0 && previous == 0 {
                break;
            }
            previous = current;
            ptr = ptr.add(1);
        }
        if FreeEnvironmentStringsW(block) == 0 {
            return Err("could not release relaunch environment snapshot".into());
        }
        Ok(digest.finalize().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::WAIT_OBJECT_0;

    const CHILD: &str = "relaunch::tests::raw_process_child";
    const RAW_ARGUMENTS: &str = r#""one  two" "" "x\\\"y"    "#;

    #[test]
    fn waits_for_consistent_registration_at_or_above_successful_deploy_version() {
        let stale = Version([1, 0, 0, 0]);
        let minimum = Version([2, 0, 0, 0]);
        let newer = Version([3, 0, 0, 0]);
        let mut probes = [
            Ok((stale, "old target")),
            Err("registration and alias temporarily disagree".into()),
            Ok((newer, "updated target")),
        ]
        .into_iter();
        let mut retries = 0;
        let mut activated = vec![];
        let result = wait_for_target(
            Some(minimum),
            || probes.next().expect("unexpected extra probe"),
            || {
                retries += 1;
                retries <= 2
            },
        )
        .and_then(|target| {
            activated.push(target);
            Err::<(), _>("activation failed".into())
        });
        assert_eq!(activated, ["updated target"]);
        assert_eq!(result, Err("activation failed".into()));
        assert_eq!(retries, 2);
    }

    #[test]
    fn failure_can_relaunch_current_registration_but_success_cannot_launch_stale() {
        let stale = Version([1, 0, 0, 0]);
        let minimum = Version([2, 0, 0, 0]);
        assert_eq!(
            wait_for_target(None, || Ok((stale, "old target")), || false).unwrap(),
            "old target",
        );
        assert!(wait_for_target(Some(minimum), || Ok((stale, "old target")), || false).is_err());
        assert!(wait_for_target::<&str>(None, || Err("wrong alias".into()), || false).is_err());
    }

    #[test]
    fn registered_version_reads_all_four_windows_package_version_components() {
        let full = wide("Microsoft.IntelligentTerminal_1.2.3456.7_x64__8wekyb3d8bbwe");
        assert_eq!(registered_version(&full).unwrap(), Version([1, 2, 3456, 7]),);
    }

    fn test_context(digest: [u8; 32]) -> Relaunch {
        Relaunch {
            arguments: vec![],
            directory: wide(env::current_exe().unwrap().parent().unwrap()),
            environment_digest: digest,
            show: 7,
        }
    }

    #[test]
    fn raw_argument_tail_preserves_quoting_and_spacing() {
        let expected = r#"--title "one  two" "" "x\\\"y"   "#;
        let command = format!("\"C:\\Program Files\\Terminal.exe\"\t  {expected}");
        assert_eq!(
            argument_tail(&command.encode_utf16().collect::<Vec<_>>()).unwrap(),
            expected.encode_utf16().collect::<Vec<_>>()
        );
    }

    #[test]
    fn relaunch_passes_raw_arguments_cwd_environment_and_show_to_a_real_process() {
        let current_exe = env::current_exe().unwrap();
        let mut context = test_context(environment_digest().unwrap());
        let digest = format!("{:02x?}", context.environment_digest);
        let digest = digest.replace([',', ' ', '[', ']'], "");
        context.arguments = format!("--ignored --exact {CHILD} -- {RAW_ARGUMENTS}{digest}")
            .encode_utf16()
            .collect();
        let serialized = serde_json::to_string(&context).unwrap();
        let context: Relaunch = serde_json::from_str(&serialized).unwrap();
        context.validate_context().unwrap();
        let child = context.spawn(&current_exe, |_| Ok(())).unwrap();
        // SAFETY: the retained process handle remains valid throughout the wait and exit query.
        unsafe {
            let handle = HANDLE(child.as_raw_handle());
            if WaitForSingleObject(handle, 10_000) != WAIT_OBJECT_0 {
                TerminateProcess(handle, 1).unwrap();
                panic!("relaunch test child did not exit");
            }
            let mut exit = 1;
            GetExitCodeProcess(handle, &mut exit).unwrap();
            assert_eq!(exit, 0);
        }
    }

    #[test]
    #[ignore = "launched by relaunch_passes_raw_arguments_cwd_environment_and_show_to_a_real_process"]
    fn raw_process_child() {
        let digest =
            format!("{:02x?}", environment_digest().unwrap()).replace([',', ' ', '[', ']'], "");
        let expected = format!("--ignored --exact {CHILD} -- {RAW_ARGUMENTS}{digest}");
        assert_eq!(
            argument_tail(command_line().unwrap()).unwrap(),
            expected.encode_utf16().collect::<Vec<_>>(),
        );
        assert_eq!(
            env::current_dir().unwrap(),
            env::current_exe().unwrap().parent().unwrap()
        );
        let mut startup = STARTUPINFOW::default();
        // SAFETY: GetStartupInfoW writes only to the initialized startup structure.
        unsafe { GetStartupInfoW(&mut startup) };
        assert!(startup.dwFlags.contains(STARTF_USESHOWWINDOW));
        assert_eq!(startup.wShowWindow, 7);
    }

    #[test]
    fn alias_cannot_target_another_family_application_or_image() {
        fn record(family: &str, aumid: &str, image: &str) -> Vec<u8> {
            let fields: Vec<u8> = format!("{family}\0{aumid}\0{image}\00\0")
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect();
            let mut header = IO_REPARSE_TAG_APPEXECLINK.to_le_bytes().to_vec();
            header.extend(((fields.len() + 4) as u16).to_le_bytes());
            header.extend([0, 0, 3, 0, 0, 0]);
            header.extend(fields);
            header
        }

        let image = r"C:\Program Files\WindowsApps\stable_123\wtai.exe";
        let expected = Path::new(image);
        assert!(validate_reparse(&record(FAMILY, AUMID, image), expected).is_ok());
        for fake in [
            record("OtherFamily", AUMID, image),
            record(FAMILY, "OtherFamily!App", image),
            record(FAMILY, AUMID, r"C:\other\wtai.exe"),
            vec![0; 20],
        ] {
            assert!(validate_reparse(&fake, expected).is_err());
        }
    }

    #[test]
    fn rejects_a_real_suspended_process_without_terminal_identity() {
        let current_exe = env::current_exe().unwrap();
        let context = test_context(environment_digest().unwrap());
        let target = AliasTarget {
            alias: current_exe.clone(),
            package: OsString::from("anything"),
            image: current_exe,
            _file: File::open(env::current_exe().unwrap()).unwrap(),
            _guards: Vec::new(),
        };
        let error = context
            .spawn(&target.alias, |child| target.verify_child(child))
            .unwrap_err();
        assert!(error.contains("package identity"), "{error}");
    }

    #[test]
    #[ignore = "read-only smoke check for a machine with stable Terminal already registered"]
    fn inspect_existing_registration_without_launching() {
        let context = test_context(environment_digest().unwrap());
        context.validate().unwrap();
    }

    #[test]
    #[ignore = "read-only smoke check for a machine with App Installer already registered"]
    fn suspended_app_alias_exposes_registered_identity() {
        let context = test_context(environment_digest().unwrap());
        let alias = local_app_data()
            .unwrap()
            .join(r"Microsoft\WindowsApps\Microsoft.DesktopAppInstaller_8wekyb3d8bbwe\winget.exe");
        let error = context
            .spawn(&alias, |child| {
                // SAFETY: the test retains the suspended process through these synchronous queries.
                let (package, aumid) = unsafe {
                    (
                        query_text(256, |size, buffer| {
                            GetPackageFullName(child, size, Some(buffer))
                        })?,
                        query_text(256, |size, buffer| {
                            GetApplicationUserModelId(child, size, Some(buffer))
                        })?,
                    )
                };
                if !package
                    .to_string_lossy()
                    .starts_with("Microsoft.DesktopAppInstaller_")
                    || aumid != "Microsoft.DesktopAppInstaller_8wekyb3d8bbwe!winget"
                {
                    return Err("wrong App Installer alias activation identity".into());
                }
                Err("identity verified without starting child code".into())
            })
            .unwrap_err();
        assert_eq!(error, "identity verified without starting child code");
    }
}
