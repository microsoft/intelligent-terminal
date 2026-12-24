use super::BuiltinProvider;
use crate::{agent_check, agent_registry};

pub(super) static ADAPTER: BuiltinProvider = BuiltinProvider {
    host_lookup: Some(agent_check::find_host_claude_cli),
    ..BuiltinProvider::new(agent_registry::CLAUDE_AGENT_ID)
};
