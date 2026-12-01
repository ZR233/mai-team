//! 从 Mai schema 10 的旧账号和模型文档一次性升级到 PL 当前声明。

use pl_model::config::AccountModelOverride;
use pl_model::model::{ModelDefinition, ModelParameter};
use pl_model::protocol::providers::deepseek;
use serde::Deserialize;
use toml::{Table, Value};

use super::MAI_CONFIG_SCHEMA_VERSION;
use crate::{Result, RuntimeError};

const PRE_ACCOUNT_SCHEMA_VERSION: i64 = 10;

pub(super) fn upgrade_document(document: &mut Table) -> Result<bool> {
    let version = document.get("schema_version").and_then(Value::as_integer);
    match version {
        Some(version) if version == i64::from(MAI_CONFIG_SCHEMA_VERSION) => return Ok(false),
        Some(PRE_ACCOUNT_SCHEMA_VERSION) => {}
        version => {
            return Err(RuntimeError::InvalidInput(format!(
                "unsupported Mai config schema version: {version:?}"
            )));
        }
    }
    let models = table(document.get_mut("models"))?;
    let mut accounts = models
        .remove("providers")
        .ok_or_else(invalid_legacy_config)?;
    for (_, account) in table(Some(&mut accounts))? {
        upgrade_account(table(Some(account))?)?;
    }
    if models.insert("accounts".into(), accounts).is_some() {
        return Err(invalid_legacy_config());
    }
    for (_, route) in table(models.get_mut("routes"))? {
        let route = table(Some(route))?;
        rename_required(route, "provider", "account_id")?;
        rename_required(route, "model", "model_id")?;
    }
    document.insert(
        "schema_version".into(),
        Value::Integer(MAI_CONFIG_SCHEMA_VERSION.into()),
    );
    Ok(true)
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
        Some(_) => return Err(invalid_legacy_config()),
    };
    account.insert("protocol".into(), Value::String(protocol.into()));
    if let Some(template) = account.remove("preset") {
        account.insert("template".into(), template);
    }
    // 旧 disabled 只关闭估价，不蕴含免计费。不能迁移为 PL 的 noCharge。
    if let Some(pricing) = account.remove("pricing_mode") {
        let kind = match pricing.as_str() {
            Some("catalog") => None,
            Some("disabled") => Some("unknown"),
            _ => return Err(invalid_legacy_config()),
        };
        if let Some(kind) = kind {
            account.insert("billing_kind".into(), Value::String(kind.into()));
        }
    }
    if let Some(capabilities) = account.get_mut("capabilities") {
        let capabilities = table(Some(capabilities))?;
        if capabilities.get("source").and_then(Value::as_str) == Some("preset_defaults") {
            capabilities.insert("source".into(), Value::String("template_defaults".into()));
        }
        if capabilities.get("files").and_then(Value::as_str) == Some("deepSeek") {
            let files = deepseek::endpoint(None).service_capabilities.files;
            capabilities.insert("files".into(), Value::String(files.as_str().into()));
        }
        if let Some(search) = capabilities.get_mut("web_search") {
            let search = table(Some(search))?;
            if search.get("standalone").and_then(Value::as_str)
                == Some("deep_seek_anthropic_messages")
            {
                search.insert(
                    "standalone".into(),
                    Value::String(deepseek::SEARCH_DIALECT.as_str().into()),
                );
            }
        }
    }
    let catalog = table(account.get_mut("catalog"))?;
    match catalog.get("source").and_then(Value::as_str) {
        Some("bundled") => {
            if let Some(models) = catalog.get_mut("additional_models") {
                upgrade_model_list(models)?;
            }
        }
        Some("explicit") => upgrade_model_list(
            catalog
                .get_mut("models")
                .ok_or_else(invalid_legacy_config)?,
        )?,
        _ => return Err(invalid_legacy_config()),
    }
    Ok(())
}

fn upgrade_model_list(models: &mut Value) -> Result<()> {
    let models = models.as_array_mut().ok_or_else(invalid_legacy_config)?;
    for legacy in models {
        let mut fields = table(Some(legacy))?.clone();
        let slug = fields.remove("slug").ok_or_else(invalid_legacy_config)?;
        let mut base = Table::from_iter([("slug".into(), slug)]);
        for key in [
            "display_name",
            "description",
            "context_window",
            "max_context_window",
            "auto_compact_token_limit",
            "truncation_policy",
        ] {
            if let Some(value) = fields.remove(key) {
                base.insert(key.into(), value);
            }
        }
        if let Some(value) = fields.remove("base_instructions") {
            base.insert(
                "model_messages".into(),
                Value::Table(Table::from_iter([("instructions_template".into(), value)])),
            );
        }
        if let Some(tools) = fields
            .get_mut("capabilities")
            .and_then(Value::as_table_mut)
            .and_then(|capabilities| capabilities.get_mut("tools"))
            .and_then(Value::as_table_mut)
            && let Some(parallel) = tools.remove("parallel_tool_calls")
        {
            base.insert("supports_parallel_tool_calls".into(), parallel);
        }
        let parameters = fields
            .remove("parameters")
            .map(Vec::<ModelParameter>::deserialize)
            .transpose()
            .map_err(|_| invalid_legacy_config())?
            .unwrap_or_default();
        let current = Value::Table(Table::from_iter([
            ("base".into(), Value::Table(base)),
            ("extra".into(), Value::Table(fields)),
        ]));
        let mut model =
            ModelDefinition::deserialize(current).map_err(|_| invalid_legacy_config())?;
        model.set_parameters(parameters);
        *legacy = Value::try_from(AccountModelOverride::from(model))
            .map_err(|_| invalid_legacy_config())?;
    }
    Ok(())
}

fn rename_required(table: &mut Table, old: &str, new: &str) -> Result<()> {
    let value = table.remove(old).ok_or_else(invalid_legacy_config)?;
    if table.insert(new.to_owned(), value).is_some() {
        return Err(invalid_legacy_config());
    }
    Ok(())
}

fn table(value: Option<&mut Value>) -> Result<&mut Table> {
    value
        .and_then(Value::as_table_mut)
        .ok_or_else(invalid_legacy_config)
}

fn invalid_legacy_config() -> RuntimeError {
    RuntimeError::InvalidInput("cannot migrate Mai config schema 10 account declarations".into())
}

#[cfg(test)]
mod tests {
    use pl_model::config::{AccountId, AgentRoleId};
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn migration_preserves_manual_models_credentials_and_routes() {
        let mut document: Table = toml::from_str(r#"
schema_version = 10

[models.providers.sandbox]
adapter = "openAiCompatible"
name = "Sandbox"
base_url = "http://localhost:9000/v1"
bearer_token = "fixture-token"
bearer_token_env = "FIXTURE_KEY"
pricing_mode = "disabled"

[models.providers.sandbox.http_headers]
x-account-secret = "fixture-header"

[models.providers.sandbox.capabilities]
source = "explicit"
files = "deepSeek"

[models.providers.sandbox.capabilities.web_search]
standalone = "deep_seek_anthropic_messages"

[models.providers.sandbox.catalog]
source = "explicit"

[[models.providers.sandbox.catalog.models]]
slug = "sandbox-model"
display_name = "Sandbox model"
context_window = 32768
max_output_tokens = 4096
base_instructions = "fixture instructions"
pricing = { kind = "unknown" }
binding = { transport = { protocol = "chat_completions", supported_connection_modes = ["http"], default_connection_mode = "http" }, request = { protocol = { api = "chatCompletions", parallelToolCalls = false, maxTokensField = "max_tokens", includeUsage = true, toolStream = false }, headers = { x-model-secret = "fixture-model-header" } } }
capabilities = { input = [{ modality = "text" }], output = ["text"], tools = { function_calling = true, parallel_tool_calls = true } }

[models.routes.executor]
provider = "sandbox"
model = "sandbox-model"

[containers]
turn_cancel_grace_ms = 750
"#).unwrap();
        assert!(upgrade_document(&mut document).unwrap());
        assert!(!upgrade_document(&mut document).unwrap());
        let migrated: super::super::MaiConfig = Value::Table(document).try_into().unwrap();
        let id = AccountId::new("sandbox").unwrap();
        let account = &migrated.models.accounts[&id];
        assert_eq!(account.bearer_token.as_deref(), Some("fixture-token"));
        assert_eq!(account.bearer_token_env.as_deref(), Some("FIXTURE_KEY"));
        assert_eq!(
            account.http_headers.as_ref().unwrap()["x-account-secret"],
            "fixture-header"
        );
        assert_eq!(migrated.containers.turn_cancel_grace_ms, 750);
        let resolved = migrated
            .models
            .resolve(&AgentRoleId::new("executor").unwrap())
            .unwrap();
        assert_eq!(resolved.key().account_id, "sandbox");
        assert_eq!(resolved.key().model_id, "sandbox-model");
        assert_eq!(
            resolved.endpoint.service_capabilities.files,
            deepseek::endpoint(None).service_capabilities.files
        );
        assert_eq!(
            resolved.endpoint.service_capabilities.web_search.standalone,
            Some(deepseek::SEARCH_DIALECT)
        );
        assert_eq!(resolved.model.extra.max_output_tokens, Some(4096));
        assert_eq!(resolved.model.base.supports_parallel_tool_calls, Some(true));
        assert_eq!(
            resolved.model.extra.binding.request.headers["x-model-secret"],
            "fixture-model-header"
        );
    }
}
