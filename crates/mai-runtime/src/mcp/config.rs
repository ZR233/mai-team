use std::collections::BTreeMap;

use any_agent::model::AgentModelConfig;
use mai_protocol::{McpServerConfig, McpServerDescriptor, McpServerTransport};
use reqwest::Url;
use reqwest::header::{HeaderName, HeaderValue};

use super::builtin;
use crate::config::MaiBuiltinMcpServerState;
use crate::{Result, RuntimeError};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct EffectiveMcpServer {
    pub(crate) config: McpServerConfig,
    pub(crate) descriptor: McpServerDescriptor,
    pub(crate) availability: McpAvailability,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum McpAvailability {
    Ready,
    Disabled,
    MissingCredential,
}

pub(crate) fn effective_servers(
    users: &BTreeMap<String, McpServerConfig>,
    builtin_states: &BTreeMap<String, MaiBuiltinMcpServerState>,
    models: &AgentModelConfig,
) -> Result<BTreeMap<String, EffectiveMcpServer>> {
    let mut servers = builtin::effective_servers(builtin_states, models);
    for (id, config) in users {
        if servers.contains_key(id) {
            return Err(RuntimeError::InvalidInput(format!(
                "MCP server id '{id}' is reserved"
            )));
        }
        validate(id, config)?;
        let mut config = config.clone();
        config.bearer_token = config
            .bearer_token
            .filter(|token| !token.trim().is_empty())
            .or_else(|| {
                config
                    .bearer_token_env
                    .as_ref()
                    .and_then(|var| std::env::var(var).ok())
                    .filter(|token| !token.trim().is_empty())
            });
        let availability = if !config.enabled {
            McpAvailability::Disabled
        } else if config.transport == McpServerTransport::StreamableHttp
            && config.bearer_token_env.is_some()
            && config.bearer_token.is_none()
        {
            McpAvailability::MissingCredential
        } else {
            McpAvailability::Ready
        };
        servers.insert(
            id.clone(),
            EffectiveMcpServer::new(id, config, "user", availability),
        );
    }
    Ok(servers)
}

impl EffectiveMcpServer {
    pub(super) fn new(
        id: &str,
        config: McpServerConfig,
        source: &str,
        availability: McpAvailability,
    ) -> Self {
        let (transport, endpoint) = match config.transport {
            McpServerTransport::Stdio => ("stdio", config.command.clone().unwrap_or_default()),
            McpServerTransport::StreamableHttp => {
                let endpoint = config
                    .url
                    .as_deref()
                    .and_then(|url| Url::parse(url).ok())
                    .map(|mut url| {
                        let _ = url.set_username("");
                        let _ = url.set_password(None);
                        url.set_query(None);
                        url.set_fragment(None);
                        url.to_string()
                    })
                    .unwrap_or_default();
                ("streamableHttp", endpoint)
            }
        };
        Self {
            descriptor: McpServerDescriptor {
                id: id.to_owned(),
                source: source.to_owned(),
                transport: transport.to_owned(),
                endpoint,
                built_in: source == "builtIn",
            },
            config,
            availability,
        }
    }
}

fn validate(id: &str, config: &McpServerConfig) -> Result<()> {
    let invalid =
        |message: &str| RuntimeError::InvalidInput(format!("MCP server '{id}': {message}"));
    if id.is_empty()
        || !id
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-'))
    {
        return Err(invalid(
            "identifier must contain only ASCII letters, digits, '_' and '-'",
        ));
    }
    if !config.enabled {
        return Ok(());
    }
    if [config.startup_timeout_secs, config.tool_timeout_secs].contains(&Some(0)) {
        return Err(invalid("timeouts must be greater than zero"));
    }
    match config.transport {
        McpServerTransport::Stdio => {
            if config
                .command
                .as_deref()
                .is_none_or(|command| command.trim().is_empty())
            {
                return Err(invalid("stdio command is required"));
            }
            for key in config.env.keys() {
                if !valid_env_key(key) {
                    return Err(invalid("invalid stdio environment key"));
                }
            }
        }
        McpServerTransport::StreamableHttp => {
            if !config
                .url
                .as_deref()
                .and_then(|url| Url::parse(url).ok())
                .is_some_and(|url| matches!(url.scheme(), "http" | "https"))
            {
                return Err(invalid("streamable HTTP requires an http or https URL"));
            }
            if config
                .bearer_token_env
                .as_deref()
                .is_some_and(|key| !valid_env_key(key))
            {
                return Err(invalid("invalid bearer token environment key"));
            }
            if config.headers.iter().any(|(key, value)| {
                HeaderName::try_from(key.as_str()).is_err()
                    || HeaderValue::try_from(value.as_str()).is_err()
            }) {
                return Err(invalid("invalid HTTP header"));
            }
        }
    }
    Ok(())
}

fn valid_env_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
}
