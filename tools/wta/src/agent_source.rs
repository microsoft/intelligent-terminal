//! Execution source for an ACP agent pane.
//!
//! The canonical agent id answers "which agent" (`copilot`, `claude`, ...).
//! [`AgentSource`] answers "where that agent runs". Keeping the two dimensions
//! separate lets `/agent` offer both Windows and the current WSL distro without
//! changing policy identifiers, telemetry bucketing, or session CLI labels.

use std::fmt;
use std::time::Duration;

pub(crate) fn is_safe_wsl_distro_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+'))
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Environment that hosts an ACP agent process.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum AgentSource {
    #[default]
    Host,
    Wsl {
        distro: String,
    },
}

impl AgentSource {
    pub const HOST_KIND: &'static str = "host";
    pub const WSL_KIND: &'static str = "wsl";

    /// Parse the source fields carried on the helper command line or `_meta.wta`.
    ///
    /// Absent or legacy source kinds retain the host default. Explicit WSL
    /// requests must name a valid distro and never fall back to a host agent.
    pub fn from_wire(kind: Option<&str>, distro: Option<&str>) -> anyhow::Result<Self> {
        match kind.map(str::trim) {
            Some(kind) if kind.eq_ignore_ascii_case(Self::WSL_KIND) => {
                let distro = distro
                    .map(str::trim)
                    .filter(|name| is_safe_wsl_distro_name(name))
                    .ok_or_else(|| anyhow::anyhow!("Invalid or missing WSL distribution name"))?;
                Ok(Self::Wsl {
                    distro: distro.to_string(),
                })
            }
            _ => Ok(Self::Host),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Host => Self::HOST_KIND,
            Self::Wsl { .. } => Self::WSL_KIND,
        }
    }

    pub fn distro(&self) -> Option<&str> {
        match self {
            Self::Host => None,
            Self::Wsl { distro } => Some(distro),
        }
    }

    pub fn display_suffix(&self) -> String {
        match self {
            Self::Host => "Windows".to_string(),
            Self::Wsl { distro } => distro.clone(),
        }
    }

    pub fn session_location(&self) -> crate::agent_sessions::SessionLocation {
        match self {
            Self::Host => crate::agent_sessions::SessionLocation::Host,
            Self::Wsl { distro } => crate::agent_sessions::SessionLocation::Wsl {
                distro: distro.clone(),
            },
        }
    }
}

impl fmt::Display for AgentSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host => f.write_str(Self::HOST_KIND),
            Self::Wsl { distro } => write!(f, "{}:{distro}", Self::WSL_KIND),
        }
    }
}

/// Extract `wsl:<distro>` from the Terminal Protocol active-pane payload.
pub fn active_pane_wsl_distro(active: Option<&serde_json::Value>) -> Option<&str> {
    active
        .and_then(|pane| pane.get("shell"))
        .and_then(serde_json::Value::as_str)
        .and_then(|shell| shell.strip_prefix("wsl:"))
        .map(str::trim)
        .filter(|distro| !distro.is_empty())
}

/// Resolve the cwd sent to an ACP agent running in `source`.
///
/// Host agents use the working directory reported by Terminal. WSL agents
/// require an absolute POSIX path, so translate the common WT forms and
/// resolve `~`/relative paths against the distro's real `$HOME`.
pub async fn resolve_source_cwd(source: &AgentSource, reported: Option<&str>) -> Option<String> {
    use crate::diagnostics::startup::{helper_event, Stage};
    let reported = reported.map(str::trim).filter(|cwd| !cwd.is_empty());
    let AgentSource::Wsl { distro } = source else {
        return reported.map(str::to_string);
    };

    if let Some(cwd) = reported.and_then(|cwd| normalize_wsl_cwd(distro, cwd)) {
        helper_event(Stage::WslCwdNormalized);
        return Some(cwd);
    }

    let home = resolve_wsl_home(distro).await;
    helper_event(if home.is_some() {
        Stage::WslHomeResolved
    } else {
        Stage::WslRootFallback
    });
    let home = home.unwrap_or_else(|| "/".to_string());
    match reported {
        Some("~") | None => Some(home),
        Some(relative) if relative.starts_with("~/") => {
            Some(format!("{}/{}", home.trim_end_matches('/'), &relative[2..]))
        }
        Some(relative) if !relative.contains(':') && !relative.starts_with('\\') => Some(format!(
            "{}/{}",
            home.trim_end_matches('/'),
            normalize_wsl_relative_cwd(relative)
        )),
        _ => Some(home),
    }
}

fn normalize_wsl_relative_cwd(cwd: &str) -> String {
    cwd.replace('\\', "/").trim_start_matches("./").to_string()
}

fn normalize_wsl_cwd(distro: &str, cwd: &str) -> Option<String> {
    if cwd == "~" || cwd.starts_with("~/") {
        return None;
    }

    let normalized = cwd.replace('\\', "/");
    for root in [
        format!("//wsl.localhost/{distro}"),
        format!("//wsl$/{distro}"),
        format!("//?/UNC/wsl.localhost/{distro}"),
        format!("//?/UNC/wsl$/{distro}"),
    ] {
        if normalized.eq_ignore_ascii_case(&root) {
            return Some("/".to_string());
        }
        let prefix = format!("{root}/");
        if normalized.len() >= prefix.len()
            && normalized[..prefix.len()].eq_ignore_ascii_case(&prefix)
        {
            return Some(format!("/{}", &normalized[prefix.len()..]));
        }
    }
    if cwd.starts_with('/') {
        return Some(cwd.to_string());
    }

    let bytes = normalized.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        return Some(format!("/mnt/{drive}/{}", &normalized[3..]));
    }
    None
}

async fn resolve_wsl_home(distro: &str) -> Option<String> {
    let mut command = tokio::process::Command::new("wsl.exe");
    command
        .arg("-d")
        .arg(distro)
        .arg("--")
        .arg("sh")
        .arg("-lc")
        .arg("printf '%s' \"$HOME\"")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);

    let output = tokio::time::timeout(Duration::from_secs(10), command.output())
        .await
        .ok()?
        .ok()?;
    let home = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && home.starts_with('/')).then_some(home)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_source_does_not_accept_unsafe_wsl_metadata() {
        for distro in [
            "Ubuntu&echo-marker",
            "Ubuntu;echo-marker",
            "Ubuntu extra",
            "../Ubuntu",
            "Ubuntu\"",
            "Ubuntu\nextra",
        ] {
            assert!(
                AgentSource::from_wire(Some("wsl"), Some(distro)).is_err(),
                "An unsafe wire distro must be rejected, not routed to WSL or a host agent."
            );
        }
        let too_long = "x".repeat(257);
        assert!(AgentSource::from_wire(Some("wsl"), Some(&too_long)).is_err());
        assert!(AgentSource::from_wire(Some("wsl"), None).is_err());
    }

    #[test]
    fn wire_source_requires_a_nonempty_wsl_distro() {
        assert_eq!(
            AgentSource::from_wire(Some("wsl"), Some("Ubuntu")).unwrap(),
            AgentSource::Wsl {
                distro: "Ubuntu".to_string()
            }
        );
        assert!(AgentSource::from_wire(Some("wsl"), Some(" ")).is_err());
        assert_eq!(
            AgentSource::from_wire(Some("unknown"), Some("Ubuntu")).unwrap(),
            AgentSource::Host
        );
        assert_eq!(
            AgentSource::from_wire(None, None).unwrap(),
            AgentSource::Host
        );
        assert_eq!(
            AgentSource::from_wire(Some("host"), None).unwrap(),
            AgentSource::Host
        );
        assert_eq!(
            AgentSource::from_wire(Some(" WSL "), Some(" Ubuntu-24.04+dev ")).unwrap(),
            AgentSource::Wsl {
                distro: "Ubuntu-24.04+dev".into(),
            }
        );
    }

    #[test]
    fn active_pane_distro_comes_from_shell_metadata() {
        let pane = serde_json::json!({ "profile": "Renamed profile", "shell": "wsl:Ubuntu" });
        assert_eq!(active_pane_wsl_distro(Some(&pane)), Some("Ubuntu"));
        assert_eq!(
            active_pane_wsl_distro(Some(&serde_json::json!({ "shell": "pwsh.exe" }))),
            None
        );
    }

    #[tokio::test]
    async fn host_source_preserves_reported_cwd() {
        assert_eq!(
            resolve_source_cwd(&AgentSource::Host, Some(r"C:\work\project")).await,
            Some(r"C:\work\project".to_string())
        );
        assert_eq!(
            resolve_source_cwd(&AgentSource::Host, Some("  ")).await,
            None
        );
    }

    #[test]
    fn wsl_cwd_normalizes_terminal_path_forms() {
        assert_eq!(
            normalize_wsl_cwd("Ubuntu", "/home/me/project").as_deref(),
            Some("/home/me/project")
        );
        assert_eq!(
            normalize_wsl_cwd("Ubuntu", r"\\wsl.localhost\Ubuntu\home\me").as_deref(),
            Some("/home/me")
        );
        assert_eq!(
            normalize_wsl_cwd("Ubuntu", r"\\wsl$\Ubuntu\home\me").as_deref(),
            Some("/home/me")
        );
        assert_eq!(
            normalize_wsl_cwd("Ubuntu", "//wsl.localhost/Ubuntu/home/me").as_deref(),
            Some("/home/me")
        );
        assert_eq!(
            normalize_wsl_cwd("Ubuntu", r"C:\src\project").as_deref(),
            Some("/mnt/c/src/project")
        );
        assert_eq!(normalize_wsl_cwd("Ubuntu", "~"), None);
        assert_eq!(normalize_wsl_cwd("Ubuntu", r"\\wsl$\Debian\home\me"), None);
    }

    #[test]
    fn wsl_cwd_normalizes_unc_roots_with_trailing_separator() {
        for cwd in [
            r"\\wsl$\Ubuntu\",
            r"\\wsl.localhost\Ubuntu\",
            "//wsl$/Ubuntu/",
            "//wsl.localhost/Ubuntu/",
        ] {
            assert_eq!(normalize_wsl_cwd("Ubuntu", cwd).as_deref(), Some("/"));
        }
    }

    #[test]
    fn wsl_relative_cwd_uses_posix_separators() {
        assert_eq!(normalize_wsl_relative_cwd(r"foo\bar"), "foo/bar");
        assert_eq!(normalize_wsl_relative_cwd(r".\foo"), "foo");
        assert_eq!(normalize_wsl_relative_cwd("./foo"), "foo");
        assert_eq!(normalize_wsl_relative_cwd("../foo"), "../foo");
    }
}
