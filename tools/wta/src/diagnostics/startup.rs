use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use uuid::Uuid;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_WRITE,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;

// Private v1 layout shared with StartupDiagnostics.h. Append only. The packer
// decodes the tag back through the same closed set, never as arbitrary text.
pub(super) const CAPACITY: usize = 64;
const WORDS: usize = CAPACITY + 2;

#[derive(Clone, Copy, Deserialize, Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
#[repr(u8)]
pub(crate) enum Stage {
    HelperStarted,
    PipeOpening,
    PipeConnected,
    PipeFailed,
    MasterReceived,
    Preparing,
    PreparationFailed,
    Spawning,
    SpawnFailed,
    Spawned,
    Initializing,
    InitializeFailed,
    InitializeTimedOut,
    Initialized,
    PoolResolved,
    PoolFailed,
    HandshakeFailed,
    HandshakeTimedOut,
    HandshakeComplete,
    SessionRequested,
    SessionFailed,
    AuthenticationRequired,
    SessionCreated,
    UiReady,
    UiPlaceholder,
    RetryRequested,
    PreflightStarted,
    DuplicateRetirement,
    StalePreflight,
    PreflightPassed,
    PreflightFailed,
    PoolReused,
    ModelSelectionFailed,
    StartupFailed,
    StartupTimedOut,
    StartupAuthenticationRequired,
    RetryLimitReached,
    SignInOffered,
    AuthPicker,
    AuthSelected,
    AuthMethodUnavailable,
    AuthRequested,
    AuthForwarded,
    ProviderAuthSucceeded,
    ProviderAuthFailed,
    MasterAuthTimedOut,
    AuthSucceeded,
    AuthFailed,
    AuthTimedOut,
    AuthCancelRequested,
    AuthCancelled,
    DeviceLoginRequested,
    DeviceLoginStarted,
    DeviceLoginLaunchFailed,
    DevicePrompt,
    DeviceLoginAbandoned,
    LoginResultIgnored,
    LoginSucceeded,
    LoginFailed,
    PostLoginReconnect,
    MissingMasterBinding,
    PostLoginAuthRequested,
    PostLoginAuthSkipped,
    PostLoginAuthRequired,
    HistoryBootstrapReceived,
    HistoryBootstrapFailed,
    RecoveryRequested,
    RecoveryMasterReady,
    RecoveryMasterTimedOut,
    RecoveryConnectionTimedOut,
    RecoveryConnected,
    HelperClosedBoundPane,
    HelperClosedUnboundPane,
    HelperPromptSending,
    MasterPromptReceived,
    MasterPromptQueued,
    MasterPromptQueueFailed,
    MasterPromptEnded,
    MasterPromptCancelled,
    MasterPromptStopped,
    MasterPromptFailed,
    MasterPromptResponded,
    MasterPromptOrphaned,
    HelperPromptEnded,
    HelperPromptCancelled,
    HelperPromptStopped,
    HelperPromptFailed,
    HelperPromptCancelRequested,
    HelperPromptFirstUpdate,
    HooksDisabled,
    HooksPending,
    HooksComplete,
    HooksAborted,
    HookCheck,
    HooksObserverLimit,
    FixMissingOwner,
    FixDetectedDisabled,
    FixDetectedPaused,
    FixManual,
    FixAutomatic,
    FixConnectionUnavailable,
    FixQueueFull,
    FixCapturePending,
    FixCaptureReplaced,
    FixCaptureStale,
    FixCaptureFailed,
    FixQueued,
    FixDispatchFailed,
    FixDispatched,
    FixArmed,
    FixRendered,
    FixHidden,
    FixDismissed,
    EscapeBanner,
    EscapeHistory,
    EscapeHelp,
    EscapePermission,
    EscapeTurn,
    MenuRendered,
    ApprovalRendered,
    ApprovalSuppressedMenu,
    ApprovalNoSpace,
    DetectionRestored,
    InteractionCleared,
    AgentHost,
    AgentWsl,
    AgentSelectionFailed,
    WslCwdNormalized,
    WslHomeResolved,
    WslRootFallback,
    ContextUnavailable,
    ContextInvalid,
    ContextLegacyFallback,
    ContextAgentPaneRejected,
    ContextDisconnected,
    PlannerContext,
    ShiftLineInserted,
    AltLineInserted,
    LineEditLocked,
    ControlJIgnored,
}

static HELPER: OnceLock<Uuid> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Default)]
pub(crate) struct Trace {
    channel: Option<Uuid>,
    operation: u16,
}

pub(crate) fn attach(id: Option<&str>) {
    if let Some(id) = id.and_then(|s| Uuid::parse_str(s).ok()) {
        if HELPER.set(id).is_ok() {
            helper_event(Stage::HelperStarted);
        }
    }
}

// Helper-wide observations are deliberately not attributed to a connection.
pub(crate) fn helper_event(stage: Stage) {
    Trace {
        channel: HELPER.get().copied(),
        operation: 0,
    }
    .record(stage);
}

pub(crate) fn planner_context(flags: u16) {
    Trace {
        channel: HELPER.get().copied(),
        operation: flags,
    }
    .record(Stage::PlannerContext);
}

impl Trace {
    pub(crate) fn observe_hooks(self) {
        if self.channel.is_some() {
            super::hooks::observe(self);
        }
    }

    pub(crate) fn begin() -> Self {
        let operation = NEXT.fetch_add(1, Ordering::Relaxed);
        Self {
            channel: HELPER.get().copied(),
            operation: u16::try_from(operation).unwrap_or(0),
        }
    }

    pub(crate) fn metadata(self) -> Option<String> {
        Some(format!("{}:{}", self.channel?, self.operation))
    }

    pub(crate) fn from_metadata(value: Option<&str>) -> Self {
        let Some((id, op)) = value.and_then(|s| s.split_once(':')) else {
            return Self::default();
        };
        match (Uuid::parse_str(id), op.parse::<u16>()) {
            (Ok(channel), Ok(operation)) if operation != 0 => Self {
                channel: Some(channel),
                operation,
            },
            _ => Self::default(),
        }
    }

    pub(crate) fn record(self, stage: Stage) {
        self.attempt(stage, 0);
    }

    pub(super) fn hook_check(self, flags: u16) {
        Self {
            operation: flags,
            ..self
        }
        .record(Stage::HookCheck);
    }

    pub(crate) fn startup_failure(self, failure: &crate::agent_lifecycle::StartupFailure) {
        use crate::agent_lifecycle::StartupReason;
        let stage = match failure.reason {
            StartupReason::Failed => Stage::StartupFailed,
            StartupReason::TimedOut => Stage::StartupTimedOut,
            StartupReason::AuthenticationRequired => Stage::StartupAuthenticationRequired,
            StartupReason::RetryLimitReached => Stage::RetryLimitReached,
        };
        self.attempt(stage, failure.attempts as u32);
    }

    pub(crate) fn attempt(self, stage: Stage, attempt: u32) {
        let Some(channel) = self.channel else { return };
        with_mapping("Startup", channel, |words, elapsed| {
            publish(words, stage, self.operation, attempt, elapsed);
        });
    }

    pub(crate) fn prompt(self) -> Self {
        let Some(channel) = self.channel else {
            return self;
        };
        let mut turn = Self::default();
        with_mapping("Startup", channel, |words, elapsed| {
            // A reservation is unique even across overlapping turns and reconnects.
            let index = words[1].fetch_add(1, Ordering::AcqRel);
            if index < CAPACITY as u64 && elapsed <= u32::MAX as u64 {
                turn = Self {
                    channel: Some(channel),
                    operation: index as u16 + 1,
                };
                words[index as usize + 2].store(
                    elapsed << 32
                        | u64::from(turn.operation) << 16
                        | (Stage::MasterPromptReceived as u64 + 1),
                    Ordering::Release,
                );
            }
        });
        turn
    }
}

pub(super) fn with_mapping(
    kind: &'static str,
    channel: Uuid,
    write: impl FnOnce(&[AtomicU64; WORDS], u64),
) {
    let name: Vec<u16> = format!(
        "Local\\IT.{kind}.1.{}\0",
        channel.braced().to_string().to_ascii_uppercase()
    )
    .encode_utf16()
    .collect();
    // SAFETY: only open an existing fixed-prefix UUID mapping. Map exactly
    // WORDS aligned atomic words, never follow shared pointers or trust
    // shared lengths. The view stays live until all accesses have ended.
    unsafe {
        let handle = OpenFileMappingW(FILE_MAP_WRITE, 0, name.as_ptr());
        if handle.is_null() {
            return;
        }
        let view = MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, WORDS * 8);
        CloseHandle(handle);
        if !view.Value.is_null() {
            let words = &*view.Value.cast::<[AtomicU64; WORDS]>();
            let elapsed = GetTickCount64().saturating_sub(words[0].load(Ordering::Acquire));
            write(words, elapsed);
            UnmapViewOfFile(view);
        }
    }
}

fn publish(words: &[AtomicU64; WORDS], stage: Stage, operation: u16, attempt: u32, ms: u64) {
    let index = words[1].fetch_add(1, Ordering::AcqRel);
    if index < CAPACITY as u64 && ms <= u32::MAX as u64 && attempt <= u8::MAX as u32 {
        let word =
            ms << 32 | u64::from(operation) << 16 | u64::from(attempt) << 8 | (stage as u64 + 1);
        words[2 + index as usize].store(word, Ordering::Release);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Channel {
    pub(super) acquired: bool,
    pub(super) available: bool,
    pub(super) missing: u32,
    pub(super) words: Vec<u64>,
}

pub(super) fn encode(channels: &[Channel], out: &mut Vec<u8>) -> Result<(usize, u64, usize)> {
    ensure!(channels.len() <= 16, "too many startup channels");
    let mut count = 0;
    let mut missing = 0;
    let mut unavailable = 0;
    for (i, channel) in channels.iter().enumerate() {
        ensure!(channel.words.len() <= CAPACITY, "too many startup records");
        let helper = i + 1;
        missing += u64::from(channel.missing);
        let mut started = false;
        serde_json::to_writer(
            &mut *out,
            &serde_json::json!({
                "helper": helper, "event": if channel.acquired {"leaseAcquired"} else {"leaseFailed"},
                "channelAvailable": channel.available, "missing": channel.missing
            }),
        )?;
        out.push(b'\n');
        count += 1;
        for &word in &channel.words {
            let tag = (word & 255) as u32;
            ensure!(tag > 0, "invalid startup tag");
            let stage = Stage::deserialize(serde::de::value::U32Deserializer::<
                serde::de::value::Error,
            >::new(tag - 1))?;
            let operation = (word >> 16) as u16;
            let attempt = (word >> 8) as u8;
            if (Stage::FixMissingOwner as u32..=Stage::InteractionCleared as u32)
                .contains(&(tag - 1))
                || (Stage::WslCwdNormalized as u32..=Stage::ContextDisconnected as u32)
                    .contains(&(tag - 1))
                || (Stage::ShiftLineInserted as u32..=Stage::ControlJIgnored as u32)
                    .contains(&(tag - 1))
            {
                ensure!(
                    operation == 0 && attempt == 0,
                    "invalid interaction metadata"
                );
            }
            if matches!(stage, Stage::HookCheck | Stage::PlannerContext) {
                ensure!(attempt == 0, "unexpected observation attempt");
                let row = if stage == Stage::HookCheck {
                    super::hooks::decode(operation, helper, word >> 32)?
                } else {
                    super::context::decode(operation, helper, word >> 32)?
                };
                serde_json::to_writer(&mut *out, &row)?;
                out.push(b'\n');
                count += 1;
                continue;
            }
            match stage {
                Stage::AgentHost | Stage::AgentWsl | Stage::AgentSelectionFailed => {
                    ensure!(operation != 0, "missing agent connection");
                }
                Stage::MasterPromptReceived
                | Stage::MasterPromptQueued
                | Stage::MasterPromptQueueFailed
                | Stage::MasterPromptEnded
                | Stage::MasterPromptCancelled
                | Stage::MasterPromptStopped
                | Stage::MasterPromptFailed
                | Stage::MasterPromptResponded
                | Stage::MasterPromptOrphaned => ensure!(
                    (1..=CAPACITY as u16).contains(&operation),
                    "invalid prompt operation"
                ),
                Stage::HelperPromptSending
                | Stage::HelperPromptFirstUpdate
                | Stage::HelperPromptEnded
                | Stage::HelperPromptCancelled
                | Stage::HelperPromptStopped
                | Stage::HelperPromptFailed
                | Stage::HelperPromptCancelRequested => {
                    ensure!(operation == 0, "unexpected helper prompt operation")
                }
                _ => {}
            }
            match stage {
                Stage::PipeConnected | Stage::PipeFailed => {
                    ensure!(attempt > 0, "missing pipe attempt")
                }
                Stage::StartupFailed
                | Stage::StartupTimedOut
                | Stage::StartupAuthenticationRequired
                | Stage::RetryLimitReached => {
                    ensure!(
                        usize::from(attempt) <= crate::agent_lifecycle::MAX_STARTUP_ATTEMPTS,
                        "invalid startup attempt"
                    );
                }
                _ => ensure!(attempt == 0, "unexpected attempt count"),
            }
            started |= stage == Stage::HelperStarted;
            serde_json::to_writer(
                &mut *out,
                &serde_json::json!({
                    "helper": helper, "operation": operation, "event": stage, "elapsedMs": word >> 32, "attempts": attempt
                }),
            )?;
            out.push(b'\n');
            count += 1;
        }
        unavailable += usize::from(!started);
    }
    Ok((count, missing, unavailable))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_channel_bounds_and_tag_validation() {
        let words = [const { AtomicU64::new(0) }; WORDS];
        publish(&words, Stage::HelperStarted, 0, 0, 1);
        publish(&words, Stage::PipeConnected, 3, 2, 44);
        for _ in 2..=CAPACITY {
            publish(&words, Stage::InitializeTimedOut, 3, 0, 60044);
        }
        let mut channel = Channel {
            acquired: true,
            available: true,
            missing: words[1].load(Ordering::Acquire) as u32 - CAPACITY as u32,
            words: words[2..]
                .iter()
                .map(|w| w.load(Ordering::Acquire))
                .collect(),
        };
        let mut out = Vec::new();
        assert_eq!(
            encode(std::slice::from_ref(&channel), &mut out).unwrap(),
            (65, 1, 0)
        );
        let rows: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(&out)
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rows[2]["attempts"], 2);
        assert_eq!(rows[2]["operation"], rows[3]["operation"]);
        assert_eq!(rows[3]["event"], "initializeTimedOut");
        channel.words[0] = 255;
        assert!(encode(std::slice::from_ref(&channel), &mut out).is_err());
        channel.words[0] = Stage::MasterPromptReceived as u64 + 1;
        assert!(encode(std::slice::from_ref(&channel), &mut out).is_err());
        channel.words[0] |= 1 << 16;
        assert!(encode(std::slice::from_ref(&channel), &mut out).is_ok());
        for bits in [1 << 16, 1 << 8] {
            channel.words[0] = bits | (Stage::EscapeTurn as u64 + 1);
            assert!(encode(std::slice::from_ref(&channel), &mut out).is_err());
            channel.words[0] = bits | (Stage::ControlJIgnored as u64 + 1);
            assert!(encode(std::slice::from_ref(&channel), &mut out).is_err());
        }
        channel.words[0] = (1 << 16) | (Stage::HelperPromptSending as u64 + 1);
        assert!(encode(&[channel], &mut out).is_err());
    }
}
