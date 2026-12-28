//! 只在离线升级边界解码旧目录。未知选项或冲突不能静默丢弃。
use pl_model::{config::AccountModelConfig, model::ProtocolModel, protocol::WireApi};
use toml::{Table, Value};

use super::{insert_new, invalid_legacy, require_table};
use crate::Result;

pub(super) fn upgrade(document: &mut Table) -> Result<()> {
    let models = require_table(document.get_mut("models"))?;
    for (_, account) in require_table(models.get_mut("accounts"))?.iter_mut() {
        let account = require_table(Some(account))?;
        let enabled = account.remove("model_enabled_overrides");
        let catalog = require_table(account.get_mut("catalog"))?;
        let list = match catalog.remove("source").as_ref().and_then(Value::as_str) {
            Some("bundled") => {
                super::rename_required(catalog, "catalog", "bundled")?;
                catalog.remove("additional_models")
            }
            Some("explicit") => Some(
                catalog
                    .remove("models")
                    .ok_or_else(|| invalid_legacy("missing explicit models"))?,
            ),
            _ => return Err(invalid_legacy("invalid catalog source")),
        };
        let mut entries = Table::new();
        if let Some(list) = list {
            let Value::Array(items) = list else {
                return Err(invalid_legacy("invalid model list"));
            };
            for item in items {
                let (id, config) = declaration(item)?;
                insert_new(&mut entries, &id, config)?;
            }
        }
        for (overrides, key) in [
            (enabled, "enabled"),
            (catalog.remove("connection_overrides"), "connection"),
            (
                catalog.remove("auto_compact_overrides"),
                "auto_compact_limit",
            ),
        ] {
            if let Some(overrides) = overrides {
                let Value::Table(overrides) = overrides else {
                    return Err(invalid_legacy("invalid model overrides"));
                };
                for (id, value) in overrides {
                    let entry = entries
                        .entry(id)
                        .or_insert_with(|| Value::Table(Table::new()));
                    insert_new(require_table(Some(entry))?, key, value)?;
                }
            }
        }
        if !entries.is_empty() {
            insert_new(catalog, "models", Value::Table(entries))?;
        }
    }
    Ok(())
}

fn declaration(mut item: Value) -> Result<(String, Value)> {
    let fields = require_table(Some(&mut item))?;
    let Some(Value::Table(mut base)) = fields.remove("base") else {
        return Err(invalid_legacy("missing model metadata"));
    };
    let Some(Value::String(id)) = base.remove("slug") else {
        return Err(invalid_legacy("missing model ID"));
    };
    let mut config = Table::new();
    config.insert("manual".into(), true.into());
    if let Some(messages) = base.remove("model_messages") {
        let Value::Table(mut messages) = messages else {
            return Err(invalid_legacy("invalid model instructions"));
        };
        if let Some(text) = messages.remove("instructions_template") {
            config.insert("instructions".into(), text);
        }
        if !messages.is_empty() {
            return Err(invalid_legacy("unsupported model messages"));
        }
    }
    let mut extra = match fields.remove("extra") {
        None => Table::new(),
        Some(Value::Table(extra)) => extra,
        Some(_) => return Err(invalid_legacy("invalid model options")),
    };
    if let Some(mut binding) = extra.remove("binding") {
        let binding = require_table(Some(&mut binding))?;
        let mut api = None;
        if let Some(mut transport) = binding.remove("transport") {
            let transport = require_table(Some(&mut transport))?;
            if let Some(wire) = transport.remove("protocol") {
                api = Some(
                    wire.try_into::<WireApi>()
                        .map_err(|_| invalid_legacy("invalid model transport"))?,
                );
            }
            for (key, value) in std::mem::take(transport) {
                insert_new(&mut config, &key, value)?;
            }
        }
        if let Some(mut request) = binding.remove("request") {
            for (key, value) in std::mem::take(require_table(Some(&mut request))?) {
                insert_new(&mut config, &key, value)?;
            }
        }
        if !binding.is_empty() {
            return Err(invalid_legacy("invalid model binding"));
        }
        if let Some(api) = api {
            let default = Value::try_from(ProtocolModel::for_api(api))
                .map_err(|_| invalid_legacy("invalid model protocol"))?;
            let request = config.entry("protocol").or_insert(default.clone());
            if request.get("api") != default.get("api") {
                return Err(invalid_legacy("inconsistent model protocol"));
            }
        }
    }
    for (key, value) in base.into_iter().chain(extra).chain(std::mem::take(fields)) {
        insert_new(&mut config, &key, value)?;
    }
    let model: AccountModelConfig = Value::Table(config)
        .try_into()
        .map_err(|_| invalid_legacy("invalid manual model options"))?;
    Ok((
        id,
        Value::try_from(model).map_err(|_| invalid_legacy("cannot serialize manual model"))?,
    ))
}
