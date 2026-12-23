use anyhow::Result;
use futures::future::BoxFuture;

use super::{DependencyKind, PreparationOutcome, PreparedArtifact, ProviderLifecycleAdapter};
use crate::agent_source::AgentSource;

pub(super) struct AntigravityProvider;
pub(super) static ADAPTER: AntigravityProvider = AntigravityProvider;

impl ProviderLifecycleAdapter for AntigravityProvider {
    fn family_id(&self) -> &'static str {
        crate::agent_registry::ANTIGRAVITY_AGENT_ID
    }

    fn dependency_kind(&self) -> DependencyKind {
        DependencyKind::NativeCli
    }

    fn prepare<'a>(
        &'a self,
        command: &'a str,
        source: &'a AgentSource,
    ) -> BoxFuture<'a, Result<PreparedArtifact>> {
        Box::pin(async move {
            match crate::antigravity_acp::prepare(command, source).await? {
                Some((executable, launch_command)) => Ok(PreparedArtifact {
                    outcome: PreparationOutcome::Ready,
                    executable: Some(executable),
                    launch_command: Some(launch_command),
                }),
                None => Ok(PreparationOutcome::NotRequired.into()),
            }
        })
    }
}
