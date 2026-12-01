use std::collections::{BTreeMap, HashMap};

use mai_protocol::{
    AccountCredentialChanges, AccountRequest, AccountSource, AccountSummary, AccountsConfigRequest,
    AccountsResponse, CredentialChange,
};
use pl_model::config::{
    AccountAuthenticationMethod, AccountConfig, AccountId, AccountModelCatalogConfig,
    AccountModelOverride, AccountTemplate, AgentModelConfig, AgentRoleId, ModelRouteConfig,
    ReasoningEffort, ResolvedModelRoute, builtin_account_catalog, model_descriptor,
};
use serde_json::{Map, Value};

use crate::{Result, RuntimeError};

pub fn replace_accounts(
    current: &AgentModelConfig,
    request: AccountsConfigRequest,
) -> Result<AgentModelConfig> {
    let mut accounts = BTreeMap::new();
    for AccountRequest {
        id,
        source,
        credentials,
        connection_modes,
    } in request.accounts
    {
        let id = AccountId::new(id)?;
        let existing = current.accounts.get(&id);
        let mut account = match source {
            AccountSource::Template {
                template_id,
                name,
                base_url,
            } => {
                let mut account = existing
                    .filter(|account| {
                        account
                            .template_id()
                            .is_some_and(|id| id.as_str() == template_id)
                    })
                    .cloned()
                    .map(Ok)
                    .unwrap_or_else(|| account_template(&template_id).map(|item| item.account))?;
                account.name = name;
                account.base_url = base_url;
                account
            }
            AccountSource::Custom { config } => {
                if config.bearer_token.is_some()
                    || config.bearer_token_env.is_some()
                    || config.http_headers.is_some()
                    || config
                        .model_overrides()
                        .iter()
                        .any(|model| model_headers(model).is_some())
                    || config.chatgpt_account.is_some()
                {
                    return Err(RuntimeError::InvalidInput(
                        "account credentials must be supplied through the credentials field".into(),
                    ));
                }
                config
            }
        };
        // PL 向该地址发送此作用域下的凭据。
        let endpoint = reqwest::Url::parse(&account.base_url).map_err(|_| {
            RuntimeError::InvalidInput(format!("account `{id}` has an invalid endpoint URL"))
        })?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(RuntimeError::InvalidInput(format!(
                "account `{id}` endpoint must be an HTTP(S) URL without user info, query, or fragment"
            )));
        }
        let existing = existing.filter(|existing| same_credential_scope(existing, &account));
        apply_credentials(&mut account, existing, credentials)?;
        if account.authentication == AccountAuthenticationMethod::ChatGpt {
            let existing = existing.ok_or_else(|| {
                RuntimeError::InvalidInput(
                    "ChatGPT accounts require a registered PL credential session".into(),
                )
            })?;
            account.chatgpt_account = existing.chatgpt_account.clone();
            account.chatgpt_credentials = existing.chatgpt_credentials.clone();
            account.chatgpt_session = existing.chatgpt_session.clone();
            account.delegated_authorization = existing.delegated_authorization.clone();
        }
        for (model_id, mode) in connection_modes {
            account.set_model_connection_mode(&model_id, mode)?;
        }
        account.validate_declarations(&id)?;
        if accounts.insert(id.clone(), account).is_some() {
            return Err(RuntimeError::InvalidInput(format!(
                "duplicate account id: {id}"
            )));
        }
    }
    Ok(AgentModelConfig {
        accounts,
        routes: current.routes.clone(),
    })
}

pub(super) fn account_template(template_id: &str) -> Result<AccountTemplate> {
    builtin_account_catalog()?
        .templates
        .into_iter()
        .find(|template| template.id.as_str() == template_id)
        .ok_or_else(|| {
            RuntimeError::InvalidInput(format!("unknown account template: {template_id}"))
        })
}

pub fn accounts_response(models: &AgentModelConfig) -> AccountsResponse {
    AccountsResponse {
        accounts: models
            .accounts
            .iter()
            .map(|(id, account)| {
                let (models, catalog_error) = match account.effective_catalog(None) {
                    Ok(entries) => (entries.iter().map(model_descriptor).collect(), None),
                    Err(_) => (
                        Vec::new(),
                        Some("PL could not resolve the account model catalog".into()),
                    ),
                };
                AccountSummary {
                    id: id.to_string(),
                    config: account.into(),
                    models,
                    catalog_error,
                    has_api_key: account.resolved_bearer_token().is_some(),
                    has_bearer_token_env: account.bearer_token_env.is_some(),
                    has_http_headers: account
                        .http_headers
                        .as_ref()
                        .is_some_and(|headers| !headers.is_empty()),
                }
            })
            .collect(),
    }
}

pub fn resolve_account_model(
    models: &AgentModelConfig,
    id: &str,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<ResolvedModelRoute> {
    let account_id = AccountId::new(id)?;
    let account = models.accounts.get(&account_id).ok_or_else(|| {
        RuntimeError::InvalidInput(format!("account `{account_id}` was not found"))
    })?;
    let role = AgentRoleId::new("account-test")?;
    let executor = models.routes.get(&AgentRoleId::new("executor")?);
    let model_id = match model.filter(|value| !value.trim().is_empty()) {
        Some(model) => model.to_owned(),
        None => {
            let catalog = account.selectable_catalog(Some(pl_model::model::ModelType::Text))?;
            let suggested_model = account
                .template_id()
                .map(|id| account_template(id.as_str()))
                .transpose()?
                .map(|template| template.suggested_model_id);
            let assigned_model = executor
                .filter(|route| route.account_id == account_id)
                .map(|route| route.model_id.clone());
            assigned_model
                .into_iter()
                .chain(suggested_model)
                .find(|id| catalog.iter().any(|entry| entry.model.base.slug == *id))
                .or_else(|| catalog.first().map(|entry| entry.model.base.slug.clone()))
                .ok_or_else(|| {
                    RuntimeError::InvalidInput(format!(
                        "account `{account_id}` has no selectable text model"
                    ))
                })?
        }
    };
    super::resolve_selection(
        models,
        role,
        &ModelRouteConfig {
            account_id,
            model_id,
            effort: effort
                .filter(|value| !value.trim().is_empty())
                .map(ReasoningEffort::new),
        },
    )
}

pub fn require_account_session(
    models: &AgentModelConfig,
    route: &ResolvedModelRoute,
) -> Result<()> {
    if models.accounts[&route.account_id].authentication == AccountAuthenticationMethod::ChatGpt
        && route.endpoint.authorization.is_none()
    {
        return Err(RuntimeError::InvalidInput(format!(
            "ChatGPT account `{}` has no registered PL credential session",
            route.account_id
        )));
    }
    Ok(())
}

fn same_credential_scope(existing: &AccountConfig, next: &AccountConfig) -> bool {
    existing.base_url.trim_end_matches('/') == next.base_url.trim_end_matches('/')
        && existing.template_id() == next.template_id()
        && existing.protocol == next.protocol
        && existing.authentication == next.authentication
}

fn apply_credentials(
    next: &mut AccountConfig,
    existing: Option<&AccountConfig>,
    changes: AccountCredentialChanges,
) -> Result<()> {
    let text_present = |value: &String| !value.trim().is_empty();
    let headers_present = |headers: &HashMap<String, String>| {
        !headers.is_empty()
            && headers.iter().all(|(name, value)| {
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_ok()
                    && reqwest::header::HeaderValue::from_str(value).is_ok()
            })
    };
    next.bearer_token = apply_change(
        changes.bearer_token,
        existing.and_then(|value| value.bearer_token.clone()),
        text_present,
    )?;
    next.bearer_token_env = apply_change(
        changes.bearer_token_env,
        existing.and_then(|value| value.bearer_token_env.clone()),
        text_present,
    )?;
    next.http_headers = apply_change(
        changes.http_headers,
        existing.and_then(|value| value.http_headers.clone()),
        headers_present,
    )?;
    let mut changes = changes.model_headers;
    let models = match &mut next.catalog {
        AccountModelCatalogConfig::Bundled {
            additional_models, ..
        } => additional_models,
        AccountModelCatalogConfig::Explicit { models, .. } => models,
    };
    for model in models {
        let previous = existing
            .and_then(|account| {
                account
                    .model_overrides()
                    .iter()
                    .find(|previous| previous.base.slug == model.base.slug)
            })
            .and_then(model_headers)
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| RuntimeError::InvalidInput("invalid saved model headers".into()))?;
        let value = apply_change(changes.remove(&model.base.slug), previous, headers_present)?;
        if let Some(headers) = value {
            let binding = model
                .extra
                .entry("binding")
                .or_insert_with(|| Value::Object(Map::new()));
            let request = binding
                .as_object_mut()
                .and_then(|binding| {
                    binding
                        .entry("request")
                        .or_insert_with(|| Value::Object(Map::new()))
                        .as_object_mut()
                })
                .ok_or_else(|| {
                    RuntimeError::InvalidInput("invalid model request declaration".into())
                })?;
            request.insert("headers".into(), serde_json::json!(headers));
        } else if let Some(request) = model
            .extra
            .get_mut("binding")
            .and_then(|binding| binding.get_mut("request"))
            .and_then(Value::as_object_mut)
        {
            request.remove("headers");
        }
    }
    if !changes.is_empty() {
        return Err(RuntimeError::InvalidInput(
            "model header changes require a declared model".into(),
        ));
    }
    Ok(())
}

fn apply_change<T>(
    change: Option<CredentialChange<T>>,
    existing: Option<T>,
    is_present: impl FnOnce(&T) -> bool,
) -> Result<Option<T>> {
    match change {
        None => Ok(existing),
        Some(CredentialChange::Clear) => Ok(None),
        Some(CredentialChange::Set { value }) if is_present(&value) => Ok(Some(value)),
        Some(CredentialChange::Set { .. }) => Err(RuntimeError::InvalidInput(
            "credential changes must contain a valid non-empty value".into(),
        )),
    }
}

fn model_headers(model: &AccountModelOverride) -> Option<&Value> {
    model.extra.get("binding")?.pointer("/request/headers")
}

#[cfg(test)]
mod tests {
    use pl_model::{model::ModelDefinition, protocol::providers::openai};
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn account_credentials_are_write_only_and_scoped_to_the_same_endpoint() {
        let id = AccountId::new("custom").unwrap();
        let endpoint = openai::compatible_endpoint("Sandbox", "http://localhost:9000/v1");
        let mut definition = ModelDefinition::compatible("sandbox-model");
        definition
            .extra
            .binding
            .request
            .headers
            .insert("x-model-auth".into(), "fixture-model-secret".into());
        let mut account = AccountConfig::from_explicit_models(endpoint, vec![definition]);
        account.bearer_token = Some("fixture-account-token".into());
        account.bearer_token_env = Some("FIXTURE_TOKEN_ENV".into());
        account.http_headers = Some(HashMap::from([("x-auth".into(), "fixture-header".into())]));
        let current = AgentModelConfig {
            accounts: BTreeMap::from([(id.clone(), account.clone())]),
            routes: BTreeMap::new(),
        };

        let public = serde_json::to_value(accounts_response(&current)).unwrap();
        for secret in [
            "fixture-model-secret",
            "fixture-account-token",
            "FIXTURE_TOKEN_ENV",
            "fixture-header",
        ] {
            assert!(!public.to_string().contains(secret));
        }
        let redacted: AccountConfig =
            serde_json::from_value(public["accounts"][0]["config"].clone()).unwrap();
        let request = |config, credentials| AccountsConfigRequest {
            accounts: vec![AccountRequest {
                id: id.to_string(),
                source: AccountSource::Custom { config },
                credentials,
                connection_modes: BTreeMap::new(),
            }],
        };
        let unchanged =
            replace_accounts(&current, request(redacted.clone(), Default::default())).unwrap();
        assert_eq!(unchanged.accounts[&id], account);
        let cleared = replace_accounts(
            &current,
            request(
                redacted.clone(),
                AccountCredentialChanges {
                    bearer_token: Some(CredentialChange::Clear),
                    model_headers: HashMap::from([(
                        "sandbox-model".into(),
                        CredentialChange::Clear,
                    )]),
                    ..Default::default()
                },
            ),
        )
        .unwrap();
        assert!(cleared.accounts[&id].bearer_token.is_none());
        assert!(model_headers(&cleared.accounts[&id].model_overrides()[0]).is_none());
        let mut moved = redacted;
        moved.base_url = "http://localhost:9001/v1".into();
        let moved = replace_accounts(&current, request(moved, Default::default())).unwrap();
        assert!(moved.accounts[&id].bearer_token.is_none());
        assert!(moved.accounts[&id].bearer_token_env.is_none());
        assert!(moved.accounts[&id].http_headers.is_none());
        assert!(model_headers(&moved.accounts[&id].model_overrides()[0]).is_none());
    }
}
