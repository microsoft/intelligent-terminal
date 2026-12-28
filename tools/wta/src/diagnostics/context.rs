use anyhow::{ensure, Result};
use serde_json::Value;

#[derive(Clone, Copy, Debug)]
#[repr(u16)]
pub(crate) enum Output {
    Other,
    LastCommand,
    BufferTail,
    Legacy,
}

pub(crate) fn flags(
    shell: Option<&str>,
    cwd: Option<&str>,
    source: Option<&str>,
    output: Output,
    explicit: bool,
) -> u16 {
    let name = shell.unwrap_or_default();
    let matches = |names: &[&str]| names.iter().any(|s| name.eq_ignore_ascii_case(s));
    let shell = if matches(&["cmd", "cmd.exe"]) {
        1
    } else if matches(&["powershell", "powershell.exe", "pwsh", "pwsh.exe"]) {
        2
    } else if name.starts_with("wsl:") || name.eq_ignore_ascii_case("wsl.exe") {
        3
    } else {
        0
    };
    let relation = match (cwd, source) {
        (None, _) => 0,
        (_, None | Some("")) => 1,
        (Some(a), Some(b)) if a == b => 2,
        _ => 3,
    };
    shell | relation << 2 | (output as u16) << 4 | u16::from(explicit) << 6
}

pub(super) fn decode(bits: u16, helper: usize, elapsed: u64) -> Result<Value> {
    ensure!(bits < 128, "invalid context flags");
    let index = usize::from(bits);
    Ok(serde_json::json!({
        "event":"plannerContext", "helper":helper, "elapsedMs":elapsed,
        "shell":(["other","cmd","powerShell","wsl"][index & 3]),
        "cwd":(["missing","noReference","same","different"][index >> 2 & 3]),
        "output":(["other","lastCommand","bufferTail","legacy"][index >> 4 & 3]),
        "explicit":bits & 64 != 0
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_projects_relations_without_path_or_distribution() {
        let bits = flags(
            Some("wsl:private"),
            Some("/private"),
            Some("/other"),
            Output::BufferTail,
            true,
        );
        let row = decode(bits, 1, 45).unwrap();
        assert_eq!(row["shell"], "wsl");
        assert_eq!(row["cwd"], "different");
        assert_eq!(row["output"], "bufferTail");
        assert!(!row.to_string().contains("private"));
        assert!(decode(bits | 128, 1, 45).is_err());
        let bits = flags(Some("CMD.EXE"), Some("x"), None, Output::Legacy, false);
        let row = decode(bits, 1, 45).unwrap();
        assert_eq!(row["cwd"], "noReference");
        assert_eq!(row["shell"], "cmd");
    }
}
