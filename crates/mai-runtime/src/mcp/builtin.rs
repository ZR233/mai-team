//! mai 产品内置 MCP server 目录与可用性计算。
//!
use std::collections::BTreeMap;

use any_agent::model::{AccountConfig, AgentModelConfig};
use mai_protocol::{McpServerConfig, McpServerTransport};

use super::config::{EffectiveMcpServer, McpAvailability};
use crate::config::MaiBuiltinMcpServerState;

/// mai 固定的内置 MCP server 定义。
struct BuiltinMcpServerDefinition {
    id: &'static str,
    transport: McpServerTransport,
    url: Option<&'static str>,
    command: Option<&'static str>,
    args: &'static [&'static str],
    env: &'static [(&'static str, &'static str)],
    credential_env_var: Option<&'static str>,
    startup_timeout_secs: Option<u64>,
    tool_timeout_secs: Option<u64>,
}

/// 优先按 preset id 识别 Zhipu Coding Plan 凭据。
const ZHIPU_PRESET_IDS: &[&str] = &["zhipu-coding-plan", "zhipu"];

/// 兜底按 base_url 端点主机识别 Zhipu 凭据。
const ZHIPU_ENDPOINT_HOSTS: &[&str] = &["open.bigmodel.cn"];

const BUILTIN_MCP_SERVERS: &[BuiltinMcpServerDefinition] = &[
    BuiltinMcpServerDefinition {
        id: "zhipu_search",
        transport: McpServerTransport::StreamableHttp,
        url: Some("https://open.bigmodel.cn/api/mcp/web_search_prime/mcp"),
        command: None,
        args: &[],
        env: &[],
        credential_env_var: None,
        startup_timeout_secs: None,
        tool_timeout_secs: None,
    },
    BuiltinMcpServerDefinition {
        id: "zhipu_reader",
        transport: McpServerTransport::StreamableHttp,
        url: Some("https://open.bigmodel.cn/api/mcp/web_reader/mcp"),
        command: None,
        args: &[],
        env: &[],
        credential_env_var: None,
        startup_timeout_secs: None,
        tool_timeout_secs: None,
    },
    BuiltinMcpServerDefinition {
        id: "zhipu_zread",
        transport: McpServerTransport::StreamableHttp,
        url: Some("https://open.bigmodel.cn/api/mcp/zread/mcp"),
        command: None,
        args: &[],
        env: &[],
        credential_env_var: None,
        startup_timeout_secs: None,
        tool_timeout_secs: None,
    },
    BuiltinMcpServerDefinition {
        id: "zhipu_vision",
        transport: McpServerTransport::Stdio,
        url: None,
        command: Some("npx"),
        args: &["-y", "@z_ai/mcp-server"],
        env: &[
            ("Z_AI_MODE", "ZHIPU"),
            // npm server 默认 32768，会显著放大简单图片冒烟的延迟和上下文。
            ("Z_AI_VISION_MODEL_MAX_TOKENS", "4096"),
        ],
        credential_env_var: Some("Z_AI_API_KEY"),
        // 首次运行可能需要由 npx 下载内置 server；后续 generation 会复用 npm cache。
        startup_timeout_secs: Some(60),
        // 上游 vision server 自身默认请求超时为 300 秒；仅对该 server 放宽，
        // 不改变其他内置 MCP 的快速失败语义。
        tool_timeout_secs: Some(360),
    },
];

/// 用产品开关和当前账户凭据计算内置服务器的连接状态。
pub(super) fn effective_servers(
    builtin_states: &BTreeMap<String, MaiBuiltinMcpServerState>,
    models: &AgentModelConfig,
) -> BTreeMap<String, EffectiveMcpServer> {
    let token = resolve_zhipu_token(models);
    BUILTIN_MCP_SERVERS
        .iter()
        .map(|definition| {
            let enabled = builtin_states
                .get(definition.id)
                .is_none_or(|state| state.enabled);
            let availability = if !enabled {
                McpAvailability::Disabled
            } else if token.is_some() {
                McpAvailability::Ready
            } else {
                McpAvailability::MissingCredential
            };
            let config = definition.config(token.as_deref());
            (
                definition.id.to_owned(),
                EffectiveMcpServer::new(definition.id, config, "builtIn", availability),
            )
        })
        .collect()
}

/// 按 preset 优先、端点兜底的顺序选择唯一的 Zhipu 凭据。
fn resolve_zhipu_token(models: &AgentModelConfig) -> Option<String> {
    models
        .accounts
        .values()
        .filter(|provider| {
            provider
                .template_id()
                .is_some_and(|preset| ZHIPU_PRESET_IDS.contains(&preset.as_str()))
        })
        .find_map(AccountConfig::resolved_bearer_token)
        .or_else(|| {
            models.accounts.values().find_map(|provider| {
                let matches_endpoint = reqwest::Url::parse(&provider.base_url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_string))
                    .is_some_and(|host| ZHIPU_ENDPOINT_HOSTS.contains(&host.as_str()));
                matches_endpoint
                    .then(|| provider.resolved_bearer_token())
                    .flatten()
            })
        })
}

impl BuiltinMcpServerDefinition {
    fn config(&self, token: Option<&str>) -> McpServerConfig {
        let mut env = self
            .env
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect::<BTreeMap<_, _>>();
        if let (Some(key), Some(token)) = (self.credential_env_var, token) {
            env.insert(key.to_string(), token.to_string());
        }
        McpServerConfig {
            enabled: token.is_some(),
            transport: self.transport,
            command: self.command.map(ToOwned::to_owned),
            args: self.args.iter().map(|arg| (*arg).to_string()).collect(),
            env,
            cwd: None,
            url: self.url.map(ToOwned::to_owned),
            bearer_token: token.map(ToOwned::to_owned),
            headers: BTreeMap::new(),
            startup_timeout_secs: self.startup_timeout_secs,
            tool_timeout_secs: self.tool_timeout_secs,
            enabled_tools: None,
            ..Default::default()
        }
    }
}
