use std::collections::{BTreeMap, BTreeSet};

use mai_docker::{DockerClient, DockerExecutor};
use mai_protocol::{McpServerConfig, McpStartupStatus};
use pl_model::config::AgentModelConfig;
use pl_tool::command::ExecutorCommandBackend;
use pl_tool::environment::{ExecutionEnvironment, ExecutionOs, ShellDialect};
use pl_tool::mcp::config::{EffectiveMcpServerConfig, McpExecutionContext, McpServerTransport};
use pl_tool::mcp::{
    McpAvailabilityKind, McpConnector, McpResetScope, McpRuntime, McpRuntimeHandle,
};
use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use super::McpServerStatus;
use super::builtin;
use crate::config::MaiBuiltinMcpServerState;
use crate::{Result, RuntimeError};

pub(crate) struct ContainerMcpSettings {
    pub(crate) enabled: bool,
    pub(crate) user_servers: BTreeMap<String, McpServerConfig>,
    pub(crate) builtin_servers: BTreeMap<String, MaiBuiltinMcpServerState>,
    pub(crate) models: AgentModelConfig,
}

/// 单个 agent 容器对应的 PL MCP runtime 产品包装。
///
/// PL `McpConnector` 通过 sidecar 执行 stdio，HTTP 保持宿主直连。
pub(crate) struct ContainerMcpRuntime {
    docker: DockerClient,
    sidecar_container_id: String,
    handle: McpRuntimeHandle,
    sidecar_commands: ExecutorCommandBackend,
    connection: Mutex<Option<DockerExecutor>>,
    required_servers: RwLock<BTreeSet<String>>,
}

impl ContainerMcpRuntime {
    pub(crate) async fn start(
        docker: DockerClient,
        plan: mai_docker::AgentMcpSidecarPlan,
        settings: ContainerMcpSettings,
        cancellation: CancellationToken,
    ) -> Result<Self> {
        let sidecar = docker.ensure_agent_mcp_sidecar_environment(&plan).await?;
        let endpoint = async {
            let connection = docker
                .open_executor(&sidecar.id, "/workspace", cancellation)
                .await?;
            let commands = ExecutorCommandBackend::new(
                connection.executor().clone(),
                "/workspace",
                ExecutionEnvironment::for_ssh(ExecutionOs::Linux, ShellDialect::Sh, "/bin/sh"),
            )
            .map_err(|error| RuntimeError::InvalidInput(error.to_string()));
            match commands {
                Ok(commands) => Ok((connection, commands)),
                Err(error) => {
                    connection.close().await?;
                    Err(error)
                }
            }
        }
        .await;
        let (connection, sidecar_commands) = match endpoint {
            Ok(value) => value,
            Err(error) => {
                docker.delete_container(&sidecar.id).await?;
                return Err(error);
            }
        };
        let handle = McpRuntime::new(McpConnector::default()).handle();
        let runtime = Self {
            docker,
            sidecar_container_id: sidecar.id,
            handle,
            sidecar_commands,
            connection: Mutex::new(Some(connection)),
            required_servers: RwLock::new(BTreeSet::new()),
        };
        if let Err(error) = runtime
            .reconcile(
                settings.enabled,
                &settings.user_servers,
                &settings.builtin_servers,
                &settings.models,
            )
            .await
        {
            runtime.shutdown().await;
            return Err(error);
        }
        Ok(runtime)
    }

    pub(crate) fn handle(&self) -> &McpRuntimeHandle {
        &self.handle
    }

    pub(crate) async fn reconcile(
        &self,
        enabled: bool,
        user_servers: &BTreeMap<String, McpServerConfig>,
        builtin_states: &BTreeMap<String, MaiBuiltinMcpServerState>,
        models: &AgentModelConfig,
    ) -> Result<()> {
        self.handle
            .reconcile(
                self.effective_servers(enabled, user_servers, builtin_states, models)
                    .await?,
            )
            .await
            .map_err(RuntimeError::Model)
    }

    pub(crate) async fn recheck(
        &self,
        enabled: bool,
        user_servers: &BTreeMap<String, McpServerConfig>,
        builtin_states: &BTreeMap<String, MaiBuiltinMcpServerState>,
        models: &AgentModelConfig,
    ) -> Result<()> {
        let servers = self
            .effective_servers(enabled, user_servers, builtin_states, models)
            .await?;
        let required_servers = self.required_servers.read().await.clone();
        for server_id in servers.keys() {
            let result = self
                .handle
                .reset(
                    McpResetScope::Server {
                        server_id: server_id.clone(),
                    },
                    servers.clone(),
                )
                .await;
            if let Err(error) = result {
                if required_servers.contains(server_id) {
                    return Err(RuntimeError::Model(error));
                }
                tracing::warn!(
                    server_id,
                    error = %error,
                    "optional MCP server recheck failed; preserved its current generation"
                );
            }
        }
        Ok(())
    }

    async fn effective_servers(
        &self,
        enabled: bool,
        user_servers: &BTreeMap<String, McpServerConfig>,
        builtin_states: &BTreeMap<String, MaiBuiltinMcpServerState>,
        models: &AgentModelConfig,
    ) -> Result<BTreeMap<String, EffectiveMcpServerConfig>> {
        self.update_required_servers(enabled, user_servers).await;
        let mut servers = if enabled {
            effective_servers(user_servers, builtin_states, models)?
        } else {
            BTreeMap::new()
        };
        bind_execution_context(&self.sidecar_commands, &mut servers);
        Ok(servers)
    }

    async fn update_required_servers(
        &self,
        enabled: bool,
        user_servers: &BTreeMap<String, McpServerConfig>,
    ) {
        *self.required_servers.write().await = user_servers
            .iter()
            .filter_map(|(id, config)| {
                (enabled && config.enabled && config.required).then_some(id.clone())
            })
            .collect();
    }

    pub(crate) async fn statuses(&self) -> Vec<McpServerStatus> {
        let required_servers = self.required_servers.read().await;
        self.handle
            .snapshots()
            .await
            .into_iter()
            .map(|(server, snapshot)| McpServerStatus {
                required: required_servers.contains(&server),
                server,
                status: startup_status(snapshot.availability_kind),
                error: snapshot.availability_message,
            })
            .collect()
    }

    pub(crate) async fn required_failures(&self) -> Vec<McpServerStatus> {
        self.statuses()
            .await
            .into_iter()
            .filter(|status| status.required && status.status == McpStartupStatus::Failed)
            .collect()
    }

    pub(crate) async fn shutdown(&self) {
        let _ = self.handle.shutdown().await;
        if let Some(connection) = self.connection.lock().await.take()
            && let Err(error) = connection.close().await
        {
            tracing::warn!(container_id = %self.sidecar_container_id, %error,
                "agent MCP sidecar executor failed to close");
        }
        if let Err(error) = self
            .docker
            .delete_container(&self.sidecar_container_id)
            .await
        {
            tracing::warn!(
                container_id = %self.sidecar_container_id,
                "failed to delete agent MCP sidecar: {error}"
            );
        }
    }
}

/// stdio 使用同一 sidecar 执行器，HTTP 使用宿主网络与凭据；保留原始 command/env/cwd。
fn bind_execution_context(
    commands: &ExecutorCommandBackend,
    servers: &mut BTreeMap<String, EffectiveMcpServerConfig>,
) {
    for server in servers.values_mut() {
        server.execution_context = match server.config.transport {
            McpServerTransport::Stdio => McpExecutionContext::Remote {
                commands: commands.clone(),
            },
            McpServerTransport::StreamableHttp => McpExecutionContext::Host,
        };
    }
}

pub(crate) fn effective_servers(
    user_servers: &BTreeMap<String, McpServerConfig>,
    builtin_states: &BTreeMap<String, MaiBuiltinMcpServerState>,
    models: &AgentModelConfig,
) -> Result<BTreeMap<String, EffectiveMcpServerConfig>> {
    let user = user_servers
        .iter()
        .map(|(id, config)| (id.clone(), core_config(config)))
        .collect();
    builtin::validate_user_servers(&user).map_err(RuntimeError::Model)?;
    let mut effective = builtin::effective_servers(&user, builtin_states, models);
    for (id, config) in user_servers {
        if let Some(server) = effective.get_mut(id) {
            server.bearer_token = config
                .bearer_token
                .clone()
                .filter(|token| !token.trim().is_empty());
        }
    }
    for server in effective.values() {
        server
            .config
            .validate(&server.id)
            .map_err(RuntimeError::Model)?;
    }
    Ok(effective)
}

fn core_config(config: &McpServerConfig) -> pl_tool::mcp::config::McpServerConfig {
    pl_tool::mcp::config::McpServerConfig {
        enabled: config.enabled,
        required: config.required,
        startup_mode: Default::default(),
        transport: match config.transport {
            mai_protocol::McpServerTransport::Stdio => McpServerTransport::Stdio,
            mai_protocol::McpServerTransport::StreamableHttp => McpServerTransport::StreamableHttp,
        },
        command: config.command.clone(),
        args: config.args.clone(),
        env: config.env.clone(),
        cwd: config.cwd.clone(),
        url: config.url.clone(),
        bearer_token_env_var: config.bearer_token_env.clone(),
        headers: config.headers.clone(),
        startup_timeout_secs: config.startup_timeout_secs,
        tool_timeout_secs: config.tool_timeout_secs,
        enabled_tools: config.enabled_tools.clone(),
        disabled_tools: config.disabled_tools.clone(),
    }
}

fn startup_status(kind: McpAvailabilityKind) -> McpStartupStatus {
    match kind {
        McpAvailabilityKind::Available => McpStartupStatus::Ready,
        McpAvailabilityKind::Checking => McpStartupStatus::Starting,
        McpAvailabilityKind::Disabled
        | McpAvailabilityKind::MissingCredential
        | McpAvailabilityKind::Unavailable => McpStartupStatus::Failed,
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn effective(
        id: &str,
        config: pl_tool::mcp::config::McpServerConfig,
    ) -> EffectiveMcpServerConfig {
        EffectiveMcpServerConfig {
            id: id.to_string(),
            config,
            source_kind: pl_tool::mcp::config::McpServerSourceKind::User,
            source_label: id.to_string(),
            source_detail: None,
            status_kind: pl_tool::mcp::config::McpServerStatusKind::Enabled,
            status_message: None,
            mutation_policy: pl_tool::mcp::config::McpServerMutationPolicy::UserEditable,
            bearer_token: None,
            tool_effect: None,
            execution_context: McpExecutionContext::Host,
        }
    }

    #[tokio::test]
    async fn empty_mcp_reconcile_and_status_finish_without_a_peer() {
        let handle = McpRuntime::new(McpConnector::default()).handle();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            handle.reconcile(BTreeMap::new()).await.expect("空配置");
            assert!(handle.snapshots().await.is_empty());
            handle.shutdown().await.expect("关闭");
        })
        .await
        .expect("空 MCP 不应阻塞装配");
    }

    #[test]
    fn execution_context_preserves_stdio_configuration_and_host_http() {
        let commands = ExecutorCommandBackend::local("/tmp").expect("本地测试后端");
        let stdio = pl_tool::mcp::config::McpServerConfig {
            command: Some("npx".to_string()),
            args: vec!["server".to_string()],
            env: BTreeMap::from([("TOKEN".to_string(), "secret".to_string())]),
            cwd: Some("/work".to_string()),
            ..Default::default()
        };
        let http = pl_tool::mcp::config::McpServerConfig {
            transport: McpServerTransport::StreamableHttp,
            url: Some("https://mcp.example/stream".to_string()),
            ..Default::default()
        };
        let mut servers = BTreeMap::from([
            ("stdio".to_string(), effective("stdio", stdio.clone())),
            ("http".to_string(), effective("http", http.clone())),
        ]);
        bind_execution_context(&commands, &mut servers);
        assert_eq!(servers["stdio"].config, stdio);
        assert_eq!(servers["http"].config, http);
        assert_eq!(
            servers["stdio"].execution_context,
            McpExecutionContext::Remote { commands }
        );
        assert_eq!(servers["http"].execution_context, McpExecutionContext::Host);
    }

    #[test]
    fn product_config_maps_transport_timeouts_filters_and_explicit_token() {
        let source = McpServerConfig {
            transport: mai_protocol::McpServerTransport::StreamableHttp,
            url: Some("https://future.example/mcp".to_string()),
            bearer_token: Some("secret".to_string()),
            bearer_token_env: Some("FUTURE_TOKEN".to_string()),
            startup_timeout_secs: Some(17),
            tool_timeout_secs: Some(31),
            enabled_tools: Some(vec!["read".to_string()]),
            disabled_tools: vec!["write".to_string()],
            ..Default::default()
        };
        let models = AgentModelConfig::default();

        let effective = effective_servers(
            &BTreeMap::from([("future".to_string(), source)]),
            &BTreeMap::new(),
            &models,
        )
        .unwrap();
        let server = &effective["future"];

        assert_eq!(server.bearer_token.as_deref(), Some("secret"));
        assert_eq!(server.config.startup_timeout_secs, Some(17));
        assert_eq!(server.config.tool_timeout_secs, Some(31));
        assert_eq!(
            server.config.enabled_tools.as_deref(),
            Some(&["read".to_string()][..])
        );
        assert_eq!(server.config.disabled_tools, vec!["write".to_string()]);
    }

    #[test]
    fn zhipu_account_enables_all_builtin_servers_from_one_token() {
        let registry = pl_model::config::builtin_account_catalog().unwrap();
        let mut account = registry
            .templates
            .into_iter()
            .find(|template| template.id.as_str() == "zhipu-coding-plan")
            .unwrap()
            .account;
        account.bearer_token = Some("coding-plan-token".to_string());
        let models = AgentModelConfig {
            accounts: BTreeMap::from([(
                pl_model::config::AccountId::new("zhipu").unwrap(),
                account,
            )]),
            routes: BTreeMap::new(),
        };

        let effective = effective_servers(&BTreeMap::new(), &BTreeMap::new(), &models).unwrap();

        assert_eq!(
            effective.keys().cloned().collect::<Vec<_>>(),
            vec![
                "zhipu_reader".to_string(),
                "zhipu_search".to_string(),
                "zhipu_vision".to_string(),
                "zhipu_zread".to_string(),
            ]
        );
        assert!(effective.values().all(|server| {
            server.status_kind == pl_tool::mcp::config::McpServerStatusKind::Enabled
                && server.bearer_token.as_deref() == Some("coding-plan-token")
        }));
        assert_eq!(
            effective["zhipu_vision"]
                .config
                .env
                .get("Z_AI_API_KEY")
                .map(String::as_str),
            Some("coding-plan-token")
        );
    }
}
