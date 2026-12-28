use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Weak},
};

use any_agent::tool::opaque::ToolAuthorization;
use pl_tool_mcp::support::FrozenTool;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, RwLock};

use super::{
    config::{EffectiveMcpServer, McpAvailability},
    connection::McpConnection,
    lease::McpLease,
    types::McpServerHealth,
};

/// 连接更新串行化。只在探测完成后发布下一张目录，现有 Thread 持有原连接。
pub(super) struct McpRegistry {
    update: Mutex<()>,
    state: RwLock<State>,
    authority: ToolAuthorization,
}

#[derive(Default)]
struct State {
    generation: u64,
    servers: BTreeMap<String, Server>,
    connections: Vec<Weak<McpConnection>>,
    closed: bool,
}

#[derive(Clone)]
struct Server {
    effective: EffectiveMcpServer,
    connection: Option<Arc<McpConnection>>,
    tools: Vec<FrozenTool>,
    revision: u64,
    checked_at: i64,
    error: Option<String>,
}

#[derive(Clone, Copy)]
pub(super) enum ReconcileMode {
    Changed,
    Recheck,
}

impl McpRegistry {
    pub(super) fn new() -> Self {
        Self {
            update: Mutex::new(()),
            state: RwLock::new(State::default()),
            authority: ToolAuthorization::unique(),
        }
    }

    pub(super) async fn reconcile(
        &self,
        desired: BTreeMap<String, EffectiveMcpServer>,
        mode: ReconcileMode,
    ) -> io::Result<()> {
        let _update = self.update.lock().await;
        let state = self.state.read().await;
        if state.closed {
            return Err(io::Error::other("MCP registry is shut down"));
        }
        let previous = state.servers.clone();
        drop(state);
        let mut changed = previous.len() != desired.len();
        let mut next = BTreeMap::new();
        let mut failure = None;
        let mut staged = futures::stream::FuturesUnordered::new();
        for (id, config) in desired {
            let old = previous.get(&id).cloned();
            if matches!(mode, ReconcileMode::Changed)
                && let Some(old) = &old
                && old.effective == config
                && (config.availability != McpAvailability::Ready
                    || old
                        .connection
                        .as_ref()
                        .is_some_and(|connection| connection.is_open()))
            {
                next.insert(id, old.clone());
                continue;
            }
            staged.push(async move {
                let server = open(config).await;
                (id, server, old)
            });
        }
        use futures::StreamExt;
        let mut connections = Vec::new();
        while let Some((id, server, old)) = staged.next().await {
            if matches!(mode, ReconcileMode::Recheck)
                && let Some(error) = &server.error
            {
                if server.effective.config.required {
                    failure.get_or_insert_with(|| {
                        io::Error::other(format!("MCP server '{id}': {error}"))
                    });
                }
                if let Some(mut old) = old.filter(|old| {
                    old.connection
                        .as_ref()
                        .is_some_and(|connection| connection.is_open())
                }) {
                    old.checked_at = server.checked_at;
                    old.error = server.error;
                    next.insert(id, old);
                    continue;
                }
            }
            if let Some(connection) = &server.connection {
                connections.push(Arc::downgrade(connection));
            }
            next.insert(id, server);
            changed = true;
        }
        if changed || matches!(mode, ReconcileMode::Recheck) {
            let mut state = self.state.write().await;
            state.servers = next;
            state.generation += u64::from(changed);
            state
                .connections
                .retain(|connection| connection.strong_count() != 0);
            state.connections.extend(connections);
        }
        failure.map_or(Ok(()), Err)
    }

    pub(super) async fn acquire(&self) -> io::Result<McpLease> {
        let _update = self.update.lock().await;
        let state = self.state.read().await;
        if state.closed {
            return Err(io::Error::other("MCP registry is shut down"));
        }
        let mut updates = futures::stream::FuturesUnordered::new();
        for (id, server) in &state.servers {
            let Some(connection) = &server.connection else {
                continue;
            };
            let revision = connection.revision();
            if revision == server.revision || !connection.is_open() {
                continue;
            }
            updates.push(async move { (id.clone(), revision, connection.list_tools().await) });
        }
        use futures::StreamExt;
        let mut changes = Vec::new();
        while let Some(change) = updates.next().await {
            changes.push(change);
        }
        drop(updates);
        drop(state);
        let mut state = self.state.write().await;
        for (id, revision, tools) in changes {
            let server = state
                .servers
                .get_mut(&id)
                .expect("MCP updates are serialized");
            server.checked_at = chrono::Utc::now().timestamp();
            match tools {
                Ok(tools) => {
                    server.tools = expose(&server.effective, tools);
                    server.revision = revision;
                    server.error = None;
                    state.generation += 1;
                }
                Err(error) => server.error = Some(error.to_string()),
            }
        }
        let mut connections = BTreeMap::new();
        let mut tools = BTreeMap::new();
        for (id, server) in &state.servers {
            let Some(connection) = server
                .connection
                .as_ref()
                .filter(|connection| connection.is_open())
            else {
                continue;
            };
            connections.insert(id.clone(), connection.clone());
            for tool in &server.tools {
                if tools
                    .insert(tool.exposed_name.clone(), tool.clone())
                    .is_some()
                {
                    return Err(io::Error::other(format!(
                        "conflicting MCP tool alias: {}",
                        tool.exposed_name
                    )));
                }
            }
        }
        let generation = state.generation;
        Ok(McpLease::new(
            generation,
            self.authority.scoped(generation),
            connections,
            tools,
        ))
    }

    pub(super) async fn health(&self) -> Vec<McpServerHealth> {
        self.state
            .read()
            .await
            .servers
            .values()
            .map(|server| {
                let open = server
                    .connection
                    .as_ref()
                    .is_some_and(|connection| connection.is_open());
                let (availability, message) = match server.effective.availability {
                    McpAvailability::Disabled => ("disabled", None),
                    McpAvailability::MissingCredential => (
                        "missingCredential",
                        Some("Configure an MCP credential to enable this server".to_owned()),
                    ),
                    McpAvailability::Ready if open => ("available", server.error.clone()),
                    McpAvailability::Ready => (
                        "unavailable",
                        server
                            .error
                            .clone()
                            .or_else(|| Some("MCP connection closed".to_owned())),
                    ),
                };
                McpServerHealth {
                    server: server.effective.descriptor.clone(),
                    availability: availability.into(),
                    message,
                    last_checked_at: Some(server.checked_at),
                    tool_count: open.then_some(server.tools.len()),
                }
            })
            .collect()
    }

    pub(super) async fn shutdown(&self) {
        let _update = self.update.lock().await;
        let mut state = self.state.write().await;
        state.closed = true;
        self.authority.revoke();
        let connections = std::mem::take(&mut state.connections)
            .into_iter()
            .filter_map(|connection| connection.upgrade())
            .collect::<Vec<_>>();
        state.servers.clear();
        drop(state);
        futures::future::join_all(connections.iter().map(|connection| connection.close())).await;
    }
}

async fn open(effective: EffectiveMcpServer) -> Server {
    let mut server = Server {
        effective,
        connection: None,
        tools: Vec::new(),
        revision: 0,
        checked_at: 0,
        error: None,
    };
    if server.effective.availability == McpAvailability::Ready {
        match McpConnection::open(&server.effective.config).await {
            Ok((connection, tools, revision)) => {
                server.tools = expose(&server.effective, tools);
                server.revision = revision;
                server.connection = Some(connection);
            }
            Err(error) => server.error = Some(error.to_string()),
        }
    }
    server.checked_at = chrono::Utc::now().timestamp();
    server
}

fn expose(server: &EffectiveMcpServer, tools: Vec<rmcp::model::Tool>) -> Vec<FrozenTool> {
    let config = &server.config;
    let server_id = &server.descriptor.id;
    tools
        .into_iter()
        .filter_map(|tool| {
            let name = tool.name.to_string();
            if config.disabled_tools.contains(&name)
                || config
                    .enabled_tools
                    .as_ref()
                    .is_some_and(|allow| !allow.contains(&name))
            {
                return None;
            }
            let mut schema = (*tool.input_schema).clone();
            schema
                .entry("type")
                .or_insert_with(|| Value::String("object".into()));
            if schema.get("properties").is_none_or(Value::is_null) {
                schema.insert("properties".into(), Value::Object(serde_json::Map::new()));
            }
            Some(FrozenTool {
                server_id: server_id.clone(),
                exposed_name: exposed_name(server_id, &name),
                raw_name: name,
                description: tool.description.unwrap_or_default().into_owned(),
                input_schema: Value::Object(schema),
                output_schema: tool.output_schema.as_deref().cloned().map(Value::Object),
            })
        })
        .collect()
}

fn exposed_name(server: &str, tool: &str) -> String {
    let component = |input: &str, fallback: &str| {
        let mut value = String::new();
        for ch in input.trim().chars() {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
                value.push(ch);
            } else if !value.ends_with('_') {
                value.push('_');
            }
        }
        let value = value.trim_matches('_');
        if value.is_empty() {
            fallback.to_owned()
        } else {
            value.to_owned()
        }
    };
    let server_part = component(server, "server");
    let tool_part = component(tool, "tool");
    let mut name = format!("mcp__{server_part}__{tool_part}");
    if name.len() > 64
        || server_part != server
        || tool_part != tool
        || server_part.contains("__")
        || tool_part.contains("__")
    {
        let digest = Sha256::new()
            .chain_update(server)
            .chain_update([0])
            .chain_update(tool)
            .finalize();
        let alias = format!("_{digest:x}");
        name.truncate(43);
        name.push_str(&alias[..21]);
    }
    name
}

#[cfg(all(test, unix))]
mod tests {
    use pl_tool_mcp::support::{FrozenMcpLease, ResourceOperation};
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    use super::*;

    const STDIO_FIXTURE: &str = r#"
import json, sys
name = sys.argv[1]
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request:
        continue
    method = request['method']
    if method == 'initialize':
        result = {'protocolVersion': request['params']['protocolVersion'], 'serverInfo': {'name': name, 'version': '1'}, 'capabilities': {'tools': {}, 'resources': {}}}
    elif method == 'tools/list':
        result = {'tools': [{'name': name, 'inputSchema': {'type': 'object'}}]}
    elif method == 'tools/call':
        result = {'content': [{'type': 'text', 'text': request['params']['name']}]}
    elif method == 'resources/list':
        result = {'resources': [{'name': name, 'uri': f'file:///{name}'}]}
    else:
        continue
    print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
"#;

    fn stdio_server(tool: &str) -> BTreeMap<String, EffectiveMcpServer> {
        let config = mai_protocol::McpServerConfig {
            command: Some("python3".into()),
            args: vec!["-u".into(), "-c".into(), STDIO_FIXTURE.into(), tool.into()],
            startup_timeout_secs: Some(4),
            ..Default::default()
        };
        BTreeMap::from([(
            "fixture".into(),
            EffectiveMcpServer::new("fixture", config, "user", McpAvailability::Ready),
        )])
    }

    #[tokio::test]
    async fn reconfiguration_keeps_the_frozen_stdio_peer_until_shutdown() {
        let registry = McpRegistry::new();
        registry
            .reconcile(stdio_server("first"), ReconcileMode::Changed)
            .await
            .unwrap();
        let first = registry.acquire().await.unwrap();
        assert_eq!(
            first
                .tools()
                .map(|tool| tool.exposed_name.as_str())
                .collect::<Vec<_>>(),
            ["mcp__fixture__first"]
        );

        registry
            .reconcile(stdio_server("second"), ReconcileMode::Changed)
            .await
            .unwrap();
        let second = registry.acquire().await.unwrap();
        assert_ne!(first.generation(), second.generation());
        assert_eq!(
            second
                .tools()
                .map(|tool| tool.exposed_name.as_str())
                .collect::<Vec<_>>(),
            ["mcp__fixture__second"]
        );
        let args = json!({});
        let cancellation = CancellationToken::new();
        let reply = first
            .call_tool(
                "fixture".into(),
                "first".into(),
                args.clone(),
                None,
                cancellation.clone(),
            )
            .await
            .unwrap();
        assert_eq!(reply.content[0].as_text().unwrap().text, "first");
        let page = second
            .resource_query(
                None,
                ResourceOperation::ListResources { cursor: None },
                cancellation.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            page,
            json!({"resources": [{"name": "second", "uri": "file:///second"}]})
        );

        registry.shutdown().await;
        assert!(!first.authorization().is_active());
        assert!(!second.authorization().is_active());
        assert!(
            first
                .call_tool("fixture".into(), "first".into(), args, None, cancellation)
                .await
                .is_err()
        );
        assert!(registry.acquire().await.is_err());
    }
}
