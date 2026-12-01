use std::fs;
use std::io;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use mai_protocol::{
    AccountsResponse, AgentConfigResponse, AgentDetail, AgentId, CreateAgentResponse,
    SendMessageRequest, SendMessageResponse, ThreadTextChannel, ThreadTurnHistory, ThreadTurnPage,
    ToolTraceListResponse, TurnState,
};
use reqwest::{Client, StatusCode};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time::sleep;

const SERVER_READY_TIMEOUT: Duration = Duration::from_secs(120);
const TURN_TIMEOUT: Duration = Duration::from_secs(600);
const POLL_INTERVAL: Duration = Duration::from_secs(2);

#[tokio::test]
#[ignore = "requires Docker, network access, and credentials for the executor account"]
async fn saved_account_completes_smoke_flow_for_executor_route() -> Result<(), SmokeError> {
    let app = SmokeServer::start().await?;
    let Some(account) = app.smoke_account().await? else {
        eprintln!("skipping account smoke test: no executor model route with credentials");
        return Ok(());
    };
    app.exercise_provider(&account).await?;

    Ok(())
}

#[derive(Debug, Clone)]
struct SmokeProvider {
    id: String,
    name: String,
    model: String,
}

struct SmokeServer {
    _data_dir: TempDir,
    child: Child,
    client: Client,
    base_url: String,
}

impl SmokeServer {
    async fn start() -> Result<Self, SmokeError> {
        let data_dir = TempDir::new()?;
        copy_provider_config(data_dir.path())?;
        let port = available_port()?;
        let bind_addr = format!("127.0.0.1:{port}");
        let base_url = format!("http://{bind_addr}");
        let mut child = Command::new(env!("CARGO_BIN_EXE_mai-server"))
            .arg("--data-path")
            .arg(data_dir.path())
            .env("MAI_BIND_ADDR", &bind_addr)
            .env("MAI_RELAY_ENABLED", "false")
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()?;
        let client = Client::builder().timeout(Duration::from_secs(30)).build()?;
        wait_for_health(&client, &base_url, &mut child).await?;
        Ok(Self {
            _data_dir: data_dir,
            child,
            client,
            base_url,
        })
    }

    async fn smoke_account(&self) -> Result<Option<SmokeProvider>, SmokeError> {
        let config: AgentConfigResponse = self.get_json("/agent-config").await?;
        let Some(executor) = config.effective_executor else {
            return Ok(None);
        };
        let response: AccountsResponse = self.get_json("/accounts").await?;
        Ok(response
            .accounts
            .into_iter()
            .find(|account| account.id == executor.account_id)
            .filter(|account| account.has_api_key || account.has_http_headers)
            .map(|account| SmokeProvider {
                id: account.id,
                name: account.config.name().to_owned(),
                model: executor.model,
            }))
    }

    async fn exercise_provider(&self, provider: &SmokeProvider) -> Result<(), SmokeError> {
        eprintln!(
            "running provider smoke test: {} ({}) / {}",
            provider.id, provider.name, provider.model
        );
        let parent = self
            .create_agent(provider, None, "mai-smoke-parent")
            .await?;
        let first = self
            .send_and_wait(
                provider,
                &parent,
                "Smoke turn 1. Reply with exactly: alpha-smoke-ok",
            )
            .await?;
        assert_assistant_message(provider, &first)?;

        let second = self
            .send_and_wait(
                provider,
                &parent,
                "Smoke turn 2. Remember the previous marker and reply with exactly: beta-smoke-ok",
            )
            .await?;
        assert_assistant_message(provider, &second)?;

        let tool = self
            .send_and_wait(
                provider,
                &parent,
                "Use exactly one harmless tool call to inspect the current workspace, preferably list_files with max_files 3. After the tool result, reply with exactly: tool-smoke-ok",
            )
            .await?;
        self.assert_successful_tool_trace(provider, parent.summary.id, &tool.turn.id)
            .await?;

        let child = self
            .create_agent(provider, Some(parent.summary.id), "mai-smoke-child")
            .await?;
        if child.summary.parent_id != Some(parent.summary.id)
            || child.summary.provider_id != provider.id
            || child.summary.model != provider.model
        {
            return Err(provider.failure(format!(
                "child agent has unexpected parent or model route: {:?}",
                child.summary
            )));
        }
        let child_turn = self
            .send_and_wait(
                provider,
                &child,
                "Child smoke turn. Reply with exactly: child-smoke-ok",
            )
            .await?;
        assert_assistant_message(provider, &child_turn)
    }

    async fn create_agent(
        &self,
        provider: &SmokeProvider,
        parent_id: Option<AgentId>,
        name: &str,
    ) -> Result<AgentDetail, SmokeError> {
        let created: CreateAgentResponse = self
            .post_json(
                "/agents",
                &json!({
                    "name": format!("{name}-{}-{}", provider.id, provider.model),
                    "account_id": provider.id,
                    "model": provider.model,
                    "parent_id": parent_id,
                    "system_prompt": "You are a deterministic mai-server smoke test agent. Be concise. When asked to use a tool, perform one harmless tool call before the final answer.",
                }),
            )
            .await?;
        self.get_json(&format!("/agents/{}", created.agent.id))
            .await
    }

    async fn send_and_wait(
        &self,
        provider: &SmokeProvider,
        agent: &AgentDetail,
        message: &str,
    ) -> Result<ThreadTurnHistory, SmokeError> {
        let thread_id = &agent.thread.id;
        let accepted: SendMessageResponse = self
            .post_json(
                &format!("/threads/{thread_id}/messages"),
                &SendMessageRequest {
                    message: message.to_owned(),
                    skill_mentions: Vec::new(),
                },
            )
            .await?;
        let history = match self
            .wait_for_input_turn(thread_id, &accepted.input_id)
            .await
        {
            Ok(history) => history,
            Err(SmokeError::Timeout(message)) => {
                return Err(self
                    .agent_failure(provider, agent.summary.id, None, message)
                    .await);
            }
            Err(error) => return Err(error),
        };
        if matches!(history.turn.state, TurnState::Completed(_)) {
            return Ok(history);
        }
        let turn = &history.turn;
        Err(self
            .agent_failure(
                provider,
                agent.summary.id,
                Some(&turn.id),
                format!(
                    "Thread {thread_id} Turn {} for input {} ended in {:?}",
                    turn.id, accepted.input_id, turn.state
                ),
            )
            .await)
    }

    async fn wait_for_input_turn(
        &self,
        thread_id: &str,
        input_id: &str,
    ) -> Result<ThreadTurnHistory, SmokeError> {
        let path = format!("/threads/{thread_id}/turns");
        tokio::time::timeout(TURN_TIMEOUT, async {
            loop {
                let mut cursor: Option<String> = None;
                loop {
                    let page: ThreadTurnPage = match &cursor {
                        Some(cursor) => {
                            self.get_json_with_query(&path, &[("cursor", cursor)])
                                .await?
                        }
                        None => self.get_json(&path).await?,
                    };
                    if let Some(history) = page.turns.into_iter().find(|history| {
                        let turn = &history.turn;
                        turn.thread_id == thread_id
                            && turn.input_id.as_deref() == Some(input_id)
                            && turn.state.is_terminal()
                    }) {
                        return Ok(history);
                    }
                    cursor = page.next_cursor;
                    if cursor.is_none() {
                        break;
                    }
                }
                sleep(POLL_INTERVAL).await;
            }
        })
        .await
        .map_err(|_| {
            SmokeError::Timeout(format!(
                "Thread {thread_id} did not publish a terminal Turn for input {input_id}"
            ))
        })?
    }

    async fn assert_successful_tool_trace(
        &self,
        provider: &SmokeProvider,
        agent_id: AgentId,
        turn_id: &str,
    ) -> Result<(), SmokeError> {
        let traces = self.tool_traces(agent_id, turn_id).await?;
        if traces.tool_calls.iter().any(|call| {
            call.turn_id.as_deref() == Some(turn_id)
                && call.success
                && matches!(
                    call.tool_name.as_str(),
                    "list_files" | "read_file" | "search_files"
                )
        }) {
            return Ok(());
        }
        Err(provider.failure(format!(
            "turn {turn_id} completed without a successful harmless tool trace: {:?}",
            traces.tool_calls
        )))
    }

    async fn agent_failure(
        &self,
        provider: &SmokeProvider,
        agent_id: AgentId,
        turn_id: Option<&str>,
        message: String,
    ) -> SmokeError {
        let mut log_query = vec![("limit", "20")];
        if let Some(turn_id) = turn_id {
            log_query.push(("turn_id", turn_id));
        }
        let logs: Value = self
            .get_json_with_query(&format!("/agents/{agent_id}/logs"), &log_query)
            .await
            .unwrap_or_else(|err| json!({ "log_error": err.to_string() }));
        let traces = match turn_id {
            Some(turn_id) => self
                .tool_traces(agent_id, turn_id)
                .await
                .map(|traces| format!("{:?}", traces.tool_calls))
                .unwrap_or_else(|err| err.to_string()),
            None => String::new(),
        };
        provider.failure(format!(
            "{message}; agent {agent_id}; logs={logs}; traces={traces}"
        ))
    }

    async fn tool_traces(
        &self,
        agent_id: AgentId,
        turn_id: &str,
    ) -> Result<ToolTraceListResponse, SmokeError> {
        self.get_json_with_query(
            &format!("/agents/{agent_id}/tool-calls"),
            &[("turn_id", turn_id)],
        )
        .await
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, SmokeError> {
        json_response(self.client.get(self.url(path)).send().await?).await
    }

    async fn get_json_with_query<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, SmokeError> {
        let mut request = self.client.get(self.url(path)).build()?;
        request
            .url_mut()
            .query_pairs_mut()
            .extend_pairs(query.iter().copied());
        json_response(self.client.execute(request).await?).await
    }

    async fn post_json<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, SmokeError> {
        json_response(self.client.post(self.url(path)).json(body).send().await?).await
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }
}

impl Drop for SmokeServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn wait_for_health(
    client: &Client,
    base_url: &str,
    child: &mut Child,
) -> Result<(), SmokeError> {
    let started = Instant::now();
    while started.elapsed() < SERVER_READY_TIMEOUT {
        if let Some(status) = child.try_wait()? {
            return Err(SmokeError::ServerExited(status.to_string()));
        }
        match client.get(format!("{base_url}/health")).send().await {
            Ok(response) if response.status().is_success() => return Ok(()),
            Ok(_) | Err(_) => sleep(Duration::from_millis(500)).await,
        }
    }
    Err(SmokeError::Timeout(format!(
        "server did not become healthy at {base_url}"
    )))
}

async fn json_response<T: DeserializeOwned>(response: reqwest::Response) -> Result<T, SmokeError> {
    let status = response.status();
    let text = response.text().await?;
    if status != StatusCode::OK {
        return Err(SmokeError::Http { status, body: text });
    }
    Ok(serde_json::from_str(&text)?)
}

fn copy_provider_config(target_data_dir: &Path) -> Result<(), SmokeError> {
    let source_data_dir = source_data_dir()?;
    let source_config = source_data_dir.join("config.toml");
    if !source_config.exists() {
        return Err(SmokeError::MissingConfig(source_config));
    }
    fs::create_dir_all(target_data_dir)?;
    fs::copy(&source_config, target_data_dir.join("config.toml"))?;
    Ok(())
}

fn source_data_dir() -> Result<PathBuf, SmokeError> {
    match std::env::var_os("MAI_PROVIDER_SMOKE_SOURCE_DATA_PATH") {
        Some(path) => Ok(PathBuf::from(path)),
        None => Ok(Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("mai-server crate is under <repo>/crates/mai-server")
            .join(".mai-team")),
    }
}

fn available_port() -> Result<u16, SmokeError> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

fn assert_assistant_message(
    provider: &SmokeProvider,
    history: &ThreadTurnHistory,
) -> Result<(), SmokeError> {
    if history.items.iter().any(|item| {
        item.turn_id == history.turn.id
            && item.text().is_some_and(|text| {
                text.channel() == ThreadTextChannel::Final && !text.text().trim().is_empty()
            })
    }) {
        return Ok(());
    }
    Err(provider.failure(format!(
        "Turn {} has no final assistant text: {history:?}",
        history.turn.id
    )))
}

impl SmokeProvider {
    fn failure(&self, message: String) -> SmokeError {
        SmokeError::Provider {
            provider_id: self.id.clone(),
            model: self.model.clone(),
            message,
        }
    }
}

#[derive(Debug)]
enum SmokeError {
    Io(io::Error),
    Reqwest(reqwest::Error),
    Json(serde_json::Error),
    Http {
        status: StatusCode,
        body: String,
    },
    MissingConfig(PathBuf),
    ServerExited(String),
    Timeout(String),
    Provider {
        provider_id: String,
        model: String,
        message: String,
    },
}

impl std::fmt::Display for SmokeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::Reqwest(err) => write!(f, "{err}"),
            Self::Json(err) => write!(f, "{err}"),
            Self::Http { status, body } => write!(f, "HTTP {status}: {body}"),
            Self::MissingConfig(path) => write!(
                f,
                "provider smoke source config does not exist: {}",
                path.display()
            ),
            Self::ServerExited(status) => write!(f, "mai-server exited before readiness: {status}"),
            Self::Timeout(message) => write!(f, "{message}"),
            Self::Provider {
                provider_id,
                model,
                message,
            } => write!(f, "provider {provider_id} model {model}: {message}"),
        }
    }
}

impl std::error::Error for SmokeError {}

impl From<io::Error> for SmokeError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<reqwest::Error> for SmokeError {
    fn from(value: reqwest::Error) -> Self {
        Self::Reqwest(value)
    }
}

impl From<serde_json::Error> for SmokeError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}
