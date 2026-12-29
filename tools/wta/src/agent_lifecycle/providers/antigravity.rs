use anyhow::{Context, Result};
use futures::future::BoxFuture;

use super::{CommandIntent, PreparationOutcome, PreparedArtifact, ProviderLifecycleAdapter};
use crate::{agent_check, agent_source::AgentSource, antigravity_acp};

pub(super) struct AntigravityProvider;
pub(super) static ADAPTER: AntigravityProvider = AntigravityProvider;

impl ProviderLifecycleAdapter for AntigravityProvider {
    fn family_id(&self) -> &'static str {
        crate::agent_registry::ANTIGRAVITY_AGENT_ID
    }

    fn normalize_delegate_command(&self, tokens: &[String]) -> Option<String> {
        let (program, args) = tokens.split_first()?;
        let executable = program.rsplit(['\\', '/']).next().unwrap_or(program);
        let cli = crate::agent_registry::lookup_profile_by_id(self.family_id()).cli_executable;
        if ["agy_acp_server", "agy_acp_server.exe", "agy_acp_server.par"]
            .iter()
            .any(|alias| executable.eq_ignore_ascii_case(alias))
        {
            return Some(cli.to_string());
        }
        if args.first().is_some_and(|argument| argument == "acp") {
            // Native ACP and the interactive CLI now share a binary.
            if program.eq_ignore_ascii_case(self.family_id()) {
                return Some(cli.to_string());
            }
            return Some(crate::coordinator::quote_windows_commandline_arg(program));
        }
        None
    }

    fn is_wsl_delegate_alias(&self, executable: &str) -> bool {
        executable == crate::agent_registry::lookup_profile_by_id(self.family_id()).cli_executable
            || executable == self.family_id()
    }

    fn find_wsl_cli<'a>(&'a self, distro: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(antigravity_acp::find_wsl_installed_cli(distro))
    }

    fn prepare<'a>(
        &'a self,
        command: &'a str,
        source: &'a AgentSource,
        intent: CommandIntent,
    ) -> BoxFuture<'a, Result<PreparedArtifact>> {
        Box::pin(async move {
            if intent != CommandIntent::BuiltinSelection
                && !antigravity_acp::is_legacy_server_alias(command, source)
            {
                return Ok(PreparationOutcome::NotRequired.into());
            }
            let executable = match source {
                AgentSource::Host => {
                    let executable = agent_check::find_exe(self.family_id())
                        .context("the Google Antigravity CLI is not installed on Windows; install it and add it to PATH")?;
                    std::path::absolute(executable)
                        .context("resolve the installed Antigravity CLI path")?
                        .to_string_lossy()
                        .into_owned()
                }
                AgentSource::Wsl { distro } => self.find_wsl_cli(distro).await?.with_context(|| {
                    format!("the native Google Antigravity CLI is not installed in WSL distro '{distro}'; install it there and add it to PATH")
                })?,
            };
            let launch_command = antigravity_acp::build_launch_command(&executable, source).await?;
            Ok(PreparedArtifact {
                outcome: PreparationOutcome::Ready,
                executable: Some(executable),
                launch_command: Some(launch_command),
            })
        })
    }
}
