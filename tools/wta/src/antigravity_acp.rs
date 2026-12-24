use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{ensure, Context, Result};

use crate::agent_lifecycle::StartupDetails;
use crate::agent_source::AgentSource;
use crate::coordinator::{join_windows_commandline, sh_quote, split_windows_commandline};
use crate::protocol::acp::process::{
    drain_capture, wsl_capture_script, AgentProcess, CapturedOutput, ProbeAdmission,
};
use crate::protocol::acp::spawn::{
    scrub_wsl_provider_environment, wsl_login_script, ChildEnvironmentPolicy,
};

// Reject Windows-mounted executables even when a Linux PATH entry is a symlink.
const WSL_INSTALLED_CLI_LOOKUP: &str = "\
    wta_select_native_acp() { \
    local native filesystem lf cr; \
    [ -f \"$1\" ] && [ -x \"$1\" ] || return 1; \
    if ! native=$(readlink -en -- \"$1\" && printf '.'); then \
    printf '%s\\n' 'Cannot canonicalize the Antigravity executable.' >&2; exit 1; fi; \
    native=${native%.}; \
    printf -v lf '\\n'; printf -v cr '\\r'; \
    case \"$native\" in *\"$lf\"*|*\"$cr\"*) return 1 ;; /*) ;; *) return 1 ;; esac; \
    [ -f \"$native\" ] && [ -x \"$native\" ] || return 1; \
    if ! filesystem=$(findmnt -n -o FSTYPE -T \"$native\"); then \
    printf '%s\\n' 'Cannot identify the Antigravity executable filesystem.' >&2; exit 1; fi; \
    case \"$filesystem\" in drvfs|9p) return 1 ;; ''|*[!a-zA-Z0-9._-]*) \
    printf '%s\\n' 'Cannot identify the Antigravity executable filesystem.' >&2; exit 1 ;; esac; \
    resolved=\"$native\"; }; \
    resolved=; for candidate in agy antigravity; do \
    while IFS= read -r entry; do \
    if wta_select_native_acp \"$entry\"; then break 2; fi; \
    done < <(type -aP \"$candidate\" 2>/dev/null || true); done; \
    printf '%s\\n' \"$resolved\"";

fn wsl_command(distro: &str, script: &str) -> Result<tokio::process::Command> {
    ensure!(
        crate::agent_source::is_safe_wsl_distro_name(distro),
        "the Antigravity WSL source is invalid"
    );
    let mut command = tokio::process::Command::new("wsl.exe");
    command
        .args([
            "-d",
            distro,
            "--exec",
            "bash",
            "--noprofile",
            "--norc",
            "-c",
        ])
        .arg(script);
    scrub_wsl_provider_environment(&mut command);
    Ok(command)
}

pub(crate) async fn find_wsl_installed_cli(distro: &str) -> Result<Option<String>> {
    let mut command = wsl_command(
        distro,
        &wsl_login_script(
            WSL_INSTALLED_CLI_LOOKUP,
            ChildEnvironmentPolicy::CleanCloudDiscovery,
        ),
    )?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let (status, output) = tokio::time::timeout(Duration::from_secs(30), async {
        let mut child = command
            .spawn()
            .context("start Antigravity CLI lookup in WSL")?;
        let stdout = child.stdout.take().context("missing WSL lookup stdout")?;
        tokio::try_join!(
            async {
                child
                    .wait()
                    .await
                    .context("wait for Antigravity CLI lookup in WSL")
            },
            async {
                drain_capture(stdout)
                    .await
                    .context("read Antigravity CLI lookup in WSL")
            },
        )
    })
    .await
    .context("Antigravity CLI lookup timed out")??;
    ensure!(
        status.success(),
        "Antigravity CLI lookup failed (status {status})"
    );
    ensure!(
        !output.truncated,
        "Antigravity CLI lookup output exceeded its size limit"
    );
    let text = String::from_utf8(output.bytes).context("WSL lookup returned invalid UTF-8")?;
    let path = text.trim_end_matches(['\n', '\r']);
    ensure!(
        path.is_empty() || (path.starts_with('/') && !path.contains(['\n', '\r', '\0'])),
        "Antigravity CLI lookup did not report a single native executable path"
    );
    Ok((!path.is_empty()).then(|| path.to_string()))
}

fn launch_args_from_help(help: &str) -> Result<&'static [&'static str]> {
    let mut lines = help.lines().map(str::trim).filter(|line| !line.is_empty());
    let usage = lines.by_ref().find_map(|line| {
        line.strip_prefix("Usage:")
            .or_else(|| line.strip_prefix("usage:"))
            .map(str::trim)
    });
    let usage = match usage {
        Some("") => lines.next(),
        line => line,
    };
    ensure!(
        usage.is_some_and(|usage| usage.split_whitespace().any(|token| token == "acp")),
        "the installed Antigravity CLI did not advertise an ACP subcommand; update it and try again"
    );
    let worker_flag = help.lines().any(|line| {
        line.split_whitespace()
            .next()
            .is_some_and(|flag| flag == "--process-per-session")
    });
    Ok(if worker_flag {
        &["acp", "--process-per-session"]
    } else {
        &["acp"]
    })
}

fn configure_host_help_command(command: &mut tokio::process::Command) {
    command.args(["acp", "--help"]);
    crate::custom_model_provider::scrub_child_for_cloud_discovery(command);
}

async fn probe_cli_help(executable: &str, source: &AgentSource) -> Result<String> {
    // This gate covers capability probes only, regardless of which startup path invokes them.
    static ADMISSION: OnceLock<Mutex<HashMap<Option<String>, ProbeAdmission>>> = OnceLock::new();
    let admission = ADMISSION
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(source.distro().map(str::to_ascii_lowercase))
        .or_default()
        .clone();
    let (command, wsl_bootstrap) = match source {
        AgentSource::Host => {
            let mut command = tokio::process::Command::new(executable);
            configure_host_help_command(&mut command);
            (command, None)
        }
        AgentSource::Wsl { distro } => {
            let marker = format!("wta-probe-{}", uuid::Uuid::new_v4());
            let login = wsl_login_script(
                &format!("exec {} acp --help", sh_quote(executable)),
                ChildEnvironmentPolicy::CleanCloudDiscovery,
            );
            (
                wsl_command(distro, &wsl_capture_script(&login, &marker))?,
                Some((distro.clone(), marker)),
            )
        }
    };
    let output =
        AgentProcess::capture_command(command, wsl_bootstrap, Duration::from_secs(10), admission)
            .await
            .context("query ACP options from the installed Antigravity CLI")?;
    decode_help(output)
}

fn decode_help(output: CapturedOutput) -> Result<String> {
    if !output.status.success() {
        let detail = match output.status.code() {
            Some(code) => format!("Antigravity capability query failed (exit status {code})"),
            None => "Antigravity capability query ended without an exit code".to_string(),
        };
        return Err(StartupDetails::attach(
            anyhow::anyhow!(
                "the installed Antigravity CLI could not report ACP options; update it and try again"
            ),
            &[detail],
        ));
    }
    ensure!(
        !output.stdout.truncated && !output.stderr.truncated,
        "Antigravity ACP options output exceeded its size limit"
    );
    Ok(format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout.bytes),
        String::from_utf8_lossy(&output.stderr.bytes)
    ))
}

pub(crate) fn is_legacy_server_alias(command: &str, source: &AgentSource) -> bool {
    let parts = split_windows_commandline(command);
    let Some((program, args)) = parts.split_first() else {
        return false;
    };
    match source {
        AgentSource::Host => program.eq_ignore_ascii_case("agy_acp_server.exe") && args.is_empty(),
        AgentSource::Wsl { .. } => {
            program == "agy_acp_server.par" && (args.is_empty() || args == ["--uid="])
        }
    }
}

pub(crate) async fn build_launch_command(executable: &str, source: &AgentSource) -> Result<String> {
    // Launch the exact executable that advertised these arguments.
    let help = probe_cli_help(executable, source).await?;
    let args = launch_args_from_help(&help)?;
    Ok(join_windows_commandline(
        &std::iter::once(executable)
            .chain(args.iter().copied())
            .collect::<Vec<_>>(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_capability_preparation_removes_fake_provider_values() {
        let mut command = tokio::process::Command::new("agy.exe");
        command.env_clear().env("KEEP_ME", "fake-unrelated");
        let provider_keys = crate::custom_model_provider::cloud_discovery_environment_keys();
        for key in provider_keys {
            command.env(key, "fake-provider-value");
        }
        configure_host_help_command(&mut command);
        let environment: HashMap<_, _> = command.as_std().get_envs().collect();
        for key in provider_keys {
            assert!(environment
                .get(std::ffi::OsStr::new(key))
                .copied()
                .flatten()
                .is_none());
        }
        assert_eq!(
            environment[std::ffi::OsStr::new("KEEP_ME")],
            Some(std::ffi::OsStr::new("fake-unrelated"))
        );
    }

    #[test]
    fn failed_capability_query_reports_status_without_echoing_child_output() {
        use crate::protocol::acp::process::CapturedStream;
        use std::os::windows::process::ExitStatusExt;

        let error = decode_help(CapturedOutput {
            status: std::process::ExitStatus::from_raw(17),
            stdout: CapturedStream {
                bytes: b"fake-private-output".to_vec(),
                truncated: true,
            },
            stderr: CapturedStream {
                bytes: b"fake-private-diagnostic".to_vec(),
                truncated: false,
            },
        })
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("exit status 17"), "{message}");
        assert!(!message.contains("fake-private"));
    }

    #[test]
    fn acp_arguments_follow_the_installed_clis_advertised_options() {
        assert_eq!(
            launch_args_from_help(
                "Usage: agy.exe acp [flags]\n  --process-per-session  Start a worker"
            )
            .unwrap(),
            ["acp", "--process-per-session"]
        );
        assert_eq!(
            launch_args_from_help("Usage:\n  agy acp [flags]\n  --stdio  Stdio transport").unwrap(),
            ["acp"]
        );
        assert!(launch_args_from_help("Usage: agy [command]\nCommands:\n  install").is_err());
    }

    #[test]
    fn only_retired_server_aliases_negotiate_without_a_builtin_selection() {
        assert!(is_legacy_server_alias(
            "agy_acp_server.exe",
            &AgentSource::Host
        ));
        assert!(is_legacy_server_alias(
            "agy_acp_server.par --uid=",
            &AgentSource::Wsl {
                distro: "Ubuntu".into()
            }
        ));
        assert!(!is_legacy_server_alias(
            "agy.exe acp --process-per-session",
            &AgentSource::Host
        ));
        assert!(!is_legacy_server_alias(
            r#""C:\My Tools\agy_acp_server.exe""#,
            &AgentSource::Host
        ));
        assert!(!is_legacy_server_alias(
            "agy_acp_server.exe --user-setting",
            &AgentSource::Host
        ));
    }

    #[test]
    fn wsl_selects_only_installed_native_executables() {
        let bash = [
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
        ]
        .into_iter()
        .find(|path| std::path::Path::new(path).is_file())
        .expect("the shell regression requires Git for Windows Bash");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!(".wta-acp-resolution-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let script = format!(
            "set -eu; export PATH=/usr/bin:/bin; \
             export XDG_DATA_HOME=\"$PWD/cache\"; \
             mkdir -p \"$XDG_DATA_HOME/intelligent-terminal/acp/old/antigravity-acp/1.6.2/linux-x86_64\" \
             \"$PWD/installed cli\" \"$PWD/foreign\"; \
             cached=\"$XDG_DATA_HOME/intelligent-terminal/acp/old/antigravity-acp/1.6.2/linux-x86_64/antigravity\"; \
             printf '#!/bin/sh\\n' > \"$cached\"; chmod +x \"$cached\"; \
             findmnt() {{ case \"$5\" in */foreign/*) echo drvfs ;; *) echo ext4 ;; esac; }}; \
             cp \"$cached\" \"$PWD/foreign/agy\"; \
             export PATH=\"$PWD/foreign:$PATH\"; \
             [ -z \"$( {WSL_INSTALLED_CLI_LOOKUP}; )\" ]; \
             cp \"$cached\" \"$PWD/installed cli/agy\"; \
             export PATH=\"$PWD/foreign:$PWD/installed cli:/usr/bin:/bin\"; \
             [ \"$( {WSL_INSTALLED_CLI_LOOKUP}; )\" = \"$PWD/installed cli/agy\" ]"
        );
        let result = std::process::Command::new(bash)
            .args(["--noprofile", "--norc", "-c", &script])
            .current_dir(&root)
            .output();
        std::fs::remove_dir_all(root).unwrap();
        let output = result.unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}
