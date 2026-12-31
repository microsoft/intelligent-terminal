// tools/wta/src/agent_pane_origin.rs
//
// On-disk index of ACP sessions that WTA created on behalf of an
// Intelligent Terminal agent pane.
//
// Why a sidecar file (instead of ACP `_meta` or CLI-specific rename):
//   * ACP `_meta` reaches the agent but agent CLIs (Copilot/Claude/Gemini)
//     are observed not to persist it. So `_meta` cannot survive a restart.
//   * Agent CLIs each generate their own on-disk titles from conversation
//     content; we don't want to interfere with that.
//   * WTA itself owns the moment when a session is created from an agent
//     pane (it's the side that calls ACP `session/new` with `owner_tab_id`
//     in scope), so recording the fact locally is authoritative.
//
// Format
// ------
// JSONL, one record per ACP `session/new` success. Each record and newline
// are buffered before writing under an exclusive file lock, preventing
// concurrent helpers from interleaving even if a write is partial.
// Records are intentionally small so the file stays compact under heavy use:
//
//   v1 (legacy, still readable):
//     {"v":1,"session_id":"<uuid>","origin":"agent_pane","started_at":"<RFC3339-ish>"}
//
//   v2 (legacy, adds `pane_session_id`):
//     {"v":2,"session_id":"<uuid>","origin":"agent_pane","pane_session_id":"<WT pane GUID>","started_at":"<RFC3339-ish>"}
//
//   v3 (current, qualifies the raw ACP id by provider and location):
//     {"v":3,"provider_id":"copilot","location":"Host","session_id":"<uuid>",
//      "origin":"agent_pane","pane_session_id":"<WT pane GUID>","started_at":"<RFC3339-ish>"}
//
// The provider/location pair is master-resolved provenance, not inferred from
// the ACP session id. It prevents equal raw ids reported by different agents
// or WSL distributions from hiding each other in history. Legacy v1/v2 rows
// remain readable through a raw-id compatibility bucket. Duplicates are
// tolerated and last-write wins within the same qualified or legacy key.
// Corrupt lines are skipped without invalidating the rest of the file.
//
// Lifetime
// --------
// The file is append-only; it is never read-then-written from this module.
// Old entries become orphans naturally when the corresponding CLI session
// directory is deleted by the user or the agent CLI itself — orphan entries
// in the index are harmless because the index is only ever consulted as a
// filter against session ids the agent itself still reports.

use std::collections::HashMap;
#[cfg(test)]
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::SystemTime;

const INDEX_FILENAME: &str = "agent-pane-sessions.jsonl";
const SCHEMA_VERSION: u32 = 3;

/// Per-session metadata stored in the index. Identity lives in either the
/// qualified [`crate::session_registry::HistoryRowKey`] map or the legacy
/// raw-id compatibility map. `pane_session_id` is the WT pane GUID that
/// hosted this session; `None` for records written before that field existed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginRecord {
    pub pane_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginScope {
    pub provider_id: String,
    pub location: crate::agent_sessions::SessionLocation,
    pub session_universe: Option<String>,
}

impl OriginScope {
    pub fn new(
        provider_id: impl AsRef<str>,
        location: crate::agent_sessions::SessionLocation,
        session_universe: Option<String>,
    ) -> Option<Self> {
        let provider_id = provider_id.as_ref().trim().to_ascii_lowercase();
        if provider_id.is_empty() || !location.is_actionable() {
            return None;
        }
        Some(Self {
            provider_id,
            location,
            session_universe: session_universe
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
        })
    }

    pub fn row_key(&self, session_id: &str) -> Option<crate::session_registry::HistoryRowKey> {
        crate::session_registry::HistoryRowKey::new(
            &self.provider_id,
            self.location.clone(),
            session_id,
            self.session_universe.clone(),
        )
    }
}

#[derive(Debug, Clone, Default)]
pub struct OriginIndex {
    qualified: HashMap<crate::session_registry::HistoryRowKey, OriginRecord>,
    legacy: HashMap<String, OriginRecord>,
}

impl OriginIndex {
    pub fn contains_key(&self, key: &crate::session_registry::HistoryRowKey) -> bool {
        self.qualified.contains_key(key) || self.legacy.contains_key(&key.session_id)
    }

    #[cfg(test)]
    pub fn contains(
        &self,
        provider_id: &str,
        location: &crate::agent_sessions::SessionLocation,
        session_id: &str,
    ) -> bool {
        crate::session_registry::HistoryRowKey::new(provider_id, location.clone(), session_id, None)
            .is_some_and(|key| self.contains_key(&key))
    }

    pub fn insert_qualified(
        &mut self,
        key: crate::session_registry::HistoryRowKey,
        record: OriginRecord,
    ) {
        self.qualified.insert(key, record);
    }

    #[cfg(test)]
    fn qualified_len(&self) -> usize {
        self.qualified.len()
    }
}

/// Resolve the canonical on-disk location for the index. Returns `None`
/// only if neither `%LOCALAPPDATA%` nor `%APPDATA%` is set, which is
/// extremely unusual on Windows but matches the rest of `runtime_paths`.
pub fn default_index_path() -> Option<PathBuf> {
    crate::runtime_paths::intelligent_terminal_root().map(|root| root.join(INDEX_FILENAME))
}

// One FIFO across reconnects. A dedicated thread, unlike a spawn_blocking
// task, cannot hold Tokio runtime shutdown hostage to a stuck file lock.
type OriginAppend = Box<dyn FnOnce() + Send>;
static ORIGIN_WRITER: std::sync::OnceLock<std::io::Result<std::sync::mpsc::Sender<OriginAppend>>> =
    std::sync::OnceLock::new();
const ORIGIN_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

fn start_origin_writer() -> std::io::Result<std::sync::mpsc::Sender<OriginAppend>> {
    let (tx, rx) = std::sync::mpsc::channel::<OriginAppend>();
    std::thread::Builder::new()
        .name("origin-writer".into())
        .spawn(move || {
            for append in rx {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(append)).is_err() {
                    tracing::warn!(target: "agent_pane_origin", "origin append worker panicked");
                }
            }
        })?;
    Ok(tx)
}

pub(crate) async fn flush_agent_pane_origins() {
    let Some(Ok(writer)) = ORIGIN_WRITER.get() else {
        return;
    };
    // A marker after the last accepted append covers both queued and active writes.
    let (done, rx) = tokio::sync::oneshot::channel();
    if writer
        .send(Box::new(move || {
            let _ = done.send(());
        }))
        .is_err()
        || !matches!(tokio::time::timeout(ORIGIN_WAIT, rx).await, Ok(Ok(())))
    {
        tracing::warn!(target: "agent_pane_origin", "origin appends did not drain before helper exit");
    }
}

#[derive(Clone, Default)]
pub(crate) struct OriginStore {
    #[cfg(test)]
    test_path: std::sync::OnceLock<(PathBuf, std::sync::Arc<tokio::sync::Notify>)>,
}

impl OriginStore {
    #[cfg(test)]
    pub(crate) fn set_test_path(&self, path: PathBuf) -> std::sync::Arc<tokio::sync::Notify> {
        let started = std::sync::Arc::new(tokio::sync::Notify::new());
        self.test_path.set((path, started.clone())).unwrap();
        started
    }

    pub(crate) fn load_until(&self, cancelled: &dyn Fn() -> bool) -> OriginIndex {
        #[cfg(test)]
        if let Some((path, _)) = self.test_path.get() {
            return load_index_from_until(path, Some(cancelled));
        }
        load_default_index_until(Some(cancelled))
    }

    fn append_path(&self) -> Option<PathBuf> {
        #[cfg(test)]
        if let Some((path, started)) = self.test_path.get() {
            started.notify_one();
            return Some(path.clone());
        }
        default_index_path()
    }

    pub(crate) async fn record(
        &self,
        scope: Option<&OriginScope>,
        session_id: &str,
        pane_session_id: Option<&str>,
        on_recorded: impl FnOnce(String, crate::session_registry::HistoryRowKey) + Send + 'static,
    ) {
        let deadline = tokio::time::Instant::now() + ORIGIN_WAIT;
        let writer = match ORIGIN_WRITER.get_or_init(start_origin_writer) {
            Ok(writer) => writer,
            Err(error) => {
                tracing::warn!(target: "agent_pane_origin", %session_id, %error, "cannot start origin writer");
                return;
            }
        };
        let store = self.clone();
        let scope = scope.cloned();
        let sid = session_id.to_owned();
        let pane_id = pane_session_id.map(str::to_owned);
        let (done, rx) = tokio::sync::oneshot::channel();
        let append = Box::new(move || {
            if let Some(path) = store.append_path() {
                let result = match &scope {
                    Some(scope) => append_qualified_to(&path, scope, &sid, pane_id.as_deref()),
                    None => append_to(&path, &sid, pane_id.as_deref()),
                };
                if let Err(error) = result {
                    tracing::warn!(target: "agent_pane_origin", session_id = %sid, %error, "failed to append origin record");
                } else if let (Some(pane_id), Some(scope)) = (pane_id, scope) {
                    // Raw legacy IDs cannot identify a unique row for a late correction.
                    if let Some(key) = scope.row_key(&sid) {
                        on_recorded(pane_id, key);
                    }
                }
            } else {
                tracing::warn!(target: "agent_pane_origin", session_id = %sid, "skipping append: no runtime root available");
            }
            let _ = done.send(());
        });
        if writer.send(append).is_err() {
            tracing::warn!(target: "agent_pane_origin", %session_id, "origin writer stopped");
            return;
        }
        // Only the binding wait expires. Never cancel or resubmit the append.
        match tokio::time::timeout_at(deadline, rx).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(target: "agent_pane_origin", %session_id, %error, "origin append worker failed")
            }
            Err(_) => {
                tracing::warn!(target: "agent_pane_origin", %session_id, "binding while origin append remains pending")
            }
        }
    }
}

/// Append an `agent_pane` record to a caller-supplied path. Public to
/// support unit tests that exercise round-tripping against a tempdir.
pub fn append_to(
    path: &std::path::Path,
    session_id: &str,
    pane_session_id: Option<&str>,
) -> std::io::Result<()> {
    let record = match pane_session_id {
        Some(pane) if !pane.is_empty() => serde_json::json!({
            "v": 2,
            "session_id": session_id,
            "origin": "agent_pane",
            "pane_session_id": pane,
            "started_at": rfc3339_now(),
        }),
        _ => serde_json::json!({
            "v": 2,
            "session_id": session_id,
            "origin": "agent_pane",
            "started_at": rfc3339_now(),
        }),
    };
    append_record(path, &record)
}

pub fn append_qualified_to(
    path: &std::path::Path,
    scope: &OriginScope,
    session_id: &str,
    pane_session_id: Option<&str>,
) -> std::io::Result<()> {
    let Some(key) = scope.row_key(session_id) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "origin record requires provider, location, and session id",
        ));
    };
    let mut record = serde_json::json!({
        "v": SCHEMA_VERSION,
        "session_id": key.session_id,
        "provider_id": key.provider_id,
        "location": key.location,
        "origin": "agent_pane",
        "started_at": rfc3339_now(),
    });
    if let Some(universe) = key.session_universe {
        record["session_universe"] = serde_json::Value::String(universe);
    }
    if let Some(pane) = pane_session_id.filter(|pane| !pane.is_empty()) {
        record["pane_session_id"] = serde_json::Value::String(pane.to_string());
    }
    append_record(path, &record)
}

fn append_record(path: &std::path::Path, record: &serde_json::Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Windows file locking requires read or write access, not append alone.
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    // Keep the lock across every write_all retry; closing the file releases it
    // on both success and error, including when another helper is waiting.
    file.lock()?;
    // A failed append may leave an unterminated tail. Don't let that fragment
    // swallow the next record, and never rewrite historical bytes.
    if file.metadata()?.len() != 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last != [b'\n'] {
            file.write_all(b"\n")?;
        }
    }
    write_record(&mut file, record)
}

fn write_record(writer: &mut impl Write, record: &serde_json::Value) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(record)?;
    bytes.push(b'\n');
    writer.write_all(&bytes)
}

/// Read a consistent view of each index file. UI callers must do this off
/// the event loop: a concurrent append can hold a file's exclusive lock.
pub fn load_default_index() -> OriginIndex {
    load_default_index_until(None)
}

pub fn load_default_index_until(cancelled: Option<&dyn Fn() -> bool>) -> OriginIndex {
    let mut out = OriginIndex::default();
    for path in default_index_paths() {
        if cancelled.is_some_and(|stop| stop()) {
            break;
        }
        let next = load_index_from_until(&path, cancelled);
        out.qualified.extend(next.qualified);
        out.legacy.extend(next.legacy);
    }
    out
}

/// Load legacy v1/v2 records from `path` into a HashSet. Public for unit tests.
#[cfg(test)]
pub fn load_set_from(path: &std::path::Path) -> HashSet<String> {
    load_records_from(path).into_keys().collect()
}

fn default_index_paths() -> Vec<PathBuf> {
    // Load installed-package indices first (dev/unpackaged only) and the
    // current runtime's index last so current qualified/legacy records win
    // within their own identity bucket.
    let mut paths = Vec::new();
    if crate::runtime_paths::current_package_family_name().is_none() {
        paths.extend(installed_package_index_paths());
    }
    if let Some(path) = default_index_path() {
        paths.push(path);
    }
    paths
}

fn installed_package_index_paths() -> Vec<PathBuf> {
    // Memoize the `%LOCALAPPDATA%\Packages` walk for the process lifetime:
    // `load_default_index` can be called repeatedly in unpackaged/dev mode,
    // and the relevant package directories don't change mid-run.
    static CACHE: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(installed_package_index_paths_uncached)
        .clone()
}

fn installed_package_index_paths_uncached() -> Vec<PathBuf> {
    let Some(local) = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("APPDATA"))
        .map(PathBuf::from)
    else {
        return Vec::new();
    };
    let packages = local.join("Packages");
    let Ok(entries) = std::fs::read_dir(packages) else {
        return Vec::new();
    };
    let mut dev = Vec::new();
    let mut store = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = entry
            .path()
            .join("LocalState")
            .join("IntelligentTerminal")
            .join(INDEX_FILENAME);
        if !path.exists() {
            continue;
        }
        if name.starts_with("IntelligentTerminal_") {
            dev.push(path);
        } else if name.starts_with("Microsoft.IntelligentTerminal_") {
            store.push(path);
        }
    }
    dev.extend(store);
    dev
}

/// Load the legacy compatibility bucket from a caller-supplied path.
#[cfg(test)]
pub fn load_records_from(path: &std::path::Path) -> HashMap<String, OriginRecord> {
    load_index_from(path).legacy
}

#[cfg(test)]
pub fn load_index_from(path: &std::path::Path) -> OriginIndex {
    load_index_from_until(path, None)
}

pub fn load_index_from_until(
    path: &std::path::Path,
    cancelled: Option<&dyn Fn() -> bool>,
) -> OriginIndex {
    let mut out = OriginIndex::default();
    let file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return out, // most commonly: file does not exist yet
    };
    // Windows byte-range locks also exclude reads. Wait for the complete
    // append instead of treating a concurrent writer as an unreadable index.
    // Tokio waits for blocking tasks on shutdown. A helper must be able to
    // leave this wait when its event receiver disappears, even if the writer
    // never unlocks. Other readers keep their normal blocking lock.
    let lock = if let Some(cancelled) = cancelled {
        loop {
            if cancelled() {
                return out;
            }
            match file.try_lock_shared() {
                Ok(()) => break Ok(()),
                Err(std::fs::TryLockError::WouldBlock) => {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(std::fs::TryLockError::Error(error)) => break Err(error),
            }
        }
    } else {
        file.lock_shared()
    };
    if let Err(err) = lock {
        tracing::warn!(
            target: "agent_pane_origin",
            error = %err,
            "failed to lock origin index for reading",
        );
        return out;
    }
    // Split before decoding: a partial UTF-8 sequence only spoils its own row.
    for bytes in BufReader::new(file).split(b'\n').map_while(Result::ok) {
        let Ok(line) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Result<serde_json::Value, _> = serde_json::from_str(trimmed);
        let Ok(value) = parsed else { continue }; // skip corrupt line
        let Some(id) = value.get("session_id").and_then(|v| v.as_str()) else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        let pane_session_id = value
            .get("pane_session_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let record = OriginRecord { pane_session_id };
        let version = value.get("v").and_then(|v| v.as_u64()).unwrap_or(1);
        if version < SCHEMA_VERSION as u64 {
            out.legacy.insert(id.to_string(), record);
            continue;
        }
        let qualified = value
            .get("provider_id")
            .and_then(|v| v.as_str())
            .zip(value.get("location"))
            .and_then(|(provider_id, location)| {
                serde_json::from_value::<crate::agent_sessions::SessionLocation>(location.clone())
                    .ok()
                    .and_then(|location| {
                        crate::session_registry::HistoryRowKey::new(
                            provider_id,
                            location,
                            id,
                            value
                                .get("session_universe")
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                        )
                    })
            });
        if let Some(key) = qualified {
            out.qualified.insert(key, record);
        }
    }
    out
}

fn rfc3339_now() -> String {
    // Tiny RFC3339 emitter — we don't pull in chrono just for this. The
    // exact format is unspecified by callers (the index is for our own
    // consumption); a sortable UTC timestamp is enough for `tail -f`
    // debugging.
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // YYYY-MM-DDTHH:MM:SSZ via simple integer math (UTC). Years 1970-2099
    // suffice for our lifetime.
    let (y, mo, d, h, mi, s) = unix_secs_to_ymdhms(secs);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, mo, d, h, mi, s)
}

fn unix_secs_to_ymdhms(secs: u64) -> (u32, u32, u32, u32, u32, u32) {
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let h = (rem / 3600) as u32;
    let mi = ((rem % 3600) / 60) as u32;
    let s = (rem % 60) as u32;

    // Days since 1970-01-01 → calendar date (Gregorian).
    let mut year: u32 = 1970;
    let mut days_left = days as i64;
    loop {
        let dy = if is_leap_year(year) { 366 } else { 365 };
        if days_left < dy {
            break;
        }
        days_left -= dy;
        year += 1;
    }
    let months: [u32; 12] = if is_leap_year(year) {
        [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    } else {
        [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    };
    let mut month: u32 = 1;
    for &dm in &months {
        if days_left < dm as i64 {
            break;
        }
        days_left -= dm as i64;
        month += 1;
    }
    let day = (days_left as u32) + 1;
    (year, month, day, h, mi, s)
}

fn is_leap_year(y: u32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_index_path(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("wta-agent-pane-origin-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{}-{}.jsonl", label, std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn record_is_submitted_as_one_complete_write() {
        struct RecordWriter(Vec<u8>);

        impl Write for RecordWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                // Each append is independently scheduled by the OS. Reject any
                // fragment that another writer could split with its own record.
                assert_eq!(bytes.last(), Some(&b'\n'), "incomplete JSONL append");
                serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
                self.0.extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let record = serde_json::json!({
            "v": SCHEMA_VERSION,
            "session_id": "session-\"quoted\"\n雪",
            "pane_session_id": "pane-\\escaped",
        });
        let mut writer = RecordWriter(Vec::new());
        write_record(&mut writer, &record).unwrap();
        assert_eq!(writer.0.iter().filter(|&&b| b == b'\n').count(), 1);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&writer.0).unwrap(),
            record
        );
    }

    #[test]
    fn record_write_retries_short_writes_and_propagates_errors() {
        struct ShortWriter {
            bytes: Vec<u8>,
            fail_after: Option<usize>,
        }

        impl Write for ShortWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if self.fail_after == Some(self.bytes.len()) {
                    return Err(std::io::ErrorKind::PermissionDenied.into());
                }
                let count = bytes.len().min(1);
                self.bytes.extend_from_slice(&bytes[..count]);
                Ok(count)
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let record = serde_json::json!({"session_id": "short-write"});
        let mut writer = ShortWriter {
            bytes: Vec::new(),
            fail_after: None,
        };
        write_record(&mut writer, &record).unwrap();
        assert_eq!(writer.bytes.last(), Some(&b'\n'));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&writer.bytes).unwrap(),
            record
        );

        writer.bytes.clear();
        writer.fail_after = Some(3);
        assert_eq!(
            write_record(&mut writer, &record).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn partial_tail_does_not_hide_later_records() {
        let path = tmp_index_path("partial-tail");
        let scope = OriginScope::new(
            "copilot",
            crate::agent_sessions::SessionLocation::Host,
            None,
        )
        .unwrap();
        // A failed write can split even a single UTF-8 code point. Preserve
        // the old bytes while ensuring the next append starts a fresh line.
        let prefix = b"{\"session_id\":\"before\"}\n{\"session_id\":\"\xe9";
        std::fs::write(&path, prefix).unwrap();
        append_qualified_to(&path, &scope, "after", None).unwrap();
        append_to(&path, "legacy", None).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(prefix));
        assert_eq!(bytes[prefix.len()], b'\n');
        let index = load_index_from(&path);
        assert!(index.legacy.contains_key("before"));
        assert!(index
            .qualified
            .contains_key(&scope.row_key("after").unwrap()));
        assert!(index.legacy.contains_key("legacy"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn concurrent_appends_preserve_every_record() {
        const WRITERS: usize = 8;
        const RECORDS: usize = 32;
        let path = tmp_index_path("concurrent");
        append_to(&path, "seed", None).unwrap();
        let origin = OriginScope::new(
            "copilot",
            crate::agent_sessions::SessionLocation::Host,
            Some("tenant-a".into()),
        )
        .unwrap();
        let barrier = std::sync::Barrier::new(WRITERS + 1);
        std::thread::scope(|scope| {
            for writer in 0..WRITERS {
                let path = &path;
                let barrier = &barrier;
                let origin = &origin;
                scope.spawn(move || {
                    barrier.wait();
                    for record in 0..RECORDS {
                        let id = format!("session-{writer}-{record}-\"雪\"\nend");
                        let pane = format!("pane-{writer}");
                        if writer % 2 == 0 {
                            append_to(path, &id, Some(&pane)).unwrap();
                        } else {
                            append_qualified_to(path, origin, &id, Some(&pane)).unwrap();
                        }
                    }
                });
            }
            barrier.wait();
            let mut count = 1;
            for _ in 0..RECORDS {
                let snapshot = load_index_from(&path);
                let next = snapshot.qualified.len() + snapshot.legacy.len();
                assert!(next >= count, "reader lost previously appended records");
                count = next;
            }
        });

        let contents = std::fs::read_to_string(&path).unwrap();
        assert!(contents.ends_with('\n'));
        assert_eq!(contents.lines().count(), 1 + WRITERS * RECORDS);
        for line in contents.lines() {
            let record: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(
                record["v"],
                if record.get("provider_id").is_some() {
                    SCHEMA_VERSION
                } else {
                    2
                }
            );
            assert_eq!(record["origin"], "agent_pane");
        }
        let index = load_index_from(&path);
        assert_eq!(index.legacy.len(), 1 + WRITERS * RECORDS / 2);
        assert_eq!(index.qualified.len(), WRITERS * RECORDS / 2);
        for writer in 0..WRITERS {
            for record in 0..RECORDS {
                let id = format!("session-{writer}-{record}-\"雪\"\nend");
                let entry = if writer % 2 == 0 {
                    &index.legacy[&id]
                } else {
                    &index.qualified[&origin.row_key(&id).unwrap()]
                };
                assert_eq!(
                    entry.pane_session_id.as_deref(),
                    Some(format!("pane-{writer}").as_str())
                );
            }
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn append_then_load_roundtrip() {
        let path = tmp_index_path("roundtrip");
        append_to(&path, "abc-123", None).unwrap();
        append_to(&path, "def-456", Some("pane-xyz")).unwrap();
        let set = load_set_from(&path);
        assert!(set.contains("abc-123"));
        assert!(set.contains("def-456"));
        assert_eq!(set.len(), 2);

        let records = load_records_from(&path);
        assert_eq!(
            records
                .get("abc-123")
                .and_then(|r| r.pane_session_id.as_deref()),
            None
        );
        assert_eq!(
            records
                .get("def-456")
                .and_then(|r| r.pane_session_id.as_deref()),
            Some("pane-xyz")
        );
    }

    #[test]
    fn qualified_records_keep_same_raw_id_separate() {
        let path = tmp_index_path("qualified-collision");
        let host = OriginScope::new(
            "copilot",
            crate::agent_sessions::SessionLocation::Host,
            None,
        )
        .unwrap();
        let wsl = OriginScope::new(
            "copilot",
            crate::agent_sessions::SessionLocation::Wsl {
                distro: "Ubuntu".to_string(),
            },
            None,
        )
        .unwrap();
        append_qualified_to(&path, &host, "same-id", Some("pane-host")).unwrap();
        append_qualified_to(&path, &wsl, "same-id", Some("pane-wsl")).unwrap();

        let index = load_index_from(&path);
        assert_eq!(index.qualified_len(), 2);
        assert!(index.contains(
            "copilot",
            &crate::agent_sessions::SessionLocation::Host,
            "same-id"
        ));
        assert!(index.contains(
            "copilot",
            &crate::agent_sessions::SessionLocation::Wsl {
                distro: "Ubuntu".to_string(),
            },
            "same-id"
        ));
        assert!(!index.contains(
            "claude",
            &crate::agent_sessions::SessionLocation::Host,
            "same-id"
        ));
        assert!(
            load_records_from(&path).is_empty(),
            "qualified records must never enter the raw compatibility map"
        );
    }

    #[test]
    fn qualified_record_round_trips_provider_and_location() {
        let path = tmp_index_path("qualified-roundtrip");
        let scope = OriginScope::new(
            "Claude",
            crate::agent_sessions::SessionLocation::Host,
            Some("tenant-a".to_string()),
        )
        .unwrap();
        append_qualified_to(&path, &scope, "session-1", None).unwrap();

        let index = load_index_from(&path);
        let key = crate::session_registry::HistoryRowKey::new(
            "claude",
            crate::agent_sessions::SessionLocation::Host,
            "session-1",
            Some("tenant-a".to_string()),
        )
        .unwrap();
        assert!(index.qualified.contains_key(&key));
        assert!(index.contains_key(&key));
        let other_universe = crate::session_registry::HistoryRowKey::new(
            "claude",
            crate::agent_sessions::SessionLocation::Host,
            "session-1",
            Some("tenant-b".to_string()),
        )
        .unwrap();
        assert!(!index.contains_key(&other_universe));
    }

    #[test]
    fn malformed_v3_record_does_not_fall_back_to_legacy_raw_id() {
        let path = tmp_index_path("malformed-v3");
        std::fs::write(
            &path,
            "{\"v\":3,\"session_id\":\"same-id\",\"provider_id\":\"copilot\",\"origin\":\"agent_pane\"}\n",
        )
        .unwrap();

        let index = load_index_from(&path);
        assert!(!index.contains(
            "copilot",
            &crate::agent_sessions::SessionLocation::Host,
            "same-id"
        ));
        assert!(load_records_from(&path).is_empty());
    }

    #[test]
    fn duplicate_appends_collapse_in_set() {
        let path = tmp_index_path("dup");
        append_to(&path, "same-id", None).unwrap();
        append_to(&path, "same-id", None).unwrap();
        append_to(&path, "same-id", None).unwrap();
        let set = load_set_from(&path);
        assert_eq!(set.len(), 1);
        assert!(set.contains("same-id"));
    }

    #[test]
    fn duplicate_appends_last_pane_wins_in_records() {
        // If the same session_id is written twice with different
        // pane_session_id, the latest pane wins. Defensive: not expected
        // in practice but keeps the contract simple.
        let path = tmp_index_path("dup-pane");
        append_to(&path, "same-id", Some("pane-old")).unwrap();
        append_to(&path, "same-id", Some("pane-new")).unwrap();
        let records = load_records_from(&path);
        assert_eq!(records.len(), 1);
        assert_eq!(
            records
                .get("same-id")
                .and_then(|r| r.pane_session_id.as_deref()),
            Some("pane-new")
        );
    }

    #[test]
    fn v1_entries_still_load_with_no_pane() {
        // Backward-compat: a pre-v2 record (no pane_session_id field)
        // must still appear in load_records_from with pane_session_id = None.
        let path = tmp_index_path("v1-compat");
        std::fs::write(
            &path,
            "{\"v\":1,\"session_id\":\"legacy-001\",\"origin\":\"agent_pane\",\"started_at\":\"2024-01-01T00:00:00Z\"}\n",
        )
        .unwrap();
        let records = load_records_from(&path);
        let rec = records.get("legacy-001").expect("v1 entry must still load");
        assert_eq!(rec.pane_session_id, None);
    }

    #[test]
    fn missing_file_yields_empty_set() {
        let path = std::env::temp_dir().join("does-not-exist-9f8d3c2.jsonl");
        let _ = std::fs::remove_file(&path);
        let set = load_set_from(&path);
        assert!(set.is_empty());
    }

    #[test]
    fn corrupt_lines_are_skipped() {
        let path = tmp_index_path("corrupt");
        // Pre-seed with garbage + a valid record + more garbage.
        std::fs::write(
            &path,
            "this is not json\n\
             {\"v\":1,\"session_id\":\"good-1\",\"origin\":\"agent_pane\"}\n\
             {malformed\n\
             \n\
             {\"v\":2,\"session_id\":\"good-2\",\"pane_session_id\":\"pane-2\"}\n",
        )
        .unwrap();
        let set = load_set_from(&path);
        assert!(set.contains("good-1"));
        assert!(set.contains("good-2"));
        assert_eq!(set.len(), 2);
        let records = load_records_from(&path);
        assert_eq!(
            records
                .get("good-1")
                .and_then(|r| r.pane_session_id.as_deref()),
            None
        );
        assert_eq!(
            records
                .get("good-2")
                .and_then(|r| r.pane_session_id.as_deref()),
            Some("pane-2")
        );
    }

    #[test]
    fn empty_session_id_is_ignored() {
        let path = tmp_index_path("empty-id");
        std::fs::write(
            &path,
            "{\"v\":1,\"session_id\":\"\",\"origin\":\"agent_pane\"}\n\
             {\"v\":1,\"origin\":\"agent_pane\"}\n",
        )
        .unwrap();
        let set = load_set_from(&path);
        assert!(set.is_empty());
    }

    #[test]
    fn empty_pane_session_id_is_treated_as_none() {
        let path = tmp_index_path("empty-pane");
        std::fs::write(
            &path,
            "{\"v\":2,\"session_id\":\"abc\",\"pane_session_id\":\"\",\"origin\":\"agent_pane\"}\n",
        )
        .unwrap();
        let records = load_records_from(&path);
        assert_eq!(
            records
                .get("abc")
                .and_then(|r| r.pane_session_id.as_deref()),
            None
        );
    }

    #[test]
    fn rfc3339_now_has_expected_shape() {
        let s = rfc3339_now();
        assert_eq!(s.len(), 20, "expected YYYY-MM-DDTHH:MM:SSZ: {:?}", s);
        assert!(s.ends_with('Z'), "expected trailing Z: {:?}", s);
        assert_eq!(&s[4..5], "-");
        assert_eq!(&s[10..11], "T");
    }

    #[test]
    fn ymdhms_known_dates() {
        // 1779393382 in UTC is 2026-05-21T19:56:22Z; the local time observed
        // in wta-main.log (12:56:22 local) maps to the same UTC instant
        // (PDT = UTC-7 in May).
        let secs = 1_779_393_382;
        let (y, mo, d, h, mi, s) = unix_secs_to_ymdhms(secs);
        assert_eq!((y, mo, d, h, mi, s), (2026, 5, 21, 19, 56, 22));
        // Unix epoch sanity.
        let (y, mo, d, h, mi, s) = unix_secs_to_ymdhms(0);
        assert_eq!((y, mo, d, h, mi, s), (1970, 1, 1, 0, 0, 0));
        // Leap-year boundary: 2024-02-29T00:00:00Z = 1709164800.
        let (y, mo, d, ..) = unix_secs_to_ymdhms(1_709_164_800);
        assert_eq!((y, mo, d), (2024, 2, 29));
    }
}
