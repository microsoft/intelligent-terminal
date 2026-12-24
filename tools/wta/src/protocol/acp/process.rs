//! Ownership and confirmed cleanup of ACP launchers and their descendants.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    OpenThread, ResumeThread, CREATE_NO_WINDOW, CREATE_SUSPENDED, THREAD_SUSPEND_RESUME,
};

use crate::agent_lifecycle::{StartupCleanupUnconfirmed, StartupDetails, StartupPhase};

const CAPTURE_STREAM_LIMIT: usize = 64 * 1024;
const WSL_RECEIPT_LIMIT: usize = 256;

#[cfg_attr(test, derive(Debug))]
pub(crate) struct CapturedOutput {
    pub status: ExitStatus,
    pub stdout: CapturedStream,
    pub stderr: CapturedStream,
}

#[cfg_attr(test, derive(Debug))]
pub(crate) struct CapturedStream {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

pub(crate) async fn drain_capture(
    mut reader: impl AsyncRead + Unpin,
) -> std::io::Result<CapturedStream> {
    let mut capture = CapturedStream {
        bytes: Vec::new(),
        truncated: false,
    };
    let mut buffer = [0; 8192];
    loop {
        let count = reader.read(&mut buffer).await?;
        if count == 0 {
            return Ok(capture);
        }
        let retained = count.min(CAPTURE_STREAM_LIMIT - capture.bytes.len());
        capture.bytes.extend_from_slice(&buffer[..retained]);
        capture.truncated |= retained < count;
    }
}

pub(crate) fn configure_child_error_reporting() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetErrorMode() -> u32;
        fn SetErrorMode(mode: u32) -> u32;
    }
    // ACP is a noninteractive protocol. Preserve enforcement, but let loaders
    // report failures to stderr instead of waiting on a native error dialog.
    unsafe {
        SetErrorMode(GetErrorMode() | 0x0001);
    }
}

pub(crate) struct ProcessJob(OwnedHandle);

impl ProcessJob {
    pub(crate) fn spawn(
        command: &mut tokio::process::Command,
    ) -> Result<(tokio::process::Child, Self)> {
        // SAFETY: every returned handle is immediately owned. The child is
        // suspended until assigned, so even cmd/npx descendants inherit this
        // job before any agent code can execute.
        let job = unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err(std::io::Error::last_os_error()).context("create ACP process job");
            }
            let handle = OwnedHandle::from_raw_handle(handle);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            ) == 0
            {
                return Err(std::io::Error::last_os_error()).context("configure ACP process job");
            }
            Self(handle)
        };
        command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        let mut child = command.spawn().context("spawn contained ACP server")?;
        let assigned = unsafe {
            // SAFETY: the child and job handles remain live across the call.
            AssignProcessToJobObject(
                job.0.as_raw_handle(),
                child
                    .raw_handle()
                    .ok_or_else(|| anyhow!("ACP child has no process handle"))?,
            )
        };
        if assigned == 0 {
            let error = std::io::Error::last_os_error();
            if let Err(kill_error) = child.start_kill() {
                tracing::error!(target: "acp_process", %kill_error, "failed to kill unassigned suspended ACP child");
            }
            return Err(error).context("assign ACP child to job");
        }
        resume_suspended_child(child.id().ok_or_else(|| anyhow!("ACP child has no PID"))?)?;
        Ok((child, job))
    }

    pub(crate) async fn terminate(&self) -> Result<()> {
        // SAFETY: this handle refers only to this launcher's private job,
        // never the master, helper, or another provider instance.
        if unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) } == 0 {
            return Err(std::io::Error::last_os_error()).context("terminate ACP process job");
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
                let queried = unsafe {
                    // SAFETY: accounting has the exact size/type required by
                    // JobObjectBasicAccountingInformation.
                    QueryInformationJobObject(
                        self.0.as_raw_handle(),
                        JobObjectBasicAccountingInformation,
                        std::ptr::addr_of_mut!(accounting).cast(),
                        std::mem::size_of_val(&accounting) as u32,
                        std::ptr::null_mut(),
                    )
                };
                if queried == 0 {
                    return Err(std::io::Error::last_os_error()).context("query ACP job exit");
                }
                if accounting.ActiveProcesses == 0 {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .context("ACP descendants did not exit within 5 seconds")?
    }
}

pub(crate) struct AgentProcess {
    job: ProcessJob,
    child: tokio::process::Child,
    pub stdin: Option<tokio::process::ChildStdin>,
    pub stderr: Option<tokio::process::ChildStderr>,
    stdout: Option<BufReader<tokio::process::ChildStdout>>,
    wsl_bootstrap: Option<(String, String)>,
    wsl_group: Option<WslProcessGroup>,
    wsl_never_started: bool,
    receipt: Vec<u8>,
    stop_requested: tokio_util::sync::CancellationToken,
}

#[derive(Clone, Default)]
pub(crate) struct ProbeAdmission(Arc<tokio::sync::Mutex<bool>>);

fn unconfirmed_probe_cleanup(error: anyhow::Error) -> anyhow::Error {
    StartupDetails::attach(error, &[StartupCleanupUnconfirmed.to_string()])
        .context(StartupCleanupUnconfirmed)
}

impl AgentProcess {
    pub(crate) fn spawn(
        command: &mut tokio::process::Command,
        wsl_bootstrap: Option<(String, String)>,
    ) -> Result<Self> {
        let (mut child, job) = ProcessJob::spawn(command)?;
        Ok(Self {
            stdin: child.stdin.take(),
            stderr: child.stderr.take(),
            stdout: child.stdout.take().map(BufReader::new),
            child,
            job,
            wsl_bootstrap,
            wsl_group: None,
            wsl_never_started: false,
            receipt: Vec::new(),
            stop_requested: tokio_util::sync::CancellationToken::new(),
        })
    }

    pub(crate) async fn capture_command(
        mut command: tokio::process::Command,
        wsl_bootstrap: Option<(String, String)>,
        timeout: Duration,
        admission: ProbeAdmission,
    ) -> Result<CapturedOutput> {
        let mut cleanup_unconfirmed = tokio::time::timeout(timeout, admission.0.lock_owned())
            .await
            .context("another ACP capability probe is still running or cleaning up")?;
        if *cleanup_unconfirmed {
            return Err(unconfirmed_probe_cleanup(anyhow!(StartupPhase::Cleanup)));
        }
        let (mut send, receive) = tokio::sync::oneshot::channel();
        // Keep the owner alive until cleanup is confirmed even when the caller
        // drops its future, as when a provider selection is superseded.
        tokio::spawn(async move {
            if send.is_closed() {
                return;
            }
            let result = async {
                let wsl = wsl_bootstrap.is_some();
                command
                    .stdin(if wsl { Stdio::piped() } else { Stdio::null() })
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let mut process = AgentProcess::spawn(&mut command, wsl_bootstrap)?;
                // Do not admit a replacement unless this owner proves cleanup.
                *cleanup_unconfirmed = true;
                let capture = tokio::time::timeout(timeout, async {
                    let stdout = process.take_stdout().await?;
                    let stderr = process.stderr.take().context("missing ACP stderr pipe")?;
                    let (status, stdout, stderr) = tokio::try_join!(
                        async {
                            let status = process.child.wait().await?;
                            if !wsl {
                                // Descendants may still hold the output pipes after the launcher exits.
                                process.job.terminate().await?;
                            }
                            Ok::<_, anyhow::Error>(status)
                        },
                        async { drain_capture(stdout).await.context("read ACP capability stdout") },
                        async { drain_capture(stderr).await.context("read ACP capability stderr") },
                    )?;
                    Ok(CapturedOutput {
                        status,
                        stdout,
                        stderr,
                    })
                });
                let result = tokio::select! {
                    result = capture => match result {
                        Ok(result) => result,
                        Err(elapsed) => Err(elapsed).context("ACP capability probe timed out"),
                    },
                    _ = send.closed() => Err(anyhow!("ACP capability probe canceled")),
                };
                // Closing the WSL ownership pipe also triggers Linux-side cleanup,
                // even if the caller canceled before the ownership receipt arrived.
                drop(process.stdin.take());
                if wsl || result.is_err() {
                    let cleanup = process
                        .terminate_with_receipt_budget(Duration::from_secs(5))
                        .await
                        .and_then(|()| {
                            if wsl && process.wsl_group.is_none() && !process.wsl_never_started {
                                return Err(anyhow!(
                                    "WSL ACP group exit could not be confirmed without an ownership receipt"
                                ))
                                .context(StartupPhase::Cleanup);
                            }
                            Ok(())
                        });
                    if let Err(error) = cleanup {
                        let error = unconfirmed_probe_cleanup(error);
                        if send.is_closed() {
                            tracing::warn!(target: "acp_process", error = %format_args!("{error:#}"),
                                "could not confirm canceled ACP probe cleanup");
                        }
                        return Err(error);
                    }
                }
                *cleanup_unconfirmed = false;
                result
            }
            .await;
            let _ = send.send(result);
        });
        receive
            .await
            .context("ACP capability probe owner stopped")?
    }

    pub(crate) fn id(&self) -> Option<u32> {
        self.child.id()
    }

    #[cfg(test)]
    pub(crate) fn raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
        self.child.raw_handle()
    }

    pub(crate) fn stop_token(&self) -> tokio_util::sync::CancellationToken {
        self.stop_requested.clone()
    }

    async fn read_wsl_receipt(&mut self, timeout: Duration) -> Result<()> {
        if let Some((distro, marker)) = &self.wsl_bootstrap {
            let incoming = self
                .stdout
                .as_mut()
                .ok_or_else(|| anyhow!("WSL ACP bootstrap pipe missing"))?;
            let receipt = &mut self.receipt;
            tokio::time::timeout(timeout, async {
                loop {
                    let buf = incoming.fill_buf().await?;
                    if buf.is_empty() {
                        break;
                    }
                    let line_end = buf.iter().position(|&byte| byte == b'\n');
                    let count = line_end.map_or(buf.len(), |index| index + 1);
                    anyhow::ensure!(
                        count <= WSL_RECEIPT_LIMIT - receipt.len(),
                        "WSL ACP ownership receipt exceeded its size limit"
                    );
                    receipt.extend_from_slice(&buf[..count]);
                    incoming.consume(count);
                    if line_end.is_some() {
                        break;
                    }
                }
                Ok::<_, anyhow::Error>(())
            })
            .await
            .context("WSL ACP ownership receipt timed out")??;
            if !self.receipt.is_empty() {
                let receipt = std::str::from_utf8(&self.receipt)?;
                if receipt.strip_prefix(marker) == Some(" not-started\n") {
                    self.wsl_never_started = true;
                } else {
                    self.wsl_group = Some(WslProcessGroup::parse(distro, marker, receipt)?);
                }
            }
            self.wsl_bootstrap = None;
        }
        Ok(())
    }

    pub(crate) async fn take_stdout(&mut self) -> Result<BufReader<tokio::process::ChildStdout>> {
        self.read_wsl_receipt(Duration::from_secs(15)).await?;
        self.stdout.take().context("ACP stdout is not available")
    }

    pub(crate) async fn terminate(&mut self) -> Result<()> {
        self.terminate_with_receipt_budget(Duration::from_secs(15))
            .await
    }

    async fn terminate_with_receipt_budget(&mut self, receipt_budget: Duration) -> Result<()> {
        self.stop_requested.cancel();
        let wsl_result: Result<()> = async {
            self.read_wsl_receipt(receipt_budget).await?;
            if let Some(group) = &self.wsl_group {
                group.terminate().await?;
            }
            Ok(())
        }
        .await;
        // A missing receipt must not skip cleanup of the Windows launcher.
        let host_result: Result<()> = async {
            self.job.terminate().await?;
            tokio::time::timeout(Duration::from_secs(5), self.child.wait())
                .await
                .context("ACP launcher exit timed out")?
                .context("wait for ACP launcher")?;
            Ok(())
        }
        .await;
        wsl_result.and(host_result).context(StartupPhase::Cleanup)
    }

    pub(crate) async fn wait_for_exit_or_stop(&mut self) -> Result<Option<ExitStatus>> {
        let stop = self.stop_requested.clone();
        tokio::select! {
            status = self.child.wait() => status.context("wait for ACP launcher").map(Some),
            _ = stop.cancelled() => Ok(None),
        }
    }

    pub(crate) async fn wait(&mut self) -> Result<ExitStatus> {
        let status = self.wait_for_exit_or_stop().await?;
        self.terminate().await?;
        match status {
            Some(status) => Ok(status),
            None => self
                .child
                .wait()
                .await
                .context("read stopped ACP exit status"),
        }
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }
}

fn resume_suspended_child(pid: u32) -> Result<()> {
    // SAFETY: snapshots and thread handles are owned; only a thread belonging
    // to the exact still-suspended child is resumed.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error()).context("snapshot suspended ACP thread");
        }
        let snapshot = OwnedHandle::from_raw_handle(snapshot);
        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut found = Thread32First(snapshot.as_raw_handle(), &mut entry);
        while found != 0 {
            if entry.th32OwnerProcessID == pid {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if thread.is_null() {
                    return Err(std::io::Error::last_os_error()).context("open ACP primary thread");
                }
                let thread = OwnedHandle::from_raw_handle(thread);
                if ResumeThread(thread.as_raw_handle()) == u32::MAX {
                    return Err(std::io::Error::last_os_error())
                        .context("resume ACP primary thread");
                }
                return Ok(());
            }
            found = Thread32Next(snapshot.as_raw_handle(), &mut entry);
        }
    }
    Err(anyhow!("suspended ACP child has no primary thread"))
}

pub(crate) fn wsl_process_script(script: &str, marker: &str) -> String {
    // Stderr closure observes host lifetime independently of a blocked stdin
    // relay. Ignore SIGPIPE in the guardian so a failed write reaches cleanup.
    wsl_group_script(
        &format!(
            "(trap '' PIPE; while sleep 1; do printf '\\n' >&2 || kill -KILL -- -$$; done) & \
             {script} < <(cat; kill -KILL -- -$$); kill -KILL -- -$$"
        ),
        marker,
    )
}

pub(crate) fn wsl_capture_script(script: &str, marker: &str) -> String {
    // Keep supervision off stdout/stderr and give the probe null stdin. The
    // guardian stays in the owned group so it can also kill inherited-pipe
    // holders after the group leader has exited with the probe's status.
    let launch = wsl_group_script(
        &format!(
            "exec 3<&0; (while IFS= read -r -t 0.1 line || [ \"$?\" -gt 128 ]; do \
             IFS= read -r stat < /proc/$$/stat || break; \
             case \"${{stat##*) }}\" in Z\\ *|X\\ *) break ;; esac; \
             done; kill -KILL -- -$$) <&3 >/dev/null 2>&1 & \
             exec 3<&-; {script} </dev/null"
        ),
        marker,
    );
    // Only the original shell can report this: a successful exec never comes
    // back, even if setsid subsequently fails before writing the group receipt.
    format!(
        "shopt -s execfail; {launch}; status=$?; \
         printf '{marker} not-started\\n'; exit \"$status\""
    )
}

fn wsl_group_script(script: &str, marker: &str) -> String {
    let inner = format!(
        "IFS= read -r stat < /proc/$$/stat || exit; set -- ${{stat##*) }}; \
         printf '{marker} %s %s\\n' \"$$\" \"${{20}}\" || exit; {script}"
    );
    format!(
        "exec setsid --wait bash --noprofile --norc -c {}",
        crate::coordinator::sh_quote(&inner)
    )
}

pub(crate) struct WslProcessGroup {
    distro: String,
    pid: u32,
    start_ticks: u64,
}

impl WslProcessGroup {
    pub(crate) fn parse(distro: &str, marker: &str, line: &str) -> Result<Self> {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() != 3 || fields[0] != marker {
            return Err(anyhow!(
                "WSL ACP process did not supply its ownership receipt"
            ));
        }
        let pid: u32 = fields[1].parse().context("invalid WSL ACP group PID")?;
        let start_ticks: u64 = fields[2].parse().context("invalid WSL ACP start time")?;
        if pid <= 1 || start_ticks == 0 {
            return Err(anyhow!("invalid WSL ACP process identity"));
        }
        Ok(Self {
            distro: distro.to_string(),
            pid,
            start_ticks,
        })
    }

    fn cleanup_script(&self) -> String {
        let pid = self.pid;
        let start = self.start_ticks;
        format!(
            "if {{ IFS= read -r stat < /proc/{pid}/stat; }} 2>/dev/null; then \
             set -- ${{stat##*) }}; [ \"${{20}}\" = '{start}' ] || exit 3; \
             kill -KILL -- -{pid} 2>/dev/null || [ ! -e /proc/{pid}/stat ] || exit 4; \
             elif [ -e /proc/{pid}/stat ]; then exit 2; fi; \
             groups=$(ps -eo pgid=) || exit 5; \
             if printf '%s\\n' \"$groups\" | grep -Eq '^[[:space:]]*{pid}[[:space:]]*$'; then exit 6; fi"
        )
    }

    pub(crate) async fn terminate(&self) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let mut command = tokio::process::Command::new("wsl.exe");
                command.args([
                    "-d",
                    &self.distro,
                    "--exec",
                    "bash",
                    "--noprofile",
                    "--norc",
                    "-c",
                ]);
                command.arg(self.cleanup_script());
                super::spawn::scrub_wsl_provider_environment(&mut command);
                command
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(true);
                command.creation_flags(CREATE_NO_WINDOW);
                let status = command.status().await.context("launch WSL ACP cleanup")?;
                if status.success() {
                    return Ok(());
                }
                if status.code() != Some(6) {
                    return Err(anyhow!(
                        "WSL ACP group exit could not be confirmed (status {})",
                        status
                    ));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .context("WSL ACP cleanup timed out")?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn capability_probe_preserves_native_output_and_exit_status() {
        let mut command = tokio::process::Command::new("pwsh.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::Out.Write('help'); [Console]::Error.Write('warning'); exit 17",
        ]);
        let output = AgentProcess::capture_command(
            command,
            None,
            Duration::from_secs(10),
            ProbeAdmission::default(),
        )
        .await
        .unwrap();
        assert_eq!(output.status.code(), Some(17));
        assert_eq!(output.stdout.bytes, b"help");
        assert_eq!(output.stderr.bytes, b"warning");
        assert!(!output.stdout.truncated && !output.stderr.truncated);
    }

    #[tokio::test]
    async fn capability_probe_drains_both_streams_past_the_retention_limit() {
        let mut command = tokio::process::Command::new("pwsh.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::Out.Write('o' * 200000); [Console]::Error.Write('e' * 200000); exit 17",
        ]);
        let output = AgentProcess::capture_command(
            command,
            None,
            Duration::from_secs(10),
            ProbeAdmission::default(),
        )
        .await
        .unwrap();
        assert_eq!(output.status.code(), Some(17));
        assert!(output.stdout.truncated && output.stderr.truncated);
        assert_eq!(output.stdout.bytes, vec![b'o'; CAPTURE_STREAM_LIMIT]);
        assert_eq!(output.stderr.bytes, vec![b'e'; CAPTURE_STREAM_LIMIT]);
    }

    #[tokio::test]
    async fn canceled_capability_probe_reclaims_its_native_descendant() {
        assert_native_probe_cleaned_up(true).await;
    }

    #[tokio::test]
    async fn timed_out_capability_probe_confirms_its_native_descendant_exited() {
        assert_native_probe_cleaned_up(false).await;
    }

    async fn assert_native_probe_cleaned_up(cancel: bool) {
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
        };

        struct FixtureFile(std::path::PathBuf);
        impl Drop for FixtureFile {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let pid_file = FixtureFile(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!(".wta-probe-pid-{}", uuid::Uuid::new_v4())),
        );
        let mut command = tokio::process::Command::new("pwsh.exe");
        command.env("WTA_PROBE_PID_FILE", &pid_file.0).args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$child = Start-Process pwsh.exe -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 30' -WindowStyle Hidden -PassThru; [IO.File]::WriteAllText($env:WTA_PROBE_PID_FILE, \"$($child.Id)`n\"); Start-Sleep -Seconds 30",
        ]);
        let admission = ProbeAdmission::default();
        let capture = tokio::spawn(AgentProcess::capture_command(
            command,
            None,
            Duration::from_secs(20),
            admission.clone(),
        ));
        let descendant = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(path) = tokio::fs::read_to_string(&pid_file.0).await {
                    if let Some(pid) = path.strip_suffix('\n').and_then(|pid| pid.parse().ok()) {
                        // SAFETY: this is a wait-only handle to the fixture's descendant.
                        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
                        assert!(!handle.is_null());
                        break unsafe { OwnedHandle::from_raw_handle(handle) };
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("fixture must start its descendant");
        assert_eq!(
            unsafe { WaitForSingleObject(descendant.as_raw_handle(), 0) },
            WAIT_TIMEOUT
        );
        if !cancel {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(21)).await;
            tokio::time::resume();
            let error = capture.await.unwrap().unwrap_err();
            assert!(error.to_string().contains("probe timed out"), "{error:#}");
            assert_eq!(
                crate::agent_lifecycle::StartupFailure::from_error(&error, 1, None, false).reason,
                crate::agent_lifecycle::StartupReason::TimedOut,
            );
        } else {
            capture.abort();
            assert!(capture.await.unwrap_err().is_cancelled());
        }

        let retry = tokio::time::timeout(Duration::from_secs(5), admission.0.lock())
            .await
            .expect("retry must not be permanently blocked after confirmed cleanup");
        assert!(!*retry, "confirmed cleanup must not quarantine the source");
        // SAFETY: the live OwnedHandle keeps the exact process identity.
        assert_eq!(
            unsafe { WaitForSingleObject(descendant.as_raw_handle(), 0) },
            WAIT_OBJECT_0,
            "retry must not be admitted before the owned descendant exits"
        );
    }

    #[tokio::test]
    async fn capability_probe_blocks_retry_if_cleanup_is_unconfirmed() {
        let admission = ProbeAdmission::default();
        let mut command = tokio::process::Command::new("pwsh.exe");
        command.args([
            "-NoProfile",
            "-Command",
            "[Console]::Error.Write('bootstrap diagnostic'); exit 1",
        ]);
        let first = AgentProcess::capture_command(
            command,
            Some(("unused".into(), "fixture-marker".into())),
            Duration::from_secs(10),
            admission.clone(),
        )
        .await
        .context(StartupPhase::Preparation)
        .unwrap_err();
        assert!(first.is::<StartupCleanupUnconfirmed>());
        assert!(!format!("{first:#}").contains("bootstrap diagnostic"));

        let retry = AgentProcess::capture_command(
            tokio::process::Command::new("must-not-spawn"),
            None,
            Duration::from_secs(10),
            admission,
        )
        .await
        .context(StartupPhase::Preparation)
        .unwrap_err();
        assert!(retry.is::<StartupCleanupUnconfirmed>());
        let reported = crate::agent_lifecycle::StartupFailure::from_error(&retry, 2, None, false);
        assert!(reported
            .details
            .unwrap()
            .contains("cleanup was not confirmed"));
    }

    #[tokio::test]
    async fn capability_probe_permits_retry_when_bootstrap_proves_no_launch() {
        let admission = ProbeAdmission::default();
        for _ in 0..2 {
            let mut command = tokio::process::Command::new("pwsh.exe");
            command.args([
                "-NoProfile",
                "-Command",
                "[Console]::Out.Write(\"fixture-marker not-started`n\"); [Console]::Error.Write('setsid not found'); exit 127",
            ]);
            let output = AgentProcess::capture_command(
                command,
                Some(("unused".into(), "fixture-marker".into())),
                Duration::from_secs(10),
                admission.clone(),
            )
            .await
            .unwrap();
            assert_eq!(output.status.code(), Some(127));
            assert!(
                output.stdout.bytes.is_empty(),
                "receipt is not probe output"
            );
            assert_eq!(output.stderr.bytes, b"setsid not found");
        }
    }

    #[tokio::test]
    #[ignore = "requires an explicitly selected WSL distro with bash, setsid, ps and grep"]
    async fn capability_probe_preserves_wsl_output_and_confirms_group_cleanup() {
        let distro = std::env::var("WTA_TEST_WSL_DISTRO").expect("select WTA_TEST_WSL_DISTRO");
        let marker = format!("wta-probe-test-{}", uuid::Uuid::new_v4());
        let mut command = tokio::process::Command::new("wsl.exe");
        command
            .args([
                "-d",
                &distro,
                "--exec",
                "bash",
                "--noprofile",
                "--norc",
                "-c",
            ])
            .arg(wsl_capture_script(
                "bash -c 'sleep 30 & printf help; printf warning >&2; exit 17'",
                &marker,
            ));
        let output = AgentProcess::capture_command(
            command,
            Some((distro, marker)),
            Duration::from_secs(10),
            ProbeAdmission::default(),
        )
        .await
        .unwrap();
        assert_eq!(output.status.code(), Some(17));
        assert_eq!(output.stdout.bytes, b"help");
        assert_eq!(output.stderr.bytes, b"warning");
    }

    #[test]
    fn wsl_ownership_receipt_and_cleanup_reject_unrelated_processes() {
        for line in [
            "other 123 456",
            "marker 1 456",
            "marker 123 0",
            "marker x 456",
            "marker 123 456 extra",
        ] {
            assert!(WslProcessGroup::parse("Ubuntu", "marker", line).is_err());
        }
        let group = WslProcessGroup::parse("Ubuntu", "marker", "marker 123 456\n").unwrap();
        let script = group.cleanup_script();
        assert!(script.contains("[ \"${20}\" = '456' ] || exit 3"));
        assert!(script.contains("kill -KILL -- -123"));
        assert!(script.contains("ps -eo pgid="));
        let launch = wsl_process_script("bash -lc 'exec agent' 3>&1 >/dev/null", "marker");
        assert!(launch.contains("setsid --wait"));
        assert!(launch.contains("printf"));
        assert!(launch.contains("cat; kill -KILL"));
    }

    #[tokio::test]
    async fn history_job_reclaims_launchers_and_their_descendants_only() {
        let mut unrelated = tokio::process::Command::new("pwsh.exe");
        unrelated
            .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
            .kill_on_drop(true);
        let mut unrelated = unrelated.spawn().unwrap();
        let mut command = tokio::process::Command::new("pwsh.exe");
        command.args(["-NoProfile", "-Command",
            "$child = Start-Process pwsh.exe -ArgumentList '-NoProfile', '-Command', 'Start-Sleep -Seconds 30' -PassThru; Write-Output $child.Id; Start-Sleep -Seconds 30"]);
        command
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true);
        let (mut child, job) = ProcessJob::spawn(&mut command).unwrap();
        use tokio::io::AsyncBufReadExt;
        let mut reader = tokio::io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(20), reader.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        assert!(line.trim().parse::<u32>().unwrap() > 0);
        job.terminate().await.unwrap();
        assert!(child.wait().await.unwrap().code().is_some());
        assert!(unrelated.try_wait().unwrap().is_none());
        unrelated.kill().await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires an explicitly selected WSL distro with bash, ps and readable process wait channels"]
    async fn wsl_host_exit_reclaims_agent_with_blocked_input() {
        use tokio::io::AsyncWriteExt;

        let distro = std::env::var("WTA_TEST_WSL_DISTRO").expect("select WTA_TEST_WSL_DISTRO");
        let mut spawned = crate::protocol::acp::spawn::spawn_history_agent_process(
            "sleep 300",
            "custom:backpressure-fixture",
            &crate::agent_source::AgentSource::Wsl {
                distro: distro.clone(),
            },
            crate::protocol::acp::spawn::SharedProviderSelection::Disabled,
        )
        .unwrap();
        let _incoming = spawned.child.take_stdout().await.unwrap();
        let mut input = spawned.child.stdin.take().unwrap();
        let writer = tokio::spawn(async move { input.write_all(&vec![b'x'; 1024 * 1024]).await });
        let group = spawned.child.wsl_group.as_ref().unwrap();
        let observation: Result<()> = async {
            let mut last_state = String::new();
            tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    let script = format!(
                        "while read -r pgid pid comm; do \
                         [ \"$pgid\" = '{}' ] || continue; \
                         [ -r /proc/$pid/wchan ] || continue; channel=$(</proc/$pid/wchan); \
                         printf '%s %s %s\\n' \"$pid\" \"$comm\" \"$channel\"; \
                         case \"$comm:$channel\" in cat:pipe_write|cat:anon_pipe_write) exit 0 ;; esac; \
                         done < <(ps -eo pgid=,pid=,comm=); exit 1",
                        group.pid
                    );
                    let output = tokio::process::Command::new("wsl.exe")
                        .args(["-d", &distro, "--exec", "bash", "--noprofile", "--norc", "-c", &script])
                        .stdin(std::process::Stdio::null())
                        .kill_on_drop(true)
                        .output()
                        .await?;
                    last_state = String::from_utf8_lossy(&output.stdout).into_owned();
                    if output.status.success() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Ok::<_, std::io::Error>(())
            })
            .await
            .with_context(|| format!("fixture did not fill the owned forwarding pipe: {last_state}"))??;

            spawned.child.job.terminate().await?;
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let script = format!(
                        "groups=$(ps -eo pgid=) || exit 2; ! printf '%s\\n' \"$groups\" | grep -Eq '^[[:space:]]*{}[[:space:]]*$'",
                        group.pid
                    );
                    let status = tokio::process::Command::new("wsl.exe")
                        .args(["-d", &distro, "--exec", "bash", "--noprofile", "--norc", "-c", &script])
                        .stdin(std::process::Stdio::null())
                        .kill_on_drop(true)
                        .status()
                        .await?;
                    if status.success() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Ok::<_, std::io::Error>(())
            })
            .await
            .context("host exit must reclaim a group with a full forwarding pipe")??;
            Ok(())
        }
        .await;
        writer.abort();
        let _ = writer.await;
        group
            .terminate()
            .await
            .expect("reclaim this test's owned group");
        observation.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires an explicitly selected WSL distro with bash, setsid, ps and grep"]
    async fn history_wsl_group_reclaims_owned_work_on_recovery_and_host_exit() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

        let distro = std::env::var("WTA_TEST_WSL_DISTRO").expect("select WTA_TEST_WSL_DISTRO");
        for host_exit in [false, true] {
            let mut spawned = crate::protocol::acp::spawn::spawn_history_agent_process(
                if host_exit { "sleep 300" } else { "cat" },
                "custom:history-fixture",
                &crate::agent_source::AgentSource::Wsl {
                    distro: distro.clone(),
                },
                crate::protocol::acp::spawn::SharedProviderSelection::Disabled,
            )
            .unwrap();
            let mut incoming = spawned.child.take_stdout().await.unwrap();
            let group = spawned.child.wsl_group.as_ref().unwrap();
            if host_exit {
                spawned.child.job.terminate().await.unwrap();
                let gone = tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let script = format!("groups=$(ps -eo pgid=) || exit 2; ! printf '%s\\n' \"$groups\" | grep -Eq '^[[:space:]]*{}[[:space:]]*$'", group.pid);
                        let status = tokio::process::Command::new("wsl.exe")
                            .args(["-d", &distro,                             "--exec", "bash", "--noprofile", "--norc", "-c", &script])
                            .stdin(std::process::Stdio::null()).kill_on_drop(true).status().await.unwrap();
                        if status.success() { break; }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }).await;
                group.terminate().await.unwrap();
                assert!(gone.is_ok(), "stdin EOF guardian must kill Linux work even if the Windows launcher is killed");
            } else {
                let mut stderr = BufReader::new(spawned.child.stderr.take().unwrap());
                for _ in 0..2 {
                    let mut heartbeat = String::new();
                    tokio::time::timeout(Duration::from_secs(5), stderr.read_line(&mut heartbeat))
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(heartbeat, "\n");
                }
                let payload = "owned transport remains usable\n";
                spawned
                    .child
                    .stdin
                    .as_mut()
                    .unwrap()
                    .write_all(payload.as_bytes())
                    .await
                    .unwrap();
                let mut echoed = String::new();
                tokio::time::timeout(Duration::from_secs(5), incoming.read_line(&mut echoed))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    echoed, payload,
                    "lifetime signaling must not alter ACP stdout"
                );
                assert!(spawned.child.try_wait().unwrap().is_none());
                spawned.child.terminate().await.unwrap();
            }
        }
    }
}
