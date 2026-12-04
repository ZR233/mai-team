use std::sync::Arc;

use mai_protocol::*;

mod smoke;
pub(crate) use smoke::ProviderTestResult;

pub(crate) struct ProviderService {
    runtime: Arc<mai_runtime::AgentRuntime>,
}

impl ProviderService {
    pub(crate) fn new(runtime: Arc<mai_runtime::AgentRuntime>) -> Self {
        Self { runtime }
    }

    pub(crate) async fn providers_response(
        &self,
    ) -> Result<ProvidersResponse, mai_runtime::RuntimeError> {
        self.runtime.providers_response().await
    }

    pub(crate) async fn save_providers(
        &self,
        request: ProvidersConfigRequest,
    ) -> Result<ProvidersResponse, mai_runtime::RuntimeError> {
        self.runtime.update_providers(request).await
    }

    pub(crate) async fn web_search(
        &self,
    ) -> Result<WebSearchSettingsResponse, mai_runtime::RuntimeError> {
        self.runtime.web_search_settings().await
    }

    pub(crate) async fn save_web_search(
        &self,
        request: WebSearchSettings,
    ) -> Result<WebSearchSettingsResponse, mai_runtime::RuntimeError> {
        self.runtime.update_web_search_settings(request).await
    }

    pub(crate) async fn mcp_servers(
        &self,
    ) -> Result<McpServersResponse, mai_runtime::RuntimeError> {
        self.runtime.mcp_servers_response().await
    }

    pub(crate) async fn save_mcp_servers(
        &self,
        request: McpServersConfigRequest,
    ) -> Result<McpServersResponse, mai_runtime::RuntimeError> {
        self.runtime.update_mcp_servers(request).await
    }

    pub(crate) async fn save_builtin_mcp_servers(
        &self,
        request: BuiltinMcpServersRequest,
    ) -> Result<McpServersResponse, mai_runtime::RuntimeError> {
        self.runtime.update_builtin_mcp_servers(request).await
    }

    pub(crate) async fn recheck_mcp_servers(
        &self,
    ) -> Result<McpServersResponse, mai_runtime::RuntimeError> {
        self.runtime.recheck_mcp_servers().await
    }

    pub(crate) async fn test_provider(
        &self,
        provider_id: &str,
        request: ProviderTestRequest,
    ) -> ProviderTestResult {
        smoke::run_provider_test(&self.runtime, provider_id, request).await
    }
}

#[cfg(test)]
mod tests {
    use mai_protocol::{MaiProductEventEnvelope, MaiProductEventKind};
    use pretty_assertions::assert_eq;

    #[tokio::test]
    async fn product_event_replay_returns_events_after_sequence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = mai_store::MaiStore::open_with_config_path(
            dir.path().join("server.sqlite3"),
            dir.path().join("config.toml"),
        )
        .await
        .expect("open store");
        for sequence in 1..=3 {
            store
                .append_product_event(&MaiProductEventEnvelope {
                    sequence,
                    timestamp: mai_protocol::now(),
                    kind: MaiProductEventKind::OperationFailed {
                        scope: "test".to_string(),
                        agent_id: None,
                        message: format!("event {sequence}"),
                    },
                })
                .await
                .expect("append event");
        }

        let replay = store.product_events_after(1, 10).await.expect("replay");
        assert_eq!(
            replay
                .iter()
                .map(|event| event.sequence)
                .collect::<Vec<_>>(),
            vec![2, 3]
        );
    }
}
