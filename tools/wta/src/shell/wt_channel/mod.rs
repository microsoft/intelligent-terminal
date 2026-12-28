mod cli_channel;
mod read_worker;

#[cfg(test)]
pub(crate) use cli_channel::classify_wtcli_output;
#[cfg(test)]
pub(crate) use cli_channel::native_profile_resume_result;
pub(crate) use cli_channel::request_outcome_unknown;
pub(crate) use cli_channel::resolve_wtcli_path;
pub use cli_channel::spawn_wtcli_split_then_focus_with_callback;
pub use cli_channel::CliChannel;
pub(crate) use cli_channel::InvalidNativeResumeReceipt;
#[cfg(test)]
pub(crate) use cli_channel::WtcliOneShotError;

/// Channel for communicating with the Windows Terminal protocol server.
#[async_trait::async_trait]
pub trait WtChannel: Send + Sync {
    async fn request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value>;

    fn is_available(&self) -> bool;
}
