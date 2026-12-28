//! 从已经冻结的产品账号和模型选择解析 SDK 路由。

use mai_protocol::{AgentModelPreference, AgentSummary};
use pl_model::config::{AgentModelConfig, AgentRoleId, ResolvedModelRoute};

use crate::{Result, config};

pub(crate) fn resolve_agent_route(
    models: &AgentModelConfig,
    summary: &AgentSummary,
) -> Result<ResolvedModelRoute> {
    let route = config::route_config(&AgentModelPreference {
        provider: summary.provider_id.clone(),
        model: summary.model.clone(),
        effort: summary.reasoning_effort.clone(),
    })?;
    let role = AgentRoleId::new(summary.role.unwrap_or_default().to_string())?;
    config::resolve_selection(models, role, &route)
}
