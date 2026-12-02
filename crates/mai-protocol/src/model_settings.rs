//! Mai 的账号、目录与角色路由 HTTP 契约。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROVIDER_CATALOG_SCHEMA_VERSION: u32 = 11;

/// 写入单个账号实例。省略凭据操作时仅在同一作用域保留已有值。
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderConfig {
    pub id: String,
    #[serde(flatten)]
    pub source: ProviderConfigSource,
    #[serde(default, skip_serializing_if = "ProviderCredentialChanges::is_empty")]
    pub credentials: ProviderCredentialChanges,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProviderConfigSource {
    Preset {
        preset_id: String,
        name: String,
        base_url: String,
    },
    Custom {
        config: CustomProviderConfig,
    },
}

/// 自定义账号可编辑声明。省略 `catalog` 时保留同实例原有模型声明。
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CustomProviderConfig {
    pub name: String,
    pub base_url: String,
    pub protocol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<CustomProviderCatalog>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CustomProviderCatalog {
    pub models: Vec<CustomModelDeclaration>,
}

/// 自定义模型写入。SDK 校验扩展模型选项，凭据另走显式更新字段。
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CustomModelDeclaration {
    pub id: String,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default)]
    pub options: BTreeMap<String, Value>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderCredentialChanges {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<CredentialChange<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bearer_token_env: Option<CredentialChange<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_headers: Option<CredentialChange<BTreeMap<String, String>>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub model_headers: BTreeMap<String, CredentialChange<BTreeMap<String, String>>>,
}

impl ProviderCredentialChanges {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum CredentialChange<T> {
    Keep,
    Set { value: T },
    Clear,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PublicProviderConfig {
    pub preset: Option<String>,
    pub name: String,
    pub base_url: String,
    pub protocol: String,
    pub authentication: ProviderAuthentication,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderAuthentication {
    ApiKey,
    ChatGpt,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderSummary {
    pub id: String,
    pub config: PublicProviderConfig,
    pub models: Vec<ModelDescriptor>,
    pub has_api_key: bool,
    pub has_bearer_token_env: bool,
    pub has_http_headers: bool,
    pub models_with_headers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProvidersResponse {
    pub providers: Vec<ProviderSummary>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProvidersConfigRequest {
    pub providers: Vec<ProviderConfig>,
}

/// 目录和账号共用的可显示模型信息。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelDescriptor {
    pub id: String,
    pub display_name: String,
    pub description: Option<String>,
    pub context_window: Option<u64>,
    pub max_context_window: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub transport: ProviderTransportProfile,
    pub max_output_token_field: Option<OutputTokenField>,
    pub capabilities: ModelCapabilitiesDto,
    pub reasoning: Option<ModelReasoningDescriptor>,
    pub enabled: bool,
    pub selectable_for_text: bool,
    pub pricing: Option<ModelPricingDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelPricingDto {
    pub currency: String,
    pub tiers: Vec<ModelPriceTierDto>,
    pub source: String,
    pub verified_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelPriceTierDto {
    pub label: String,
    pub input_per_mtok: f64,
    pub output_per_mtok: f64,
    pub cache_read_per_mtok: Option<f64>,
    pub cache_write_per_mtok: Option<f64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutputTokenField {
    Omit,
    MaxOutputTokens,
    MaxCompletionTokens,
    MaxTokens,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderTransportProfile {
    pub protocol: String,
    pub supported_connection_modes: Vec<String>,
    pub default_connection_mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelCapabilitiesDto {
    pub input: Vec<String>,
    pub output: Vec<String>,
    pub streaming: bool,
    pub temperature: bool,
    pub reasoning: bool,
    pub web_search: bool,
    pub function_calling: bool,
    pub parallel_tool_calls: bool,
    pub custom_tools: bool,
    pub freeform_tools: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelReasoningDescriptor {
    pub label: Option<String>,
    pub default: Option<String>,
    pub candidates: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderCatalogSnapshot {
    pub schema_version: u32,
    pub revision: String,
    pub presets: Vec<ProviderPresetDescriptor>,
    pub model_catalogs: BTreeMap<String, ModelCatalogDescriptor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderPresetDescriptor {
    pub id: String,
    pub display_name: String,
    pub description: Option<String>,
    pub base_url: String,
    pub credential: CredentialDescriptorDto,
    pub model_catalog_id: String,
    pub suggested_model: String,
    pub icon_key: Option<String>,
    pub protocol: String,
    pub supports_model_discovery: bool,
    pub service_capabilities: ProviderServiceCapabilitiesDescriptor,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CredentialDescriptorDto {
    pub label: String,
    pub env_var: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderServiceCapabilitiesDescriptor {
    pub web_search: ProviderSearchCapabilitiesDescriptor,
    pub prompt_cache_dialect: String,
    pub responses_programmatic_tool_calling: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderSearchCapabilitiesDescriptor {
    pub hosted_responses: bool,
    pub hosted_dialect: String,
    pub standalone: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelCatalogDescriptor {
    pub id: String,
    pub models: Vec<ModelDescriptor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderTestRequest {
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub deep: bool,
}

impl Default for ProviderTestRequest {
    fn default() -> Self {
        Self {
            model: None,
            reasoning_effort: None,
            deep: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderTestResponse {
    pub ok: bool,
    pub provider_id: String,
    pub provider_name: String,
    pub transport: ProviderTransportProfile,
    pub model: String,
    pub base_url: String,
    pub latency_ms: u64,
    pub output_preview: String,
    pub usage: Option<ProviderTestUsage>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTestUsage {
    pub prompt_tokens: u64,
    pub cached_prompt_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_miss_tokens: u64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub inference_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentModelPreference {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResolvedAgentModelPreference {
    pub provider_id: String,
    pub provider_name: String,
    pub transport: ProviderTransportProfile,
    pub model: String,
    pub model_name: String,
    pub reasoning_effort: Option<String>,
    pub context_tokens: Option<u64>,
    pub max_context_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfigRequest {
    pub planner: Option<AgentModelPreference>,
    pub explorer: Option<AgentModelPreference>,
    pub executor: Option<AgentModelPreference>,
    pub reviewer: Option<AgentModelPreference>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentConfigResponse {
    pub planner: Option<AgentModelPreference>,
    pub explorer: Option<AgentModelPreference>,
    pub executor: Option<AgentModelPreference>,
    pub reviewer: Option<AgentModelPreference>,
    pub effective_planner: Option<ResolvedAgentModelPreference>,
    pub effective_explorer: Option<ResolvedAgentModelPreference>,
    pub effective_executor: Option<ResolvedAgentModelPreference>,
    pub effective_reviewer: Option<ResolvedAgentModelPreference>,
    pub validation_error: Option<String>,
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn provider_test_accepts_empty_body() {
        let request = serde_json::from_value::<ProviderTestRequest>(json!({})).unwrap();
        assert_eq!(request, ProviderTestRequest::default());
    }

    #[test]
    fn provider_template_wire_contains_only_instance_fields_and_explicit_credential_operations() {
        let wire = json!({
            "id": "fixture-proxy",
            "source": "preset",
            "preset_id": "openai",
            "name": "Fixture",
            "base_url": "https://fixture.invalid/v1",
            "credentials": { "bearer_token_env": { "op": "set", "value": "FIXTURE_ENV" } },
        });
        let parsed: ProviderConfig = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), wire);
    }
}
