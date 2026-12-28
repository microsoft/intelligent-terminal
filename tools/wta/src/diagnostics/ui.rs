use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Snapshot {
    prior: u8,
    recording: bool,
    pub current: Vec<u8>,
    pub previous: Vec<u8>,
    pub dropped: u32,
    pub previous_dropped: u32,
}

// Private wire ordinals mirror UiDiagnostics.h. No arbitrary strings or IDs.
fn project(events: &[u8], dropped: u32) -> Result<Vec<&'static str>> {
    ensure!(
        events.len() <= 16 && (dropped == 0 || events.len() == 16),
        "invalid UI trail length"
    );
    events
        .iter()
        .map(|event| {
            Ok(match event {
                1 => "moveBackward",
                2 => "moveForward",
                3 => "selectionCleared",
                4 => "reorderSynced",
                5 => "selectionStarted",
                6 => "selectionApplied",
                7 => "selectionMenuRequested",
                8 => "plainMenuRequested",
                9 => "menuRejected",
                10 => "menuAccepted",
                11 => "plainFlyoutOpened",
                12 => "plainFlyoutClosed",
                13 => "selectionFlyoutOpened",
                14 => "selectionFlyoutClosed",
                _ => anyhow::bail!("invalid UI milestone"),
            })
        })
        .collect()
}

impl Snapshot {
    pub fn encode(&self) -> Result<Value> {
        let prior = [
            "unavailable",
            "missing",
            "invalid",
            "shutdownObserved",
            "shutdownNotObserved",
        ]
        .get(self.prior as usize)
        .context("invalid prior state")?;
        ensure!(
            (self.prior >= 3 || self.previous.is_empty()) && (!self.recording || self.prior != 0),
            "inconsistent UI trail"
        );
        Ok(json!({
            "prior": prior,
            "recording": self.recording,
            "current": project(&self.current, self.dropped)?,
            "previous": project(&self.previous, self.previous_dropped)?,
            "dropped": self.dropped,
            "previousDropped": self.previous_dropped
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_or_unattributed_prior_evidence() {
        let mut s: Snapshot = serde_json::from_value(json!({
            "recording": true, "prior": 4, "current": [], "previous": [1,3,4],
            "dropped": 0, "previousDropped": 0
        }))
        .unwrap();
        let output = s.encode().unwrap();
        assert_eq!(output["prior"], "shutdownNotObserved");
        assert_eq!(output["previous"][2], "reorderSynced");
        s.prior = 2;
        assert!(s.encode().is_err());
        s.prior = 3;
        s.previous = vec![255];
        assert!(s.encode().is_err());
        s.previous = vec![1; 17];
        assert!(s.encode().is_err());
        s.previous.clear();
        s.previous_dropped = 1;
        assert!(s.encode().is_err());
    }
}
