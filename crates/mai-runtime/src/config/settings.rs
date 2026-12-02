//! 账号与角色设置的运行时读写入口。

use any_agent::model::{AgentModelConfig, ResolvedModelRoute};
use mai_protocol::{
    AgentConfigRequest, AgentConfigResponse, ProvidersConfigRequest, ProvidersResponse,
};

use crate::{AgentRuntime, Result};

use super::{accounts, projection, routes};

impl AgentRuntime {
    pub async fn agent_config(&self) -> Result<AgentConfigResponse> {
        Ok(role_config_response(&self.mai_config.read().await.models))
    }

    pub async fn update_agent_config(
        &self,
        request: AgentConfigRequest,
    ) -> Result<AgentConfigResponse> {
        let mut config = self.mai_config.write().await;
        let mut next = config.clone();
        routes::replace_role_routes(&mut next.models, &request)?;
        super::save(&self.deps.store, &next).await?;
        let response = role_config_response(&next.models);
        *config = next;
        Ok(response)
    }

    pub async fn providers_response(&self) -> Result<ProvidersResponse> {
        projection::providers_response_from_models(&self.mai_config.read().await.models)
    }

    pub async fn update_providers(
        &self,
        request: ProvidersConfigRequest,
    ) -> Result<ProvidersResponse> {
        let response = {
            let mut config = self.mai_config.write().await;
            let mut next = config.clone();
            next.models = accounts::replace_accounts(&config.models, request)?;
            let response = projection::providers_response_from_models(&next.models)?;
            super::save(&self.deps.store, &next).await?;
            *config = next;
            response
        };
        self.reconcile_active_mcp_runtimes().await?;
        Ok(response)
    }

    pub async fn resolve_provider_test_selection(
        &self,
        provider_id: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<ResolvedModelRoute> {
        let config = self.mai_config.read().await;
        accounts::resolve_provider_model(&config.models, provider_id, model, effort)
    }
}

fn role_config_response(models: &AgentModelConfig) -> AgentConfigResponse {
    let configured = routes::agent_config_from_models(models);
    let mut errors = Vec::new();
    let mut effective = |role| match routes::resolve_role(models, role) {
        Ok(route) => Some(routes::resolved_model_preference(&route)),
        Err(error) => {
            errors.push(error.to_string());
            None
        }
    };
    AgentConfigResponse {
        planner: configured.planner,
        explorer: configured.explorer,
        executor: configured.executor,
        reviewer: configured.reviewer,
        effective_planner: effective(mai_protocol::AgentRole::Planner),
        effective_explorer: effective(mai_protocol::AgentRole::Explorer),
        effective_executor: effective(mai_protocol::AgentRole::Executor),
        effective_reviewer: effective(mai_protocol::AgentRole::Reviewer),
        validation_error: match errors.is_empty() {
            true => None,
            false => Some(errors.join("\n")),
        },
    }
}
