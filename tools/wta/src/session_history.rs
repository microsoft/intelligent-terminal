//! Shared mapping of ACP `session/list` rows into `AgentSession`s.
//!
//! One source of truth for master's host scan (of its already-running agent)
//! and for the `probe-host-sessions` diagnostic in [`crate::cli::probes`].
//! Class-A (agent-pane) rows are
//! filtered out by `session_id` against the `agent_pane_origin` index —
//! the picker's MVP filter hides WTA-created sessions; ACP `session/list`
//! returns them, so we subtract them here.

use crate::agent_sessions::{AgentSession, AgentStatus, CliSource, SessionLocation, SessionOrigin};
use std::collections::HashSet;
use std::time::{Duration, SystemTime};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

pub(crate) fn acp_session_to_agent_session(
    info: &agent_client_protocol::schema::v1::SessionInfo,
    location: SessionLocation,
    cli: &CliSource,
) -> AgentSession {
    let key = info.session_id.to_string();
    let last = info
        .updated_at
        .as_deref()
        .and_then(parse_iso_to_system_time)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    AgentSession {
        key,
        session_universe: None,
        cli_source: cli.clone(),
        pane_session_id: None,
        window_id: None,
        tab_id: None,
        title: info.title.clone().unwrap_or_default(),
        cwd: info.cwd.clone(),
        started_at: last,
        last_activity_at: last,
        status: AgentStatus::Historical,
        last_error: None,
        current_tool: None,
        attention_reason: None,
        attention_timestamp_ms: None,
        attention_cooldown_until_ms: None,
        log_path: None,
        origin: if crate::agent_registry::is_known_id(cli_label(cli))
            && !crate::agent_registry::lookup_profile_by_id(cli_label(cli))
                .cli_can_resume_acp_sessions
        {
            SessionOrigin::AgentPane
        } else {
            SessionOrigin::default()
        },
        location,
    }
}

pub(crate) fn classify_and_map(
    sessions: &[agent_client_protocol::schema::v1::SessionInfo],
    agent_pane_index: &crate::agent_pane_origin::OriginIndex,
    location: SessionLocation,
    cli: &CliSource,
) -> Vec<AgentSession> {
    classify_and_map_scoped(sessions, agent_pane_index, location, cli, None)
}

pub(crate) fn classify_and_map_scoped(
    sessions: &[agent_client_protocol::schema::v1::SessionInfo],
    agent_pane_index: &crate::agent_pane_origin::OriginIndex,
    location: SessionLocation,
    cli: &CliSource,
    universe: Option<&str>,
) -> Vec<AgentSession> {
    sessions
        .iter()
        .filter(|s| {
            !s.title
                .as_deref()
                .is_some_and(|title| crate::agent_sessions::title_is_placeholder(cli, title))
        })
        .map(|s| {
            let mut row = acp_session_to_agent_session(s, location.clone(), cli);
            row.session_universe = universe.map(str::to_owned);
            row
        })
        .filter(|s| {
            !s.identity()
                .history_key
                .is_some_and(|key| agent_pane_index.contains_key(&key))
        })
        .collect()
}

pub(crate) fn retain_titled_history(
    rows: &mut Vec<AgentSession>,
    sessions: &[agent_client_protocol::schema::v1::SessionInfo],
) {
    let titled_ids: HashSet<&str> = sessions
        .iter()
        .filter(|s| s.title.as_deref().is_some_and(|title| !title.is_empty()))
        .map(|s| s.session_id.0.as_ref())
        .collect();
    rows.retain(|row| titled_ids.contains(row.key.as_str()));
}

pub(crate) fn cli_label(cli: &CliSource) -> &'static str {
    match cli {
        CliSource::Copilot => "copilot",
        CliSource::Claude => "claude",
        CliSource::Codex => "codex",
        CliSource::Gemini => "gemini",
        CliSource::OpenCode => "opencode",
        CliSource::Antigravity => "antigravity",
        CliSource::Unknown(_) => "agent",
    }
}

/// Parse an RFC 3339 timestamp into `SystemTime`.
///
/// Covers what agents put in ACP `SessionInfo::updated_at` — `Z` and
/// numeric-offset forms, with or without fractional seconds — and, as a
/// legacy concession, an offset-less `YYYY-MM-DDTHH:MM:SS`, which is read
/// as UTC. Returns `None` for malformed input and for anything before the
/// Unix epoch, so callers can keep treating `SystemTime` as an offset from
/// `UNIX_EPOCH` (never panics).
pub(crate) fn parse_iso_to_system_time(s: &str) -> Option<SystemTime> {
    let s = s.trim();
    let parsed = OffsetDateTime::parse(s, &Rfc3339)
        // No `Z` and no `±HH:MM` — assume UTC rather than dropping the value.
        .or_else(|_| OffsetDateTime::parse(&format!("{s}Z"), &Rfc3339))
        .ok()?;
    // `try_from` rejects pre-epoch timestamps. `checked_add` is used because
    // `SystemTime::from(OffsetDateTime)` is implemented as
    // `SystemTime::UNIX_EPOCH + duration`, and that `Add` impl panics on
    // overflow. `time` caps years at 9999 unless the `large-dates` feature is
    // on, and feature unification puts that outside our control, so fail
    // closed rather than rely on the cap.
    let seconds = u64::try_from(parsed.unix_timestamp()).ok()?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::new(seconds, parsed.nanosecond()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_sessions::{AgentStatus, CliSource, SessionLocation, SessionOrigin};
    use agent_client_protocol as acp;
    use std::path::PathBuf;

    fn info(id: &str, cwd: &str) -> acp::schema::v1::SessionInfo {
        let mut session = acp::schema::v1::SessionInfo::new(
            acp::schema::v1::SessionId::new(id.to_string()),
            PathBuf::from(cwd),
        );
        session.title = Some(id.to_string());
        session
    }

    #[test]
    fn history_requires_a_provider_title_across_agents_and_locations() {
        let mut untitled = info("untitled", "C:\\project");
        untitled.title = None;
        let mut empty = info("empty", "C:\\project");
        empty.title = Some(String::new());
        let named = info("named", "C:\\project");
        let rows = [untitled, empty, named];
        let index = crate::agent_pane_origin::OriginIndex::default();
        for cli in [
            CliSource::Copilot,
            CliSource::Claude,
            CliSource::Codex,
            CliSource::Gemini,
            CliSource::OpenCode,
            CliSource::Antigravity,
            CliSource::Unknown("custom:agent".into()),
        ] {
            for location in [
                SessionLocation::Host,
                SessionLocation::Wsl {
                    distro: "Ubuntu".into(),
                },
                SessionLocation::Unknown,
            ] {
                let mut result = classify_and_map(&rows, &index, location.clone(), &cli);
                assert_eq!(
                    result.len(),
                    3,
                    "the inference inventory keeps untitled rows"
                );
                assert!(result[0].title.is_empty());
                assert!(result[1].title.is_empty());
                retain_titled_history(&mut result, &rows);
                assert_eq!(result.len(), 1, "{cli:?} {location:?}");
                assert_eq!(result[0].key, "named");
                assert_eq!(result[0].title, "named");
            }
        }
    }

    #[test]
    fn antigravity_acp_history_does_not_masquerade_as_cli_history() {
        let location = SessionLocation::Wsl {
            distro: "Ubuntu".into(),
        };
        let sessions = [info("acp-only-session", "/home/u/project")];
        let mut index = crate::agent_pane_origin::OriginIndex::default();
        index.insert_qualified(
            crate::session_registry::HistoryRowKey::new(
                "copilot",
                location.clone(),
                "acp-only-session",
                None,
            )
            .unwrap(),
            crate::agent_pane_origin::OriginRecord {
                pane_session_id: None,
            },
        );
        let rows = classify_and_map(&sessions, &index, location.clone(), &CliSource::Antigravity);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].origin, SessionOrigin::AgentPane);
        index.insert_qualified(
            crate::session_registry::HistoryRowKey::new(
                "antigravity",
                location.clone(),
                "acp-only-session",
                None,
            )
            .unwrap(),
            crate::agent_pane_origin::OriginRecord {
                pane_session_id: None,
            },
        );
        assert!(classify_and_map(&sessions, &index, location, &CliSource::Antigravity).is_empty());
    }

    #[test]
    fn maps_host_row_with_origin_and_location() {
        let mut s = info("abc-1", "C:/Users/u");
        s.title = Some("Hello".into());
        s.updated_at = Some("2026-06-24T04:42:14.588Z".into());
        let row = acp_session_to_agent_session(&s, SessionLocation::Host, &CliSource::Copilot);
        assert_eq!(row.key, "abc-1");
        assert_eq!(row.location, SessionLocation::Host);
        assert_eq!(row.status, AgentStatus::Historical);
        assert_eq!(row.origin, SessionOrigin::default());
        assert!(row.last_activity_at > std::time::SystemTime::UNIX_EPOCH);
    }

    #[test]
    fn classify_filters_class_a_by_session_id() {
        let rows = vec![info("keep-b", "C:/p"), info("hide-a", "C:/q")];
        let mut idx = crate::agent_pane_origin::OriginIndex::default();
        idx.insert_qualified(
            crate::session_registry::HistoryRowKey::new(
                "copilot",
                SessionLocation::Host,
                "hide-a",
                None,
            )
            .unwrap(),
            crate::agent_pane_origin::OriginRecord {
                pane_session_id: None,
            },
        );
        let out = classify_and_map(&rows, &idx, SessionLocation::Host, &CliSource::Copilot);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].key, "keep-b");
    }

    #[test]
    fn classify_does_not_cross_provider_or_location_boundaries() {
        let rows = vec![info("same-id", "C:/p")];
        let mut idx = crate::agent_pane_origin::OriginIndex::default();
        idx.insert_qualified(
            crate::session_registry::HistoryRowKey::new(
                "copilot",
                SessionLocation::Host,
                "same-id",
                None,
            )
            .unwrap(),
            crate::agent_pane_origin::OriginRecord {
                pane_session_id: None,
            },
        );

        assert!(
            classify_and_map(&rows, &idx, SessionLocation::Host, &CliSource::Copilot).is_empty()
        );
        assert_eq!(
            classify_and_map(&rows, &idx, SessionLocation::Host, &CliSource::Claude).len(),
            1
        );
        assert_eq!(
            classify_and_map(
                &rows,
                &idx,
                SessionLocation::Wsl {
                    distro: "Ubuntu".to_string(),
                },
                &CliSource::Copilot,
            )
            .len(),
            1
        );
    }

    #[test]
    fn classify_filters_only_opencode_timestamp_placeholders() {
        let mut placeholder = info("placeholder", "C:/p");
        placeholder.title = Some("New session - 2026-07-23T01:14:00.422Z".into());
        let mut real = info("real", "C:/p");
        real.title = Some("Project overview".into());
        let rows = vec![placeholder.clone(), real];

        let opencode = classify_and_map(
            &rows,
            &crate::agent_pane_origin::OriginIndex::default(),
            SessionLocation::Host,
            &CliSource::OpenCode,
        );
        assert_eq!(opencode.len(), 1);
        assert_eq!(opencode[0].key, "real");

        let copilot = classify_and_map(
            &[placeholder],
            &crate::agent_pane_origin::OriginIndex::default(),
            SessionLocation::Host,
            &CliSource::Copilot,
        );
        assert_eq!(
            copilot.len(),
            1,
            "the placeholder shape is OpenCode-specific"
        );
    }

    #[test]
    fn parse_iso_handles_positive_offset() {
        // 2026-05-27T10:53:09+08:00 is 2026-05-27T02:53:09Z
        let t1 = parse_iso_to_system_time("2026-05-27T10:53:09+08:00").unwrap();
        let t2 = parse_iso_to_system_time("2026-05-27T02:53:09Z").unwrap();
        assert_eq!(t1, t2);
    }

    #[test]
    fn parse_iso_handles_negative_offset() {
        // 2026-05-27T02:53:09-05:00 is 2026-05-27T07:53:09Z
        let t1 = parse_iso_to_system_time("2026-05-27T02:53:09-05:00").unwrap();
        let t2 = parse_iso_to_system_time("2026-05-27T07:53:09Z").unwrap();
        assert_eq!(t1, t2);
    }

    #[test]
    fn parse_iso_rejects_pre_1970_years() {
        assert!(parse_iso_to_system_time("1969-12-31T23:59:59Z").is_none());
    }

    #[test]
    fn parse_iso_rejects_invalid_month() {
        assert!(parse_iso_to_system_time("2026-13-01T00:00:00Z").is_none());
        assert!(parse_iso_to_system_time("2026-00-01T00:00:00Z").is_none());
    }

    #[test]
    fn parse_iso_rejects_invalid_day_for_month() {
        assert!(parse_iso_to_system_time("2026-02-30T00:00:00Z").is_none());
        assert!(parse_iso_to_system_time("2026-05-32T00:00:00Z").is_none());
        assert!(parse_iso_to_system_time("2026-04-31T00:00:00Z").is_none()); // April has 30
    }

    #[test]
    fn parse_iso_rejects_invalid_time_components() {
        assert!(parse_iso_to_system_time("2026-05-28T25:30:00Z").is_none());
        assert!(parse_iso_to_system_time("2026-05-28T10:60:00Z").is_none());
        assert!(parse_iso_to_system_time("2026-05-28T10:30:60Z").is_none());
    }

    #[test]
    fn parse_iso_accepts_february_29_leap_year() {
        // 2024 IS a leap year; 2023 is not.
        assert!(parse_iso_to_system_time("2024-02-29T00:00:00Z").is_some());
        assert!(parse_iso_to_system_time("2023-02-29T00:00:00Z").is_none());
    }

    #[test]
    fn parse_iso_reads_timestamps_without_offset_as_utc() {
        // Not RFC 3339 (no `Z`, no offset), but accepted by the legacy
        // hand-rolled parser, so the fallback keeps reading it as UTC.
        let naive = parse_iso_to_system_time("2026-05-27T10:53:09").unwrap();
        let utc = parse_iso_to_system_time("2026-05-27T10:53:09Z").unwrap();
        assert_eq!(naive, utc);
    }

    #[test]
    fn parse_iso_preserves_fractional_seconds() {
        // The conversion builds its own `Duration`, so sub-second precision
        // has to be carried across explicitly.
        let whole = parse_iso_to_system_time("2026-06-24T04:42:14Z").unwrap();
        let frac = parse_iso_to_system_time("2026-06-24T04:42:14.588Z").unwrap();
        assert_eq!(
            frac.duration_since(whole).unwrap(),
            Duration::from_millis(588)
        );
    }

    #[test]
    fn parse_iso_rejects_malformed_input() {
        assert!(parse_iso_to_system_time("").is_none());
        assert!(parse_iso_to_system_time("not a timestamp").is_none());
        assert!(parse_iso_to_system_time("2026-05-27").is_none());
    }
}
