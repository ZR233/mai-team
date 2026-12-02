use any_agent::TypedTool;
use any_agent::binding::{CallContext, Registration, ToolError, ToolOutput, prepare_native_tool};
use any_agent::context::{ContextContent, ContextSource};
use any_agent::model::{
    AgentModelConfig, HostedTool, HostedWebSearchDialect, HostedWebSearchOptions,
    ResolvedModelRoute, ToolPresentationContract, WebSearchContextSize, WebSearchFilters,
    WebSearchUserLocation, WebSearchUserLocationType, WireApi,
    openai_search::{
        ExternalWebAccess, ExternalWebAccessMode, SEARCH_DIALECT, SearchAllowedCaller,
        SearchEndpoint, SearchRequest, SearchSettings, WebSearchClient, WebSearchError,
    },
};
use any_agent::tool::opaque::RuntimeTool;
use mai_protocol::WebSearchResolutionDescriptor;
use pl_tool_search::tools::web_search;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{Result, RuntimeError};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WebSearchMode {
    Disabled,
    #[default]
    Cached,
    Indexed,
    Live,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WebSearchLocation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WebSearchConfig {
    #[serde(default)]
    pub mode: WebSearchMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_size: Option<WebSearchContextSize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_domains: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<WebSearchLocation>,
}

impl WebSearchConfig {
    fn user_location(&self) -> Option<WebSearchUserLocation> {
        let location = self.location.as_ref()?;
        [
            &location.country,
            &location.region,
            &location.city,
            &location.timezone,
        ]
        .into_iter()
        .any(|entry| entry.as_deref().is_some_and(|value| !value.is_empty()))
        .then(|| WebSearchUserLocation {
            kind: WebSearchUserLocationType::Approximate,
            country: location.country.clone(),
            region: location.region.clone(),
            city: location.city.clone(),
            timezone: location.timezone.clone(),
        })
    }

    fn filters(&self) -> Option<WebSearchFilters> {
        (!self.allowed_domains.is_empty()).then(|| WebSearchFilters {
            allowed_domains: self.allowed_domains.clone(),
        })
    }
}

#[derive(Default, Debug)]
pub(crate) struct SearchBinding {
    pub(crate) hosted_tools: Vec<HostedTool>,
    pub(crate) registrations: Vec<Registration>,
}

pub(super) struct SearchPlan {
    pub(super) descriptor: WebSearchResolutionDescriptor,
    path: Option<SearchPath>,
}

enum SearchPath {
    Standalone {
        endpoint: SearchEndpoint,
        model: String,
        max_output_tokens: Option<u64>,
    },
    Hosted,
}

/// 选路供设置页和 Thread 装配共用。Mai 的 DeepSeek 路由通过 OpenAI 独立服务搜索。
pub(super) fn plan_search(
    models: &AgentModelConfig,
    route: &ResolvedModelRoute,
    config: &WebSearchConfig,
) -> Result<SearchPlan> {
    let configured_mode = super::mode_name(config.mode).to_owned();
    let mut plan = SearchPlan {
        descriptor: WebSearchResolutionDescriptor {
            configured_mode: configured_mode.clone(),
            effective_mode: "disabled".into(),
            availability: "disabled".into(),
            path: None,
            provider_id: None,
            model: None,
        },
        path: None,
    };
    if config.mode == WebSearchMode::Disabled {
        return Ok(plan);
    }
    let mut availability = "provider_unsupported";
    for (id, account) in &models.accounts {
        let capabilities = account.service_capabilities().map_err(invalid_search)?;
        if capabilities.web_search.standalone != Some(SEARCH_DIALECT) {
            continue;
        }
        let endpoint = account.to_endpoint().map_err(invalid_search)?;
        if endpoint.bearer_token.is_none() {
            availability = "missing_credential";
            continue;
        }
        availability = "model_unsupported";
        if !route.model.extra.capabilities.supports_function_calling() {
            continue;
        }
        let entries = account.effective_catalog(None).map_err(invalid_search)?;
        let model = entries
            .iter()
            .filter(|entry| entry.enabled)
            .find(|entry| entry.model.base.slug == "gpt-6-sol")
            .or_else(|| entries.iter().find(|entry| entry.enabled));
        let Some(entry) = model else { continue };
        let model = entry
            .model
            .extra
            .binding
            .request
            .api_model
            .clone()
            .unwrap_or_else(|| entry.model.base.slug.clone());
        plan.descriptor.path = Some("standalone".into());
        plan.descriptor.provider_id = Some(id.to_string());
        plan.descriptor.model = Some(model.clone());
        plan.path = Some(SearchPath::Standalone {
            endpoint: SearchEndpoint {
                base_url: endpoint.base_url,
                bearer_token: endpoint.bearer_token,
                http_headers: endpoint.http_headers,
            },
            model,
            max_output_tokens: entry.model.extra.max_output_tokens,
        });
        break;
    }
    let hosted = &route.endpoint.service_capabilities.web_search;
    if plan.path.is_none()
        && hosted.hosted_responses
        && hosted.hosted_dialect == HostedWebSearchDialect::RESPONSES
        && route.model.extra.binding.transport.protocol == WireApi::Responses
        && route.model.extra.capabilities.supports_web_search()
    {
        if route.endpoint.bearer_token.is_some() {
            plan.descriptor.path = Some("hosted".into());
            plan.descriptor.provider_id = Some(route.account_id.to_string());
            plan.descriptor.model = Some(route.model.base.slug.clone());
            plan.path = Some(SearchPath::Hosted);
        } else {
            availability = "missing_credential";
        }
    }
    if plan.path.is_some() {
        plan.descriptor.effective_mode = configured_mode;
        plan.descriptor.availability = "available".into();
    } else {
        plan.descriptor.availability = availability.into();
    }
    Ok(plan)
}

impl SearchPlan {
    pub(super) fn bind(self, config: &WebSearchConfig) -> Result<SearchBinding> {
        let mut binding = SearchBinding::default();
        match self.path {
            Some(SearchPath::Hosted) => {
                binding
                    .hosted_tools
                    .push(HostedTool::WebSearch(HostedWebSearchOptions::OpenAi {
                        external_web_access: matches!(
                            config.mode,
                            WebSearchMode::Live | WebSearchMode::Indexed
                        ),
                        indexed_web_access: (config.mode == WebSearchMode::Indexed).then_some(true),
                        filters: config.filters(),
                        user_location: config.user_location(),
                        search_context_size: config.context_size,
                        search_content_types: None,
                    }))
            }
            Some(SearchPath::Standalone {
                endpoint,
                model,
                max_output_tokens,
            }) => {
                let service = SearchTransport {
                    client: WebSearchClient::new(&endpoint).map_err(invalid_search)?,
                    model,
                    max_output_tokens,
                    settings: SearchSettings {
                        user_location: config.user_location(),
                        search_context_size: config.context_size,
                        filters: config.filters(),
                        allowed_callers: vec![SearchAllowedCaller::Direct],
                        external_web_access: match config.mode {
                            WebSearchMode::Disabled | WebSearchMode::Cached => {
                                ExternalWebAccess::Boolean(false)
                            }
                            WebSearchMode::Indexed => {
                                ExternalWebAccess::Mode(ExternalWebAccessMode::Indexed)
                            }
                            WebSearchMode::Live => ExternalWebAccess::Boolean(true),
                        },
                    },
                };
                let author = prepare_native_tool::<SearchTool>()
                    .and_then(|tool| tool.with_output_schema(web_search::output_schema()))
                    .map_err(invalid_search)?;
                let registration = Registration::prepare(
                    SearchTool::NAME.into(),
                    author.definition().clone(),
                    false,
                )
                .map_err(invalid_search)?
                .attach(RuntimeTool::new(
                    author.attach(SearchTool(web_search::WebSearch::new(service))),
                ))
                .with_presentation_contract(ToolPresentationContract::new("builtin.web_search@1"));
                binding.registrations.push(registration);
            }
            None => {}
        }
        Ok(binding)
    }
}

fn invalid_search(error: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::InvalidInput(format!("web search: {error}"))
}

struct SearchTransport {
    client: WebSearchClient,
    model: String,
    settings: SearchSettings,
    max_output_tokens: Option<u64>,
}

impl web_search::SearchService for SearchTransport {
    type Error = WebSearchError;

    async fn search(
        &self,
        request: web_search::Request,
    ) -> std::result::Result<web_search::Response, Self::Error> {
        self.client
            .search(&SearchRequest {
                id: request.session_id,
                model: self.model.clone(),
                input: request.input,
                commands: request.commands,
                settings: self.settings.clone(),
                max_output_tokens: self.max_output_tokens,
            })
            .await
    }
}

struct SearchTool(web_search::WebSearch<SearchTransport>);

impl TypedTool for SearchTool {
    const NAME: &'static str = web_search::WebSearch::<SearchTransport>::NAME;
    const DESCRIPTION: &'static str = web_search::WebSearch::<SearchTransport>::DESCRIPTION;
    type Args = web_search::SearchCommands;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;

    async fn execute(
        &self,
        args: Self::Args,
        call: CallContext,
    ) -> std::result::Result<ToolOutput, ToolError> {
        let records = &call.context.records;
        let input = records
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, record)| record.source == ContextSource::User)
            .take(2)
            .last()
            .map(|(start, _)| {
                let mut assistant_budget = 4_000usize;
                records[start..]
                    .iter()
                    .filter_map(|record| {
                        let role = if record.source == ContextSource::User {
                            "user"
                        } else if record.source == ContextSource::Assistant
                            && record.tool_calls.is_empty()
                        {
                            "assistant"
                        } else {
                            return None;
                        };
                        let mut text = record
                            .content
                            .iter()
                            .filter_map(|part| match part {
                                ContextContent::Text { text } => Some(text.as_ref()),
                                ContextContent::Resource { .. }
                                | ContextContent::Opaque { .. }
                                | ContextContent::Media { .. } => None,
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        if role == "assistant" {
                            text = text.chars().take(assistant_budget).collect();
                            assistant_budget -= text.chars().count();
                        }
                        (!text.is_empty()).then(|| json!({"role": role, "content": text}))
                    })
                    .collect()
            });
        let cancellation = call.cancellation;
        let output = tokio::select! {
            result = self.0.execute(args, web_search::Context {
                session_id: call.thread_id,
                input,
                cancellation: cancellation.clone(),
            }) => result.map_err(ToolError::new)?,
            _ = cancellation.cancelled() => return Err(ToolError::new(any_agent::ThreadError::Cancelled)),
        };
        Ok(ToolOutput::new(
            output
                .into_result()
                .map_err(ToolError::new)?
                .map_content(|text| ContextContent::Text { text: text.into() }),
        ))
    }
}

#[cfg(test)]
mod tests {
    use any_agent::model::{AccountCatalogRegistry, AccountId, AgentRoleId, ModelRouteConfig};
    use pretty_assertions::assert_eq;
    use std::collections::BTreeMap;

    use super::*;

    fn fixture() -> (AgentModelConfig, AgentRoleId, AgentRoleId) {
        let catalog = AccountCatalogRegistry::builtin().unwrap();
        let mut accounts = BTreeMap::new();
        let mut routes = BTreeMap::new();
        for provider in ["openai", "deepseek"] {
            let template = catalog
                .templates
                .iter()
                .find(|template| template.id.as_str() == provider)
                .unwrap();
            let mut account = template.account.clone();
            account.bearer_token = Some("fixture-credential".into());
            account.bearer_token_env = None;
            let id = AccountId::new(provider).unwrap();
            accounts.insert(id.clone(), account);
            routes.insert(
                AgentRoleId::new(provider).unwrap(),
                ModelRouteConfig {
                    account_id: id,
                    model_id: template.suggested_model_id.clone(),
                    effort: None,
                },
            );
        }
        (
            AgentModelConfig { accounts, routes },
            AgentRoleId::new("openai").unwrap(),
            AgentRoleId::new("deepseek").unwrap(),
        )
    }

    #[test]
    fn deepseek_uses_the_configured_openai_search_transport() {
        let (models, _, deepseek) = fixture();
        let route = models.resolve(&deepseek).unwrap();
        let config = WebSearchConfig::default();
        let plan = plan_search(&models, &route, &config).unwrap();
        assert_eq!(
            (
                plan.descriptor.path.as_deref(),
                plan.descriptor.provider_id.as_deref()
            ),
            (Some("standalone"), Some("openai"))
        );
        let binding = plan.bind(&config).unwrap();
        assert_eq!(
            binding
                .registrations
                .iter()
                .map(|tool| tool.tool_id())
                .collect::<Vec<_>>(),
            ["web_search"]
        );
        assert!(binding.hosted_tools.is_empty());
    }

    #[test]
    fn responses_route_can_host_search_and_respects_disabled_mode() {
        let (models, openai, _) = fixture();
        let route = models.resolve(&openai).unwrap();
        let config = WebSearchConfig {
            mode: WebSearchMode::Indexed,
            ..Default::default()
        };
        let plan = plan_search(&AgentModelConfig::default(), &route, &config).unwrap();
        assert_eq!(plan.descriptor.path.as_deref(), Some("hosted"));
        let binding = plan.bind(&config).unwrap();
        let [HostedTool::WebSearch(options)] = binding.hosted_tools.as_slice() else {
            panic!("expected one hosted web search tool");
        };
        assert_eq!(
            options,
            &HostedWebSearchOptions::OpenAi {
                external_web_access: true,
                indexed_web_access: Some(true),
                filters: None,
                user_location: None,
                search_context_size: None,
                search_content_types: None,
            }
        );
        assert!(binding.registrations.is_empty());
        let disabled = WebSearchConfig {
            mode: WebSearchMode::Disabled,
            ..config
        };
        let plan = plan_search(&models, &route, &disabled).unwrap();
        assert_eq!(
            plan.descriptor,
            WebSearchResolutionDescriptor {
                configured_mode: "disabled".into(),
                effective_mode: "disabled".into(),
                availability: "disabled".into(),
                path: None,
                provider_id: None,
                model: None,
            }
        );
        assert!(plan.bind(&disabled).unwrap().hosted_tools.is_empty());
    }
}
