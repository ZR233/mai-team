use std::collections::{BTreeMap, HashMap};

use pl_model::config::{AccountConfig, AccountModelCatalogConfig};
use pl_model::model::ModelTransportProfile;
use pl_model::protocol::ConnectionMode;
use serde::{Deserialize, Serialize};

pub use pl_model::config::{
    ACCOUNT_CATALOG_SCHEMA_VERSION, AccountCatalogSnapshot, AccountTemplateDescriptor,
    ModelCatalogDescriptor, ModelDescriptor, ModelReasoningDescriptor,
};

/// 通过模板或 PL 自定义声明写入的账号实例。
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct AccountRequest {
    pub id: String,
    #[serde(flatten)]
    pub source: AccountSource,
    #[serde(default, skip_serializing_if = "AccountCredentialChanges::is_empty")]
    pub credentials: AccountCredentialChanges,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connection_modes: BTreeMap<String, ConnectionMode>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum AccountSource {
    Template {
        template_id: String,
        name: String,
        base_url: String,
    },
    Custom {
        config: AccountConfig,
    },
}

/// 省略字段时保留同一安全作用域中的既有凭据。
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AccountCredentialChanges {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<CredentialChange<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token_env: Option<CredentialChange<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_headers: Option<CredentialChange<HashMap<String, String>>>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub model_headers: HashMap<String, CredentialChange<HashMap<String, String>>>,
}

impl AccountCredentialChanges {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum CredentialChange<T> {
    Set { value: T },
    Clear,
}

/// 只向查询方公开账号声明与凭据状态。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AccountSummary {
    pub id: String,
    pub config: PublicAccountConfig,
    pub models: Vec<ModelDescriptor>,
    pub catalog_error: Option<String>,
    pub has_api_key: bool,
    pub has_bearer_token_env: bool,
    pub has_http_headers: bool,
}

/// 从账号声明生成可回填的安全投影。
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(transparent)]
pub struct PublicAccountConfig(AccountConfig);

impl From<&AccountConfig> for PublicAccountConfig {
    fn from(account: &AccountConfig) -> Self {
        let mut config = account.clone();
        config.bearer_token = None;
        config.bearer_token_env = None;
        config.http_headers = None;
        config.chatgpt_account = None;
        config.chatgpt_credentials = None;
        config.chatgpt_session = None;
        config.delegated_authorization = None;
        let models = match &mut config.catalog {
            AccountModelCatalogConfig::Bundled {
                additional_models, ..
            } => additional_models,
            AccountModelCatalogConfig::Explicit { models, .. } => models,
        };
        for model in models {
            if let Some(request) = model
                .extra
                .get_mut("binding")
                .and_then(|binding| binding.get_mut("request"))
                .and_then(serde_json::Value::as_object_mut)
            {
                request.remove("headers");
            }
        }
        Self(config)
    }
}

impl PublicAccountConfig {
    pub fn name(&self) -> &str {
        &self.0.name
    }

    pub fn base_url(&self) -> &str {
        &self.0.base_url
    }
}

impl<'de> Deserialize<'de> for PublicAccountConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        AccountConfig::deserialize(deserializer).map(|config| Self::from(&config))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AccountsResponse {
    pub accounts: Vec<AccountSummary>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AccountsConfigRequest {
    pub accounts: Vec<AccountRequest>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AccountTestRequest {
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub deep: bool,
}

impl Default for AccountTestRequest {
    fn default() -> Self {
        Self {
            model: None,
            reasoning_effort: None,
            deep: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountTestResponse {
    pub ok: bool,
    pub account_id: String,
    pub account_name: String,
    pub transport: ModelTransportProfile,
    pub model: String,
    pub base_url: String,
    pub latency_ms: u64,
    pub output_preview: String,
    pub usage: Option<crate::TokenUsageSnapshot>,
    pub error: Option<String>,
}

/// 角色实际搜索路径及其可用性，由 PL 规划结果投影。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WebSearchResolutionDescriptor {
    pub configured_mode: String,
    pub effective_mode: String,
    pub availability: String,
    pub path: Option<String>,
    pub account_id: Option<String>,
    pub model_id: Option<String>,
    pub reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn test_request_defaults_to_deep() {
        let request: AccountTestRequest = serde_json::from_value(json!({})).unwrap();
        assert_eq!(request, AccountTestRequest::default());
    }

    #[test]
    fn template_request_uses_explicit_credential_changes() {
        let payload = json!({
            "id": "openai-proxy",
            "source": "template",
            "template_id": "openai",
            "name": "OpenAI proxy",
            "base_url": "https://proxy.example/v1",
            "credentials": {
                "bearer_token": { "action": "clear" },
                "bearer_token_env": { "action": "set", "value": "PROXY_API_KEY" }
            }
        });
        let request: AccountRequest = serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(serde_json::to_value(request).unwrap(), payload);
    }
}
