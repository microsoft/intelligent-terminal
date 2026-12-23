use super::BuiltinProvider;
use crate::{agent_check, agent_registry};

pub(super) static ADAPTER: BuiltinProvider = BuiltinProvider {
    host_lookup: Some(agent_check::find_host_opencode_cli),
    ..BuiltinProvider::new(agent_registry::OPENCODE_AGENT_ID)
};
