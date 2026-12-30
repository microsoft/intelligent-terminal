// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! The Copilot SDK v4 uses Content-Length framed JSON-RPC on stdio, not ACP.

use std::{io, process::Stdio, time::Duration};

use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::{timeout_at, Instant},
};

use crate::protocol::acp::process::ProcessJob;

const MAX_HEADER: usize = 1024;
const MAX_MESSAGE: usize = 4 * 1024 * 1024;
const MAX_NOTIFICATIONS: usize = 16;
const DEADLINE: Duration = Duration::from_secs(8);

pub(super) struct CopilotRpc {
    _job: ProcessJob,
    _child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    deadline: Instant,
    id: u32,
}

impl CopilotRpc {
    pub(super) async fn connect(mut command: Command) -> io::Result<Self> {
        let deadline = Instant::now() + DEADLINE;
        command
            .args([
                "--headless",
                "--no-auto-update",
                "--stdio",
                "--no-auto-login",
                "--disable-client-telemetry",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let (mut child, job) = ProcessJob::spawn(&mut command)
            .map_err(|_| io::Error::other("could not launch contained Copilot SDK process"))?;
        let input = child.stdin.take().ok_or_else(invalid_reply)?;
        let output = BufReader::new(child.stdout.take().ok_or_else(invalid_reply)?);
        let mut rpc = Self {
            _job: job,
            _child: child,
            input,
            output,
            deadline,
            id: 0,
        };
        let ping = rpc.call("ping", json!({})).await?;
        if ping["protocolVersion"].as_u64() != Some(4) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "unsupported Copilot SDK protocol",
            ));
        }
        Ok(rpc)
    }

    pub(super) async fn call(&mut self, method: &str, params: Value) -> io::Result<Value> {
        self.id += 1;
        let id = self.id;
        let request = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        }))?;
        if request.len() > MAX_MESSAGE {
            return Err(invalid_reply());
        }
        timeout_at(self.deadline, async {
            self.input
                .write_all(format!("Content-Length: {}\r\n\r\n", request.len()).as_bytes())
                .await?;
            self.input.write_all(&request).await?;
            self.input.flush().await?;
            read_response(&mut self.output, id).await
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Copilot SDK deadline exceeded"))?
    }
}

fn invalid_reply() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Copilot SDK message")
}

async fn read_response(reader: &mut (impl AsyncBufRead + Unpin), id: u32) -> io::Result<Value> {
    for _ in 0..=MAX_NOTIFICATIONS {
        let mut header = Vec::new();
        let mut content_length = None;
        loop {
            let remaining = MAX_HEADER - header.len();
            if remaining == 0 {
                return Err(invalid_reply());
            }
            let start = header.len();
            let count = (&mut *reader)
                .take(remaining as u64)
                .read_until(b'\n', &mut header)
                .await?;
            if count == 0 {
                return Err(invalid_reply());
            }
            let line = header[start..]
                .strip_suffix(b"\r\n")
                .ok_or_else(invalid_reply)?;
            if line.is_empty() {
                break;
            }
            let line = std::str::from_utf8(line).map_err(|_| invalid_reply())?;
            let (key, value) = line.split_once(':').ok_or_else(invalid_reply)?;
            if key.eq_ignore_ascii_case("Content-Length") {
                let len = value.trim().parse::<usize>().map_err(|_| invalid_reply())?;
                if len == 0 || len > MAX_MESSAGE || content_length.replace(len).is_some() {
                    return Err(invalid_reply());
                }
            }
        }
        let mut body = vec![0; content_length.ok_or_else(invalid_reply)?];
        reader.read_exact(&mut body).await?;
        let mut message: Value = serde_json::from_slice(&body)?;
        let fields = message.as_object_mut().ok_or_else(invalid_reply)?;
        if fields.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(invalid_reply());
        }
        if !fields.contains_key("id") && fields.get("method").and_then(Value::as_str).is_some() {
            continue;
        }
        if fields.get("id").and_then(Value::as_u64) != Some(u64::from(id)) {
            return Err(invalid_reply());
        }
        if let Some(error) = fields.get("error") {
            let kind = if error["code"].as_i64() == Some(-32601) {
                io::ErrorKind::Unsupported
            } else {
                io::ErrorKind::Other
            };
            // Provider payloads may contain user settings and paths.
            return Err(io::Error::new(kind, "Copilot SDK rejected the request"));
        }
        return fields.remove("result").ok_or_else(invalid_reply);
    }
    Err(invalid_reply())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(message: Value) -> Vec<u8> {
        let body = serde_json::to_vec(&message).unwrap();
        let mut frame = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
        frame.extend(body);
        frame
    }

    #[tokio::test]
    async fn reads_v4_result_after_notification() {
        let mut frames = frame(json!({"jsonrpc":"2.0","method":"log","params":{}}));
        frames.extend(frame(
            json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":4}}),
        ));
        assert_eq!(
            read_response(&mut frames.as_slice(), 1).await.unwrap(),
            json!({"protocolVersion":4})
        );
    }

    #[tokio::test]
    async fn rejects_ambiguous_or_excessive_frames() {
        for header in [
            "Content-Length: 1\r\nContent-Length: 1\r\n\r\n{",
            "Content-Length: 999999999\r\n\r\n",
        ] {
            assert!(read_response(&mut header.as_bytes(), 1).await.is_err());
        }
        let oversized = "a".repeat(MAX_HEADER + 1);
        assert!(read_response(&mut oversized.as_bytes(), 1).await.is_err());
        let wrong_id = frame(json!({"jsonrpc":"2.0","id":2,"result":{}}));
        assert!(read_response(&mut wrong_id.as_slice(), 1).await.is_err());
    }
}
