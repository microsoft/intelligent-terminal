// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::{
    automatic::{
        commit_manual, consent_file, deploy_then_relaunch, settle_bootstrap, Pending, PendingStore,
    },
    engine::{Artifact, Platform},
    helper_trust::Signature,
    isolation::{pin_private_directory, reclaim_attempts, STAGED_FILES},
    launch_gate, network, package,
    policy::{self, Installation, Origin, Update, Version},
    relaunch::Relaunch,
    windows_adapter::{
        pin_ancestors, signature_status, verify_helper, verify_signature, wait_for_shutdown, wide,
        LockedArtifact,
    },
    Result,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    mem::{size_of, zeroed},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    time::Duration,
};
use windows::{
    core::{PCWSTR, PWSTR},
    Win32::{
        Foundation::*,
        Storage::{FileSystem::FILE_FLAG_DELETE_ON_CLOSE, Packaging::Appx::*},
        System::{
            Com::CoCreateGuid, JobObjects::*, Threading::*,
            WindowsProgramming::PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_ENABLE_PROCESS_TREE,
        },
    },
};

pub const HELPER_PRODUCT: &str = "Intelligent Terminal Updater";

// DWORD64 process-creation mitigation fields from the Windows SDK winbase.h.
const IMAGE_LOAD_PREFER_SYSTEM32_ALWAYS_ON: u64 = 1 << 60;
const BLOCK_NON_MICROSOFT_BINARIES_ALWAYS_ON: u64 = 1 << 44;
const IMAGE_LOAD_NO_REMOTE_ALWAYS_ON: u64 = 1 << 52;
const IMAGE_LOAD_NO_LOW_LABEL_ALWAYS_ON: u64 = 1 << 56;

pub fn spawn_with_handles(
    application: &std::path::Path,
    arguments: &str,
    handles: &[HANDLE],
) -> Result<OwnedHandle> {
    let attributes = Attributes::new(handles)?;
    let application_text = wide(application);
    let mut command = wide(format!("\"{}\" {arguments}", application.display()));
    let directory = wide(application.parent().ok_or("no helper directory")?);
    // SAFETY: startup structures, attribute storage, handle list, and strings
    // remain live through the synchronous creation; returned handles are adopted once.
    unsafe {
        let mut startup: STARTUPINFOEXW = zeroed();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = attributes.list;
        let mut process: PROCESS_INFORMATION = zeroed();
        CreateProcessW(
            PCWSTR(application_text.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            true,
            creation_flags()?,
            None,
            PCWSTR(directory.as_ptr()),
            &startup.StartupInfo,
            &mut process,
        )
        .map_err(|e| format!("external updater launch: {e}"))?;
        drop(owned(process.hThread));
        Ok(owned(process.hProcess))
    }
}

fn creation_flags() -> Result<PROCESS_CREATION_FLAGS> {
    let mut flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW;
    // Breakaway is only needed for a job that can die with its owner; requesting
    // it unconditionally makes ordinary restricted, non-killing jobs deny launch.
    // SAFETY: job information is written into a correctly sized owned structure.
    unsafe {
        let mut in_job = windows::core::BOOL(0);
        IsProcessInJob(GetCurrentProcess(), None, &mut in_job).map_err(|e| e.to_string())?;
        if in_job.as_bool() {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            QueryInformationJobObject(
                None,
                JobObjectExtendedLimitInformation,
                &mut info as *mut _ as _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                None,
            )
            .map_err(|e| e.to_string())?;
            let limits = info.BasicLimitInformation.LimitFlags;
            if limits.contains(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE) {
                if limits.contains(JOB_OBJECT_LIMIT_BREAKAWAY_OK) {
                    flags |= CREATE_BREAKAWAY_FROM_JOB;
                }
                // A non-breakaway host job can contain unrelated processes and
                // outlive this parent. Do not confuse parent exit with job-owner
                // exit; package identity is independently checked before ready.
            }
        }
    }
    Ok(flags)
}
pub fn wait_ready(child: HANDLE, ready: HANDLE, timeout: Duration) -> Result<()> {
    // SAFETY: callers retain both synchronization-capable handles for this wait.
    unsafe {
        let status = WaitForMultipleObjects(
            &[child, ready],
            false,
            timeout.as_millis().min(u32::MAX as u128) as u32,
        );
        if status != WAIT_EVENT(WAIT_OBJECT_0.0 + 1)
            || WaitForSingleObject(child, 0) != WAIT_TIMEOUT
        {
            return Err("updater did not become ready".into());
        }
    }
    Ok(())
}

fn owned(handle: HANDLE) -> OwnedHandle {
    // SAFETY: callers transfer a newly-created uniquely-owned kernel handle.
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}
fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

pub fn digest(file: &File) -> Result<[u8; 32]> {
    let mut reader = file.try_clone().map_err(|e| e.to_string())?;
    reader.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let count = reader.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(hash.finalize().into())
}

pub struct WindowsPlatform {
    staged: Option<Staged>,
    installation: Option<Installation>,
    cache: Option<PendingStore>,
    cached: Option<Pending>,
    settings_path: Option<PathBuf>,
    reverified_in_place: bool,
}

fn reopen_automatic_cache<T>(
    automatic: bool,
    cached: Option<&Pending>,
    reopen: impl FnOnce(&Pending) -> Result<T>,
) -> Result<Option<T>> {
    let Some(cached) = cached.filter(|_| automatic) else {
        return Ok(None);
    };
    match reopen(cached) {
        Ok(stage) => Ok(Some(stage)),
        Err(error) if cached.is_consumed() => Err(error),
        // A broken unconsumed cache can be replaced by a newly verified download.
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn automatic_cache_reopens_in_place_and_manual_does_not_use_that_route() {
        let version = Version([1, 0, 0, 1]);
        let cached = Pending::verified(
            "installed".into(),
            "verified-directory".into(),
            version,
            Ok(()),
        )
        .unwrap();
        let reused =
            reopen_automatic_cache(true, Some(&cached), |record| Ok(record.directory.clone()))
                .unwrap();
        assert_eq!(reused.as_deref(), Some("verified-directory"));
        assert_eq!(
            reopen_automatic_cache::<()>(false, Some(&cached), |_| panic!(
                "manual stages separately"
            ))
            .unwrap(),
            None
        );
        assert_eq!(
            reopen_automatic_cache::<()>(true, None, |_| panic!("no cache")).unwrap(),
            None
        );
    }

    #[test]
    fn invalid_cache_can_be_rebuilt_but_cannot_revive_a_consumed_attempt() {
        let version = Version([1, 0, 0, 1]);
        let mut cached = Pending::verified(
            "installed".into(),
            "verified-directory".into(),
            version,
            Ok(()),
        )
        .unwrap();
        assert_eq!(
            reopen_automatic_cache(true, Some(&cached), |_| Err::<(), _>(
                "cached verification failed".into()
            ))
            .unwrap(),
            None
        );
        cached.consume();
        assert!(
            reopen_automatic_cache(true, Some(&cached), |_| Err::<(), _>(
                "cached verification failed".into()
            ))
            .is_err()
        );
    }
}

impl WindowsPlatform {
    pub fn new() -> Self {
        Self {
            staged: None,
            installation: None,
            cache: None,
            cached: None,
            settings_path: None,
            reverified_in_place: false,
        }
    }

    pub(crate) fn for_automatic(settings_path: &Path) -> Self {
        Self {
            settings_path: Some(settings_path.to_owned()),
            ..Self::new()
        }
    }

    fn publish_verified_stage(&mut self, version: Version) -> Result<()> {
        let Some(cache) = self.cache.take() else {
            return Ok(());
        };
        let stage = self.staged.as_mut().ok_or("no verified stage")?;
        let existing = self.cached.take();
        let reused = existing
            .as_ref()
            .is_some_and(|record| record.reusable(&stage.parent_full_name, version));
        if self.settings_path.is_none() && reused {
            // Manual preparation has already copied and verified this payload.
            return Ok(());
        }
        let mut record = if let Some(record) = existing.filter(|_| reused) {
            record
        } else {
            Pending::verified(
                stage.parent_full_name.clone(),
                stage
                    .cleanup
                    .directory
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or("invalid stage name")?
                    .to_owned(),
                version,
                Ok(()), // Both locked artifacts have passed Engine::prepare's trust checks.
            )?
        };
        // Keep the settings snapshot locked through publication. A successful
        // opt-out between selection and the end of download prevents arming.
        let consent = self
            .settings_path
            .as_deref()
            .and_then(|path| consent_file(path).ok().flatten());
        record.arm(consent.is_some());
        cache.save(&record)?;
        if !reused {
            stage.cleanup.armed = false;
        }
        Ok(())
    }
}
impl Default for WindowsPlatform {
    fn default() -> Self {
        Self::new()
    }
}

struct Staged {
    helper: LockedArtifact,
    bundle: LockedArtifact,
    source_digest: [u8; 32],
    caller_signature: Signature,
    store: bool,
    version: Version,
    parent_full_name: String,
    control: Option<Control>,
    cleanup: CacheCleanup,
}

struct CacheCleanup {
    directory: PathBuf,
    armed: bool,
}
impl Drop for CacheCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Ok(guards) = pin_ancestors(&self.directory) {
            for name in STAGED_FILES {
                let _ = fs::remove_file(self.directory.join(name));
            }
            drop(guards);
            // Never recurse: unexpected contents make cleanup fail safely.
            let _ = fs::remove_dir(&self.directory);
        }
    }
}
impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(control) = &self.control {
            if !control.committed {
                // SAFETY: this is the owned cancellation event for this helper.
                // The helper also has a deadline if signaling fails.
                let _ = unsafe { SetEvent(raw(&control.cancel)) };
            }
            // SAFETY: this wrapper retains its exact child process handle.
            let running = unsafe { WaitForSingleObject(raw(&control.child), 0) } != WAIT_OBJECT_0;
            if control.committed || running {
                self.cleanup.armed = false;
            }
        }
    }
}
struct Control {
    commit: OwnedHandle,
    cancel: OwnedHandle,
    child: OwnedHandle,
    committed: bool,
}

impl Platform for WindowsPlatform {
    fn installation(&mut self) -> Result<Option<Installation>> {
        self.installation = package::installation()?;
        Ok(self.installation.clone())
    }
    fn latest(&mut self) -> Result<policy::Release> {
        network::latest()
    }
    fn stage(&mut self, update: &Update) -> Result<()> {
        let installed = self
            .installation
            .as_ref()
            .ok_or("installation not checked")?;
        // A manual click waits for any ongoing download, then copies the
        // trusted cache into its own one-shot handoff directory.
        let cache =
            PendingStore::acquire(Duration::from_secs(310))?.ok_or("update cache is busy")?;
        let root = &cache.root;
        let root_guards = pin_ancestors(&root)?;
        let cached = cache.load().ok().flatten();
        let package = windows::ApplicationModel::Package::Current().map_err(|e| e.to_string())?;
        let package_id = package.Id().map_err(|e| e.to_string())?;
        let parent_full_name = package_id
            .FullName()
            .map_err(|e| e.to_string())?
            .to_string();
        let automatic = self.settings_path.is_some();
        self.reverified_in_place = false;
        if let Some(stage) = reopen_automatic_cache(
            automatic,
            cached
                .as_ref()
                .filter(|record| record.reusable(&parent_full_name, update.version)),
            |record| {
                let stage = Staged::reopen(&cache, record, &package, installed)?;
                if stage
                    .bundle
                    .file
                    .metadata()
                    .map_err(|e| e.to_string())?
                    .len()
                    != update.size
                {
                    return Err("cached bundle size differs from the release".into());
                }
                Ok(stage)
            },
        )? {
            // Reopen retains the original directory and both reverified handles.
            self.staged = Some(stage);
            self.cached = cached;
            self.cache = Some(cache);
            self.reverified_in_place = true;
            return Ok(());
        }
        let keep = cached.as_ref().map(|record| root.join(&record.directory));
        reclaim_attempts(root, keep.as_deref());
        // SAFETY: CoCreateGuid returns a new GUID without retained pointers.
        let id = unsafe { CoCreateGuid().map_err(|e| e.to_string())? };
        let directory = root.join(format!("{id:?}"));
        let mut cleanup = CacheCleanup {
            directory: directory.clone(),
            armed: false,
        };
        let mut directory_guards = crate::isolation::create_private_directory(&directory)?;
        cleanup.armed = true;
        let helper_path = directory.join("TerminalUpdater.exe");
        let bundle_path = directory.join("update.msixbundle");
        let source_root = PathBuf::from(
            package
                .InstalledLocation()
                .and_then(|p| p.Path())
                .map_err(|e| e.to_string())?
                .to_string(),
        );
        let (source_digest, caller_signature) = {
            // These source/installed-payload guards are deliberately NOT retained or inherited.
            let source = LockedArtifact::open(&source_root.join("TerminalUpdater.exe"))?;
            // SAFETY: pseudo-handle is valid for this live process; no ownership transfer.
            let caller_signature =
                unsafe { process_signature(GetCurrentProcess(), &parent_full_name)? };
            verify_helper(&source, caller_signature)?;
            if source.file.metadata().map_err(|e| e.to_string())?.len() > 16 * 1024 * 1024 {
                return Err("installed updater exceeds size limit".into());
            }
            let expected = digest(&source.file)?;
            let mut reader = source.file.try_clone().map_err(|e| e.to_string())?;
            reader.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            let mut target = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&helper_path)
                .map_err(|e| e.to_string())?;
            std::io::copy(&mut reader, &mut target).map_err(|e| e.to_string())?;
            target.sync_all().map_err(|e| e.to_string())?;
            (expected, caller_signature)
        };
        let mut helper = LockedArtifact::open(&helper_path)?;
        // Keep the staging directory guard until the staged files are released,
        // including through the helper's inherited guard list after handoff.
        helper.guards.push(
            directory_guards
                .pop()
                .ok_or("missing staging directory guard")?,
        );
        if digest(&helper.file)? != source_digest {
            return Err("copied updater differs from installed source".into());
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&bundle_path)
            .map_err(|e| e.to_string())?;
        let cached_bundle = cached
            .filter(|record| !automatic && record.reusable(&parent_full_name, update.version))
            .and_then(|record| {
                let directory = root.join(&record.directory);
                let _guard = pin_private_directory(&directory).ok()?;
                let bundle = LockedArtifact::open(&directory.join("update.msixbundle")).ok()?;
                if bundle.file.metadata().ok()?.len() != update.size {
                    return None;
                }
                verify_signature(&bundle, None, installed.origin == Origin::Store).ok()?;
                package::verify_bundle(&bundle, update.version).ok()?;
                Some((record, bundle))
            });
        let (count, reused) = match cached_bundle {
            Some((record, mut bundle)) => {
                bundle
                    .file
                    .seek(SeekFrom::Start(0))
                    .map_err(|e| e.to_string())?;
                (
                    std::io::copy(&mut bundle.file, &mut output).map_err(|e| e.to_string())?,
                    Some(record),
                )
            }
            None => (
                network::fetch(
                    &update.url,
                    &mut output,
                    update.size,
                    Duration::from_secs(300),
                )?,
                None,
            ),
        };
        output.sync_all().map_err(|e| e.to_string())?;
        drop(output);
        if count != update.size {
            return Err("incomplete release bundle".into());
        }
        let bundle = LockedArtifact::open(&bundle_path)?;
        self.staged = Some(Staged {
            helper,
            bundle,
            source_digest,
            caller_signature,
            store: installed.origin == Origin::Store,
            version: update.version,
            parent_full_name,
            control: None,
            cleanup: CacheCleanup {
                directory,
                armed: true,
            },
        });
        cleanup.armed = false;
        drop(directory_guards);
        drop(root_guards);
        self.cached = reused;
        self.cache = Some(cache);
        Ok(())
    }
    fn verify(&mut self, artifact: Artifact, update: &Update) -> Result<()> {
        let stage = self.staged.as_ref().ok_or("not staged")?;
        if stage.version != update.version {
            return Err("prepared stage version changed".into());
        }
        match artifact {
            // The cache hit already held and verified both artifacts. The
            // engine still reaches publish only after both verification steps.
            Artifact::Helper if self.reverified_in_place => Ok(()),
            Artifact::Helper => verify_helper(&stage.helper, stage.caller_signature),
            Artifact::Bundle => {
                if !self.reverified_in_place {
                    verify_signature(&stage.bundle, None, stage.store)?;
                    package::verify_bundle(&stage.bundle, update.version)?;
                }
                let result = self.publish_verified_stage(update.version);
                if self.settings_path.is_some() {
                    result
                } else {
                    // The cache is additive; a safe, already verified manual
                    // artifact is usable even if publication failed.
                    Ok(())
                }
            }
        }
    }
    fn start(&mut self, _update: &Update) -> Result<()> {
        self.staged.as_mut().ok_or("not staged")?.start(None)
    }
    fn commit(&mut self) -> Result<()> {
        let stage = self.staged.as_mut().ok_or("not staged")?;
        let full_name = stage.parent_full_name.clone();
        let version = stage.version;
        commit_manual(
            || {
                if let Some(cache) = PendingStore::acquire(Duration::ZERO)? {
                    if let Some(mut pending) = cache.load()? {
                        if pending.reusable(&full_name, version) {
                            pending.consume();
                            cache.save(&pending)?;
                        }
                    }
                }
                Ok(())
            },
            || stage.commit(),
        )
    }
    fn cancel(&mut self) {
        self.cache = None;
        if let Some(control) = self.staged.as_ref().and_then(|s| s.control.as_ref()) {
            if !control.committed {
                // SAFETY: event remains owned by this control; failure is safe (helper has a deadline).
                unsafe {
                    let _ = SetEvent(raw(&control.cancel));
                }
            }
        }
    }
}

impl Staged {
    fn commit(&mut self) -> Result<()> {
        let control = self.control.as_mut().ok_or("helper unavailable")?;
        // SAFETY: these are owned live synchronization handles.
        unsafe {
            if WaitForSingleObject(raw(&control.child), 0) == WAIT_OBJECT_0 {
                return Err("updater exited before commit".into());
            }
            SetEvent(raw(&control.commit)).map_err(|e| e.to_string())?;
        }
        control.committed = true;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Handoff {
    protocol: u32,
    helper_path: PathBuf,
    bundle_path: PathBuf,
    version: [u16; 4],
    source_digest: [u8; 32],
    store: bool,
    parent_full_name: String,
    parent: usize,
    commit: usize,
    cancel: usize,
    ready: usize,
    helper: usize,
    bundle: usize,
    guards: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    automatic: Option<AutomaticHandoff>,
}

#[derive(Serialize, Deserialize)]
struct AutomaticHandoff {
    settings_path: PathBuf,
    relaunch: Relaunch,
}

fn duplicate(source: HANDLE, keep: &mut Vec<OwnedHandle>) -> Result<usize> {
    // SAFETY: a live source handle is duplicated into this process, then uniquely owned.
    unsafe {
        let mut result = HANDLE::default();
        DuplicateHandle(
            GetCurrentProcess(),
            source,
            GetCurrentProcess(),
            &mut result,
            0,
            true,
            DUPLICATE_SAME_ACCESS,
        )
        .map_err(|e| e.to_string())?;
        let value = result.0 as usize;
        keep.push(owned(result));
        Ok(value)
    }
}

struct Attributes {
    storage: Vec<usize>,
    policy: Box<u32>,
    mitigations: Box<u64>,
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
}
impl Attributes {
    fn new(handles: &[HANDLE]) -> Result<Self> {
        // SAFETY: buffers are aligned, sized by Windows, and retained through CreateProcess.
        unsafe {
            let mut size = 0;
            let _ = InitializeProcThreadAttributeList(None, 3, None, &mut size);
            let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr() as _);
            InitializeProcThreadAttributeList(Some(list), 3, None, &mut size)
                .map_err(|e| e.to_string())?;
            let attributes = Self {
                storage,
                policy: Box::new(PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_ENABLE_PROCESS_TREE),
                // Creation-time image policy precedes all imported DLLs/main:
                // PREFER_SYSTEM32, Microsoft-only DLLs, no remote/low-label images.
                mitigations: Box::new(
                    IMAGE_LOAD_PREFER_SYSTEM32_ALWAYS_ON
                        | BLOCK_NON_MICROSOFT_BINARIES_ALWAYS_ON
                        | IMAGE_LOAD_NO_REMOTE_ALWAYS_ON
                        | IMAGE_LOAD_NO_LOW_LABEL_ALWAYS_ON,
                ),
                list,
            };
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY as usize,
                Some(&*attributes.mitigations as *const _ as _),
                size_of::<u64>(),
                None,
                None,
            )
            .map_err(|e| e.to_string())?;
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(handles.as_ptr() as _),
                std::mem::size_of_val(handles),
                None,
                None,
            )
            .map_err(|e| e.to_string())?;
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY as usize,
                Some(&*attributes.policy as *const _ as _),
                size_of::<u32>(),
                None,
                None,
            )
            .map_err(|e| e.to_string())?;
            Ok(attributes)
        }
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: list points into this wrapper's still-live storage.
        unsafe {
            DeleteProcThreadAttributeList(self.list);
        }
        let _ = &self.storage;
    }
}

impl Staged {
    fn reopen(
        cache: &PendingStore,
        pending: &Pending,
        package: &windows::ApplicationModel::Package,
        installed: &Installation,
    ) -> Result<Self> {
        let directory = cache.root.join(&pending.directory);
        let private_guard = pin_private_directory(&directory)?;
        let mut helper = LockedArtifact::open(&directory.join("TerminalUpdater.exe"))?;
        helper.guards.push(private_guard);
        let bundle = LockedArtifact::open(&directory.join("update.msixbundle"))?;
        let source_root = PathBuf::from(
            package
                .InstalledLocation()
                .and_then(|location| location.Path())
                .map_err(|e| e.to_string())?
                .to_string(),
        );
        let source = LockedArtifact::open(&source_root.join("TerminalUpdater.exe"))?;
        // SAFETY: this live bootstrap process is queried without transferring ownership.
        let caller_signature =
            unsafe { process_signature(GetCurrentProcess(), &pending.parent_full_name)? };
        verify_helper(&source, caller_signature)?;
        let source_digest = digest(&source.file)?;
        verify_helper(&helper, caller_signature)?;
        if digest(&helper.file)? != source_digest {
            return Err("cached updater differs from installed source".into());
        }
        let store = installed.origin == Origin::Store;
        verify_signature(&bundle, None, store)?;
        package::verify_bundle(&bundle, pending.version)?;
        Ok(Self {
            helper,
            bundle,
            source_digest,
            caller_signature,
            store,
            version: pending.version,
            parent_full_name: pending.parent_full_name.clone(),
            control: None,
            cleanup: CacheCleanup {
                directory,
                armed: false,
            },
        })
    }

    fn start(&mut self, automatic: Option<AutomaticHandoff>) -> Result<()> {
        self.helper.check_path()?;
        self.bundle.check_path()?;
        let mut inherited = Vec::new();
        // SAFETY: newly created events/process handles are immediately uniquely owned.
        unsafe {
            let commit = owned(CreateEventW(None, true, false, None).map_err(|e| e.to_string())?);
            let cancel = owned(CreateEventW(None, true, false, None).map_err(|e| e.to_string())?);
            let ready = owned(CreateEventW(None, true, false, None).map_err(|e| e.to_string())?);
            let parent = owned(
                OpenProcess(
                    PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                    false,
                    GetCurrentProcessId(),
                )
                .map_err(|e| e.to_string())?,
            );
            if process_signature(raw(&parent), &self.parent_full_name)? != self.caller_signature {
                return Err("caller trust changed during preparation".into());
            }
            verify_helper(&self.helper, self.caller_signature)?;
            let mut data = Handoff {
                protocol: if automatic.is_some() { 2 } else { 1 },
                helper_path: self.helper.path.clone(),
                bundle_path: self.bundle.path.clone(),
                version: self.version.0,
                source_digest: self.source_digest,
                store: self.store,
                parent_full_name: self.parent_full_name.clone(),
                parent: duplicate(raw(&parent), &mut inherited)?,
                commit: duplicate(raw(&commit), &mut inherited)?,
                cancel: duplicate(raw(&cancel), &mut inherited)?,
                ready: duplicate(raw(&ready), &mut inherited)?,
                helper: duplicate(HANDLE(self.helper.file.as_raw_handle()), &mut inherited)?,
                bundle: duplicate(HANDLE(self.bundle.file.as_raw_handle()), &mut inherited)?,
                guards: Vec::new(),
                automatic,
            };
            for guard in self.helper.guards.iter().chain(self.bundle.guards.iter()) {
                data.guards
                    .push(duplicate(HANDLE(guard.as_raw_handle()), &mut inherited)?);
            }
            let descriptor = self
                .helper
                .path
                .parent()
                .ok_or("no staging directory")?
                .join("handoff.json");
            let mut output = OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .share_mode(0)
                .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
                .open(&descriptor)
                .map_err(|e| e.to_string())?;
            serde_json::to_writer(&mut output, &data).map_err(|e| e.to_string())?;
            output.flush().map_err(|e| e.to_string())?;
            // Only the helper's inherited handle can read the create-new
            // descriptor. Windows removes it when both sides close it.
            output.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            let descriptor_handle = duplicate(HANDLE(output.as_raw_handle()), &mut inherited)?;
            let handles: Vec<_> = inherited.iter().map(raw).collect();
            let child = spawn_with_handles(
                &self.helper.path,
                &format!("--handoff {descriptor_handle}"),
                &handles,
            )?;
            self.control = Some(Control {
                commit,
                cancel,
                child,
                committed: false,
            });
            let child_handle = raw(&self.control.as_ref().ok_or("missing child")?.child);
            if let Err(error) = wait_ready(child_handle, raw(&ready), Duration::from_secs(30)) {
                let _ = SetEvent(raw(&self.control.as_ref().ok_or("missing child")?.cancel));
                return Err(error);
            }
        }
        Ok(())
    }
}

pub(crate) fn stage_automatic(settings_path: &Path) -> Result<()> {
    let Some(installation) = package::installation()? else {
        return Ok(());
    };
    if !policy::eligible(&installation) {
        return Ok(());
    }
    if consent_file(settings_path).ok().flatten().is_none() {
        if let Some(cache) = PendingStore::existing(Duration::from_secs(5))? {
            cache.disarm_if_opted_out(settings_path)?;
        }
        return Ok(());
    }
    let mut engine = crate::engine::Engine::new(WindowsPlatform::for_automatic(settings_path));
    if engine.check()?.is_some() {
        engine.prepare()?;
    }
    Ok(())
}

/// True only if a verified helper has taken responsibility for this
/// invocation. Callers must then exit normally, before creating any work.
pub(crate) fn start_automatic(settings_path: PathBuf, show: i32) -> Result<bool> {
    let Some(installed) = package::installation()? else {
        return Ok(false);
    };
    if !policy::eligible(&installed) {
        return Ok(false);
    }
    let Some(cache) = PendingStore::existing(Duration::ZERO)? else {
        return Ok(false);
    };
    let Some(mut pending) = cache.load()? else {
        return Ok(false);
    };
    let consent = consent_file(&settings_path).ok().flatten();
    if consent.is_none() {
        pending.arm(false);
        cache.save(&pending)?;
        return Ok(false);
    }
    let Some(_launch) = launch_gate::try_start()? else {
        return Ok(false);
    };
    let package = windows::ApplicationModel::Package::Current().map_err(|e| e.to_string())?;
    let full_name = package
        .Id()
        .and_then(|id| id.FullName())
        .map_err(|e| e.to_string())?
        .to_string();
    let retryable = pending.clone();
    if !pending.claim(true, &full_name, installed.version) {
        return Ok(false);
    }
    let relaunch = Relaunch::capture(show)?;
    relaunch.validate()?;
    let mut stage = Staged::reopen(&cache, &pending, &package, &installed)?;
    stage.start(Some(AutomaticHandoff {
        settings_path,
        relaunch,
    }))?;
    // Consume only after Ready but before granting ownership of the invocation.
    // The cache lock prevents anyone from observing the intermediate claim.
    cache.save(&pending)?;
    if let Err(error) = stage.commit() {
        cache.save(&retryable)?;
        return Err(error);
    }
    Ok(true)
}

fn process_package_name(parent: HANDLE) -> Result<String> {
    // SAFETY: caller provides a retained query-capable exact process handle.
    unsafe {
        let mut count = 0;
        if GetPackageFullName(parent, &mut count, None) != ERROR_INSUFFICIENT_BUFFER
            || count > 32768
        {
            return Err("parent is not packaged".into());
        }
        let mut text = vec![0u16; count as usize];
        GetPackageFullName(parent, &mut count, Some(PWSTR(text.as_mut_ptr())))
            .ok()
            .map_err(|e| e.to_string())?;
        String::from_utf16(&text[..count.saturating_sub(1) as usize]).map_err(|e| e.to_string())
    }
}

/// Read trust from the exact process image in its OS-resolved package root.
/// All installed-payload locks are dropped on return, before Ready/shutdown.
pub fn process_signature(parent: HANDLE, full_name: &str) -> Result<Signature> {
    // SAFETY: parent is a retained query-capable handle; bounded owned buffers
    // remain live through synchronous Windows queries.
    unsafe {
        if process_package_name(parent)? != full_name {
            return Err("caller package identity changed".into());
        }
        let mut path = vec![0u16; 32768];
        let mut count = path.len() as u32;
        QueryFullProcessImageNameW(
            parent,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut count,
        )
        .map_err(|e| e.to_string())?;
        let image =
            PathBuf::from(String::from_utf16(&path[..count as usize]).map_err(|e| e.to_string())?);
        let name = wide(full_name);
        let mut length = 0;
        if GetPackagePathByFullName(PCWSTR(name.as_ptr()), &mut length, None)
            != ERROR_INSUFFICIENT_BUFFER
            || length == 0
            || length > 32768
        {
            return Err("caller package location unavailable".into());
        }
        let mut root = vec![0u16; length as usize];
        GetPackagePathByFullName(
            PCWSTR(name.as_ptr()),
            &mut length,
            Some(PWSTR(root.as_mut_ptr())),
        )
        .ok()
        .map_err(|e| e.to_string())?;
        let root = PathBuf::from(
            String::from_utf16(&root[..length.saturating_sub(1) as usize])
                .map_err(|e| e.to_string())?,
        );
        let caller = LockedArtifact::open(&image)?;
        caller.check_other_path(&root.join(image.file_name().ok_or("caller has no filename")?))?;
        signature_status(&caller)
    }
}

pub fn assert_external_runtime() -> Result<()> {
    let mut length = 0;
    // SAFETY: the first query has no output pointer and cannot access caller memory.
    let identity = unsafe { GetCurrentPackageFullName(&mut length, None) };
    if identity != APPMODEL_ERROR_NO_PACKAGE {
        return Err("updater did not prove absence of package identity".into());
    }
    Ok(())
}

fn refresh_copilot_marketplace(expected: Version) -> Result<()> {
    // Resolve the current user's production registration anew, never the staged
    // helper directory, the old parent image or a PATH/app execution alias.
    let (_, full_name, image) = crate::relaunch::registered_target()?;
    let installed = package::find_installed(full_name.to_str().ok_or("invalid package name")?)?;
    start_marketplace_refresh(expected, &installed, &image)
}

fn start_marketplace_refresh(
    expected: Version,
    installed: &Installation,
    image: &Path,
) -> Result<()> {
    if installed.version != expected || !policy::eligible(installed) {
        return Err("updated production package not registered".into());
    }
    let wta = LockedArtifact::open(&image.with_file_name("wta.exe"))?;
    let application = wide(&wta.path);
    let directory = wide(wta.path.parent().ok_or("missing package root")?);
    let mut command = wide("wta.exe hooks refresh-copilot-marketplace");
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut child = PROCESS_INFORMATION::default();
    // SAFETY: keep the image pinned and all buffers live through creation.
    // Do not inherit transaction handles or wait for the advisory one-shot.
    unsafe {
        CreateProcessW(
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW,
            None,
            PCWSTR(directory.as_ptr()),
            &startup,
            &mut child,
        )
        .map_err(|e| e.to_string())?;
    }
    drop(owned(child.hThread));
    drop(owned(child.hProcess));
    Ok(())
}

#[cfg(test)]
mod refresh_tests {
    use super::*;
    use std::{env, process::Command, thread, time::Instant};

    #[test]
    fn only_the_new_production_package_starts_a_nonblocking_refresh() {
        let version = Version([2, 0, 0, 0]);
        let mut installed = Installation {
            name: policy::NAME.into(),
            publisher: policy::PUBLISHER.into(),
            family: policy::FAMILY.into(),
            version,
            origin: Origin::Store,
            development: false,
            app_installer: false,
        };
        let root = env::current_exe()
            .unwrap()
            .with_file_name(format!("refresh probe {}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let image = root.join("wtai.exe");
        assert!(start_marketplace_refresh(version, &installed, &image).is_err());
        assert!(Command::new("rustc")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/refresh.rs"))
            .arg("-o")
            .arg(root.join("wta.exe"))
            .status()
            .unwrap()
            .success());
        assert!(start_marketplace_refresh(Version([3, 0, 0, 0]), &installed, &image).is_err());
        installed.development = true;
        assert!(start_marketplace_refresh(version, &installed, &image).is_err());
        installed.development = false;
        start_marketplace_refresh(version, &installed, &image).unwrap();
        // The probe cannot finish until the launcher has returned.
        fs::write(root.join("release"), []).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !root.join("finished").exists() {
            assert!(Instant::now() < deadline, "refresh probe did not finish");
            thread::sleep(Duration::from_millis(20));
        }
        while fs::remove_dir_all(&root).is_err() {
            assert!(Instant::now() < deadline, "refresh probe did not exit");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

fn helper_run() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 3 || args[1] != "--handoff" {
        return Err("invalid updater protocol".into());
    }
    let descriptor: usize = args[2].parse().map_err(|_| "invalid descriptor handle")?;
    if descriptor == 0 || descriptor == usize::MAX {
        return Err("invalid descriptor".into());
    }
    // SAFETY: successful parent protocol transfers ownership of this inherited file handle.
    let input = unsafe { File::from_raw_handle(descriptor as _) };
    let mut bytes = Vec::new();
    input
        .take(65537)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 65536 {
        return Err("oversized updater descriptor".into());
    }
    let data: Handoff = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let mut values = vec![
        data.parent,
        data.commit,
        data.cancel,
        data.ready,
        data.helper,
        data.bundle,
        descriptor,
    ];
    values.extend(&data.guards);
    let mut unique = values.clone();
    unique.sort_unstable();
    unique.dedup();
    if data.protocol != if data.automatic.is_some() { 2 } else { 1 }
        || values.len() != unique.len()
        || values.len() > 256
        || unique.contains(&0)
        || unique.contains(&usize::MAX)
    {
        return Err("invalid or duplicate inherited handles".into());
    }
    let _apartment = package::Apartment::new()?;
    // The copied process must not retain the installation's package identity.
    assert_external_runtime()?;
    // SAFETY: distinct inherited handles were validated above; each is adopted exactly once.
    let (parent, commit, cancel, ready, helper, bundle, guards) = unsafe {
        (
            owned(HANDLE(data.parent as _)),
            owned(HANDLE(data.commit as _)),
            owned(HANDLE(data.cancel as _)),
            owned(HANDLE(data.ready as _)),
            File::from_raw_handle(data.helper as _),
            File::from_raw_handle(data.bundle as _),
            data.guards
                .iter()
                .map(|h| File::from_raw_handle(*h as _))
                .collect::<Vec<_>>(),
        )
    };
    if process_package_name(raw(&parent))? != data.parent_full_name {
        return Err("parent package changed".into());
    }
    let installed = package::find_installed(&data.parent_full_name)?;
    if !policy::eligible(&installed)
        || Version(data.version) <= installed.version
        || data.store != (installed.origin == Origin::Store)
    {
        return Err("installation no longer eligible".into());
    }
    let helper = LockedArtifact {
        file: helper,
        path: data.helper_path,
        guards: pin_ancestors(data.bundle_path.parent().ok_or("missing stage")?)?,
    };
    let bundle = LockedArtifact {
        file: bundle,
        path: data.bundle_path,
        guards,
    };
    helper.check_other_path(&std::env::current_exe().map_err(|e| e.to_string())?)?;
    if helper.path.parent() != bundle.path.parent() || digest(&helper.file)? != data.source_digest {
        return Err("handoff artifact binding failed".into());
    }
    // Re-derive authority; the descriptor cannot assert unsigned-caller permission.
    verify_helper(
        &helper,
        process_signature(raw(&parent), &data.parent_full_name)?,
    )?;
    verify_signature(&bundle, None, data.store)?;
    package::verify_bundle(&bundle, Version(data.version))?;
    if let Some(automatic) = &data.automatic {
        automatic.relaunch.validate()?;
        if consent_file(&automatic.settings_path)?.is_none() {
            return Err("automatic update no longer authorized".into());
        }
    }
    // Both workflows use non-forced servicing. A ready helper additionally
    // owns the machine-wide transaction until it has deployed/replayed or
    // canceled; it is still visible to later launches after the parent exits.
    let _transaction = launch_gate::try_transaction()?.ok_or("another updater owns servicing")?;
    // SAFETY: ready is a distinct inherited event retained until helper exit.
    unsafe {
        SetEvent(raw(&ready)).map_err(|e| e.to_string())?;
    }
    let allowed = wait_for_shutdown(
        raw(&parent),
        raw(&commit),
        raw(&cancel),
        Duration::from_secs(120),
    );
    let deploy = || {
        let installed = package::find_installed(&data.parent_full_name)?;
        if !policy::eligible(&installed)
            || Version(data.version) <= installed.version
            || data.store != (installed.origin == Origin::Store)
        {
            return Err("installation changed during shutdown".into());
        }
        bundle.check_path()?;
        if data.automatic.is_some() {
            package::deploy_automatic(&bundle.path)
        } else {
            crate::deployment::finish(
                true,
                &bundle.path,
                &mut crate::deployment::WindowsDeployment,
            )
        }?;
        // Both manual and automatic updates are complete at this point.
        // Missing WTA or a failed repair must not affect success or replay.
        let _ = refresh_copilot_marketplace(Version(data.version));
        Ok(())
    };
    if let Some(automatic) = &data.automatic {
        let deploy_allowed = settle_bootstrap(
            allowed,
            || {
                // SAFETY: both events are owned by this exact handoff.
                unsafe {
                    WaitForSingleObject(raw(&commit), 0) == WAIT_OBJECT_0
                        && WaitForSingleObject(raw(&cancel), 0) == WAIT_TIMEOUT
                }
            },
            || {
                // SAFETY: this is the exact retained bootstrap process handle.
                if unsafe { WaitForSingleObject(raw(&parent), INFINITE) } != WAIT_OBJECT_0 {
                    return Err("could not wait for committed bootstrap to exit".into());
                }
                Ok(())
            },
        )?;
        deploy_then_relaunch(
            || {
                if !deploy_allowed {
                    return Err("bootstrap shutdown deadline elapsed; skipped installation".into());
                }
                let _consent = consent_file(&automatic.settings_path)?
                    .ok_or("automatic update no longer authorized")?;
                if !launch_gate::helper_idle()? {
                    return Err("another Terminal process is running".into());
                }
                deploy()
            },
            |deployed| {
                automatic
                    .relaunch
                    .launch_at_least(deployed.then_some(Version(data.version)))
            },
        )
    } else {
        if !allowed? {
            return Err("update cancelled or parent exit timed out".into());
        }
        deploy()
    }
}

pub fn helper_main() -> Result<()> {
    let result = helper_run();
    if let Ok(executable) = std::env::current_exe() {
        if let Some(directory) = executable.parent() {
            let message = match &result {
                Ok(()) => "deployment succeeded".into(),
                Err(e) => format!("deployment not completed: {e}"),
            };
            // Create-new cannot follow/overwrite an existing log or reparse file.
            // Diagnostics must not change the actual deployment result.
            if let Ok(_guards) = pin_ancestors(directory) {
                if let Ok(mut log) = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(directory.join("result.log"))
                {
                    let _ = log.write_all(message.as_bytes());
                }
            }
        }
    }
    result
}
