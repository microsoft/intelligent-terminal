use super::startup::{with_mapping, Channel, CAPACITY};
use crate::agent_sessions::{AgentStatus, CliSource};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use uuid::Uuid;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[repr(u8)]
enum Provider {
    Other,
    Claude,
    Copilot,
    OpenCode,
    Gemini,
    Codex,
    Antigravity,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[repr(u8)]
enum Kind {
    Prompt,
    ToolStart,
    ToolReturn,
    Stop,
    Error,
    IdleReminder,
    Permission,
    Elicitation,
    Plugin,
    Notification,
    SessionStart,
    Directory,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
#[repr(u8)]
enum Cwd {
    Unobserved,
    Unbound,
    Established,
    Changed,
    Unchanged,
    Unavailable,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[repr(u8)]
enum Status {
    Ignored,
    NoRow,
    Idle,
    Working,
    Attention,
    Error,
    Ended,
    Historical,
    InUse,
    ExcludedWorker,
    UnresolvedSession,
    SourceRejected,
}

pub(crate) struct Hook {
    pane: Uuid,
    provider: Provider,
    kind: Kind,
    cwd: Cwd,
}

impl Hook {
    pub(crate) fn new(
        pane: &str,
        source: &CliSource,
        event: &str,
        payload: &serde_json::Value,
    ) -> Option<Self> {
        let kind = match event {
            "agent.session.start" | "agent.session.started" => Kind::SessionStart,
            "agent.cwd.changed" => Kind::Directory,
            "agent.prompt.submit" => Kind::Prompt,
            "agent.tool.starting" => Kind::ToolStart,
            "agent.tool.completed" | "agent.tool.finished" => Kind::ToolReturn,
            "agent.stop" | "agent.subagent.stop" => Kind::Stop,
            "agent.error" => Kind::Error,
            "agent.notification" => match crate::app::notification_type(payload) {
                "idle_prompt" => Kind::IdleReminder,
                "permission_prompt" => Kind::Permission,
                "elicitation_dialog" => Kind::Elicitation,
                "plugin_notification" => Kind::Plugin,
                _ => Kind::Notification,
            },
            _ => return None,
        };
        let provider = match source {
            CliSource::Claude => Provider::Claude,
            CliSource::Copilot => Provider::Copilot,
            CliSource::OpenCode => Provider::OpenCode,
            CliSource::Gemini => Provider::Gemini,
            CliSource::Codex => Provider::Codex,
            CliSource::Antigravity => Provider::Antigravity,
            CliSource::Unknown(_) => Provider::Other,
        };
        Some(Self {
            pane: Uuid::parse_str(pane).ok()?,
            provider,
            kind,
            cwd: Cwd::Unobserved,
        })
    }

    pub(crate) fn ignored(self) {
        self.record(Status::Ignored, false);
    }

    pub(crate) fn excluded_worker(self) {
        self.record(Status::ExcludedWorker, false);
    }

    pub(crate) fn unresolved_session(self) {
        self.record(Status::UnresolvedSession, false);
    }

    pub(crate) fn source_rejected(self) {
        self.record(Status::SourceRejected, false);
    }

    pub(crate) fn unbound(mut self) {
        self.cwd = Cwd::Unbound;
        self.ignored();
    }

    pub(crate) fn processed(
        mut self,
        status: Option<&AgentStatus>,
        changed: bool,
        before: Option<&std::path::Path>,
        after: Option<&std::path::Path>,
    ) {
        if matches!(
            self.kind,
            Kind::SessionStart | Kind::Directory | Kind::Prompt
        ) {
            self.cwd = match (before, after) {
                (_, None) => Cwd::Unavailable,
                (_, Some(path)) if path.as_os_str().is_empty() => Cwd::Unavailable,
                (None, _) => Cwd::Established,
                (Some(old), Some(new)) if old == new => Cwd::Unchanged,
                _ => Cwd::Changed,
            };
        }
        let status = match status {
            None => Status::NoRow,
            Some(AgentStatus::Idle) => Status::Idle,
            Some(AgentStatus::Working) => Status::Working,
            Some(AgentStatus::Attention) => Status::Attention,
            Some(AgentStatus::Error) => Status::Error,
            Some(AgentStatus::Ended) => Status::Ended,
            Some(AgentStatus::Historical) => Status::Historical,
            Some(AgentStatus::InUse) => Status::InUse,
        };
        self.record(status, changed);
    }

    fn record(self, status: Status, changed: bool) {
        with_mapping("Provider", self.pane, |words, ms| {
            let slot = words[1].fetch_add(1, Ordering::AcqRel);
            if slot < CAPACITY as u64 && ms <= u32::MAX as u64 {
                let word = ms << 32
                    | (self.cwd as u64) << 25
                    | u64::from(changed) << 24
                    | (status as u64) << 16
                    | (self.provider as u64) << 8
                    | (self.kind as u64 + 1);
                words[2 + slot as usize].store(word, Ordering::Release);
            }
        });
    }
}

fn ordinal<T: serde::de::DeserializeOwned>(tag: u32) -> Result<T> {
    Ok(T::deserialize(serde::de::value::U32Deserializer::<
        serde::de::value::Error,
    >::new(tag))?)
}

#[derive(Serialize, Default)]
pub(super) struct Evidence {
    pub events: Vec<serde_json::Value>,
    pub missing: u64,
    unavailable: usize,
    evicted: u32,
}

pub(super) fn encode(channels: &[Channel], evicted: u32) -> Result<Evidence> {
    ensure!(channels.len() <= 16, "too many provider channels");
    let mut result = Evidence {
        evicted,
        ..Default::default()
    };
    for (index, channel) in channels.iter().enumerate() {
        ensure!(
            !channel.acquired && channel.words.len() <= CAPACITY,
            "invalid provider channel"
        );
        ensure!(
            channel.available || channel.words.is_empty(),
            "unavailable provider data"
        );
        result.missing += u64::from(channel.missing);
        result.unavailable += usize::from(!channel.available);
        for &word in &channel.words {
            let tag = (word & 255) as u32;
            if tag == 253 {
                ensure!(word >> 10 & 0x3fffff == 0, "reserved context flags");
                let report = ["notReported", "firstReport", "noNewReport", "newReport"]
                    [(word >> 8 & 3) as usize];
                result.events.push(serde_json::json!({
                    "source":"terminal", "pane":index + 1, "elapsedMs":word >> 32,
                    "kind":"context", "report":report
                }));
                continue;
            }
            // wtcli uses a distinct tag and two closed byte fields for pre-delivery drops.
            if tag == 254 {
                ensure!(word >> 24 & 255 == 0, "reserved bridge flags");
                let kind = ["other", "prompt", "toolStart", "stop"]
                    .get((word >> 8 & 255) as usize)
                    .ok_or_else(|| anyhow::anyhow!("invalid bridge event"))?;
                let status = [
                    "filtered",
                    "tooLarge",
                    "noServer",
                    "contextRejected",
                    "sendFailed",
                    "invalidJson",
                    "invalidAntigravityIdentity",
                    "nonCliTranscript",
                    "missingIdleSignal",
                    "notFullyIdle",
                    "wslSourceRejected",
                ]
                .get((word >> 16 & 255) as usize)
                .ok_or_else(|| anyhow::anyhow!("invalid bridge result"))?;
                result.events.push(serde_json::json!({
                    "source":"wtcli", "pane":index + 1, "elapsedMs":word >> 32,
                    "kind":kind, "status":status
                }));
                continue;
            }
            ensure!(tag != 0 && word >> 28 & 15 == 0, "invalid provider tag");
            let kind: Kind = ordinal(tag - 1)?;
            let provider: Provider = ordinal((word >> 8 & 255) as u32)?;
            let status: Status = ordinal((word >> 16 & 255) as u32)?;
            let changed = word >> 24 & 1 != 0;
            let cwd: Cwd = ordinal((word >> 25 & 7) as u32)?;
            let skipped = matches!(
                status,
                Status::Ignored
                    | Status::ExcludedWorker
                    | Status::UnresolvedSession
                    | Status::SourceRejected
            );
            ensure!(!changed || !skipped, "ignored hook changed state");
            ensure!(
                match cwd {
                    Cwd::Unobserved => true,
                    Cwd::Unbound => matches!((kind, status), (Kind::Directory, Status::Ignored)),
                    _ =>
                        !skipped
                            && matches!(kind, Kind::Prompt | Kind::Directory | Kind::SessionStart),
                },
                "invalid directory observation"
            );
            let mut row = serde_json::json!({
                "source":"master", "pane":index + 1, "elapsedMs":word >> 32,
                "provider":provider, "kind":kind, "status":status, "changed":changed
            });
            if cwd != Cwd::Unobserved {
                row["cwd"] = serde_json::to_value(cwd)?;
            }
            result.events.push(row);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_private_payload_and_rejects_unknown_wire_values() {
        let payload = serde_json::json!({"notification_type":"","notificationType":"idle_prompt","message":"private"});
        let hook = Hook::new(
            &Uuid::new_v4().to_string(),
            &CliSource::Claude,
            "agent.notification",
            &payload,
        )
        .unwrap();
        let mut channel = Channel {
            acquired: false,
            available: true,
            words: vec![(hook.provider as u64) << 8 | (hook.kind as u64 + 1)],
            missing: 2,
        };
        let evidence = encode(std::slice::from_ref(&channel), 0).unwrap();
        assert_eq!(evidence.events[0]["kind"], "idleReminder");
        assert_eq!(evidence.events[0]["status"], "ignored");
        assert_eq!(evidence.missing, 2);
        channel.words[0] = 0x03fe;
        let evidence = encode(std::slice::from_ref(&channel), 0).unwrap();
        assert_eq!(evidence.events[0]["source"], "wtcli");
        assert_eq!(evidence.events[0]["kind"], "stop");
        assert_eq!(evidence.events[0]["status"], "filtered");
        channel.words[0] = 0x02fd;
        let evidence = encode(std::slice::from_ref(&channel), 0).unwrap();
        assert_eq!(evidence.events[0]["report"], "noNewReport");
        for invalid in [
            0, 255, 0xff01, 0xff0001, 0x1000001, 0x2000001, 0x04fe, 0x0b00fe, 0x10000fe, 0x04fd,
            0x10000fd, 0x0e000001, 0x10000001,
        ] {
            channel.words[0] = invalid;
            assert!(encode(std::slice::from_ref(&channel), 0).is_err());
        }
    }
}
