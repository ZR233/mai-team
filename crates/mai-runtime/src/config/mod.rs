//! Mai 产品配置及 SDK 账号边界。

mod accounts;
mod migration;
mod projection;
mod routes;
mod settings;

use std::collections::BTreeMap;

use crate::runtime_tool_settings::WebSearchConfig;
use any_agent::model::{
    AccountConfig, AccountId, AgentModelConfig, ModelRouteAvailability, ModelRouteConfig,
};
use serde::{Deserialize, Serialize};

use crate::{Result, RuntimeError};

pub use migration::{migrate_config_document, validate_config_document};
pub use projection::{provider_catalog_snapshot, public_endpoint, transport_profile};
pub use routes::{resolve_role, resolve_selection, resolved_model_preference, route_config};

pub const MAI_CONFIG_SCHEMA_VERSION: u32 = 11;

pub(crate) const BUILTIN_MCP_SERVER_IDS: [&str; 4] = [
    "zhipu_search",
    "zhipu_reader",
    "zhipu_zread",
    "zhipu_vision",
];

/// mai 自己的完整配置文档。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MaiConfig {
    pub schema_version: u32,
    pub models: AgentModelConfig,
    #[serde(default)]
    pub web_search: WebSearchConfig,
    #[serde(default)]
    pub containers: MaiContainerConfig,
    #[serde(default)]
    pub instructions: MaiInstructionsConfig,
    #[serde(default)]
    pub skills: MaiSkillsConfig,
    #[serde(default)]
    pub mcp: MaiMcpConfig,
    #[serde(default)]
    pub github: MaiGithubConfig,
    #[serde(default)]
    pub review: MaiReviewConfig,
    #[serde(default)]
    pub retention: MaiRetentionConfig,
    #[serde(flatten)]
    pub extra_sections: toml::Table,
}

/// 容器与 turn 资源参数。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaiContainerConfig {
    pub turn_cancel_grace_ms: u64,
}

/// mai 产品提示词覆盖。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaiInstructionsConfig {
    #[serde(default)]
    pub base: String,
    #[serde(default)]
    pub developer: String,
    #[serde(default)]
    pub user: String,
}

/// mai skill 目录和启用规则。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaiSkillsConfig {
    pub enabled: bool,
    #[serde(default)]
    pub disabled: Vec<String>,
}

/// mai MCP 默认行为。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaiMcpConfig {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub builtin_servers: BTreeMap<String, MaiBuiltinMcpServerState>,
}

/// mai 持久化的内置 MCP server 开关。
///
/// PL 只提供连接配置值对象；内置目录、可用性与开关属于 mai 产品配置。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct MaiBuiltinMcpServerState {
    #[serde(default = "enabled_by_default", skip_serializing_if = "is_enabled")]
    pub enabled: bool,
}

/// GitHub 产品能力开关。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaiGithubConfig {
    pub api_base_url: String,
}

/// 自动审查产品参数。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaiReviewConfig {
    #[serde(default)]
    pub enabled_by_default: bool,
}

/// 服务器历史数据与临时资源的保留策略。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaiRetentionConfig {
    pub review_history_days: i64,
    pub product_events_days: i64,
    pub agent_logs_days: i64,
    pub tool_traces_days: i64,
    pub tool_output_days: i64,
    pub cleanup_interval_secs: u64,
    pub cleanup_batch_size: usize,
}

impl MaiConfig {
    /// 校验配置声明和 Mai 必需角色，无需解析环境变量或连接账号。
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != MAI_CONFIG_SCHEMA_VERSION {
            return Err(RuntimeError::InvalidInput(format!(
                "unsupported mai config schema version: {}",
                self.schema_version
            )));
        }
        for role in routes::REQUIRED_ROLES {
            if !self.models.routes.contains_key(&routes::role_id(role)) {
                return Err(RuntimeError::InvalidInput(format!(
                    "Missing `{role}` model route"
                )));
            }
        }
        self.models.validate_declarations().map_err(|_| {
            RuntimeError::InvalidInput("Invalid SDK account or model route declaration".into())
        })?;
        for server_id in self.mcp.builtin_servers.keys() {
            if !BUILTIN_MCP_SERVER_IDS.contains(&server_id.as_str()) {
                return Err(RuntimeError::InvalidInput(format!(
                    "unknown built-in MCP server: {server_id}"
                )));
            }
        }
        if self.containers.turn_cancel_grace_ms == 0 {
            return Err(RuntimeError::InvalidInput(
                "turn_cancel_grace_ms must be greater than zero".to_string(),
            ));
        }
        if [
            self.retention.review_history_days,
            self.retention.product_events_days,
            self.retention.agent_logs_days,
            self.retention.tool_traces_days,
            self.retention.tool_output_days,
        ]
        .into_iter()
        .any(|days| !(1..=5).contains(&days))
        {
            return Err(RuntimeError::InvalidInput(
                "retention day values must be between 1 and 5".to_string(),
            ));
        }
        if !(1..=900).contains(&self.retention.cleanup_interval_secs)
            || self.retention.cleanup_batch_size == 0
        {
            return Err(RuntimeError::InvalidInput(
                "retention cleanup interval must be 1..=900 seconds and batch size must be positive".to_string(),
            ));
        }
        Ok(())
    }
}

pub(crate) async fn load_or_initialize(store: &mai_store::MaiStore) -> Result<MaiConfig> {
    let documents = store.config_documents();
    match tokio::fs::read_to_string(documents.path()).await {
        Ok(source) => {
            let mut document = migration::parse(&source)?;
            let changed = migration::remove_global_review_limit(&mut document);
            let config = migration::load_current(document.clone())?;
            if changed {
                documents.save(&document).await?;
            }
            Ok(config)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let config = MaiConfig::default();
            config.validate()?;
            documents.save(&config).await?;
            Ok(config)
        }
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn save(store: &mai_store::MaiStore, config: &MaiConfig) -> Result<()> {
    config.validate()?;
    store.config_documents().save(config).await?;
    Ok(())
}

/// 首次启动时把环境变量 provider seed 写入完整 MaiConfig 文档。
pub async fn seed_default_provider_from_env(
    store: &mai_store::MaiStore,
    api_key: Option<String>,
    base_url: String,
    model: Option<String>,
) -> Result<()> {
    let documents = store.config_documents();
    if tokio::fs::try_exists(documents.path()).await? {
        return Ok(());
    }
    let Some(api_key) = api_key.filter(|value| !value.trim().is_empty()) else {
        return Ok(());
    };
    let template = accounts::account_template("openai")?;
    let mut account = template.account;
    account.base_url = base_url;
    account.bearer_token = Some(api_key);
    account.bearer_token_env = None;
    let config = MaiConfig {
        models: initial_model_config(
            "openai",
            account,
            model.unwrap_or(template.suggested_model_id),
        )?,
        ..MaiConfig::default()
    };
    save(store, &config).await
}

fn initial_model_config(
    id: &str,
    account: AccountConfig,
    model_id: String,
) -> Result<AgentModelConfig> {
    let account_id = AccountId::new(id).expect("Mai 内置账号 ID 有效");
    let route = ModelRouteConfig {
        account_id: account_id.clone(),
        model_id,
        effort: None,
    };
    let models = AgentModelConfig {
        accounts: BTreeMap::from([(account_id, account)]),
        routes: routes::REQUIRED_ROLES
            .into_iter()
            .map(|role| (routes::role_id(role), route.clone()))
            .collect(),
    };
    if !matches!(
        models.route_availability(&route),
        Ok(ModelRouteAvailability::Available)
    ) {
        return Err(RuntimeError::InvalidInput(
            "Initial SDK model is unavailable for this account".into(),
        ));
    }
    Ok(models)
}

impl Default for MaiConfig {
    fn default() -> Self {
        let template = accounts::account_template("deepseek").expect("SDK 包含 DeepSeek 模板");
        Self {
            schema_version: MAI_CONFIG_SCHEMA_VERSION,
            models: initial_model_config("deepseek", template.account, template.suggested_model_id)
                .expect("SDK 包含可用的 DeepSeek 默认模型"),
            web_search: WebSearchConfig::default(),
            containers: MaiContainerConfig::default(),
            instructions: MaiInstructionsConfig::default(),
            skills: MaiSkillsConfig::default(),
            mcp: MaiMcpConfig::default(),
            github: MaiGithubConfig::default(),
            review: MaiReviewConfig::default(),
            retention: MaiRetentionConfig::default(),
            extra_sections: toml::Table::new(),
        }
    }
}

impl Default for MaiContainerConfig {
    fn default() -> Self {
        Self {
            turn_cancel_grace_ms: 500,
        }
    }
}

impl Default for MaiSkillsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            disabled: Vec::new(),
        }
    }
}

impl Default for MaiMcpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            builtin_servers: BTreeMap::new(),
        }
    }
}

impl Default for MaiBuiltinMcpServerState {
    fn default() -> Self {
        Self {
            enabled: enabled_by_default(),
        }
    }
}

fn enabled_by_default() -> bool {
    true
}

fn is_enabled(value: &bool) -> bool {
    *value
}

impl Default for MaiGithubConfig {
    fn default() -> Self {
        Self {
            api_base_url: "https://api.github.com".to_string(),
        }
    }
}

impl Default for MaiReviewConfig {
    fn default() -> Self {
        Self {
            enabled_by_default: false,
        }
    }
}

impl Default for MaiRetentionConfig {
    fn default() -> Self {
        Self {
            review_history_days: 5,
            product_events_days: 5,
            agent_logs_days: 5,
            tool_traces_days: 5,
            tool_output_days: 5,
            cleanup_interval_secs: 900,
            cleanup_batch_size: 500,
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[tokio::test]
    async fn mai_config_round_trips_through_generic_document_store() {
        let directory = tempfile::tempdir().unwrap();
        let store = mai_store::ConfigDocumentStore::new(directory.path().join("config.toml"));
        let config = MaiConfig::default();

        store.save(&config).await.unwrap();
        let restored: MaiConfig = store.load().await.unwrap().unwrap();

        assert_eq!(restored, config);
        restored.validate().unwrap();
    }

    #[test]
    fn retention_defaults_match_server_storage_policy() {
        assert_eq!(
            MaiRetentionConfig {
                review_history_days: 5,
                product_events_days: 5,
                agent_logs_days: 5,
                tool_traces_days: 5,
                tool_output_days: 5,
                cleanup_interval_secs: 900,
                cleanup_batch_size: 500,
            },
            MaiRetentionConfig::default()
        );
    }

    #[test]
    fn product_validation_requires_all_mai_roles() {
        let mut config = MaiConfig::default();
        config
            .models
            .routes
            .remove(&routes::role_id(mai_protocol::AgentRole::Reviewer));

        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("reviewer")
        );
    }
}
