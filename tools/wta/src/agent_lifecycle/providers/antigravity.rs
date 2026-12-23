use anyhow::{Context, Result};
use futures::future::BoxFuture;

use super::{PreparationOutcome, PreparedArtifact, ProviderLifecycleAdapter};
use crate::{agent_check, agent_source::AgentSource, antigravity_acp};

pub(super) struct AntigravityProvider;
pub(super) static ADAPTER: AntigravityProvider = AntigravityProvider;

impl ProviderLifecycleAdapter for AntigravityProvider {
    fn family_id(&self) -> &'static str {
        crate::agent_registry::ANTIGRAVITY_AGENT_ID
    }

    fn find_wsl_cli<'a>(&'a self, distro: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(antigravity_acp::find_wsl_installed_cli(distro))
    }

    fn prepare<'a>(
        &'a self,
        command: &'a str,
        source: &'a AgentSource,
    ) -> BoxFuture<'a, Result<PreparedArtifact>> {
        Box::pin(async move {
            if !antigravity_acp::is_builtin_command(command, source) {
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
