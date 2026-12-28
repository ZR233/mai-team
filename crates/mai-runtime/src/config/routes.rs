use mai_protocol::{
    AgentConfigRequest, AgentModelPreference, AgentRole, ResolvedAgentModelPreference,
};
use pl_model::config::{
    AccountId, AgentModelConfig, AgentRoleId, ModelRouteAvailability, ModelRouteConfig,
    ReasoningEffort, ResolvedModelRoute,
};

use crate::{Result, RuntimeError};

use super::projection::transport_profile;

pub(super) const REQUIRED_ROLES: [AgentRole; 4] = [
    AgentRole::Planner,
    AgentRole::Explorer,
    AgentRole::Executor,
    AgentRole::Reviewer,
];

pub fn route_config(preference: &AgentModelPreference) -> Result<ModelRouteConfig> {
    Ok(ModelRouteConfig {
        account_id: AccountId::new(&preference.provider)
            .map_err(|_| RuntimeError::InvalidInput("Invalid account ID".into()))?,
        model_id: preference.model.clone(),
        effort: preference.effort.as_deref().map(ReasoningEffort::new),
    })
}

pub fn replace_role_routes(
    models: &mut AgentModelConfig,
    request: &AgentConfigRequest,
) -> Result<()> {
    let mut routes = models.routes.clone();
    for (role, requested) in REQUIRED_ROLES.into_iter().zip([
        &request.planner,
        &request.explorer,
        &request.executor,
        &request.reviewer,
    ]) {
        let role_id = role_id(role);
        let route =
            route_config(requested.as_ref().ok_or_else(|| {
                RuntimeError::InvalidInput(format!("Missing `{role}` model route"))
            })?)?;
        if routes.get(&role_id) != Some(&route) {
            check_available(models, &role_id, &route)?;
            routes.insert(role_id, route);
        }
    }
    models.routes = routes;
    Ok(())
}

pub fn agent_config_from_models(models: &AgentModelConfig) -> AgentConfigRequest {
    let route = |role| {
        models
            .routes
            .get(&role_id(role))
            .map(|route| AgentModelPreference {
                provider: route.account_id.to_string(),
                model: route.model_id.clone(),
                effort: route
                    .effort
                    .as_ref()
                    .map(|effort| effort.as_str().to_owned()),
            })
    };
    AgentConfigRequest {
        planner: route(AgentRole::Planner),
        explorer: route(AgentRole::Explorer),
        executor: route(AgentRole::Executor),
        reviewer: route(AgentRole::Reviewer),
    }
}

pub fn resolve_role(models: &AgentModelConfig, role: AgentRole) -> Result<ResolvedModelRoute> {
    let role = role_id(role);
    let route = models
        .routes
        .get(&role)
        .ok_or_else(|| RuntimeError::InvalidInput(format!("Missing `{role}` model route")))?;
    resolve_selection(models, role, route)
}

pub fn resolve_selection(
    models: &AgentModelConfig,
    role: AgentRoleId,
    route: &ModelRouteConfig,
) -> Result<ResolvedModelRoute> {
    check_available(models, &role, route)?;
    let mut resolved = models.resolve_route(role, route).map_err(|_| {
        RuntimeError::InvalidInput("SDK could not resolve the selected account route".into())
    })?;
    // 目录记录供应商能力，执行时不把它转换为本次生成的请求预算。
    resolved.model.spec.max_output_tokens = None;
    Ok(resolved)
}

fn check_available(
    models: &AgentModelConfig,
    role: &AgentRoleId,
    route: &ModelRouteConfig,
) -> Result<()> {
    let availability = models.route_availability(route).map_err(|_| {
        RuntimeError::InvalidInput(format!("Invalid account or model declaration for `{role}`"))
    })?;
    let reason = match availability {
        ModelRouteAvailability::Available => return Ok(()),
        ModelRouteAvailability::AccountDisabled { .. } => "the account is disabled",
        ModelRouteAvailability::ModelUnavailable { .. } => "the model is absent from the catalog",
        ModelRouteAvailability::ModelDisabled { .. } => "the model is disabled",
        ModelRouteAvailability::TypeUnsupported { .. } => "the model cannot run text requests",
        ModelRouteAvailability::EffortUnavailable { .. } => "the reasoning effort is unavailable",
        ModelRouteAvailability::ConnectionUnavailable { .. } => {
            "the connection mode is unavailable"
        }
    };
    Err(RuntimeError::InvalidInput(format!(
        "Role `{role}` cannot run: {reason}"
    )))
}

pub fn resolved_model_preference(route: &ResolvedModelRoute) -> ResolvedAgentModelPreference {
    ResolvedAgentModelPreference {
        provider_id: route.account_id.to_string(),
        provider_name: route.endpoint.name.clone(),
        transport: transport_profile(&route.model),
        model: route.model.spec.metadata.model_id.clone(),
        model_name: if route.model.spec.metadata.display_name.is_empty() {
            route.model.spec.metadata.model_id.clone()
        } else {
            route.model.spec.metadata.display_name.clone()
        },
        reasoning_effort: route
            .effort
            .as_ref()
            .map(|effort| effort.as_str().to_owned()),
        context_tokens: route.context.context_window,
        max_context_tokens: route.model.spec.metadata.max_context_window,
        output_tokens: route.model.spec.max_output_tokens,
    }
}

pub(super) fn role_id(role: AgentRole) -> AgentRoleId {
    AgentRoleId::new(role.to_string()).expect("Mai 角色 ID 有效")
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::config::MaiConfig;

    #[test]
    fn catalog_output_capacity_is_not_a_request_budget() {
        let models = MaiConfig::default().models;
        let role = role_id(AgentRole::Reviewer);
        let route = models.resolve(&role).unwrap();
        assert!(route.model.spec.max_output_tokens.is_some());
        let resolved = resolve_role(&models, AgentRole::Reviewer).unwrap();
        assert_eq!(
            (
                resolved.model.spec.max_output_tokens,
                resolved.context.context_window
            ),
            (None, route.context.context_window)
        );
    }

    #[test]
    fn replacing_role_routes_is_atomic_and_retains_auxiliary_routes() {
        let mut models = MaiConfig::default().models;
        let account = models.accounts.values().next().unwrap().clone();
        let second = AccountId::new("second").unwrap();
        models.accounts.insert(second.clone(), account);
        let auxiliary = AgentRoleId::new("auxiliary").unwrap();
        let original_planner = models.routes[&role_id(AgentRole::Planner)].clone();
        models
            .routes
            .insert(auxiliary.clone(), original_planner.clone());
        let initial = models.routes.clone();

        let mut request = agent_config_from_models(&models);
        request.planner.as_mut().unwrap().provider = second.to_string();
        let valid_request = request.clone();
        request.reviewer.as_mut().unwrap().model.clear();
        assert!(replace_role_routes(&mut models, &request).is_err());
        assert_eq!(models.routes, initial);

        replace_role_routes(&mut models, &valid_request).unwrap();
        assert_eq!(models.routes[&auxiliary], original_planner);
        assert_eq!(
            models.routes[&role_id(AgentRole::Planner)].account_id,
            second
        );
    }
}
