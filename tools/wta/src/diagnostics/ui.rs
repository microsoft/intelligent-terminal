use super::{startup, FirstRun, Record};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Snapshot {
    source: u8,
    version: [u16; 4],
    invalid_slots: u8,
    omitted: u8,
    recording: bool,
    current: Vec<u8>,
    dropped: u32,
    history: Vec<Run>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Run {
    version: [u16; 4],
    shutdown: bool,
    degraded: bool,
    dropped: u32,
    events: Vec<u8>,
    omitted_windows: u32,
    windows: Vec<Window>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Window {
    closing: bool,
    first_run: FirstRun,
    evicted: u32,
    dropped: u32,
    startup: Vec<startup::Channel>,
    shell: Vec<Record>,
}

impl Window {
    fn encode(&self) -> Result<(Value, usize, u64)> {
        ensure!(
            self.shell.len() <= 16 && self.startup.len() <= 2,
            "oversized window history"
        );
        for (index, record) in self.shell.iter().enumerate() {
            ensure!(
                record.sequence() == index as u64 + 1,
                "invalid historical sequence"
            );
            if let Record::DetectedGroup {
                pane,
                completion: Some(seq),
                ..
            } = record
            {
                ensure!(
                    *seq > 0
                        && *seq <= index as u64
                        && matches!(&self.shell[*seq as usize - 1], Record::ShellCompletion { pane: owner, .. } if pane == owner),
                    "invalid historical completion"
                );
            }
        }
        for channel in &self.startup {
            ensure!(
                channel
                    .words
                    .iter()
                    .all(
                        |word| (1..=startup::Stage::HelperClosedUnboundPane as u8 + 1)
                            .contains(&(*word as u8))
                    ),
                "unexpected historical stage"
            );
        }
        let mut rows = Vec::new();
        let (count, missing, unavailable) = startup::project(&self.startup, |row| {
            rows.push(row);
            Ok(())
        })?;
        Ok((
            json!({
                "checkpoint": if self.closing { "windowClosing" } else { "sample" },
                "firstRun": self.first_run.encode()?, "evictedHelpers": self.evicted,
                "helpersWithoutStart": unavailable, "shellDropped": self.dropped,
                "startup": rows, "shell": self.shell
            }),
            count + self.shell.len(),
            missing + u64::from(self.dropped),
        ))
    }
}

fn version([major, minor, build, revision]: [u16; 4]) -> String {
    format!("{major}.{minor}.{build}.{revision}")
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
    pub fn encode(&self) -> Result<(Value, usize, u64)> {
        let source = ["unavailable", "missing", "read", "busy", "unsupported"]
            .get(self.source as usize)
            .context("invalid history source")?;
        ensure!(
            self.history.len() <= 20
                && self.history.len() + usize::from(self.omitted) <= 21
                && self.invalid_slots <= 21
                && (self.source == 2 || (self.history.is_empty() && self.omitted == 0))
                && (!self.recording || matches!(self.source, 1 | 2))
                && self.history.iter().filter(|run| run.degraded).count()
                    <= usize::from(self.invalid_slots),
            "inconsistent UI history"
        );
        let mut versions = vec![self.version];
        let mut history = Vec::with_capacity(self.history.len());
        let mut count = self.current.len();
        let mut lost = u64::from(self.dropped);
        for run in &self.history {
            if !versions.contains(&run.version) {
                ensure!(versions.len() < 3, "too many retained UI versions");
                versions.push(run.version);
            }
            let exit = match (run.degraded, run.shutdown) {
                (true, _) => "unknown",
                (false, true) => "shutdownObserved",
                (false, false) => "shutdownNotObserved",
            };
            ensure!(run.windows.len() <= 2, "too many historical windows");
            let mut windows = Vec::new();
            for window in &run.windows {
                let (value, records, losses) = window.encode()?;
                windows.push(value);
                count += records;
                lost += losses;
            }
            history.push(json!({
                "version": version(run.version), "exit": exit, "degraded": run.degraded,
                "omittedWindows": run.omitted_windows, "windows": windows,
                "events": project(&run.events, run.dropped)?, "dropped": run.dropped
            }));
            count += run.events.len();
            lost += u64::from(run.dropped);
        }
        Ok((
            json!({
                "source": source, "recording": self.recording, "version": version(self.version),
                "invalidSlots": self.invalid_slots, "omitted": self.omitted,
                "current": project(&self.current, self.dropped)?, "dropped": self.dropped,
                "history": history
            }),
            count,
            lost,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_or_unattributed_prior_evidence() {
        let mut s: Snapshot = serde_json::from_value(json!({
            "source": 2, "version": [1,0,2,0], "recording":true, "current":[], "dropped":0,
            "invalidSlots":1, "omitted":0, "history":[{"version":[1,0,3,0],"shutdown":false,
            "degraded":true,"events":[1,3,4],"dropped":0,"omittedWindows":0,"windows":[]}]
        }))
        .unwrap();
        let (output, count, lost) = s.encode().unwrap();
        assert_eq!((count, lost), (3, 0));
        assert_eq!(output["history"][0]["exit"], "unknown");
        assert_eq!(output["history"][0]["version"], "1.0.3.0");
        assert_eq!(output["history"][0]["events"][2], "reorderSynced");
        let window = json!({"closing":false,"evicted":1,"dropped":4,
            "firstRun":{"phase":4,"lastProblem":0,"lastPolicy":0,"saves":0,"completionHandled":false,"settingsWriteFailed":false},
            "startup":[{"acquired":true,"available":true,"missing":2,"words":[1,45]}],"shell":[]});
        s.history[0]
            .windows
            .push(serde_json::from_value(window).unwrap());
        let (output, count, lost) = s.encode().unwrap();
        assert_eq!((count, lost), (6, 6));
        assert_eq!(
            output["history"][0]["windows"][0]["startup"][2]["event"],
            "providerAuthFailed"
        );
        s.history[0].windows[0].startup[0].words.push(74);
        assert!(s.encode().is_err());
        s.history[0].windows.clear();
        s.source = 3;
        assert!(s.encode().is_err());
        s.source = 2;
        s.history[0].events = vec![255];
        assert!(s.encode().is_err());
        s.history[0].events = vec![1; 17];
        assert!(s.encode().is_err());
        s.history[0].events.clear();
        s.history[0].dropped = 1;
        assert!(s.encode().is_err());
    }
}
