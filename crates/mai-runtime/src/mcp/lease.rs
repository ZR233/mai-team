use std::{collections::BTreeMap, io, sync::Arc};

use any_agent::tool::opaque::ToolAuthorization;
use pl_tool_mcp::support::{FrozenMcpLease, FrozenTool, ResourceOperation};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, PaginatedRequestParams,
    ReadResourceRequestParams,
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::connection::McpConnection;

/// 一次 Thread 装配固定的服务器连接和声明。连接只在所有使用者释放后退休。
#[derive(Clone)]
pub(crate) struct McpLease(Arc<FrozenGeneration>);

struct FrozenGeneration {
    id: u64,
    authorization: ToolAuthorization,
    connections: BTreeMap<String, Arc<McpConnection>>,
    resource_servers: Vec<String>,
    tools: BTreeMap<String, FrozenTool>,
}

impl McpLease {
    pub(super) fn new(
        id: u64,
        authorization: ToolAuthorization,
        connections: BTreeMap<String, Arc<McpConnection>>,
        tools: BTreeMap<String, FrozenTool>,
    ) -> Self {
        let resource_servers = connections
            .iter()
            .filter(|(_, connection)| connection.has_resources)
            .map(|(server, _)| server.clone())
            .collect();
        Self(Arc::new(FrozenGeneration {
            id,
            authorization,
            connections,
            resource_servers,
            tools,
        }))
    }

    pub(crate) fn authorization(&self) -> ToolAuthorization {
        self.0.authorization.clone()
    }

    pub(crate) fn server_ids(&self) -> impl Iterator<Item = &String> {
        self.0.connections.keys()
    }

    pub(crate) fn tools(&self) -> impl Iterator<Item = &FrozenTool> {
        self.0.tools.values()
    }
}

impl FrozenMcpLease for McpLease {
    type Interaction = std::convert::Infallible;
    type Error = io::Error;

    fn generation(&self) -> u64 {
        self.0.id
    }

    fn tool(&self, name: &str) -> Option<FrozenTool> {
        self.0.tools.get(name).cloned()
    }

    fn resource_server_ids(&self) -> &[String] {
        &self.0.resource_servers
    }

    async fn call_tool(
        &self,
        server: String,
        raw_name: String,
        arguments: Value,
        _interaction: Option<Self::Interaction>,
        cancellation: CancellationToken,
    ) -> io::Result<CallToolResult> {
        let connection =
            self.0.connections.get(&server).ok_or_else(|| {
                io::Error::other("server is absent from the frozen MCP generation")
            })?;
        let mut params = CallToolRequestParams::new(raw_name);
        if let Value::Object(arguments) = arguments {
            params = params.with_arguments(arguments);
        }
        match connection
            .request(&cancellation, connection.peer.call_tool_once(params))
            .await?
        {
            CallToolResponse::Complete(result) => Ok(result),
            _ => Err(io::Error::other("MCP returned an unsupported continuation")),
        }
    }

    async fn resource_query(
        &self,
        server: Option<String>,
        operation: ResourceOperation,
        cancellation: CancellationToken,
    ) -> io::Result<Value> {
        if let Some(server) = server.as_deref() {
            return self.query(server, operation, &cancellation).await;
        }
        if let [server] = self.resource_server_ids() {
            return self.query(server, operation, &cancellation).await;
        }
        let mut responses = serde_json::Map::new();
        for server in self.resource_server_ids() {
            let result = self.query(server, operation.clone(), &cancellation).await?;
            responses.insert(server.clone(), result);
        }
        Ok(Value::Object(responses))
    }
}

impl McpLease {
    async fn query(
        &self,
        server: &str,
        operation: ResourceOperation,
        cancellation: &CancellationToken,
    ) -> io::Result<Value> {
        let connection = self
            .0
            .connections
            .get(server)
            .filter(|connection| connection.has_resources)
            .ok_or_else(|| {
                io::Error::other("server has no resource capability in this MCP generation")
            })?;
        let result = match operation {
            ResourceOperation::ListResources { cursor } => serde_json::to_value(
                connection
                    .request(
                        cancellation,
                        connection.peer.list_resources(Some(
                            PaginatedRequestParams::default().with_cursor(cursor),
                        )),
                    )
                    .await?,
            ),
            ResourceOperation::ListResourceTemplates { cursor } => serde_json::to_value(
                connection
                    .request(
                        cancellation,
                        connection.peer.list_resource_templates(Some(
                            PaginatedRequestParams::default().with_cursor(cursor),
                        )),
                    )
                    .await?,
            ),
            ResourceOperation::ReadResource { uri } => serde_json::to_value(
                connection
                    .request(
                        cancellation,
                        connection
                            .peer
                            .read_resource(ReadResourceRequestParams::new(uri)),
                    )
                    .await?,
            ),
        };
        result.map_err(io::Error::other)
    }
}
