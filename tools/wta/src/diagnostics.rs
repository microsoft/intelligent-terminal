use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

// Only the owning helper may reply. The random, single-completion
// event names never enter the bundle. No extra wtcli process per command.
pub(crate) fn acknowledge(
    params: &serde_json::Value,
    owner: Option<&str>,
    trigger: bool,
) -> Option<uuid::Uuid> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};

    let id = params.get("diagnosticId")?.as_str()?;
    if owner.is_none_or(str::is_empty) || params.get("tab_id").and_then(|v| v.as_str()) != owner {
        return None;
    }
    let id = uuid::Uuid::parse_str(id).ok()?;
    let suffix = if trigger { "trigger" } else { "informational" };
    let name: Vec<u16> = format!(
        "Local\\IT.Shell.{}.{suffix}\0",
        id.to_string().to_ascii_uppercase()
    )
    .encode_utf16()
    .collect();
    // SAFETY: the string is NUL terminated and lives through OpenEventW.
    // The handle is private to this call. A closed/evicted record stays unknown.
    unsafe {
        let handle = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if handle.is_null() {
            return None;
        }
        let signaled = SetEvent(handle);
        CloseHandle(handle);
        (signaled != 0).then_some(id)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Status {
    Zero,
    Nonzero,
    Unknown,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Helper {
    Informational,
    Trigger,
    Unknown,
    Conflict,
}

#[derive(Deserialize, Serialize)]
#[serde(
    tag = "event",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Record {
    ShellCompletion {
        sequence: u64,
        elapsed_ms: u64,
        pane: u32,
        reported_status: Status,
        published: bool,
        helper: Helper,
    },
    DetectedGroup {
        sequence: u64,
        elapsed_ms: u64,
        pane: u32,
        completion: Option<u64>,
        visible: bool,
    },
}

impl Record {
    fn sequence(&self) -> u64 {
        match self {
            Self::ShellCompletion { sequence, .. } | Self::DetectedGroup { sequence, .. } => {
                *sequence
            }
        }
    }
}

fn encode(input: &[u8]) -> Result<[(&'static str, Vec<u8>); 2]> {
    let records: Vec<Record> = serde_json::from_slice(input)?;
    ensure!(records.len() <= 128, "too many shell records");
    let mut events = Vec::new();
    let dropped = records
        .first()
        .map_or(0, |r| r.sequence().saturating_sub(1));
    for (index, record) in records.iter().enumerate() {
        ensure!(
            dropped.checked_add(index as u64 + 1) == Some(record.sequence()),
            "invalid sequence"
        );
        serde_json::to_writer(&mut events, record)?;
        events.push(b'\n');
    }
    let manifest = serde_json::json!({
        "schemaVersion": 1,
        "scope": "currentWindowInMemory",
        "status": if records.is_empty() { "empty" } else { "partial" },
        "recordCount": records.len(),
        "droppedRecords": dropped,
        "covered": ["shellCompletion", "helperDispatch", "detectedGroupVisibility"],
        "notCovered": ["auth", "fre", "agentLifecycle", "agentInput", "sessions", "notifications",
                       "hooks", "wsl", "crashes", "previousRuns", "otherWindows", "analysisResults"],
        "interpretation": {
            "reportedStatus": "Shell report only, not actual command success.",
            "helper": "Branch observed by snapshot; trigger does not confirm analysis or UI.",
            "detectedGroup": "XAML visibility for the linked completion sequence, not proof of user perception. Null means unlinked.",
            "missing": "No event does not establish inactivity or absence of errors."
        }
    });
    Ok([
        ("collection-manifest.json", serde_json::to_vec(&manifest)?),
        ("events/shell.jsonl", events),
    ])
}

pub(crate) fn pack() -> Result<()> {
    let mut input = Vec::new();
    File::open("snapshot.json")?
        .take(65537)
        .read_to_end(&mut input)?;
    ensure!(input.len() <= 65536, "oversized diagnostic snapshot");
    let entries = encode(&input)?;
    let file = File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open("bundle.tmp")?;
    let mut writer = ZipWriter::new(file);
    for (name, bytes) in &entries {
        writer.start_file(*name, SimpleFileOptions::default())?;
        writer.write_all(bytes)?;
    }
    let file = writer.finish()?;
    file.sync_all()?;
    let mut archive = ZipArchive::new(file)?;
    ensure!(archive.len() == entries.len(), "wrong entry count");
    for (name, expected) in entries {
        let mut data = Vec::new();
        archive
            .by_name(name)?
            .take(expected.len() as u64 + 1)
            .read_to_end(&mut data)?;
        ensure!(data == expected, "archive verification failed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_untyped_or_discontinuous_evidence() {
        let mut event = serde_json::json!({"event":"shellCompletion", "pane":1, "sequence":5,
            "elapsedMs":10, "reportedStatus":"zero", "helper":"informational", "published":true});
        let encode_one =
            |e: &serde_json::Value| encode(serde_json::json!([e]).to_string().as_bytes());
        let entries = encode_one(&event).unwrap();
        let manifest: serde_json::Value = serde_json::from_slice(&entries[0].1).unwrap();
        assert_eq!(manifest["droppedRecords"], 4);
        assert!(encode(serde_json::json!([event, event]).to_string().as_bytes()).is_err());
        event["command"] = "private".into();
        assert!(encode_one(&event).is_err());
        event.as_object_mut().unwrap().remove("command");
        event["helper"] = "private".into();
        assert!(encode_one(&event).is_err());
    }
}
