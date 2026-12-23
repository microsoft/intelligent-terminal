mod antigravity;
mod claude;
mod codex;
mod copilot;
mod gemini;
mod opencode;

use anyhow::Result;
use futures::future::BoxFuture;

use crate::agent_source::AgentSource;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DependencyKind {
    NativeCli,
    NpmAdapter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreparationOutcome {
    NotRequired,
    DeferredToLaunch,
    Ready,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreparedArtifact {
    pub outcome: PreparationOutcome,
    pub executable: Option<String>,
    pub launch_command: Option<String>,
}

impl From<PreparationOutcome> for PreparedArtifact {
    fn from(outcome: PreparationOutcome) -> Self {
        Self {
            outcome,
            executable: None,
            launch_command: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstallerKind {
    Manual,
    CopilotCli,
}

pub(crate) trait ProviderLifecycleAdapter: Sync {
    fn family_id(&self) -> &'static str;
    fn dependency_kind(&self) -> DependencyKind;
    fn installer_kind(&self) -> InstallerKind {
        InstallerKind::Manual
    }
    fn prepare<'a>(
        &'a self,
        _command: &'a str,
        _source: &'a AgentSource,
    ) -> BoxFuture<'a, Result<PreparedArtifact>> {
        Box::pin(async move {
            Ok(match self.dependency_kind() {
                DependencyKind::NativeCli => PreparationOutcome::NotRequired,
                DependencyKind::NpmAdapter => PreparationOutcome::DeferredToLaunch,
            }
            .into())
        })
    }
}

pub(super) struct NativeProvider {
    pub id: &'static str,
    pub installer: InstallerKind,
}

impl ProviderLifecycleAdapter for NativeProvider {
    fn family_id(&self) -> &'static str {
        self.id
    }

    fn dependency_kind(&self) -> DependencyKind {
        if crate::agent_registry::lookup_profile_by_id(self.id)
            .acp_launch_command
            .starts_with("npx ")
        {
            DependencyKind::NpmAdapter
        } else {
            DependencyKind::NativeCli
        }
    }

    fn installer_kind(&self) -> InstallerKind {
        self.installer
    }
}

static PROVIDERS: [&dyn ProviderLifecycleAdapter; 6] = [
    &copilot::ADAPTER,
    &claude::ADAPTER,
    &codex::ADAPTER,
    &gemini::ADAPTER,
    &opencode::ADAPTER,
    &antigravity::ADAPTER,
];

pub(crate) fn lookup(agent_id: &str) -> Option<&'static dyn ProviderLifecycleAdapter> {
    PROVIDERS
        .iter()
        .copied()
        .find(|provider| provider.family_id().eq_ignore_ascii_case(agent_id))
}

pub(crate) async fn prepare(
    command: &str,
    agent_id: Option<&str>,
    source: &AgentSource,
) -> Result<PreparedArtifact> {
    let id = agent_id.unwrap_or_else(|| crate::agent_registry::resolve_agent_id_from_cmd(command));
    match lookup(id) {
        Some(provider) => provider.prepare(command, source).await,
        None => Ok(PreparationOutcome::NotRequired.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_adapters_cover_the_registry_without_owning_custom_commands() {
        for profile in crate::agent_registry::KNOWN_AGENTS {
            let provider = lookup(profile.id).expect("every built-in has a lifecycle adapter");
            assert_eq!(provider.family_id(), profile.id);
            assert_eq!(
                provider.dependency_kind() == DependencyKind::NpmAdapter,
                profile.acp_launch_command.starts_with("npx ")
            );
        }
        assert_eq!(PROVIDERS.len(), crate::agent_registry::KNOWN_AGENTS.len());
        assert!(lookup("custom:antigravity").is_none());
        assert!(lookup("unknown").is_none());
    }

    #[tokio::test]
    async fn native_and_adapter_preparation_preserve_the_existing_launch_contracts() {
        for profile in crate::agent_registry::KNOWN_AGENTS {
            if profile.id == crate::agent_registry::ANTIGRAVITY_AGENT_ID {
                continue;
            }
            let expected = if profile.acp_launch_command.starts_with("npx ") {
                PreparationOutcome::DeferredToLaunch
            } else {
                PreparationOutcome::NotRequired
            };
            for source in [
                AgentSource::Host,
                AgentSource::Wsl {
                    distro: "Ubuntu".into(),
                },
            ] {
                let command =
                    crate::agent_registry::build_acp_command_for_source(profile.id, None, &source);
                let artifact = prepare(&command, Some(profile.id), &source).await.unwrap();
                assert_eq!(artifact.outcome, expected);
                assert!(
                    artifact.launch_command.is_none(),
                    "{} {source} must launch its original command",
                    profile.id
                );
            }
        }
        for (command, source) in [
            ("agy.exe acp --process-per-session", AgentSource::Host),
            (
                "antigravity acp --process-per-session",
                AgentSource::Wsl {
                    distro: "Ubuntu".into(),
                },
            ),
        ] {
            let artifact = prepare(command, Some("custom:antigravity"), &source)
                .await
                .unwrap();
            assert_eq!(artifact.outcome, PreparationOutcome::NotRequired);
            assert!(
                artifact.launch_command.is_none(),
                "an explicit custom command must not be rewritten"
            );
        }
        assert_eq!(
            crate::agent_registry::resolve_agent_id_from_cmd("agy acp"),
            crate::agent_registry::ANTIGRAVITY_AGENT_ID
        );
        for source in [
            AgentSource::Host,
            AgentSource::Wsl {
                distro: "Ubuntu".into(),
            },
        ] {
            let artifact = prepare("agy acp", None, &source).await.unwrap();
            assert_eq!(artifact.outcome, PreparationOutcome::NotRequired);
            assert!(artifact.launch_command.is_none(), "bare agy is user-owned");
        }
    }
}
