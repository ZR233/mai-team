use mai_protocol::{AgentConfigRequest, AgentRole};
use pl_model::config::{
    AgentModelConfig, AgentRoleId, ModelRouteAvailability, ModelRouteConfig, ResolvedModelRoute,
};

use crate::{Result, RuntimeError, agent_role_label, role_preference};

pub(super) const ROLES: [AgentRole; 4] = [
    AgentRole::Planner,
    AgentRole::Explorer,
    AgentRole::Executor,
    AgentRole::Reviewer,
];

pub fn replace_role_routes(
    models: &mut AgentModelConfig,
    request: &AgentConfigRequest,
) -> Result<()> {
    for role in ROLES {
        let role_id = AgentRoleId::new(agent_role_label(role))?;
        let route = role_preference(request, role)
            .ok_or_else(|| RuntimeError::InvalidInput(format!("missing `{role}` model route")))?;
        if models.routes.get(&role_id) != Some(route) {
            resolve_selection(models, role_id.clone(), route)?;
            models.routes.insert(role_id, route.clone());
        }
    }
    Ok(())
}

pub fn agent_config_from_models(models: &AgentModelConfig) -> AgentConfigRequest {
    let route = |role| {
        let id = AgentRoleId::new(agent_role_label(role)).expect("static role id is valid");
        models.routes.get(&id).cloned()
    };
    AgentConfigRequest {
        planner: route(AgentRole::Planner),
        explorer: route(AgentRole::Explorer),
        executor: route(AgentRole::Executor),
        reviewer: route(AgentRole::Reviewer),
    }
}

pub fn resolve_role(models: &AgentModelConfig, role: AgentRoleId) -> Result<ResolvedModelRoute> {
    let selector = models
        .routes
        .get(&role)
        .ok_or_else(|| RuntimeError::InvalidInput(format!("missing `{role}` model route")))?;
    resolve_selection(models, role, selector)
}

pub fn resolve_selection(
    models: &AgentModelConfig,
    role: AgentRoleId,
    selector: &ModelRouteConfig,
) -> Result<ResolvedModelRoute> {
    let unavailable = match models.route_availability(selector)? {
        ModelRouteAvailability::Available => {
            let route = models.resolve_route(role, selector)?;
            super::accounts::require_account_session(models, &route)?;
            return Ok(route);
        }
        ModelRouteAvailability::ModelUnavailable { .. } => "the model is no longer in the catalog",
        ModelRouteAvailability::ModelDisabled { .. } => "the model is disabled",
        ModelRouteAvailability::TypeUnsupported { .. } => "the model cannot run text requests",
        ModelRouteAvailability::EffortUnavailable { .. } => "the reasoning effort is unavailable",
        ModelRouteAvailability::ConnectionUnavailable { .. } => {
            "the connection mode is unavailable"
        }
    };
    Err(RuntimeError::InvalidInput(format!(
        "role `{role}` cannot use `{}/{}`: {unavailable}",
        selector.account_id, selector.model_id
    )))
}
