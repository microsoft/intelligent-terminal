// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use anyhow::{anyhow, ensure, Result};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot, OnceCell};
use tokio::time::{timeout, timeout_at, Instant};

struct Request {
    command: Command,
    deadline: Instant,
    budget: Duration,
    reply: oneshot::Sender<Result<Sample>>,
}

#[derive(Clone)]
struct Sample {
    started_qpc: i64,
    value: Value,
}

fn performance_counter() -> i64 {
    #[cfg(windows)]
    {
        let mut ticks = 0;
        // SAFETY: QueryPerformanceCounter writes one i64 into the supplied local.
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut ticks) };
        ticks
    }
    #[cfg(not(windows))]
    {
        0
    }
}

type Snapshot = OnceCell<Result<Sample, String>>;

// A single owner of both pipes finishes or discards the current exchange even
// if the caller drops its future. Never let another caller read a late reply.
#[derive(Default)]
pub(super) struct ReadWorker {
    sender: OnceLock<mpsc::Sender<Request>>,
    pending: Mutex<Weak<Snapshot>>,
}

impl ReadWorker {
    pub(super) async fn request(&self, command: Command, budget: Duration) -> Result<Value> {
        let deadline = Instant::now() + budget;
        let arrived = performance_counter();
        let mut command = Some(command);
        loop {
            let snapshot = {
                let mut current = self.pending.lock().unwrap();
                match current.upgrade().filter(|s| !s.initialized()) {
                    Some(active) => active,
                    None => {
                        let active = Arc::new(OnceCell::new());
                        *current = Arc::downgrade(&active);
                        active
                    }
                }
            };
            let read = snapshot.get_or_init(|| async {
                let cmd = command.take().expect("only the initiating caller submits");
                self.enqueue(cmd, deadline, budget)
                    .await
                    .map_err(|err| err.to_string())
            });
            let sample = timeout_at(deadline, read)
                .await?
                .as_ref()
                .map_err(|err| anyhow::Error::msg(err.clone()))?;
            // The initiating caller always owns this sample. A waiter whose
            // request came after sampling must join the next read instead.
            if command.is_none() || (arrived > 0 && arrived < sample.started_qpc) {
                return Ok(sample.value.clone());
            }
        }
    }

    async fn enqueue(
        &self,
        command: Command,
        deadline: Instant,
        budget: Duration,
    ) -> Result<Sample> {
        let sender = self.sender.get_or_init(|| {
            let (sender, receiver) = mpsc::channel(1);
            tokio::spawn(run(receiver));
            sender
        });
        let (reply, receive) = oneshot::channel();
        let slot = sender
            .reserve()
            .await
            .map_err(|_| anyhow!("wtcli read worker unavailable"))?;
        // Batch simultaneous pipe clients before sampling, not while an old
        // result may already be on its way back from Terminal.
        tokio::time::sleep(Duration::from_millis(5)).await;
        slot.send(Request {
            command,
            deadline,
            budget,
            reply,
        });
        receive.await?
    }
}

struct Process {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Process {
    fn spawn(mut command: Command) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // No CLI diagnostics or settings contents should reach the master log.
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        Ok(Self {
            input: child.stdin.take().expect("piped stdin"),
            output: BufReader::new(child.stdout.take().expect("piped stdout")),
            child,
        })
    }

    async fn exchange(&mut self, id: u64) -> Result<Option<Sample>> {
        let dispatched = performance_counter();
        self.input.write_all(format!("{id}\n").as_bytes()).await?;
        self.input.flush().await?;
        let mut frame = read_worker_frame(&mut self.output).await?;
        ensure!(
            frame["id"].as_u64() == Some(id),
            "unexpected wtcli response id"
        );
        if frame["error"].as_bool() == Some(true) {
            return Ok(None);
        }
        // Older workers do not report the COM sampling boundary.
        let started_qpc = frame["sample_qpc"]
            .as_i64()
            .filter(|&tick| tick >= dispatched && tick <= performance_counter())
            .unwrap_or(dispatched);
        let result = frame
            .get_mut("result")
            .ok_or_else(|| anyhow!("missing wtcli result"))?;
        Ok(Some(Sample {
            started_qpc,
            value: result.take(),
        }))
    }

    async fn stop(mut self) -> bool {
        let _ = self.child.start_kill();
        matches!(
            timeout(Duration::from_secs(2), self.child.wait()).await,
            Ok(Ok(_))
        )
    }
}

pub(super) async fn read_worker_frame(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Value> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let mut line = Vec::new();
    reader.take(LIMIT + 1).read_until(b'\n', &mut line).await?;
    ensure!(
        line.last() == Some(&b'\n'),
        "truncated or oversized wtcli response"
    );
    serde_json::from_slice(&line).map_err(|_| anyhow!("invalid wtcli response"))
}

async fn run(mut requests: mpsc::Receiver<Request>) {
    let mut process: Option<Process> = None;
    let mut retry_at = Instant::now();
    let mut delay = 1;
    let mut id = 0u64;
    while let Some(Request {
        command,
        deadline,
        budget,
        reply,
    }) = requests.recv().await
    {
        if reply.is_closed() || Instant::now() >= deadline {
            continue;
        }
        if Instant::now() < retry_at {
            let _ = reply.send(Err(anyhow!("wtcli read worker restarting")));
            continue;
        }
        id = id.wrapping_add(1);
        // A caller may time out while queued. Only a full exchange timeout
        // indicates a hung child; drain late replies before reusing the pipe.
        let response = timeout(budget, async {
            if process.is_none() {
                process = Some(Process::spawn(command)?);
            }
            process.as_mut().unwrap().exchange(id).await
        })
        .await;
        match response {
            Ok(Ok(value)) => {
                delay = 1;
                let _ = reply.send(value.ok_or_else(|| anyhow!("wtcli read failed")));
            }
            _ => {
                if let Some(child) = process.take() {
                    if !child.stop().await {
                        // Never launch another worker while the last one's exit is unconfirmed.
                        tracing::warn!(target: "wtcli", "read worker exit unconfirmed; disabling lane");
                        return;
                    }
                }
                retry_at = Instant::now() + Duration::from_secs(delay);
                delay = (delay * 2).min(5);
                let _ = reply.send(Err(anyhow!("wtcli read worker unavailable")));
            }
        }
    }
    if let Some(child) = process {
        child.stop().await;
    }
}

#[cfg(all(windows, test))]
mod freshness_tests;
#[cfg(all(windows, test))]
mod overlap_tests;
#[cfg(all(windows, test))]
mod sampling_tests;

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn concurrent_reads_wait_for_capacity_without_losing_responses() {
        let worker = ReadWorker::default();
        let replies = futures::future::join_all((0..8).map(|_| {
            let mut cmd = Command::new("powershell.exe");
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                r#"while ($null -ne ($id = [Console]::ReadLine())) {
                    [Console]::WriteLine('{"id":' + $id + ',"result":' + $PID + '}')
                }"#,
            ]);
            worker.request(cmd, Duration::from_secs(5))
        }))
        .await;
        let pid = replies[0].as_ref().unwrap().as_u64().unwrap();
        for reply in replies {
            assert_eq!(reply.unwrap().as_u64(), Some(pid));
        }
    }
}
