//! 从 SDK 元数据显式投影公开字段。账号和模型请求配置始终留在运行边界。

use any_agent::model::{
    AccountAuthenticationMethod, AccountCatalogRegistry, AgentModelConfig, ModelDefinition,
};
use mai_protocol::{
    CredentialDescriptorDto, ModelCapabilitiesDto, ModelCatalogDescriptor, ModelDescriptor,
    ModelPriceTierDto, ModelPricingDto, ModelReasoningDescriptor, OutputTokenField,
    PROVIDER_CATALOG_SCHEMA_VERSION, ProviderAuthentication, ProviderCatalogSnapshot,
    ProviderPresetDescriptor, ProviderSearchCapabilitiesDescriptor,
    ProviderServiceCapabilitiesDescriptor, ProviderSummary, ProviderTransportProfile,
    ProvidersResponse, PublicProviderConfig,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Result, RuntimeError};

// ModelType 由调用点推断，避免引用 SDK 的内部实现 crate。
macro_rules! text_model_type {
    () => {
        serde_json::from_value(serde_json::json!("text")).expect("SDK 支持文本目录类型")
    };
}
pub(super) use text_model_type;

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
                        support.model_type == text_model_type!() && support.exclusions.is_empty()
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
                    let selectable = entry.type_support(text_model_type!()).exclusions.is_empty();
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
                .model_overrides()
                .iter()
                .filter(|model| {
                    model
                        .extra
                        .get("binding")
                        .and_then(|binding| binding.pointer("/request/headers"))
                        .and_then(Value::as_object)
                        .is_some_and(|headers| !headers.is_empty())
                })
                .map(|model| model.base.slug.clone())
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

fn describe_model(model: &ModelDefinition, facts: ModelCatalogFacts) -> Result<ModelDescriptor> {
    // SDK 公开 ModelDefinition，但当前未导出其请求选项枚举；这里只读无密钥的协议选项。
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct WireOptions {
        max_tokens_field: Option<OutputTokenField>,
    }
    let wire = serde_json::to_value(&model.extra.binding.request.protocol)
        .and_then(serde_json::from_value::<WireOptions>)
        .map_err(|_| catalog_error())?;
    let caps = &model.extra.capabilities;
    Ok(ModelDescriptor {
        id: model.base.slug.clone(),
        display_name: if model.base.display_name.is_empty() {
            model.base.slug.clone()
        } else {
            model.base.display_name.clone()
        },
        description: model.base.description.clone(),
        context_window: facts.context_window,
        max_context_window: model.base.max_context_window,
        max_output_tokens: model.extra.max_output_tokens,
        transport: transport_profile(model),
        max_output_token_field: wire.max_tokens_field,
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
            parallel_tool_calls: model.base.supports_parallel_tool_calls.unwrap_or_default(),
            custom_tools: caps.tools.custom_tools,
            freeform_tools: caps.tools.freeform_tools,
        },
        reasoning: model
            .effort_parameter()
            .map(|parameter| ModelReasoningDescriptor {
                default: model.default_effort(),
                label: parameter.label,
                candidates: parameter.candidates,
            }),
        enabled: facts.enabled,
        selectable_for_text: facts.enabled && facts.supports_text,
        pricing: model
            .extra
            .account_pricing_source
            .as_ref()
            .and_then(|source| model.extra.pricing.catalog_pricing(source).ok().flatten())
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

pub fn transport_profile(model: &ModelDefinition) -> ProviderTransportProfile {
    let transport = &model.extra.binding.transport;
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
