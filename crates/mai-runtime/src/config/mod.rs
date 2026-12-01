//! mai 产品配置；通过组合 PL 值对象形成独立 serde 文档。

mod accounts;
mod migration;
mod routes;

use std::collections::BTreeMap;

use pl_model::config::{
    AccountId, AgentModelConfig, AgentRoleId, ModelRouteConfig, builtin_account_catalog,
};
use pl_tool::search::WebSearchConfig;
use serde::{Deserialize, Serialize};

use crate::{Result, RuntimeError};

pub(crate) use accounts::{accounts_response, replace_accounts, resolve_account_model};
pub(crate) use routes::{
    agent_config_from_models, replace_role_routes, resolve_role, resolve_selection,
};
pub const MAI_CONFIG_SCHEMA_VERSION: u32 = 11;

const REQUIRED_ROLES: [&str; 4] = ["planner", "explorer", "executor", "reviewer"];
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
    pub enabled_by_default: bool,
    pub max_concurrent_reviews: usize,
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
    /// 校验 schema、PL 模型引用和 mai 必需角色。
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != MAI_CONFIG_SCHEMA_VERSION {
            return Err(RuntimeError::InvalidInput(format!(
                "unsupported mai config schema version: {}",
                self.schema_version
            )));
        }
        for (id, account) in &self.models.accounts {
            account.validate_declarations(id)?;
        }
        for (role, route) in &self.models.routes {
            if route.model_id.trim().is_empty()
                || !self.models.accounts.contains_key(&route.account_id)
            {
                return Err(RuntimeError::InvalidInput(format!(
                    "role `{role}` must select a model and an existing account"
                )));
            }
        }
        for server_id in self.mcp.builtin_servers.keys() {
            if !BUILTIN_MCP_SERVER_IDS.contains(&server_id.as_str()) {
                return Err(RuntimeError::InvalidInput(format!(
                    "unknown built-in MCP server: {server_id}"
                )));
            }
        }
        for role in REQUIRED_ROLES {
            let role = AgentRoleId::new(role).map_err(RuntimeError::Model)?;
            if !self.models.routes.contains_key(&role) {
                return Err(RuntimeError::InvalidInput(format!(
                    "missing `{role}` model route"
                )));
            }
        }
        if self.containers.turn_cancel_grace_ms == 0 {
            return Err(RuntimeError::InvalidInput(
                "turn_cancel_grace_ms must be greater than zero".to_string(),
            ));
        }
        if self.review.max_concurrent_reviews == 0 {
            return Err(RuntimeError::InvalidInput(
                "max_concurrent_reviews must be greater than zero".to_string(),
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
        .any(|days| days <= 0)
        {
            return Err(RuntimeError::InvalidInput(
                "retention day values must be greater than zero".to_string(),
            ));
        }
        if self.retention.cleanup_interval_secs == 0 || self.retention.cleanup_batch_size == 0 {
            return Err(RuntimeError::InvalidInput(
                "retention cleanup interval and batch size must be greater than zero".to_string(),
            ));
        }
        Ok(())
    }
}

pub(crate) async fn load_or_initialize(store: &mai_store::MaiStore) -> Result<MaiConfig> {
    let documents = store.config_documents();
    match documents.load::<toml::Table>().await? {
        Some(mut document) => {
            let migrated = migration::upgrade_document(&mut document)?;
            let config: MaiConfig =
                toml::Value::Table(document.clone())
                    .try_into()
                    .map_err(|_| {
                        RuntimeError::InvalidInput("invalid Mai configuration document".into())
                    })?;
            config.validate()?;
            if migrated {
                documents.save(&document).await?;
            }
            Ok(config)
        }
        None => {
            let config = MaiConfig::default();
            config.validate()?;
            documents.save(&config).await?;
            Ok(config)
        }
    }
}

pub(crate) async fn save(store: &mai_store::MaiStore, config: &MaiConfig) -> Result<()> {
    config.validate()?;
    store.config_documents().save(config).await?;
    Ok(())
}

/// 首次启动时将环境变量提供的账号写入完整 MaiConfig 文档。
pub async fn seed_default_account_from_env(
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
    let models = initial_model_config(
        AccountId::new("openai")?,
        account,
        model.unwrap_or(template.suggested_model_id),
    )?;
    let config = MaiConfig {
        models,
        ..MaiConfig::default()
    };
    save(store, &config).await
}

/// 返回 PL 原生账号模板及模型目录的公开快照。
pub fn account_catalog_snapshot() -> Result<pl_model::config::AccountCatalogSnapshot> {
    builtin_account_catalog()
        .map_err(RuntimeError::Model)?
        .snapshot()
        .map_err(RuntimeError::Model)
}

impl Default for MaiConfig {
    fn default() -> Self {
        let account_id = AccountId::new("deepseek").expect("static account id is valid");
        let template = accounts::account_template("deepseek").expect("PL deepseek template exists");
        Self {
            schema_version: MAI_CONFIG_SCHEMA_VERSION,
            models: initial_model_config(account_id, template.account, template.suggested_model_id)
                .expect("PL deepseek suggested model is resolvable"),
            web_search: WebSearchConfig::default(),
            containers: MaiContainerConfig::default(),
            instructions: MaiInstructionsConfig::default(),
            skills: MaiSkillsConfig::default(),
            mcp: MaiMcpConfig::default(),
            github: MaiGithubConfig::default(),
            review: MaiReviewConfig::default(),
            retention: MaiRetentionConfig::default(),
        }
    }
}

fn initial_model_config(
    account_id: AccountId,
    account: pl_model::config::AccountConfig,
    model_id: String,
) -> Result<AgentModelConfig> {
    let mut selector = ModelRouteConfig {
        account_id: account_id.clone(),
        model_id,
        effort: None,
    };
    let mut models = AgentModelConfig {
        accounts: BTreeMap::from([(account_id, account)]),
        routes: BTreeMap::new(),
    };
    selector.effort = models
        .resolve_route(AgentRoleId::new("executor")?, &selector)?
        .effort;
    models.routes = REQUIRED_ROLES
        .into_iter()
        .map(|role| {
            (
                AgentRoleId::new(role).expect("static role id is valid"),
                selector.clone(),
            )
        })
        .collect();
    Ok(models)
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
            max_concurrent_reviews: 1,
        }
    }
}

impl Default for MaiRetentionConfig {
    fn default() -> Self {
        Self {
            review_history_days: 5,
            product_events_days: 7,
            agent_logs_days: 7,
            tool_traces_days: 7,
            tool_output_days: 14,
            cleanup_interval_secs: 3600,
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
                product_events_days: 7,
                agent_logs_days: 7,
                tool_traces_days: 7,
                tool_output_days: 14,
                cleanup_interval_secs: 3600,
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
            .remove(&AgentRoleId::new("reviewer").unwrap());

        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("reviewer")
        );
    }
}
