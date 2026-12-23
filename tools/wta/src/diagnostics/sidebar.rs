use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

#[cfg_attr(test, derive(Default))]
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Snapshot {
    pub tabs: u32,
    strip_tabs: u32,
    list_tabs: u32,
    visible_containers: u32,
    collapsed_containers: u32,
    history_rows: u32,
    projected_rows: u32,
    idle: u32,
    working: u32,
    attention: u32,
    ended: u32,
    historical: u32,
    vertical: bool,
    switching: bool,
    search: bool,
    agents_only: bool,
    history_enabled: bool,
    expanded: bool,
    ready: bool,
    refreshing: bool,
    pub dropped: u64,
    pub events: Vec<Record>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Record {
    #[serde(deserialize_with = "read_event")]
    event: Event,
    operation: u64,
    elapsed_ms: u64,
}

// Private wire ordinals mirror SidebarDiagnostics.h, not provider-supplied strings.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Event {
    TabAdded,
    TabRemoved,
    PaneClosed,
    PaneFailed,
    DuplicateEnd,
    ActivationRequested,
    ReceiptQuery,
    CliLaunched,
    AgentAccepted,
    FocusAccepted,
    OtherAccepted,
    Rejected,
    Pending,
    Unknown,
    StaleActivation,
    RefreshDiscarded,
    HistoryLoading,
    HistoryReady,
    HistoryError,
    HistoryTimeout,
    InvalidResponse,
    RefreshCancelled,
    MasterUnavailable,
    Idle,
    Working,
    Attention,
    Ended,
    Historical,
    OtherStatus,
    ResumeAlreadyInProgress,
    LaunchedButNotAccepted,
}

fn read_event<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Event, D::Error> {
    Event::deserialize(serde::de::value::U32Deserializer::new(u32::deserialize(
        input,
    )?))
}

impl Snapshot {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.events.len() <= 64 && (self.dropped == 0 || self.events.len() == 64),
            "invalid sidebar retention"
        );
        ensure!(
            u64::from(self.visible_containers) + u64::from(self.collapsed_containers)
                <= u64::from(self.list_tabs),
            "invalid container count"
        );
        let statuses = [
            self.idle,
            self.working,
            self.attention,
            self.ended,
            self.historical,
        ];
        ensure!(
            statuses.into_iter().map(u64::from).sum::<u64>() <= u64::from(self.history_rows),
            "invalid history counts"
        );
        let mut previous = 0;
        for record in &self.events {
            use Event::*;
            let activation = matches!(
                record.event,
                ActivationRequested
                    | ReceiptQuery
                    | CliLaunched
                    | AgentAccepted
                    | FocusAccepted
                    | OtherAccepted
                    | Rejected
                    | Pending
                    | Unknown
                    | StaleActivation
                    | ResumeAlreadyInProgress
                    | LaunchedButNotAccepted
            );
            ensure!(
                activation == (record.operation != 0) && record.elapsed_ms >= previous,
                "invalid sidebar event"
            );
            previous = record.elapsed_ms;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_projection_mismatch_but_rejects_private_or_invalid_events() {
        let mut data = serde_json::to_value(Snapshot {
            tabs: 3,
            strip_tabs: 2,
            list_tabs: 1,
            ..Default::default()
        })
        .unwrap();
        data["events"] = serde_json::json!([{"event":5,"operation":7,"elapsedMs":100},{"event":7,"operation":7,"elapsedMs":101}]);
        let parse = |value: &serde_json::Value| -> Result<Snapshot> {
            let snapshot: Snapshot = serde_json::from_value(value.clone())?;
            snapshot.validate()?;
            Ok(snapshot)
        };
        let output = serde_json::to_value(parse(&data).unwrap()).unwrap();
        assert_eq!(output["events"][1]["event"], "cliLaunched");
        assert_ne!(output["tabs"], output["listTabs"]);
        for (key, value) in [
            ("sessionId", "private".into()),
            ("event", 999.into()),
            ("operation", 0.into()),
            ("elapsedMs", 99.into()),
        ] {
            let mut invalid = data.clone();
            invalid["events"][1][key] = value;
            assert!(parse(&invalid).is_err());
        }
    }
}
