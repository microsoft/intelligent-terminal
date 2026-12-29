#[derive(Debug)]
pub(crate) struct MasterConfig {
    pub(crate) agent: String,
    pub(crate) agent_id: Option<String>,
    pub(crate) allowed_agent_ids: Vec<String>,
    pub(crate) session_management_enabled: bool,
}

pub(crate) fn parse_custom_acp_agent_catalog(
    catalog: serde_json::Value,
) -> anyhow::Result<std::collections::HashMap<String, String>> {
    let commands: std::collections::HashMap<String, String> = serde_json::from_value(catalog)
        .map_err(|_| anyhow::anyhow!("custom agent commands must be a JSON object of strings"))?;
    let mut normalized = std::collections::HashMap::new();
    for (id, command) in commands {
        if !id
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("custom:"))
            || !id.get(7..).is_some_and(|name| {
                !name.is_empty() && name.trim() == name && !id.chars().any(char::is_control)
            })
            || command.trim().is_empty()
            || command.contains('\0')
        {
            anyhow::bail!("invalid custom agent identity or command");
        }
        if normalized
            .insert(crate::agent_registry::canonical_agent_id(&id), command)
            .is_some()
        {
            anyhow::bail!("duplicate custom agent identity");
        }
    }
    Ok(normalized)
}
