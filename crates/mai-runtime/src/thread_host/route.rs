//! 从 mai 产品事实解析一个 Thread 的唯一模型路由。
//!
//! 每个产品 Agent 创建时冻结账号、模型和推理强度。装配入口消费 PL 解析出的路由或不可用原因。

use mai_protocol::AgentSummary;
use pl_model::config::{
    AccountId, AgentModelConfig, AgentRoleId, ModelRouteConfig, ReasoningEffort, ResolvedModelRoute,
};

/// 一个产品 Thread 的模型路由解析结果。
#[derive(Debug)]
pub(crate) enum ProductRoute {
    /// 当前配置下可以建立模型会话。
    Available(Box<ResolvedModelRoute>),
    /// 该 Agent 冻结的账号模型在当前配置中不可用。
    Unavailable {
        account_id: String,
        model: String,
        reason: String,
    },
}

/// 解析一个产品 Agent 的模型路由。
///
/// 使用 [`AgentSummary`] 冻结的选择，通过 PL 解析当前账号和模型声明。
pub(crate) fn resolve_agent_route(
    models: &AgentModelConfig,
    summary: &AgentSummary,
) -> ProductRoute {
    let unavailable = |reason: String| ProductRoute::Unavailable {
        account_id: summary.provider_id.clone(),
        model: summary.model.clone(),
        reason,
    };

    let role = summary.role.unwrap_or_default();
    let role_id = match AgentRoleId::new(role.to_string()) {
        Ok(role_id) => role_id,
        Err(error) => return unavailable(error.to_string()),
    };
    let account_id = match AccountId::new(summary.provider_id.clone()) {
        Ok(account_id) => account_id,
        Err(error) => return unavailable(error.to_string()),
    };

    let selector = ModelRouteConfig {
        account_id,
        model_id: summary.model.clone(),
        effort: summary.reasoning_effort.clone().map(ReasoningEffort::new),
    };
    match crate::config::resolve_selection(models, role_id, &selector) {
        Ok(route) => ProductRoute::Available(Box::new(route)),
        Err(error) => unavailable(error.to_string()),
    }
}
