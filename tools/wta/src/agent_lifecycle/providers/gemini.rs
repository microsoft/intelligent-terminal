use super::BuiltinProvider;
use crate::agent_registry;

pub(super) static ADAPTER: BuiltinProvider = BuiltinProvider::new(agent_registry::GEMINI_AGENT_ID);
