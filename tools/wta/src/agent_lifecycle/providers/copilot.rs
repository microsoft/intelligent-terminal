use super::{BuiltinProvider, InstallerKind};
use crate::agent_registry;

pub(super) static ADAPTER: BuiltinProvider = BuiltinProvider {
    host_installer: InstallerKind::CopilotCli,
    ..BuiltinProvider::new(agent_registry::COPILOT_AGENT_ID)
};
