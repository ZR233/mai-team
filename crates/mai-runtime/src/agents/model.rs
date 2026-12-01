use mai_protocol::ResolvedAgentModelPreference;
use pl_model::config::{ModelRouteConfig, ResolvedModelRoute};

use crate::ResolvedAgentModel;

pub(crate) fn resolved_agent_model(selection: ResolvedModelRoute) -> ResolvedAgentModel {
    let effective = ResolvedAgentModelPreference {
        account_id: selection.account_id.to_string(),
        account_name: selection.endpoint.name,
        transport: selection.model.extra.binding.transport,
        model: selection.model.base.slug.clone(),
        model_name: selection.model.base.display_name,
        reasoning_effort: selection
            .effort
            .as_ref()
            .map(|effort| effort.as_str().to_owned()),
        context_tokens: selection.context.context_window,
        max_context_tokens: selection.model.base.max_context_window,
        output_tokens: selection.model.extra.max_output_tokens,
    };
    ResolvedAgentModel {
        preference: ModelRouteConfig {
            account_id: selection.account_id,
            model_id: selection.model.base.slug,
            effort: selection.effort,
        },
        effective,
    }
}
