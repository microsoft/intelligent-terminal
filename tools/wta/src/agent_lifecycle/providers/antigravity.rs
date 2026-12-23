use anyhow::Result;
use futures::future::BoxFuture;

use super::{
    DependencyKind, InstallerKind, PreparationOutcome, PreparedArtifact, ProviderLifecycleAdapter,
};
use crate::agent_source::AgentSource;

pub(super) struct AntigravityProvider;
pub(super) static ADAPTER: AntigravityProvider = AntigravityProvider;

impl ProviderLifecycleAdapter for AntigravityProvider {
    fn family_id(&self) -> &'static str {
        crate::agent_registry::ANTIGRAVITY_AGENT_ID
    }

    fn dependency_kind(&self) -> DependencyKind {
        DependencyKind::StandaloneAcp
    }

    fn installer_kind(&self) -> InstallerKind {
        InstallerKind::StandaloneAcp
    }

    fn find_host_acp(&self) -> Option<String> {
        prefer_installed_cli(crate::agent_check::find_exe(self.family_id()), || {
            crate::antigravity_acp::managed_host_executable()
                .map(|candidate| candidate.to_string_lossy().into_owned())
        })
    }

    fn host_bootstrap_available(&self, launch_ready: bool) -> bool {
        crate::antigravity_acp::host_platform().is_ok() && !launch_ready
    }

    fn prepare<'a>(
        &'a self,
        command: &'a str,
        source: &'a AgentSource,
    ) -> BoxFuture<'a, Result<PreparedArtifact>> {
        Box::pin(async move {
            match crate::antigravity_acp::prepare(command, Some(self.family_id()), source).await? {
                Some(cli) => Ok(PreparedArtifact {
                    outcome: PreparationOutcome::Ready,
                    executable: Some(cli.executable),
                    launch_command: Some(cli.launch_command),
                }),
                None => Ok(PreparationOutcome::NotRequired.into()),
            }
        })
    }
}

fn prefer_installed_cli(
    installed: Option<String>,
    managed: impl FnOnce() -> Option<String>,
) -> Option<String> {
    installed.or_else(managed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_cli_precedes_the_pinned_fallback() {
        let upgraded = Some(r"C:\User Install\agy.exe".to_string());
        assert_eq!(
            prefer_installed_cli(upgraded.clone(), || panic!("managed cache consulted")),
            upgraded
        );
        assert_eq!(
            prefer_installed_cli(None, || Some("managed".into())).as_deref(),
            Some("managed")
        );
    }
}
