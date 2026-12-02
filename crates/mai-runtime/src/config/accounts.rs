use std::collections::{BTreeMap, HashMap};

use any_agent::model::{
    AccountAuthenticationMethod, AccountCatalogRegistry, AccountConfig, AccountId,
    AccountModelCatalogConfig, AccountTemplate, AgentModelConfig, AgentRoleId, ModelRouteConfig,
    ReasoningEffort, ResolvedModelRoute, WireApi,
};
use mai_protocol::{
    AgentRole, CredentialChange, CustomProviderConfig, ProviderConfig, ProviderConfigSource,
    ProviderCredentialChanges, ProvidersConfigRequest,
};
use serde_json::{Value, json};

use crate::{Result, RuntimeError};

use super::{projection::text_model_type, routes};

pub fn replace_accounts(
    current: &AgentModelConfig,
    request: ProvidersConfigRequest,
) -> Result<AgentModelConfig> {
    let mut accounts = BTreeMap::new();
    for ProviderConfig {
        id,
        source,
        credentials,
    } in request.providers
    {
        let id = AccountId::new(id).map_err(|_| invalid("Invalid account ID"))?;
        let existing = current.accounts.get(&id);
        let mut account = match source {
            ProviderConfigSource::Preset {
                preset_id,
                name,
                base_url,
            } => {
                let mut account = match existing.filter(|account| {
                    account
                        .template_id()
                        .is_some_and(|id| id.as_str() == preset_id)
                }) {
                    Some(account) => account.clone(),
                    None => account_template(&preset_id)?.account,
                };
                account.name = name;
                account.base_url = base_url;
                account
            }
            ProviderConfigSource::Custom { config } => custom_account(existing, config)?,
        };
        validate_endpoint(&account.base_url)?;
        let existing = existing.filter(|previous| same_credential_scope(previous, &account));
        if account.authentication == AccountAuthenticationMethod::ChatGpt && existing.is_none() {
            return Err(invalid(
                "Changing a ChatGPT credential scope requires a registered SDK session",
            ));
        }
        if existing.is_none() {
            account.delegated_authorization = None;
        }
        apply_credentials(&mut account, existing, credentials)?;
        account.validate_declarations(&id).map_err(|_| {
            RuntimeError::InvalidInput(format!("SDK rejected account `{id}` declarations"))
        })?;
        if accounts.insert(id, account).is_some() {
            return Err(invalid("Duplicate account ID"));
        }
    }
    Ok(AgentModelConfig {
        accounts,
        routes: current.routes.clone(),
    })
}

fn custom_account(
    existing: Option<&AccountConfig>,
    config: CustomProviderConfig,
) -> Result<AccountConfig> {
    let protocol = config
        .protocol
        .parse()
        .map_err(|_| invalid("Invalid account protocol"))?;
    let mut account =
        if let Some(existing) = existing.filter(|account| account.template_id().is_none()) {
            existing.clone()
        } else {
            serde_json::from_value(json!({
                "name": config.name,
                "base_url": config.base_url,
                "catalog": { "source": "explicit", "models": [] },
            }))
            .map_err(|_| invalid("Invalid custom account declaration"))?
        };
    account.name = config.name;
    account.base_url = config.base_url;
    account.protocol = protocol;
    if let Some(catalog) = config.catalog {
        let models = catalog
            .models
            .into_iter()
            .map(|model| {
                let mut metadata = model.metadata;
                if metadata
                    .insert("slug".into(), Value::String(model.id))
                    .is_some()
                    || model
                        .options
                        .get("binding")
                        .and_then(|binding| binding.pointer("/request/headers"))
                        .is_some()
                {
                    return Err(invalid(
                        "Model IDs and model headers must use their dedicated fields",
                    ));
                }
                serde_json::from_value(json!({ "base": metadata, "extra": model.options }))
                    .map_err(|_| invalid("Invalid custom model declaration"))
            })
            .collect::<Result<_>>()?;
        match &mut account.catalog {
            AccountModelCatalogConfig::Bundled {
                additional_models, ..
            } => *additional_models = models,
            AccountModelCatalogConfig::Explicit {
                models: declared, ..
            } => *declared = models,
        }
    }
    Ok(account)
}

pub(super) fn account_template(template_id: &str) -> Result<AccountTemplate> {
    AccountCatalogRegistry::builtin()
        .map_err(|_| invalid("SDK account catalog is unavailable"))?
        .templates
        .into_iter()
        .find(|template| template.id.as_str() == template_id)
        .ok_or_else(|| invalid("Unknown account template"))
}

pub fn resolve_provider_model(
    models: &AgentModelConfig,
    provider_id: &str,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<ResolvedModelRoute> {
    let id = AccountId::new(provider_id).map_err(|_| invalid("Invalid account ID"))?;
    let account = models
        .accounts
        .get(&id)
        .ok_or_else(|| invalid("Account was not found"))?;
    let model_id = match model.filter(|value| !value.trim().is_empty()) {
        Some(model) => model.to_owned(),
        None => {
            let catalog = account
                .selectable_catalog(Some(text_model_type!()))
                .map_err(|_| invalid("SDK could not resolve the account catalog"))?;
            let executor = models
                .routes
                .get(&routes::role_id(AgentRole::Executor))
                .filter(|route| route.account_id == id)
                .map(|route| route.model_id.clone());
            let suggested = account
                .template_id()
                .map(|id| account_template(id.as_str()))
                .transpose()?
                .map(|template| template.suggested_model_id);
            executor
                .into_iter()
                .chain(suggested)
                .find(|id| catalog.iter().any(|entry| entry.model.base.slug == *id))
                .or_else(|| catalog.first().map(|entry| entry.model.base.slug.clone()))
                .ok_or_else(|| invalid("Account has no selectable text model"))?
        }
    };
    let route = routes::resolve_selection(
        models,
        AgentRoleId::new("provider-test").expect("测试角色 ID 有效"),
        &ModelRouteConfig {
            account_id: id,
            model_id,
            effort: effort.map(ReasoningEffort::new),
        },
    )?;
    let has_account_headers = route
        .endpoint
        .http_headers
        .as_ref()
        .is_some_and(|headers| !headers.is_empty());
    let has_model_headers = !route.model.extra.binding.request.headers.is_empty();
    if route.endpoint.bearer_token.is_none()
        && route.endpoint.authorization.is_none()
        && !has_account_headers
        && !has_model_headers
    {
        return Err(invalid("Account has no available credential"));
    }
    Ok(route)
}

fn same_credential_scope(current: &AccountConfig, next: &AccountConfig) -> bool {
    current.base_url.trim_end_matches('/') == next.base_url.trim_end_matches('/')
        && current.template_id() == next.template_id()
        && current.protocol == next.protocol
        && current.authentication == next.authentication
}

fn validate_endpoint(value: &str) -> Result<()> {
    let endpoint =
        reqwest::Url::parse(value).map_err(|_| invalid("Invalid account endpoint URL"))?;
    if !matches!(endpoint.scheme(), "http" | "https")
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return Err(invalid(
            "Account endpoint must be HTTP(S) without user info, query, or fragment",
        ));
    }
    Ok(())
}

fn apply_credentials(
    account: &mut AccountConfig,
    existing: Option<&AccountConfig>,
    changes: ProviderCredentialChanges,
) -> Result<()> {
    account.bearer_token = update_secret(
        changes.bearer_token,
        existing.and_then(|account| account.bearer_token.clone()),
        |token| !token.trim().is_empty() && reqwest::header::HeaderValue::from_str(token).is_ok(),
    )?;
    account.bearer_token_env = update_secret(
        changes.bearer_token_env,
        existing.and_then(|account| account.bearer_token_env.clone()),
        |name| !name.trim().is_empty() && !name.contains(['=', '\0']),
    )?;
    account.http_headers = update_secret(
        changes.http_headers,
        existing
            .and_then(|account| account.http_headers.clone())
            .map(BTreeMap::from_iter),
        valid_headers,
    )?
    .map(HashMap::from_iter);

    let next_protocols = model_protocols(account)?;
    let old_protocols = existing
        .map(model_protocols)
        .transpose()?
        .unwrap_or_default();
    let mut changes = changes.model_headers;
    let models = match &mut account.catalog {
        AccountModelCatalogConfig::Bundled {
            additional_models, ..
        } => additional_models,
        AccountModelCatalogConfig::Explicit { models, .. } => models,
    };
    for model in models {
        let id = &model.base.slug;
        let previous = existing
            .filter(|_| {
                old_protocols
                    .get(id)
                    .is_some_and(|wire| Some(wire) == next_protocols.get(id))
            })
            .and_then(|account| {
                account
                    .model_overrides()
                    .iter()
                    .find(|model| model.base.slug == *id)
            })
            .and_then(|model| model.extra.get("binding"))
            .and_then(|binding| binding.pointer("/request/headers"))
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| invalid("Invalid saved model headers"))?;
        if let Some(headers) = update_secret(changes.remove(id), previous, valid_headers)? {
            let binding = model
                .extra
                .entry("binding".to_owned())
                .or_insert_with(|| json!({}));
            let request = binding
                .as_object_mut()
                .and_then(|binding| {
                    binding
                        .entry("request")
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                })
                .ok_or_else(|| invalid("Invalid model request declaration"))?;
            request.insert("headers".into(), json!(headers));
        } else if let Some(request) = model
            .extra
            .get_mut("binding")
            .and_then(|binding| binding.pointer_mut("/request"))
            .and_then(Value::as_object_mut)
        {
            request.remove("headers");
            if request.is_empty()
                && let Some(binding) = model
                    .extra
                    .get_mut("binding")
                    .and_then(Value::as_object_mut)
            {
                binding.remove("request");
                if binding.is_empty() {
                    model.extra.remove("binding");
                }
            }
        }
    }
    if !changes.is_empty() {
        return Err(invalid(
            "Model header changes require a manually declared model",
        ));
    }
    Ok(())
}

fn model_protocols(account: &AccountConfig) -> Result<BTreeMap<String, WireApi>> {
    account
        .effective_catalog(None)
        .map_err(|_| invalid("Invalid SDK model catalog"))
        .map(|catalog| {
            catalog
                .into_iter()
                .map(|entry| {
                    (
                        entry.model.base.slug,
                        entry.model.extra.binding.transport.protocol,
                    )
                })
                .collect()
        })
}

fn valid_headers(headers: &BTreeMap<String, String>) -> bool {
    !headers.is_empty()
        && headers.iter().all(|(name, value)| {
            reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_ok()
                && reqwest::header::HeaderValue::from_str(value).is_ok()
        })
}

fn update_secret<T>(
    change: Option<CredentialChange<T>>,
    previous: Option<T>,
    valid: impl FnOnce(&T) -> bool,
) -> Result<Option<T>> {
    match change {
        None | Some(CredentialChange::Keep) => Ok(previous),
        Some(CredentialChange::Clear) => Ok(None),
        Some(CredentialChange::Set { value }) if valid(&value) => Ok(Some(value)),
        Some(CredentialChange::Set { .. }) => {
            Err(invalid("Credential set requires a valid non-empty value"))
        }
    }
}

fn invalid(message: &str) -> RuntimeError {
    RuntimeError::InvalidInput(message.into())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::config::projection::providers_response_from_models;

    fn request(
        endpoint: &str,
        protocol: &str,
        credentials: Value,
        models: Value,
    ) -> ProvidersConfigRequest {
        serde_json::from_value(json!({ "providers": [{
            "id": "sandbox", "source": "custom",
            "config": { "name": "Sandbox", "base_url": endpoint, "protocol": protocol, "catalog": { "models": models } },
            "credentials": credentials,
        }] })).unwrap()
    }

    #[test]
    fn write_only_credentials_follow_account_and_model_scope() {
        let empty = AgentModelConfig {
            accounts: BTreeMap::new(),
            routes: BTreeMap::new(),
        };
        let endpoint = "https://sandbox.invalid/v1";
        let protocol = "open_ai_compatible";
        let models = json!([{ "id": "local-model" }]);
        let set = request(
            endpoint,
            protocol,
            json!({
                "bearer_token": { "op": "set", "value": "fixture-bearer" },
                "bearer_token_env": { "op": "set", "value": "FIXTURE_UNUSED_ENV" },
                "http_headers": { "op": "set", "value": { "x-account-private": "account-private-value" } },
                "model_headers": { "local-model": { "op": "set", "value": { "x-model-private": "model-private-value" } } },
            }),
            models.clone(),
        );
        let saved = replace_accounts(&empty, set).unwrap();
        let keep = replace_accounts(
            &saved,
            request(
                endpoint,
                protocol,
                json!({ "bearer_token": { "op": "keep" } }),
                models.clone(),
            ),
        )
        .unwrap();
        assert_eq!(saved, keep);
        let view = providers_response_from_models(&saved).unwrap();
        assert_eq!(view.providers[0].models_with_headers, ["local-model"]);
        let public = serde_json::to_string(&view).unwrap();
        for secret in [
            "fixture-bearer",
            "FIXTURE_UNUSED_ENV",
            "x-account-private",
            "account-private-value",
            "x-model-private",
            "model-private-value",
        ] {
            assert!(!public.contains(secret));
        }

        let cleared = replace_accounts(&saved, request(endpoint, protocol, json!({
            "bearer_token": {"op": "clear"}, "bearer_token_env": {"op": "clear"}, "http_headers": {"op": "clear"},
            "model_headers": {"local-model": {"op": "clear"}},
        }), models.clone())).unwrap();
        let no_secrets = |models: AgentModelConfig| {
            let account = models.accounts.into_values().next().unwrap();
            assert_eq!(
                (
                    account.bearer_token,
                    account.bearer_token_env,
                    account.http_headers
                ),
                (None, None, None)
            );
        };
        assert!(
            providers_response_from_models(&cleared).unwrap().providers[0]
                .models_with_headers
                .is_empty()
        );
        no_secrets(cleared);
        let moved = replace_accounts(
            &saved,
            request(
                "https://different.invalid/v1",
                protocol,
                json!({}),
                models.clone(),
            ),
        )
        .unwrap();
        assert!(
            providers_response_from_models(&moved).unwrap().providers[0]
                .models_with_headers
                .is_empty()
        );
        no_secrets(moved);
        let switched =
            replace_accounts(&saved, request(endpoint, "open_ai", json!({}), models)).unwrap();
        no_secrets(switched);
    }

    #[test]
    fn model_header_keep_requires_the_same_wire_protocol() {
        let empty = AgentModelConfig {
            accounts: BTreeMap::new(),
            routes: BTreeMap::new(),
        };
        let endpoint = "https://sandbox.invalid/v1";
        let protocol = "open_ai_compatible";
        let saved = replace_accounts(&empty, request(endpoint, protocol, json!({
            "model_headers": { "local-model": { "op": "set", "value": { "x-model-private": "model-private-value" } } },
        }), json!([{ "id": "local-model" }]))).unwrap();
        let swapped = replace_accounts(&saved, request(endpoint, protocol, json!({}), json!([{
            "id": "local-model", "options": { "binding": { "transport": { "protocol": "responses" } } },
        }]))).unwrap();
        let view = providers_response_from_models(&swapped).unwrap();
        assert_eq!(view.providers[0].models[0].transport.protocol, "responses");
        assert_eq!(
            view.providers[0].models[0].max_output_token_field,
            Some(mai_protocol::OutputTokenField::Omit)
        );
        assert!(view.providers[0].models_with_headers.is_empty());
    }
}
