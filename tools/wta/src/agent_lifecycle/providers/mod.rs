mod antigravity;
mod claude;
mod codex;
mod copilot;
mod gemini;
mod opencode;

use std::ffi::OsStr;

use anyhow::Result;
use futures::future::BoxFuture;

use crate::agent_check;
use crate::agent_registry;
use crate::agent_source::AgentSource;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DependencyKind {
    NativeCli,
    NpmAdapterAtLaunch,
}

impl DependencyKind {
    pub(crate) fn prerequisite(self) -> Option<&'static str> {
        match self {
            Self::NativeCli => None,
            Self::NpmAdapterAtLaunch => Some("npx"),
        }
    }

    pub(crate) fn availability(
        self,
        cli_path: Option<String>,
        prerequisite_found: bool,
    ) -> AgentAvailability {
        let native_cli_found = cli_path.is_some();
        let requires_npx = self.prerequisite().is_some();
        AgentAvailability {
            cli_path,
            native_cli_found,
            launch_ready: native_cli_found && (!requires_npx || prerequisite_found),
            requires_npx,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentAvailability {
    pub(crate) cli_path: Option<String>,
    pub(crate) native_cli_found: bool,
    pub(crate) launch_ready: bool,
    pub(crate) requires_npx: bool,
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

    fn normalize_delegate_command(&self, _tokens: &[String]) -> Option<String> {
        None
    }

    fn is_wsl_delegate_alias(&self, _executable: &str) -> bool {
        false
    }

    fn find_host_cli(&self, path: &OsStr) -> Option<String> {
        agent_check::find_host_path_cli(self.family_id(), path)
    }

    fn find_wsl_cli<'a>(&'a self, distro: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            let executable = agent_registry::lookup_profile_by_id(self.family_id()).cli_executable;
            Ok(agent_check::find_wsl_exe(distro, executable).await)
        })
    }

    fn dependency_kind(&self, source: &AgentSource) -> DependencyKind {
        if agent_registry::lookup_profile_by_id(self.family_id())
            .acp_command_override(source)
            .starts_with("npx ")
        {
            DependencyKind::NpmAdapterAtLaunch
        } else {
            DependencyKind::NativeCli
        }
    }

    fn installer_kind(&self, _source: &AgentSource) -> InstallerKind {
        InstallerKind::Manual
    }

    fn prepare<'a>(
        &'a self,
        _command: &'a str,
        source: &'a AgentSource,
    ) -> BoxFuture<'a, Result<PreparedArtifact>> {
        Box::pin(async move {
            Ok(match self.dependency_kind(source) {
                DependencyKind::NativeCli => PreparationOutcome::NotRequired,
                DependencyKind::NpmAdapterAtLaunch => PreparationOutcome::DeferredToLaunch,
            }
            .into())
        })
    }
}

pub(super) struct BuiltinProvider {
    id: &'static str,
    host_lookup: Option<fn(&OsStr) -> Option<String>>,
    host_installer: InstallerKind,
}

impl BuiltinProvider {
    const fn new(id: &'static str) -> Self {
        Self {
            id,
            host_lookup: None,
            host_installer: InstallerKind::Manual,
        }
    }
}

impl ProviderLifecycleAdapter for BuiltinProvider {
    fn family_id(&self) -> &'static str {
        self.id
    }

    fn find_host_cli(&self, path: &OsStr) -> Option<String> {
        match self.host_lookup {
            Some(lookup) => lookup(path),
            None => agent_check::find_host_path_cli(self.id, path),
        }
    }

    fn installer_kind(&self, source: &AgentSource) -> InstallerKind {
        match source {
            AgentSource::Host => self.host_installer,
            AgentSource::Wsl { .. } => InstallerKind::Manual,
        }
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

pub(crate) fn lookup_exact(agent_id: &str) -> Option<&'static dyn ProviderLifecycleAdapter> {
    lookup(agent_id).filter(|provider| provider.family_id() == agent_id)
}

pub(crate) fn installer_for(agent_id: &str, source: &AgentSource) -> InstallerKind {
    lookup(agent_id).map_or(InstallerKind::Manual, |provider| {
        provider.installer_kind(source)
    })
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
            for source in [
                AgentSource::Host,
                AgentSource::Wsl {
                    distro: "Ubuntu".into(),
                },
            ] {
                let command =
                    agent_registry::build_acp_command_for_source(profile.id, None, &source);
                assert_eq!(
                    provider.dependency_kind(&source).prerequisite() == Some("npx"),
                    command.starts_with("npx "),
                    "{} {source} prerequisites must match its launch command",
                    profile.id
                );
            }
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
            let expected = if matches!(profile.id, "claude" | "codex") {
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
