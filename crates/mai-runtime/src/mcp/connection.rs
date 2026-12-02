use std::{
    collections::HashMap,
    future::Future,
    io,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use mai_protocol::{McpServerConfig, McpServerTransport};
use reqwest::header::{HeaderName, HeaderValue};
use rmcp::model::Tool;
use rmcp::service::{NotificationContext, Peer, RunningService, ServiceError};
use rmcp::transport::{
    StreamableHttpClientTransport, TokioChildProcess,
    streamable_http_client::StreamableHttpClientTransportConfig,
};
use rmcp::{ClientHandler, RoleClient, ServiceExt};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

#[derive(Default, Clone)]
struct MaiMcpClient {
    tools_revision: Arc<AtomicU64>,
}

impl ClientHandler for MaiMcpClient {
    async fn on_tool_list_changed(&self, _: NotificationContext<RoleClient>) {
        self.tools_revision.fetch_add(1, Ordering::Relaxed);
    }
}

/// 一条 rmcp transport，直到最后一个使用它的冻结租约释放。
pub(super) struct McpConnection {
    pub(super) peer: Peer<RoleClient>,
    pub(super) has_resources: bool,
    service: Mutex<Option<RunningService<RoleClient, MaiMcpClient>>>,
    cancellation: CancellationToken,
    timeout: Duration,
    tools_revision: Arc<AtomicU64>,
}

impl McpConnection {
    pub(super) async fn open(config: &McpServerConfig) -> io::Result<(Arc<Self>, Vec<Tool>, u64)> {
        let startup_timeout = Duration::from_secs(config.startup_timeout_secs.unwrap_or(8));
        tokio::time::timeout(startup_timeout, async {
            let client = MaiMcpClient::default();
            let tools_revision = client.tools_revision.clone();
            let service = match config.transport {
                McpServerTransport::Stdio => {
                    let mut command = tokio::process::Command::new(
                        config
                            .command
                            .as_deref()
                            .ok_or_else(|| io::Error::other("MCP stdio command is missing"))?,
                    );
                    command
                        .args(&config.args)
                        .envs(&config.env)
                        .kill_on_drop(true);
                    if let Some(cwd) = &config.cwd {
                        command.current_dir(cwd);
                    }
                    let (transport, _) = TokioChildProcess::builder(command)
                        .stderr(Stdio::null())
                        .spawn()?;
                    client.serve(transport).await
                }
                McpServerTransport::StreamableHttp => {
                    let http = reqwest::Client::builder()
                        .redirect(reqwest::redirect::Policy::none())
                        .retry(reqwest::retry::never())
                        .build()
                        .map_err(io::Error::other)?;
                    let transport =
                        StreamableHttpClientTransport::with_client(http, http_config(config)?);
                    client.serve(transport).await
                }
            }
            .map_err(|_| io::Error::other("MCP initialization failed"))?;
            let peer = service.peer().clone();
            let has_resources = peer
                .peer_info()
                .is_some_and(|info| info.capabilities.resources.is_some());
            let connection = Arc::new(Self {
                peer,
                has_resources,
                service: Mutex::new(Some(service)),
                cancellation: CancellationToken::new(),
                timeout: Duration::from_secs(config.tool_timeout_secs.unwrap_or(120)),
                tools_revision,
            });
            let revision = connection.revision();
            match connection.list_tools().await {
                Ok(tools) => Ok((connection, tools, revision)),
                Err(error) => {
                    connection.close().await;
                    Err(error)
                }
            }
        })
        .await
        .map_err(|_| io::Error::other("MCP startup timed out"))?
    }

    pub(super) fn revision(&self) -> u64 {
        self.tools_revision.load(Ordering::Relaxed)
    }

    pub(super) fn is_open(&self) -> bool {
        !self.cancellation.is_cancelled() && !self.peer.is_transport_closed()
    }

    pub(super) async fn list_tools(&self) -> io::Result<Vec<Tool>> {
        if self
            .peer
            .peer_info()
            .is_some_and(|info| info.capabilities.tools.is_none())
        {
            return Ok(Vec::new());
        }
        self.request(&CancellationToken::new(), self.peer.list_all_tools())
            .await
    }

    pub(super) async fn request<T>(
        &self,
        cancellation: &CancellationToken,
        command: impl Future<Output = Result<T, ServiceError>> + Send,
    ) -> io::Result<T> {
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(io::Error::new(io::ErrorKind::Interrupted, "MCP request cancelled")),
            _ = self.cancellation.cancelled() => Err(io::Error::new(io::ErrorKind::Interrupted, "MCP connection closed")),
            result = tokio::time::timeout(self.timeout, command) => match result {
                Ok(Ok(result)) => Ok(result),
                Ok(Err(ServiceError::TransportClosed | ServiceError::TransportSend(_))) => Err(io::Error::other("MCP transport closed")),
                Ok(Err(error)) => Err(io::Error::other(error)),
                Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "MCP request timed out")),
            },
        }
    }

    pub(super) async fn close(&self) {
        self.cancellation.cancel();
        if let Some(mut service) = self.service.lock().await.take() {
            match service.close_with_timeout(Duration::from_secs(5)).await {
                Ok(Some(_)) => {}
                Ok(None) => tracing::warn!("MCP transport close timed out"),
                Err(error) => tracing::warn!(%error, "MCP transport close failed"),
            }
        }
    }
}

fn http_config(config: &McpServerConfig) -> io::Result<StreamableHttpClientTransportConfig> {
    let headers = config
        .headers
        .iter()
        .map(|(name, value)| {
            let name = HeaderName::try_from(name.as_str())
                .map_err(|_| io::Error::other("invalid MCP header name"))?;
            let mut value = HeaderValue::try_from(value.as_str())
                .map_err(|_| io::Error::other("invalid MCP header value"))?;
            value.set_sensitive(true);
            Ok((name, value))
        })
        .collect::<io::Result<HashMap<_, _>>>()?;
    let url = config
        .url
        .as_deref()
        .ok_or_else(|| io::Error::other("MCP HTTP URL is missing"))?;
    let mut transport = StreamableHttpClientTransportConfig::with_uri(url)
        .custom_headers(headers)
        .reinit_on_expired_session(false);
    if let Some(token) = &config.bearer_token {
        transport = transport.auth_header(token);
    }
    Ok(transport)
}

#[cfg(all(test, unix))]
mod tests {
    use pretty_assertions::assert_eq;
    use tokio::io::{AsyncBufReadExt, BufReader};

    use super::*;

    const HTTP_FIXTURE: &str = r#"
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_): pass
    def do_POST(self):
        if self.path != '/mcp' or self.headers.get('Authorization') != 'Bearer test-token' or self.headers.get('X-Mai-Test') != 'test-header':
            self.send_error(401)
            return
        message = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        if 'id' not in message:
            self.send_response(202)
            self.end_headers()
            return
        if message['method'] == 'initialize':
            result = {'protocolVersion': message['params']['protocolVersion'], 'serverInfo': {'name': 'fixture', 'version': '1'}, 'capabilities': {'tools': {}}}
        elif message['method'] == 'tools/list':
            result = {'tools': [{'name': 'remote', 'inputSchema': {'type': 'object'}}]}
        else:
            self.send_error(400)
            return
        payload = json.dumps({'jsonrpc': '2.0', 'id': message['id'], 'result': result}).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)
server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
print(server.server_port, flush=True)
server.serve_forever()
"#;

    #[tokio::test]
    async fn streamable_http_uses_server_headers_and_closes_the_peer() {
        let mut server = tokio::process::Command::new("python3")
            .args(["-u", "-c", HTTP_FIXTURE])
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdout = server.stdout.take().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        let port = tokio::time::timeout(Duration::from_secs(3), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .parse::<u16>()
            .unwrap();
        let config = McpServerConfig {
            transport: McpServerTransport::StreamableHttp,
            url: Some(format!("http://127.0.0.1:{port}/mcp")),
            bearer_token: Some("test-token".into()),
            headers: [("X-Mai-Test".into(), "test-header".into())].into(),
            startup_timeout_secs: Some(3),
            ..Default::default()
        };
        let (connection, tools, _) = McpConnection::open(&config).await.unwrap();
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool.name.as_ref())
                .collect::<Vec<_>>(),
            ["remote"]
        );
        connection.close().await;
        assert!(!connection.is_open());
        server.kill().await.unwrap();
    }
}
