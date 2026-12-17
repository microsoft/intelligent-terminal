// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::Result;
use std::{
    ffi::OsString,
    marker::PhantomData,
    mem::size_of,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
};
use windows::{
    core::{Error, BOOL, PCWSTR},
    Win32::{
        Foundation::{
            GetLastError, ERROR_NO_MORE_FILES, HANDLE, MAX_PATH, WAIT_ABANDONED, WAIT_OBJECT_0,
            WAIT_TIMEOUT,
        },
        System::Threading::{
            CreateMutexExW, GetCurrentProcessId, ReleaseMutex, WaitForSingleObject,
            MUTEX_MODIFY_STATE, SYNCHRONIZATION_SYNCHRONIZE,
        },
    },
};

const ELECTION: &str = r"Global\Microsoft.IntelligentTerminal.AutomaticUpdate.Launch";
const TRANSACTION: &str = r"Global\Microsoft.IntelligentTerminal.AutomaticUpdate.Transaction";
const HOST: &str = "WindowsTerminal.exe";
const TH32CS_SNAPPROCESS: u32 = 2;

// Toolhelp process-only ABI from TlHelp32.h; the crate does not enable the ToolHelp bindings.
#[repr(C)]
struct ProcessEntry {
    size: u32,
    usage: u32,
    pid: u32,
    default_heap: usize,
    module: u32,
    threads: u32,
    parent_pid: u32,
    base_priority: i32,
    flags: u32,
    exe: [u16; MAX_PATH as usize],
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
    fn Process32FirstW(snapshot: HANDLE, entry: *mut ProcessEntry) -> BOOL;
    fn Process32NextW(snapshot: HANDLE, entry: *mut ProcessEntry) -> BOOL;
}

pub(crate) struct LaunchGuard {
    mutex: OwnedHandle,
    // Win32 mutex ownership and release are thread-affine.
    _thread: PhantomData<*mut ()>,
}

impl Drop for LaunchGuard {
    fn drop(&mut self) {
        // SAFETY: this guard owns the mutex on this thread. Release is best effort in Drop.
        let _ = unsafe { ReleaseMutex(HANDLE(self.mutex.as_raw_handle())) };
    }
}

pub(crate) fn try_start() -> Result<Option<LaunchGuard>> {
    try_start_for(ELECTION, TRANSACTION, HOST)
}

pub(crate) fn try_transaction() -> Result<Option<LaunchGuard>> {
    try_lock(TRANSACTION)
}

pub(crate) fn helper_idle() -> Result<bool> {
    helper_idle_for(HOST)
}

fn try_start_for(election: &str, transaction: &str, host: &str) -> Result<Option<LaunchGuard>> {
    let Some(guard) = try_lock(election)? else {
        return Ok(None);
    };
    // Keep the probe through the census, but return only the election guard.
    // The helper must take its own transaction guard before reporting Ready.
    let Some(_transaction_probe) = try_lock(transaction)? else {
        return Ok(None);
    };
    // SAFETY: this API takes no arguments and returns the caller's PID.
    let pid = unsafe { GetCurrentProcessId() };
    Ok(processes_idle(host, Some(pid))?.then_some(guard))
}

fn try_lock(mutex_name: &str) -> Result<Option<LaunchGuard>> {
    let name: Vec<_> = mutex_name.encode_utf16().chain([0]).collect();
    // SAFETY: the name is NUL terminated and lives through the call.
    // Do not fall back to a session-local lock if cross-user access is denied.
    let mutex = unsafe {
        CreateMutexExW(
            None,
            PCWSTR(name.as_ptr()),
            0,
            (SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE).0,
        )
    }
    .map_err(|error| format!("open mutex {mutex_name}: {error}"))?;
    // SAFETY: CreateMutexExW returned a new, valid handle, transferred to OwnedHandle.
    let owned = unsafe { OwnedHandle::from_raw_handle(mutex.0) };
    // SAFETY: owned keeps the handle live for the nonblocking wait.
    let wait = unsafe { WaitForSingleObject(mutex, 0) };
    match wait {
        WAIT_TIMEOUT => return Ok(None),
        WAIT_OBJECT_0 | WAIT_ABANDONED => {}
        _ => {
            return Err(format!(
                "wait for mutex {mutex_name}: {}",
                Error::from_thread()
            ))
        }
    }
    let guard = LaunchGuard {
        mutex: owned,
        _thread: PhantomData,
    };
    if wait == WAIT_ABANDONED {
        return Err(format!("mutex {mutex_name} was abandoned"));
    }
    Ok(Some(guard))
}

fn helper_idle_for(host: &str) -> Result<bool> {
    processes_idle(host, None)
}

fn processes_idle(host: &str, excluded_pid: Option<u32>) -> Result<bool> {
    // Process-only snapshots span sessions and elevations without opening each process.
    // A matching basename vetoes even if it is an unrelated version, channel or user.
    // SAFETY: the process-only flag ignores the PID argument.
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if handle.is_invalid() {
        return Err(format!(
            "snapshot processes for automatic update: {}",
            Error::from_thread()
        ));
    }
    // SAFETY: the valid snapshot handle is now owned and closed by OwnedHandle.
    let _snapshot = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    let mut entry = ProcessEntry {
        size: size_of::<ProcessEntry>() as u32,
        usage: 0,
        pid: 0,
        default_heap: 0,
        module: 0,
        threads: 0,
        parent_pid: 0,
        base_priority: 0,
        flags: 0,
        exe: [0; MAX_PATH as usize],
    };
    // SAFETY: handle remains live and entry is a writable PROCESSENTRY32W with dwSize set.
    if !unsafe { Process32FirstW(handle, &mut entry) }.as_bool() {
        return Err(format!(
            "read first process for automatic update: {}",
            Error::from_thread()
        ));
    }
    loop {
        if Some(entry.pid) != excluded_pid {
            let len = entry
                .exe
                .iter()
                .position(|&unit| unit == 0)
                .filter(|&len| len != 0)
                .ok_or("automatic-update snapshot has an unknown process image")?;
            if OsString::from_wide(&entry.exe[..len]).eq_ignore_ascii_case(host) {
                return Ok(false);
            }
        }
        // SAFETY: the same live snapshot and writable entry are used for each iteration.
        if !unsafe { Process32NextW(handle, &mut entry) }.as_bool() {
            // SAFETY: this reads the current thread's error immediately after the failed call.
            let error = unsafe { GetLastError() };
            return if error == ERROR_NO_MORE_FILES {
                Ok(true)
            } else {
                Err(format!("read next process for automatic update: {error:?}"))
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        env, fs,
        io::{self, BufRead, BufReader, Read, Write},
        os::windows::process::CommandExt,
        path::PathBuf,
        process::{self, Child, Command, Stdio},
        sync::mpsc,
        thread,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    struct Identity {
        election: String,
        transaction: String,
        host: String,
        executable: PathBuf,
    }

    impl Identity {
        fn new() -> Self {
            let id = format!(
                "TerminalLaunchGateTest-{}-{}",
                process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            );
            let election = format!(r"Global\{id}");
            let transaction = format!(r"{election}-transaction");
            let host = format!("{id}.exe");
            let original = env::current_exe().unwrap();
            let executable = original.with_file_name(&host);
            fs::copy(original, &executable).unwrap();
            Self {
                election,
                transaction,
                host,
                executable,
            }
        }

        fn spawn(&self, mode: &str) -> Probe {
            let executable = if mode == "transaction" {
                env::current_exe().unwrap()
            } else {
                self.executable.clone()
            };
            let child = Command::new(executable)
                .args([
                    "--exact",
                    "launch_gate::tests::child_process",
                    "--nocapture",
                ])
                .env("IT_LAUNCH_GATE_TEST_MODE", mode)
                .env("IT_LAUNCH_GATE_TEST_ELECTION", &self.election)
                .env("IT_LAUNCH_GATE_TEST_TRANSACTION", &self.transaction)
                .env("IT_LAUNCH_GATE_TEST_HOST", &self.host)
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            Probe(child)
        }
    }

    impl Drop for Identity {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.executable);
        }
    }

    struct Probe(Child);

    impl Probe {
        fn report(&mut self) -> String {
            let stdout = self.0.stdout.take().unwrap();
            let (send, receive) = mpsc::channel();
            thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if let Some(report) = line.strip_prefix("GATE: ") {
                        let _ = send.send(report.to_owned());
                    }
                }
            });
            receive
                .recv_timeout(Duration::from_secs(10))
                .expect("child reported a gate result")
        }
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                if matches!(self.0.try_wait(), Ok(Some(_))) {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            // Only our isolated test child can be cleaned up on timeout.
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn child_process() {
        let Ok(mode) = env::var("IT_LAUNCH_GATE_TEST_MODE") else {
            return;
        };
        let guard = if mode == "launch" {
            let guard = try_start_for(
                &env::var("IT_LAUNCH_GATE_TEST_ELECTION").unwrap(),
                &env::var("IT_LAUNCH_GATE_TEST_TRANSACTION").unwrap(),
                &env::var("IT_LAUNCH_GATE_TEST_HOST").unwrap(),
            )
            .unwrap();
            println!(
                "\nGATE: {}",
                if guard.is_some() { "elected" } else { "vetoed" }
            );
            guard
        } else if mode == "transaction" {
            let guard = try_lock(&env::var("IT_LAUNCH_GATE_TEST_TRANSACTION").unwrap()).unwrap();
            assert!(guard.is_some(), "helper takes the transaction mutex");
            println!("\nGATE: holding");
            guard
        } else {
            assert_eq!(mode, "host");
            println!("\nGATE: ready");
            None
        };
        io::stdout().flush().unwrap();
        let _ = io::stdin().read(&mut [0]).unwrap();
        drop(guard);
    }

    #[test]
    fn headless_host_vetoes_launch_and_helper_until_exit() {
        let identity = Identity::new();
        let mut host = identity.spawn("host");
        assert_eq!(host.report(), "ready");
        assert!(
            try_start_for(&identity.election, &identity.transaction, &identity.host)
                .unwrap()
                .is_none()
        );
        assert!(!helper_idle_for(&identity.host).unwrap());
        drop(host);
        assert!(
            helper_idle_for(&identity.host).unwrap(),
            "helper permits deployment only after host exits"
        );
        assert!(
            try_start_for(&identity.election, &identity.transaction, &identity.host)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn sole_bootstrap_excludes_itself_and_holds_election_through_overlap() {
        let identity = Identity::new();
        let mut first = identity.spawn("launch");
        assert_eq!(
            first.report(),
            "elected",
            "a sole bootstrap excludes its own PID"
        );
        let unrelated = format!("unrelated-{}", identity.host);
        assert!(
            try_start_for(&identity.election, &identity.transaction, &unrelated)
                .unwrap()
                .is_none(),
            "an overlapping election loses even when the census has no matches"
        );
        let mut second = identity.spawn("launch");
        assert_eq!(second.report(), "vetoed");
        assert!(!helper_idle_for(&identity.host).unwrap());
        drop(first);
        assert!(
            !helper_idle_for(&identity.host).unwrap(),
            "helper sees the racing launch after bootstrap exits"
        );
        drop(second);
        assert!(helper_idle_for(&identity.host).unwrap());
        assert!(
            try_start_for(&identity.election, &identity.transaction, &unrelated)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn helper_transaction_vetoes_restart_after_bootstrap_exits() {
        let identity = Identity::new();
        let mut bootstrap = identity.spawn("launch");
        assert_eq!(bootstrap.report(), "elected");
        let mut helper = identity.spawn("transaction");
        assert_eq!(
            helper.report(),
            "holding",
            "bootstrap must release its transaction probe before helper Ready"
        );
        drop(bootstrap);
        assert!(
            helper_idle_for(&identity.host).unwrap(),
            "the helper is not a host"
        );
        assert!(
            try_start_for(&identity.election, &identity.transaction, &identity.host)
                .unwrap()
                .is_none(),
            "a live transaction vetoes startup even without a live host"
        );
        assert!(try_lock(&identity.transaction).unwrap().is_none());
        drop(helper);
        assert!(
            try_start_for(&identity.election, &identity.transaction, &identity.host)
                .unwrap()
                .is_some()
        );
        assert!(try_lock(&identity.transaction).unwrap().is_some());
    }
}
