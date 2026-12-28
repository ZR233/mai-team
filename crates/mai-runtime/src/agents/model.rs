use pl_model::config::ResolvedModelRoute;
use pl_model::model::{
    MissingCandidatePolicy, ModelParameterCandidateError, ModelParameterCandidateRequest,
};

use crate::{Result, RuntimeError};

pub(crate) fn normalize_reasoning_effort(
    route: &ResolvedModelRoute,
    effort: Option<&str>,
) -> Result<Option<String>> {
    let effort = effort.or_else(|| route.effort.as_ref().map(|value| value.as_str()));
    let model = &route.model;
    let Some(parameter) = model.effort_parameter() else {
        return Ok(None);
    };
    parameter
        .resolve_candidate(ModelParameterCandidateRequest {
            requested: effort,
            default_candidate: None,
            missing: MissingCandidatePolicy::UseDefault,
            disabled_values: &["none"],
        })
        .map_err(|error| match error {
            ModelParameterCandidateError::UnsupportedCandidate { candidate, .. } => {
                RuntimeError::InvalidInput(format!(
                    "reasoning effort `{candidate}` is not supported by model `{}`",
                    model.spec.metadata.model_id
                ))
            }
        })
}
