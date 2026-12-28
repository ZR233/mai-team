//! Mai schema 10、11 到 SDK 账号配置的离线转换。

mod catalog;
use toml::{Table, Value};

use crate::{Result, RuntimeError};

use super::{MAI_CONFIG_SCHEMA_VERSION, MaiConfig};

const PROVIDER_SCHEMA: i64 = 10;

/// 校验当前版本的完整配置。错误不包含原始配置文本或凭据。
pub fn validate_config_document(source: &str) -> Result<()> {
    load_current(parse(source)?).map(|_| ())
}

/// 校验源并在内存中转换旧版配置。当前版本已通过校验时返回 `None`。
/// 返回值可能含凭据，由调用方负责保护，并在整体迁移提交前写入工作副本。
pub fn migrate_config_document(source: &str) -> Result<Option<String>> {
    let mut document = parse(source)?;
    let version = document.get("schema_version").and_then(Value::as_integer);
    match version {
        Some(version) if version == i64::from(MAI_CONFIG_SCHEMA_VERSION) => {
            let changed = remove_global_review_limit(&mut document)
                | migrate_retention(&mut document)
                | migrate_billing(&mut document)?;
            load_current(document.clone())?;
            if changed {
                toml::to_string_pretty(&document)
                    .map(Some)
                    .map_err(|_| invalid_legacy("cannot encode the migrated document"))
            } else {
                Ok(None)
            }
        }
        Some(PROVIDER_SCHEMA | 11) => {
            if version == Some(PROVIDER_SCHEMA) {
                upgrade(&mut document)?;
            }
            catalog::upgrade(&mut document)?;
            document.insert(
                "schema_version".into(),
                Value::Integer(MAI_CONFIG_SCHEMA_VERSION.into()),
            );
            remove_global_review_limit(&mut document);
            migrate_retention(&mut document);
            migrate_billing(&mut document)?;
            load_current(document.clone())?;
            toml::to_string_pretty(&document)
                .map(Some)
                .map_err(|_| invalid_legacy("cannot encode the migrated document"))
        }
        _ => Err(invalid_legacy("unsupported or missing schema version")),
    }
}

// 旧类别只用于一次性转换，计费策略由上游按账号实际端点判定。
fn migrate_billing(document: &mut Table) -> Result<bool> {
    let accounts = require_table(require_table(document.get_mut("models"))?.get_mut("accounts"))?;
    let mut changed = false;
    for (_, account) in accounts.iter_mut() {
        let fields = require_table(Some(account))?;
        let Some(kind) = fields.remove("billing_kind") else {
            continue;
        };
        let kind = kind
            .try_into()
            .map_err(|_| invalid_legacy("invalid billing kind"))?;
        let config: pl_model::config::AccountConfig = Value::Table(fields.clone())
            .try_into()
            .map_err(|_| invalid_legacy("invalid account for billing migration"))?;
        if let Some(policy) =
            pl_model::config::migrate_legacy_account_billing(&config, Some(kind), None)
                .map_err(|_| invalid_legacy("invalid account billing policy"))?
        {
            insert_new(
                fields,
                "billing_policy",
                Value::try_from(policy).map_err(|_| invalid_legacy("invalid billing policy"))?,
            )?;
        }
        changed = true;
    }
    Ok(changed)
}

// 只在显式执行离线迁移时收紧旧配置，避免服务器启动时无提示删除历史。
fn migrate_retention(document: &mut Table) -> bool {
    let Some(policy) = document.get_mut("retention").and_then(Value::as_table_mut) else {
        return false;
    };
    let mut changed = false;
    for key in [
        "review_history_days",
        "product_events_days",
        "agent_logs_days",
        "tool_traces_days",
        "tool_output_days",
        "cleanup_interval_secs",
    ] {
        let limit = if key == "cleanup_interval_secs" {
            900
        } else {
            5
        };
        if let Some(value) = policy.get_mut(key)
            && value.as_integer().is_some_and(|days| days > limit)
        {
            *value = Value::Integer(limit);
            changed = true;
        }
    }
    changed
}

pub(super) fn remove_global_review_limit(document: &mut Table) -> bool {
    document
        .get_mut("review")
        .and_then(Value::as_table_mut)
        .and_then(|review| review.remove("max_concurrent_reviews"))
        .is_some()
}

pub(super) fn parse(source: &str) -> Result<Table> {
    toml::from_str(source)
        .map_err(|_| RuntimeError::InvalidInput("Malformed Mai configuration TOML".into()))
}

pub(super) fn load_current(document: Table) -> Result<MaiConfig> {
    if let Some(version @ (PROVIDER_SCHEMA | 11)) =
        document.get("schema_version").and_then(Value::as_integer)
    {
        return Err(RuntimeError::InvalidInput(format!(
            "Mai configuration schema {version} requires offline migration"
        )));
    }
    if document
        .get("models")
        .and_then(Value::as_table)
        .is_some_and(|models| models.contains_key("providers"))
    {
        return Err(RuntimeError::InvalidInput(
            "Current configuration contains legacy model providers".into(),
        ));
    }
    let config: MaiConfig = Value::Table(document).try_into().map_err(|_| {
        RuntimeError::InvalidInput("Invalid current Mai configuration document".into())
    })?;
    config.validate()?;
    Ok(config)
}

fn upgrade(document: &mut Table) -> Result<()> {
    let models = require_table(document.get_mut("models"))?;
    rename_required(models, "providers", "accounts")?;
    for (_, account) in require_table(models.get_mut("accounts"))?.iter_mut() {
        upgrade_account(require_table(Some(account))?)?;
    }
    for (_, route) in require_table(models.get_mut("routes"))?.iter_mut() {
        let route = require_table(Some(route))?;
        rename_required(route, "provider", "account_id")?;
        rename_required(route, "model", "model_id")?;
    }
    Ok(())
}

fn upgrade_account(account: &mut Table) -> Result<()> {
    let adapter = account.remove("adapter");
    let protocol = match adapter.as_ref().map(Value::as_str) {
        None | Some(Some("openAiCompatible")) => "open_ai_compatible",
        Some(Some("openAi")) => "open_ai",
        Some(Some("deepSeek")) => "deep_seek",
        Some(Some("zhipu")) => "zhipu",
        Some(Some("miMo")) => "mi_mo",
        Some(Some("xai")) => "xai",
        Some(_) => return Err(invalid_legacy("unknown account protocol")),
    };
    insert_new(account, "protocol", Value::String(protocol.into()))?;
    if account.contains_key("preset") {
        rename_required(account, "preset", "template")?;
    }
    if let Some(pricing) = account.remove("pricing_mode") {
        match pricing.as_str() {
            Some("catalog") => {}
            // 旧版关闭估价从不证明该请求免费。
            Some("disabled") => {
                insert_new(account, "billing_kind", Value::String("unknown".into()))?
            }
            _ => return Err(invalid_legacy("unknown account pricing policy")),
        }
    }
    if let Some(capabilities) = account.get_mut("capabilities") {
        let capabilities = require_table(Some(capabilities))?;
        replace_spelling(
            capabilities,
            "source",
            "preset_defaults",
            "template_defaults",
        );
        replace_spelling(capabilities, "files", "deepSeek", "deep_seek");
        if let Some(search) = capabilities.get_mut("web_search") {
            replace_spelling(
                require_table(Some(search))?,
                "standalone",
                "deep_seek_anthropic_messages",
                "deep_seek_tools_api",
            );
        }
    }
    let catalog = require_table(account.get_mut("catalog"))?;
    let list = match catalog.get("source").and_then(Value::as_str) {
        Some("bundled") => catalog.get_mut("additional_models"),
        Some("explicit") => Some(
            catalog
                .get_mut("models")
                .ok_or_else(|| invalid_legacy("missing custom models"))?,
        ),
        _ => return Err(invalid_legacy("unknown account catalog source")),
    };
    if let Some(models) = list {
        for model in models
            .as_array_mut()
            .ok_or_else(|| invalid_legacy("invalid model list"))?
        {
            upgrade_model(require_table(Some(model))?)?;
        }
    }
    Ok(())
}

fn upgrade_model(extra: &mut Table) -> Result<()> {
    let mut base = Table::new();
    for key in [
        "slug",
        "display_name",
        "description",
        "context_window",
        "max_context_window",
        "auto_compact_token_limit",
        "truncation_policy",
    ] {
        if let Some(value) = extra.remove(key) {
            base.insert(key.into(), value);
        }
    }
    if let Some(value) = extra.remove("base_instructions") {
        base.insert(
            "model_messages".into(),
            Value::Table(Table::from_iter([("instructions_template".into(), value)])),
        );
    }
    if let Some(parallel) = extra
        .get_mut("capabilities")
        .and_then(Value::as_table_mut)
        .and_then(|caps| caps.get_mut("tools"))
        .and_then(Value::as_table_mut)
        .and_then(|tools| tools.remove("parallel_tool_calls"))
    {
        base.insert("supports_parallel_tool_calls".into(), parallel);
    }
    *extra = Table::from_iter([
        ("base".into(), Value::Table(base)),
        ("extra".into(), Value::Table(std::mem::take(extra))),
    ]);
    Ok(())
}

fn replace_spelling(table: &mut Table, key: &str, old: &str, new: &str) {
    if let Some(value) = table.get_mut(key)
        && value.as_str() == Some(old)
    {
        *value = Value::String(new.into());
    }
}

fn rename_required(table: &mut Table, old: &str, new: &str) -> Result<()> {
    let value = table
        .remove(old)
        .ok_or_else(|| invalid_legacy("missing required declaration"))?;
    insert_new(table, new, value)
}

fn insert_new(table: &mut Table, key: &str, value: Value) -> Result<()> {
    if table.insert(key.into(), value).is_some() {
        return Err(invalid_legacy("conflicting account declarations"));
    }
    Ok(())
}

fn require_table(value: Option<&mut Value>) -> Result<&mut Table> {
    value
        .and_then(Value::as_table_mut)
        .ok_or_else(|| invalid_legacy("invalid account table"))
}

fn invalid_legacy(reason: &str) -> RuntimeError {
    RuntimeError::InvalidInput(format!("Cannot migrate Mai configuration: {reason}"))
}

#[cfg(test)]
mod tests {
    use pl_model::config::{AccountId, AgentRoleId};
    use pretty_assertions::assert_eq;

    use super::*;

    const LEGACY: &str = r#"
schema_version = 10
[models.providers.sandbox]
adapter = "openAiCompatible"
name = "Sandbox"
base_url = "https://sandbox.invalid/v1"
bearer_token = "fixture-token"
bearer_token_env = "FIXTURE_KEY"
pricing_mode = "disabled"

[models.providers.sandbox.http_headers]
x-account-secret = "fixture-header"

[models.providers.sandbox.capabilities]
source = "explicit"
files = "deepSeek"
web_search = { standalone = "deep_seek_anthropic_messages" }

[models.providers.sandbox.catalog]
source = "explicit"
auto_compact_overrides = { sandbox-model = 23456 }
connection_overrides = { sandbox-model = "http" }

[[models.providers.sandbox.catalog.models]]
slug = "sandbox-model"
display_name = "Sandbox model"
context_window = 32768
max_output_tokens = 4096
base_instructions = "fixture instructions"
pricing = { kind = "unknown" }
parameters = [{ name = "effort", label = "Intensity", candidates = ["low", "high"], wire = { high = { set = [{path = "reasoning_effort", value = "maximum"}] } } }]
binding = { transport = { protocol = "chat_completions", supported_connection_modes = ["http"], default_connection_mode = "http" }, request = { protocol = { api = "chatCompletions", parallelToolCalls = false, maxTokensField = "max_tokens", includeUsage = true, toolStream = false }, headers = { x-model-secret = "fixture-model-header" } } }
capabilities = { input = [{ modality = "text" }], output = ["text"], tools = { function_calling = true, parallel_tool_calls = true }, reasoning = true }

[models.routes]
planner = { provider = "sandbox", model = "sandbox-model" }
explorer = { provider = "sandbox", model = "sandbox-model" }
executor = { provider = "sandbox", model = "sandbox-model", effort = "high" }
reviewer = { provider = "sandbox", model = "sandbox-model" }
auxiliary = { provider = "sandbox", model = "sandbox-model" }

[instructions]
user = "keep deep_seek_anthropic_messages in product text"

[web_search]
mode = "indexed"
context_size = "low"
allowed_domains = ["fixture.invalid"]

[web_search.location]
country = "CN"

[containers]
turn_cancel_grace_ms = 750

[other_product_extension]
keep = { scope = "project", env_ref = "FIXTURE_EXTENSION" }
"#;

    #[test]
    fn review_limit_config_migration_removes_only_obsolete_key() {
        let mut expected = toml::Table::try_from(MaiConfig::default()).unwrap();
        expected["review"]["enabled_by_default"] = true.into();
        expected["review"]
            .as_table_mut()
            .unwrap()
            .insert("custom_extension".into(), "保留".into());
        let mut legacy = expected.clone();
        legacy["review"]
            .as_table_mut()
            .unwrap()
            .insert("max_concurrent_reviews".into(), 8.into());
        let migrated = migrate_config_document(&toml::to_string(&legacy).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(parse(&migrated).unwrap(), expected);
        assert_eq!(migrate_config_document(&migrated).unwrap(), None);
    }

    #[test]
    fn migration_preserves_sections_credentials_model_options_and_role_routes() {
        let migrated = migrate_config_document(LEGACY).unwrap().unwrap();
        validate_config_document(&migrated).unwrap();
        assert_eq!(migrate_config_document(&migrated).unwrap(), None);

        let mut before = parse(LEGACY).unwrap();
        let mut after = parse(&migrated).unwrap();
        for document in [&mut before, &mut after] {
            document.remove("schema_version");
            document.remove("models");
        }
        assert_eq!(before, after);
        let config: MaiConfig = toml::from_str(&migrated).unwrap();
        let id = AccountId::new("sandbox").unwrap();
        let account = &config.models.accounts[&id];
        assert_eq!(
            (
                account.bearer_token.as_deref(),
                account.bearer_token_env.as_deref(),
                account.http_headers.as_ref().unwrap()["x-account-secret"].as_str()
            ),
            (Some("fixture-token"), Some("FIXTURE_KEY"), "fixture-header"),
        );
        let resolved = config
            .models
            .resolve(&AgentRoleId::new("executor").unwrap())
            .unwrap();
        assert_eq!(
            (
                resolved.key().account_id.as_str(),
                resolved.key().model_id.as_str(),
                resolved.effort.unwrap().as_str()
            ),
            ("sandbox", "sandbox-model", "high"),
        );
        assert_eq!(
            (
                resolved.model.spec.max_output_tokens,
                resolved.context.auto_compact_limit,
                resolved.model.spec.metadata.supports_parallel_tool_calls
            ),
            (Some(4096), Some(23456), Some(true)),
        );
        assert_eq!(
            (
                resolved.model.spec.metadata.instructions.as_str(),
                resolved.model.spec.binding.request.headers["x-model-secret"].as_str()
            ),
            ("fixture instructions", "fixture-model-header"),
        );
        let effort = resolved.model.effort_parameter().unwrap();
        assert_eq!(
            effort.wire["high"].set[0].value,
            serde_json::json!("maximum")
        );
        assert_eq!(config.models.routes.len(), 5);
    }

    #[test]
    fn migration_preserves_a_saved_route_when_sdk_catalog_retires_its_model() {
        let legacy = r#"
schema_version = 10
[models.providers.openai]
name = "Fixture OpenAI"
base_url = "https://api.openai.com/v1"
adapter = "openAi"
preset = "openai"
capabilities = { source = "preset_defaults" }
catalog = { source = "bundled", catalog = "openai" }

[models.routes]
planner = { provider = "openai", model = "gpt-5.5", effort = "low" }
explorer = { provider = "openai", model = "gpt-5.5" }
executor = { provider = "openai", model = "gpt-5.5" }
reviewer = { provider = "openai", model = "gpt-5.5" }
"#;
        let migrated = migrate_config_document(legacy).unwrap().unwrap();
        let config = load_current(parse(&migrated).unwrap()).unwrap();
        let planner = &config.models.routes[&AgentRoleId::new("planner").unwrap()];
        assert_eq!(planner.model_id, "gpt-5.5");
        assert!(matches!(
            config.models.route_availability(planner).unwrap(),
            pl_model::config::ModelRouteAvailability::ModelUnavailable { .. }
        ));
    }

    #[test]
    fn schema_11_moves_model_overrides_without_turning_bundled_models_into_manual_entries() {
        use toml::{Table, Value};
        let mut old = toml::Table::try_from(MaiConfig::default()).unwrap();
        old["schema_version"] = 11.into();
        let route = old["models"]["routes"]["reviewer"].clone();
        let id = route["model_id"].as_str().unwrap();
        let account = route["account_id"].as_str().unwrap();
        let fields = old["models"]["accounts"][account].as_table_mut().unwrap();
        let bundled = fields["catalog"]["bundled"].clone();
        fields.insert(
            "catalog".into(),
            Value::Table(Table::from_iter([
                ("source".into(), "bundled".into()),
                ("catalog".into(), bundled),
                (
                    "auto_compact_overrides".into(),
                    Value::Table(Table::from_iter([(id.to_owned(), 98765.into())])),
                ),
            ])),
        );
        let original = toml::to_string(&old).unwrap();
        assert!(validate_config_document(&original).is_err());
        let upgraded = migrate_config_document(&original).unwrap().unwrap();
        let new = parse(&upgraded).unwrap();
        assert_eq!(
            (
                &old["models"]["routes"],
                &Value::Table(Table::from_iter([(
                    "auto_compact_limit".into(),
                    98765.into()
                )]))
            ),
            (
                &new["models"]["routes"],
                &new["models"]["accounts"][account]["catalog"]["models"][id]
            )
        );
        assert_eq!(None, migrate_config_document(&upgraded).unwrap());
    }

    #[test]
    fn migration_rejects_invalid_current_and_legacy_without_exposing_secrets() {
        let bad_legacy = LEGACY.replace("openAiCompatible", "fixture-private-value");
        let bad_route = LEGACY.replace("effort = \"high\"", "effort = \"unknown\"");
        let legacy_as_current = LEGACY.replace("schema_version = 10", "schema_version = 11");
        for input in [&bad_legacy, &bad_route, &legacy_as_current] {
            let failure = migrate_config_document(input).unwrap_err().to_string();
            for secret in [
                "fixture-private-value",
                "fixture-token",
                "fixture-model-header",
            ] {
                assert!(!failure.contains(secret));
            }
        }
    }

    #[test]
    fn retention_migration_is_explicit_and_idempotent() {
        let mut config = MaiConfig::default();
        config.retention.review_history_days = 36500;
        config.retention.agent_logs_days = 2;
        config.retention.cleanup_interval_secs = 3600;
        let original = toml::to_string(&config).unwrap();
        assert!(validate_config_document(&original).is_err());
        let migrated = migrate_config_document(&original).unwrap().unwrap();
        let actual: MaiConfig = toml::from_str(&migrated).unwrap();
        config.retention.review_history_days = 5;
        config.retention.cleanup_interval_secs = 900;
        assert_eq!(config, actual);
        assert_eq!(None, migrate_config_document(&migrated).unwrap());
    }
}
