//! 从 SDK 元数据显式投影公开字段。账号和模型请求配置始终留在运行边界。

use mai_protocol::{
    CredentialDescriptorDto, ModelCapabilitiesDto, ModelCatalogDescriptor, ModelDescriptor,
    ModelPriceTierDto, ModelPricingDto, ModelReasoningDescriptor, OutputTokenField,
    PROVIDER_CATALOG_SCHEMA_VERSION, ProviderAuthentication, ProviderCatalogSnapshot,
    ProviderPresetDescriptor, ProviderSearchCapabilitiesDescriptor,
    ProviderServiceCapabilitiesDescriptor, ProviderSummary, ProviderTransportProfile,
    ProvidersResponse, PublicProviderConfig,
};
use pl_model::config::{AccountAuthenticationMethod, AccountCatalogRegistry, AgentModelConfig};
use pl_model::model::CatalogModel;
use serde::Serialize;

use crate::{Result, RuntimeError};

use pl_model::model::{MaxTokensField, ModelType, ProtocolModel, ResponsesMaxTokensField};

pub fn provider_catalog_snapshot() -> Result<ProviderCatalogSnapshot> {
    let registry = AccountCatalogRegistry::builtin().map_err(|_| catalog_error())?;
    let snapshot = registry.snapshot().map_err(|_| catalog_error())?;
    let presets = snapshot
        .templates
        .into_iter()
        .map(|template| ProviderPresetDescriptor {
            id: template.id,
            display_name: template.display_name,
            description: template.description,
            base_url: template.base_url,
            credential: CredentialDescriptorDto {
                label: template.credential.label,
                env_var: template.credential.env_var,
            },
            model_catalog_id: template.model_catalog_id,
            suggested_model: template.suggested_model_id,
            icon_key: template.icon_key,
            protocol: template.protocol,
            supports_model_discovery: template.supports_model_discovery,
            service_capabilities: ProviderServiceCapabilitiesDescriptor {
                web_search: ProviderSearchCapabilitiesDescriptor {
                    hosted_responses: template.service_capabilities.web_search.hosted_responses,
                    hosted_dialect: template.service_capabilities.web_search.hosted_dialect,
                    standalone: template.service_capabilities.web_search.standalone,
                },
                prompt_cache_dialect: template.service_capabilities.prompt_cache_dialect,
                responses_programmatic_tool_calling: template
                    .service_capabilities
                    .responses_programmatic_tool_calling,
            },
        })
        .collect();
    let model_catalogs = registry
        .model_catalogs
        .into_iter()
        .map(|(id, catalog)| {
            let upstream = &snapshot.model_catalogs[id.as_str()];
            let models = catalog
                .models
                .iter()
                .zip(&upstream.models)
                .map(|(model, facts)| {
                    let selectable = facts.type_support.iter().any(|support| {
                        support.model_type == ModelType::Text && support.exclusions.is_empty()
                    });
                    describe_model(
                        model,
                        ModelCatalogFacts {
                            enabled: facts.enabled,
                            supports_text: selectable,
                            context_window: facts.context.context_window,
                        },
                    )
                })
                .collect::<Result<_>>()?;
            let id = id.to_string();
            Ok((id.clone(), ModelCatalogDescriptor { id, models }))
        })
        .collect::<Result<_>>()?;
    Ok(ProviderCatalogSnapshot {
        schema_version: PROVIDER_CATALOG_SCHEMA_VERSION,
        revision: format!(
            "mai-{PROVIDER_CATALOG_SCHEMA_VERSION}-{}",
            snapshot.revision
        ),
        presets,
        model_catalogs,
    })
}

pub fn providers_response_from_models(models: &AgentModelConfig) -> Result<ProvidersResponse> {
    let providers = models
        .accounts
        .iter()
        .map(|(id, account)| {
            let models = account
                .effective_catalog(None)
                .map_err(|_| catalog_error())?
                .iter()
                .map(|entry| {
                    let selectable = entry.type_support(ModelType::Text).exclusions.is_empty();
                    describe_model(
                        &entry.model,
                        ModelCatalogFacts {
                            enabled: entry.enabled,
                            supports_text: selectable,
                            context_window: entry.context.context_window,
                        },
                    )
                })
                .collect::<Result<_>>()?;
            let models_with_headers = account
                .catalog
                .models
                .iter()
                .filter(|(_, model)| {
                    model
                        .headers
                        .as_ref()
                        .is_some_and(|headers| !headers.is_empty())
                })
                .map(|(id, _)| id.clone())
                .collect();
            let authentication = match account.authentication {
                AccountAuthenticationMethod::ApiKey => ProviderAuthentication::ApiKey,
                AccountAuthenticationMethod::ChatGpt => ProviderAuthentication::ChatGpt,
            };
            Ok(ProviderSummary {
                id: id.to_string(),
                config: PublicProviderConfig {
                    preset: account.template_id().map(ToString::to_string),
                    name: account.name.clone(),
                    base_url: public_endpoint(&account.base_url),
                    protocol: account.protocol.to_string(),
                    authentication,
                },
                models,
                has_api_key: account.resolved_bearer_token().is_some(),
                has_bearer_token_env: account.bearer_token_env.is_some(),
                has_http_headers: account
                    .http_headers
                    .as_ref()
                    .is_some_and(|headers| !headers.is_empty()),
                models_with_headers,
            })
        })
        .collect::<Result<_>>()?;
    Ok(ProvidersResponse { providers })
}

struct ModelCatalogFacts {
    enabled: bool,
    supports_text: bool,
    context_window: Option<u64>,
}

fn describe_model(model: &CatalogModel, facts: ModelCatalogFacts) -> Result<ModelDescriptor> {
    let output_field = match &model.spec.binding.request.protocol {
        ProtocolModel::Responses(options) => Some(match options.max_tokens_field {
            ResponsesMaxTokensField::Omit => OutputTokenField::Omit,
            ResponsesMaxTokensField::MaxOutputTokens => OutputTokenField::MaxOutputTokens,
            ResponsesMaxTokensField::MaxCompletionTokens => OutputTokenField::MaxCompletionTokens,
            ResponsesMaxTokensField::MaxTokens => OutputTokenField::MaxTokens,
        }),
        ProtocolModel::ChatCompletions(options) => Some(match options.max_tokens_field {
            MaxTokensField::MaxCompletionTokens => OutputTokenField::MaxCompletionTokens,
            MaxTokensField::MaxTokens => OutputTokenField::MaxTokens,
        }),
        ProtocolModel::GeminiGenerateContent(_) => None,
    };
    let caps = &model.spec.capabilities;
    Ok(ModelDescriptor {
        id: model.spec.metadata.model_id.clone(),
        display_name: if model.spec.metadata.display_name.is_empty() {
            model.spec.metadata.model_id.clone()
        } else {
            model.spec.metadata.display_name.clone()
        },
        description: model.spec.metadata.description.clone(),
        context_window: facts.context_window,
        max_context_window: model.spec.metadata.max_context_window,
        max_output_tokens: model.spec.max_output_tokens,
        transport: transport_profile(model),
        max_output_token_field: output_field,
        capabilities: ModelCapabilitiesDto {
            input: caps
                .input
                .iter()
                .map(|input| wire_label(input.modality))
                .collect::<Result<_>>()?,
            output: caps
                .output
                .iter()
                .copied()
                .map(wire_label)
                .collect::<Result<_>>()?,
            streaming: caps.streaming,
            temperature: caps.temperature,
            reasoning: caps.reasoning,
            web_search: caps.web_search,
            function_calling: caps.tools.function_calling,
            parallel_tool_calls: model
                .spec
                .metadata
                .supports_parallel_tool_calls
                .unwrap_or_default(),
            custom_tools: caps.tools.custom_tools,
            freeform_tools: caps.tools.freeform_tools,
        },
        reasoning: model
            .effort_parameter()
            .map(|parameter| ModelReasoningDescriptor {
                default: model.default_effort(),
                label: parameter.label.clone(),
                candidates: parameter.candidates.clone(),
            }),
        enabled: facts.enabled,
        selectable_for_text: facts.enabled && facts.supports_text,
        pricing: model
            .rates
            .account_pricing_source
            .as_ref()
            .and_then(|source| model.rates.pricing.catalog_pricing(source).ok().flatten())
            .and_then(|pricing| {
                Some(ModelPricingDto {
                    currency: pricing.currency.to_string(),
                    tiers: pricing
                        .tiers
                        .into_iter()
                        .map(|tier| {
                            Some(ModelPriceTierDto {
                                label: tier.label,
                                input_per_mtok: tier.input_per_mtok.to_string().parse().ok()?,
                                output_per_mtok: tier.output_per_mtok.to_string().parse().ok()?,
                                cache_read_per_mtok: tier
                                    .cache_read_per_mtok
                                    .and_then(|rate| rate.to_string().parse().ok()),
                                cache_write_per_mtok: tier
                                    .cache_write_per_mtok
                                    .and_then(|rate| rate.to_string().parse().ok()),
                            })
                        })
                        .collect::<Option<Vec<_>>>()?,
                    source: pricing.source,
                    verified_at: pricing.verified_at,
                })
            }),
    })
}

fn wire_label(value: impl Serialize) -> Result<String> {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(catalog_error)
}

pub fn transport_profile(model: &CatalogModel) -> ProviderTransportProfile {
    let transport = &model.spec.binding.transport();
    ProviderTransportProfile {
        protocol: transport.protocol.label().into(),
        supported_connection_modes: transport
            .supported_connection_modes
            .iter()
            .map(|mode| mode.label().into())
            .collect(),
        default_connection_mode: transport.default_connection_mode.label().into(),
    }
}

pub fn public_endpoint(value: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(value) else {
        return String::new();
    };
    if !matches!(url.scheme(), "http" | "https") {
        return String::new();
    }
    if url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
    {
        return value.to_owned();
    }
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

fn catalog_error() -> RuntimeError {
    RuntimeError::InvalidInput("SDK model catalog is unavailable or invalid".into())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn canonical_catalog_revision_is_stable_and_includes_sdk_output_token_policy() {
        let snapshot = provider_catalog_snapshot().unwrap();
        assert_eq!(provider_catalog_snapshot().unwrap(), snapshot);
        assert_eq!(snapshot.schema_version, PROVIDER_CATALOG_SCHEMA_VERSION);
        assert!(
            snapshot
                .presets
                .iter()
                .any(|preset| preset.id == "mimo-api")
        );
        assert!(
            snapshot.model_catalogs["openai"]
                .models
                .iter()
                .any(|model| {
                    model.transport.protocol == "responses"
                        && model.max_output_token_field == Some(OutputTokenField::Omit)
                })
        );
    }
}
