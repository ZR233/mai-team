use std::collections::{BTreeMap, BTreeSet};

use any_agent::model::AgentModelConfig;
use mai_docker::DockerClient;
use mai_protocol::{McpServerConfig, McpServerTransport, McpStartupStatus};

use super::McpServerStatus;
use super::config::{EffectiveMcpServer, effective_servers};
use super::lease::McpLease;
use super::registry::{McpRegistry, ReconcileMode};
use super::types::McpServerHealth;
use crate::Result;
use crate::config::MaiBuiltinMcpServerState;

pub(crate) struct ContainerMcpSettings {
    pub(crate) enabled: bool,
    pub(crate) user_servers: BTreeMap<String, McpServerConfig>,
    pub(crate) builtin_servers: BTreeMap<String, MaiBuiltinMcpServerState>,
    pub(crate) models: AgentModelConfig,
}

/// Agent 的 MCP 连接和容器内 stdio 进程共享同一个生命周期。
pub(crate) struct ContainerMcpRuntime {
    docker: DockerClient,
    sidecar_container_id: String,
    registry: McpRegistry,
    required_servers: tokio::sync::RwLock<BTreeSet<String>>,
}

impl ContainerMcpRuntime {
    pub(crate) async fn start(
        docker: DockerClient,
        plan: mai_docker::AgentMcpSidecarPlan,
        settings: ContainerMcpSettings,
    ) -> Result<Self> {
        let sidecar = docker.ensure_agent_mcp_sidecar_environment(&plan).await?;
        let runtime = Self {
            docker,
            sidecar_container_id: sidecar.id,
            registry: McpRegistry::new(),
            required_servers: Default::default(),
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

    pub(crate) async fn acquire_turn_lease(&self) -> Result<McpLease> {
        Ok(self.registry.acquire().await?)
    }

    pub(crate) async fn health(&self) -> Vec<McpServerHealth> {
        self.registry.health().await
    }

    pub(crate) async fn reconcile(
        &self,
        enabled: bool,
        user_servers: &BTreeMap<String, McpServerConfig>,
        builtin_states: &BTreeMap<String, MaiBuiltinMcpServerState>,
        models: &AgentModelConfig,
    ) -> Result<()> {
        self.apply(
            enabled,
            user_servers,
            builtin_states,
            models,
            ReconcileMode::Changed,
        )
        .await
    }

    pub(crate) async fn recheck(
        &self,
        enabled: bool,
        user_servers: &BTreeMap<String, McpServerConfig>,
        builtin_states: &BTreeMap<String, MaiBuiltinMcpServerState>,
        models: &AgentModelConfig,
    ) -> Result<()> {
        self.apply(
            enabled,
            user_servers,
            builtin_states,
            models,
            ReconcileMode::Recheck,
        )
        .await
    }

    async fn apply(
        &self,
        enabled: bool,
        user_servers: &BTreeMap<String, McpServerConfig>,
        builtin_states: &BTreeMap<String, MaiBuiltinMcpServerState>,
        models: &AgentModelConfig,
        mode: ReconcileMode,
    ) -> Result<()> {
        let mut servers = if enabled {
            effective_servers(user_servers, builtin_states, models)?
        } else {
            BTreeMap::new()
        };
        let required_servers = servers
            .iter()
            .filter(|(_, server)| server.config.enabled && server.config.required)
            .map(|(id, _)| id.clone())
            .collect();
        rewrite_sidecar_stdio(&self.docker, &self.sidecar_container_id, &mut servers);
        let mut current_required = self.required_servers.write().await;
        let result = self.registry.reconcile(servers, mode).await;
        *current_required = required_servers;
        Ok(result?)
    }

    pub(crate) async fn statuses(&self) -> Vec<McpServerStatus> {
        let required_servers = self.required_servers.read().await;
        self.health()
            .await
            .into_iter()
            .map(|observation| McpServerStatus {
                required: required_servers.contains(&observation.server.id),
                server: observation.server.id,
                status: match observation.availability.as_str() {
                    "available" => McpStartupStatus::Ready,
                    "checking" => McpStartupStatus::Starting,
                    _ => McpStartupStatus::Failed,
                },
                error: observation.message,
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
        self.registry.shutdown().await;
        if let Err(error) = self
            .docker
            .delete_container(&self.sidecar_container_id)
            .await
        {
            tracing::warn!(container_id = %self.sidecar_container_id, "failed to delete agent MCP sidecar: {error}");
        }
    }
}

/// 把 sidecar 内执行的 stdio server 改写为宿主侧 `docker exec -i` 命令。
///
/// 宿主启动 改写后的命令并注入 `config.env`；argv 里的 `-e KEY` 负责把
/// 宿主环境中的值透传进容器，`-w` 承载容器内工作目录，因此改写后 `cwd` 清空。
/// StreamableHttp server 保持宿主直连。
fn rewrite_sidecar_stdio(
    docker: &DockerClient,
    sidecar_container_id: &str,
    servers: &mut BTreeMap<String, EffectiveMcpServer>,
) {
    for server in servers.values_mut() {
        if server.config.transport != McpServerTransport::Stdio {
            continue;
        }
        let Some(command) = server.config.command.clone() else {
            continue;
        };
        let env = server
            .config
            .env
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect::<Vec<_>>();
        let argv = docker.exec_argv(
            sidecar_container_id,
            &command,
            &server.config.args,
            server.config.cwd.as_deref(),
            &env,
        );
        let (binary, args) = argv.split_first().expect("exec argv is non-empty");
        server.config.command = Some(binary.clone());
        server.config.args = args.to_vec();
        server.config.cwd = None;
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn docker() -> DockerClient {
        DockerClient::new("mai-team/test:latest")
    }

    fn effective(id: &str, config: McpServerConfig) -> EffectiveMcpServer {
        EffectiveMcpServer::new(
            id,
            config,
            "user",
            super::super::config::McpAvailability::Ready,
        )
    }

    #[tokio::test]
    async fn empty_mcp_reconcile_and_status_finish_without_a_peer() {
        let registry = McpRegistry::new();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            registry
                .reconcile(BTreeMap::new(), ReconcileMode::Changed)
                .await
                .expect("空配置");
            assert!(registry.health().await.is_empty());
            registry.shutdown().await;
        })
        .await
        .expect("空 MCP 不应阻塞装配");
    }

    #[test]
    fn stdio_servers_are_rewritten_to_sidecar_docker_exec() {
        let mut servers = BTreeMap::from([(
            "local".to_string(),
            effective(
                "local",
                McpServerConfig {
                    transport: McpServerTransport::Stdio,
                    command: Some("npx".to_string()),
                    args: vec!["-y".to_string(), "server".to_string()],
                    env: BTreeMap::from([("TOKEN".to_string(), "secret".to_string())]),
                    cwd: Some("/work".to_string()),
                    ..Default::default()
                },
            ),
        )]);
        rewrite_sidecar_stdio(&docker(), "sidecar-1", &mut servers);

        let config = &servers["local"].config;
        assert_eq!(config.command.as_deref(), Some("docker"));
        assert_eq!(
            config.args,
            vec![
                "exec".to_string(),
                "-i".to_string(),
                "-w".to_string(),
                "/work".to_string(),
                "-e".to_string(),
                "TOKEN".to_string(),
                "sidecar-1".to_string(),
                "npx".to_string(),
                "-y".to_string(),
                "server".to_string(),
            ]
        );
        assert_eq!(config.cwd, None);
        // env 保留：PL 注入宿主进程环境后由 -e TOKEN 透传进容器。
        assert_eq!(config.env.get("TOKEN").map(String::as_str), Some("secret"));
    }

    #[test]
    fn http_servers_keep_host_direct_connection() {
        let mut servers = BTreeMap::from([(
            "remote".to_string(),
            effective(
                "remote",
                McpServerConfig {
                    transport: McpServerTransport::StreamableHttp,
                    url: Some("https://mcp.example/stream".to_string()),
                    ..Default::default()
                },
            ),
        )]);
        rewrite_sidecar_stdio(&docker(), "sidecar-1", &mut servers);

        let config = &servers["remote"].config;
        assert_eq!(config.command, None);
        assert_eq!(config.url.as_deref(), Some("https://mcp.example/stream"));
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
        let models = AgentModelConfig {
            accounts: BTreeMap::new(),
            routes: BTreeMap::new(),
        };

        let effective = effective_servers(
            &BTreeMap::from([("future".to_string(), source)]),
            &BTreeMap::new(),
            &models,
        )
        .unwrap();
        let server = &effective["future"];

        assert_eq!(server.config.bearer_token.as_deref(), Some("secret"));
        assert_eq!(server.config.startup_timeout_secs, Some(17));
        assert_eq!(server.config.tool_timeout_secs, Some(31));
        assert_eq!(
            server.config.enabled_tools.as_deref(),
            Some(&["read".to_string()][..])
        );
        assert_eq!(server.config.disabled_tools, vec!["write".to_string()]);
    }
    #[test]
    fn zhipu_coding_plan_account_supplies_builtin_http_and_stdio_credentials() {
        use any_agent::model::{AccountCatalogRegistry, AccountId};

        let catalog = AccountCatalogRegistry::builtin().unwrap();
        let mut account = catalog
            .templates
            .into_iter()
            .find(|template| template.id.as_str() == "zhipu-coding-plan")
            .unwrap()
            .account;
        account.bearer_token = Some("fixture-credential".into());
        account.bearer_token_env = None;
        let models = AgentModelConfig {
            accounts: BTreeMap::from([(AccountId::new("zhipu").unwrap(), account)]),
            routes: BTreeMap::new(),
        };
        let effective = effective_servers(&BTreeMap::new(), &BTreeMap::new(), &models).unwrap();
        assert_eq!(
            effective.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "zhipu_reader",
                "zhipu_search",
                "zhipu_vision",
                "zhipu_zread"
            ]
        );
        assert!(
            effective
                .values()
                .all(|server| server.availability == super::super::config::McpAvailability::Ready)
        );
        assert_eq!(
            effective["zhipu_search"].config.bearer_token.as_deref(),
            Some("fixture-credential")
        );
        assert_eq!(
            effective["zhipu_vision"]
                .config
                .env
                .get("Z_AI_API_KEY")
                .map(String::as_str),
            Some("fixture-credential")
        );
    }
}
