#[cfg(test)]
use std::sync::Arc;
use std::time::Instant;

use axum::http::StatusCode;
use mai_protocol::*;
#[cfg(test)]
use mai_store::MaiStore;
use pl_model::completion::{
    CompletionFailure, CompletionResponseOutputSnapshot, CompletionResponseSnapshot, Message,
    MessageContent, MessageRole, ModelContextItem, SystemPrompt,
};
use pl_model::config::ResolvedModelRoute;
use pl_model::model::ModelTransportProfile;
use pl_model::runtime::{ModelTurnOptions, ModelTurnRequest, turn_client_from_route};

pub(crate) struct AccountTestResult {
    pub(crate) status: StatusCode,
    pub(crate) response: AccountTestResponse,
}

pub(crate) async fn run_account_test(
    runtime: &mai_runtime::AgentRuntime,
    account_id: &str,
    request: AccountTestRequest,
) -> AccountTestResult {
    let started = Instant::now();
    let elapsed = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let selection = match runtime
        .resolve_account_selection(
            account_id,
            request.model.as_deref(),
            request.reasoning_effort.as_deref(),
        )
        .await
    {
        Ok(selection) => selection,
        Err(error) => {
            let account = runtime.accounts_response().await.ok().and_then(|response| {
                response
                    .accounts
                    .into_iter()
                    .find(|item| item.id == account_id)
            });
            return AccountTestResult {
                status: StatusCode::BAD_REQUEST,
                response: AccountTestResponse {
                    ok: false,
                    account_id: account_id.into(),
                    account_name: account
                        .as_ref()
                        .map(|item| item.config.name())
                        .unwrap_or_default()
                        .into(),
                    transport: ModelTransportProfile::default(),
                    model: request.model.unwrap_or_default(),
                    base_url: account
                        .as_ref()
                        .map(|item| item.config.base_url())
                        .unwrap_or_default()
                        .into(),
                    latency_ms: elapsed(),
                    output_preview: String::new(),
                    usage: None,
                    error: Some(error.to_string()),
                },
            };
        }
    };
    let secrets = selection
        .endpoint
        .bearer_token
        .iter()
        .chain(
            selection
                .endpoint
                .http_headers
                .iter()
                .flat_map(|headers| headers.values()),
        )
        .chain(selection.model.extra.binding.request.headers.values())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    let redact = |text: String| {
        let text = if selection.endpoint.authorization.is_some() {
            String::new()
        } else {
            secrets.iter().fold(text, |text, secret| {
                text.replace(secret.as_str(), "[redacted]")
            })
        };
        mai_protocol::preview(&text, 1_500)
    };
    let result = complete_test(&selection, &request).await;
    let (output_preview, usage, error) = match result {
        Ok(response) => (
            redact(completion_text(&response)),
            Some(mai_runtime::model_token_usage(response.accounting())),
            None,
        ),
        Err(error) => {
            let detail = if selection.endpoint.authorization.is_some() {
                "Model call with delegated credentials failed".to_owned()
            } else {
                redact(error.to_string())
            };
            (String::new(), None, Some(detail))
        }
    };
    AccountTestResult {
        status: StatusCode::OK,
        response: AccountTestResponse {
            ok: error.is_none(),
            account_id: selection.account_id.to_string(),
            account_name: selection.endpoint.name,
            transport: selection.model.extra.binding.transport,
            model: selection.model.base.slug,
            base_url: selection.endpoint.base_url,
            latency_ms: elapsed(),
            output_preview,
            usage,
            error,
        },
    }
}

async fn complete_test(
    selection: &ResolvedModelRoute,
    request: &AccountTestRequest,
) -> Result<CompletionResponseSnapshot, CompletionFailure> {
    let client = turn_client_from_route(selection)?;
    let instructions =
        SystemPrompt::new("This is an account connectivity test. Reply with exactly: ok");
    let turn = || ModelTurnRequest::from_route(selection).with_system_prompt(instructions.clone());
    let mut input = vec![test_input(MessageRole::User, "Reply exactly: ok")];
    let first = client
        .complete(&input, turn(), ModelTurnOptions::default())
        .await?;
    if !request.deep {
        return Ok(first);
    }
    input.push(test_input(MessageRole::Assistant, completion_text(&first)));
    input.push(test_input(MessageRole::User, "Reply exactly: ok"));
    client
        .complete(&input, turn(), ModelTurnOptions::default())
        .await
}

fn test_input(role: MessageRole, text: impl Into<String>) -> ModelContextItem {
    ModelContextItem::from(Message {
        role,
        content: MessageContent::text(text),
        presentation: Default::default(),
        reasoning_content: None,
        tool_calls: None,
        tool_result: None,
        metadata: Default::default(),
    })
}

fn completion_text(response: &CompletionResponseSnapshot) -> String {
    response
        .output()
        .iter()
        .filter_map(CompletionResponseOutputSnapshot::as_message)
        .collect()
}

#[cfg(test)]
async fn account_test_state(
    account: pl_model::config::AccountConfig,
) -> (tempfile::TempDir, Arc<crate::handlers::state::AppState>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(
        MaiStore::open_with_config_and_artifact_index_path(
            dir.path().join("config.sqlite3"),
            dir.path().join("config.toml"),
            dir.path().join("artifacts/index"),
        )
        .await
        .expect("open store"),
    );
    let id = pl_model::config::AccountId::new("openai").unwrap();
    let mut config = mai_runtime::MaiConfig::default();
    config.models.accounts = std::collections::BTreeMap::from([(id.clone(), account)]);
    for route in config.models.routes.values_mut() {
        route.account_id = id.clone();
        route.model_id = "smoke-model".into();
        route.effort = None;
    }
    store
        .config_documents()
        .save(&config)
        .await
        .expect("save config");
    let runtime = mai_runtime::AgentRuntime::new(
        mai_docker::DockerClient::new("unused-image"),
        Arc::clone(&store),
        mai_runtime::RuntimeConfig {
            reference_application_observer: None,
            references_policy_path: None,
            repo_root: dir.path().to_path_buf(),
            projects_root: dir.path().join("projects"),
            sessions_root: dir.path().join("sessions"),
            cache_root: dir.path().join("cache"),
            artifact_files_root: dir.path().join("artifacts/files"),
            sidecar_image: "unused-sidecar".to_string(),
            github_api_base_url: None,
            git_binary: None,
            system_skills_root: None,
            system_agents_root: None,
        },
    )
    .await
    .expect("runtime");
    let state = crate::handlers::state::AppState {
        runtime,
        relay: crate::services::relay_manager::RelayManager::new(Arc::clone(&store)),
        store,
        shutdown: tokio_util::sync::CancellationToken::new(),
    };
    (dir, Arc::new(state))
}

#[cfg(test)]
fn account_config(base_url: &str, api_key: Option<&str>) -> pl_model::config::AccountConfig {
    use pl_model::{
        config::AccountConfig,
        model::{ModelDefinition, effort_parameter},
        protocol::providers::openai,
    };

    let mut model = ModelDefinition::compatible("smoke-model");
    model.extra.capabilities.reasoning = true;
    model
        .extra
        .binding
        .set_transport(ModelTransportProfile::responses_http());
    model.set_parameters(vec![effort_parameter(
        "reasoning.effort",
        &["low", "high"],
        Some("low"),
    )]);
    let mut config =
        AccountConfig::from_explicit_models(openai::endpoint(Some(base_url.into())), vec![model]);
    config.bearer_token = api_key.map(str::to_owned);
    config
}

#[cfg(test)]
mod tests {
    use super::*;
    use mai_protocol::{AccountTestRequest, TokenUsageSnapshot};
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};
    use std::collections::{HashMap, VecDeque};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::Mutex as TokioMutex;

    async fn start_account_http(
        state: Arc<crate::handlers::state::AppState>,
    ) -> (String, reqwest::Client, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let router = crate::http::router::create_router(state);
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap();
        (base_url, client, task)
    }

    #[tokio::test]
    async fn account_http_tests_requested_candidate_against_mock_responses_server() {
        let (base_url, requests) = start_account_mock(vec![
            json!({
                "id": "resp_test_1",
                "output": [
                    {
                        "type": "message",
                        "content": [{ "type": "output_text", "text": "ok" }]
                    }
                ],
                "usage": {
                    "input_tokens": 3,
                    "input_tokens_details": { "cached_tokens": 1 },
                    "output_tokens": 2,
                    "output_tokens_details": { "reasoning_tokens": 1 },
                    "total_tokens": 5
                }
            }),
            json!({
                "id": "resp_test_2",
                "output": [
                    {
                        "type": "message",
                        "content": [{ "type": "output_text", "text": "ok" }]
                    }
                ],
                "usage": {
                    "input_tokens": 4,
                    "input_tokens_details": { "cached_tokens": 3 },
                    "output_tokens": 2,
                    "output_tokens_details": { "reasoning_tokens": 2 },
                    "total_tokens": 6
                }
            }),
        ])
        .await;
        let (_dir, state) = account_test_state(account_config(&base_url, Some("secret"))).await;
        let (http_url, client, server) = start_account_http(state).await;
        let result = client
            .post(format!("{http_url}/accounts/openai/test"))
            .json(&AccountTestRequest {
                model: Some("smoke-model".into()),
                reasoning_effort: Some("low".to_string()),
                deep: true,
            })
            .send()
            .await
            .unwrap();

        assert_eq!(result.status(), StatusCode::OK);
        let response: AccountTestResponse = result.json().await.unwrap();
        server.abort();
        assert!(response.ok, "{:?}", response.error);
        assert_eq!(response.account_id, "openai");
        assert_eq!(response.account_name, "OpenAI");
        assert_eq!(response.transport, ModelTransportProfile::responses_http());
        assert_eq!(response.model, "smoke-model");
        assert_eq!(response.base_url, base_url);
        assert_eq!(response.output_preview, "ok");
        assert_eq!(
            response.usage.expect("usage"),
            TokenUsageSnapshot {
                prompt_tokens: 4,
                cached_prompt_tokens: 3,
                cache_write_tokens: 0,
                completion_tokens: 2,
                reasoning_tokens: 2,
                total_tokens: 6,
                cache_miss_tokens: 1,
                inference_count: 1,
            }
        );
        assert_eq!(response.error, None);

        let requests = requests.lock().await;
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["path"], "/responses");
        assert_eq!(requests[0]["authorization"], "Bearer secret");
        assert_eq!(requests[0]["body"]["model"], "smoke-model");
        assert_eq!(requests[0]["body"]["store"], false);
        assert_eq!(
            requests[0]["body"].pointer("/reasoning/effort"),
            Some(&json!("low"))
        );
        assert!(requests[1]["body"].get("previous_response_id").is_none());
        assert_eq!(
            requests[1]["body"].pointer("/reasoning/effort"),
            Some(&json!("low"))
        );
    }

    #[tokio::test]
    async fn account_test_deep_mode_uses_full_history_over_responses_http() {
        let (base_url, requests) = start_account_mock(vec![
            json!({
                "id": "resp_test_1",
                "output": [
                    {
                        "type": "message",
                        "content": [{ "type": "output_text", "text": "ok" }]
                    }
                ],
                "usage": { "input_tokens": 3, "output_tokens": 2, "total_tokens": 5 }
            }),
            json!({
                "id": "resp_test_2",
                "output": [
                    {
                        "type": "message",
                        "content": [{ "type": "output_text", "text": "ok" }]
                    }
                ],
                "usage": { "input_tokens": 6, "output_tokens": 2, "total_tokens": 8 }
            }),
        ])
        .await;
        let (_dir, state) = account_test_state(account_config(&base_url, Some("secret"))).await;

        let result =
            run_account_test(&state.runtime, "openai", AccountTestRequest::default()).await;

        assert_eq!(result.status, axum::http::StatusCode::OK);
        let response = result.response;
        assert!(response.ok, "{:?}", response.error);
        assert_eq!(response.output_preview, "ok");
        assert_eq!(response.usage.expect("usage").total_tokens, 8);

        let requests = requests.lock().await;
        assert_eq!(requests.len(), 2);
        assert!(requests[0]["body"].get("previous_response_id").is_none());
        assert!(requests[1]["body"].get("previous_response_id").is_none());
        assert_eq!(requests[1]["body"]["store"], false);
        for field in ["max_tokens", "max_output_tokens", "max_completion_tokens"] {
            assert!(requests[0]["body"].get(field).is_none());
            assert!(requests[1]["body"].get(field).is_none());
        }
        let roles = |request: &Value| {
            request["body"]["input"]
                .as_array()
                .expect("input")
                .iter()
                .map(|item| item["role"].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(roles(&requests[0]), [json!("developer"), json!("user")]);
        assert_eq!(
            roles(&requests[1]),
            [
                json!("developer"),
                json!("user"),
                json!("assistant"),
                json!("user")
            ]
        );
        assert_eq!(
            requests[1]["body"].pointer("/input/2/content/0/text"),
            Some(&json!("ok"))
        );
    }

    #[tokio::test]
    async fn account_test_reports_missing_account() {
        let (_dir, state) =
            account_test_state(account_config("http://127.0.0.1:1", Some("secret"))).await;

        let result =
            run_account_test(&state.runtime, "missing", AccountTestRequest::default()).await;

        assert_eq!(result.status, axum::http::StatusCode::BAD_REQUEST);
        let response = result.response;
        assert!(!response.ok);
        assert_eq!(response.account_id, "missing");
        assert!(
            response
                .error
                .unwrap()
                .contains("account `missing` was not found")
        );
    }

    #[tokio::test]
    async fn account_http_rejects_unknown_candidate_before_calling_upstream() {
        let (endpoint, requests) = start_account_mock(Vec::new()).await;
        let (_dir, state) = account_test_state(account_config(&endpoint, Some("secret"))).await;
        let (http_url, client, server) = start_account_http(state).await;
        let result = client
            .post(format!("{http_url}/accounts/openai/test"))
            .json(&AccountTestRequest {
                model: Some("missing-model".to_string()),
                reasoning_effort: None,
                deep: false,
            })
            .send()
            .await
            .unwrap();

        assert_eq!(result.status(), StatusCode::BAD_REQUEST);
        let response: AccountTestResponse = result.json().await.unwrap();
        server.abort();
        assert!(!response.ok);
        assert_eq!(response.account_id, "openai");
        assert_eq!(response.model, "missing-model");
        assert!(requests.lock().await.is_empty());
        assert_eq!(
            response.error.as_deref(),
            Some(
                "invalid input: role `account-test` cannot use `openai/missing-model`: the model is no longer in the catalog"
            )
        );
    }

    #[tokio::test]
    async fn account_test_reports_upstream_error_without_leaking_key() {
        let (base_url, _requests) = start_account_mock(vec![json!({
            "__status": 401,
            "error": {
                "message": "bad token secret-token",
                "type": "invalid_request_error"
            }
        })])
        .await;
        let (_dir, state) =
            account_test_state(account_config(&base_url, Some("secret-token"))).await;

        let result =
            run_account_test(&state.runtime, "openai", AccountTestRequest::default()).await;

        assert_eq!(result.status, axum::http::StatusCode::OK);
        let response = result.response;
        assert!(!response.ok);
        assert_eq!(response.base_url, base_url);
        let error = response.error.expect("error");
        assert!(error.contains("bad token"), "error: {error}");
        assert!(
            !error.contains("secret-token"),
            "account test leaked api key: {error}"
        );
    }

    #[tokio::test]
    async fn account_update_preserves_secret_headers_and_full_mai_config_document() {
        let mut original = account_config("https://old.example/v1", Some("secret"));
        original.http_headers = Some(HashMap::from([(
            "x-openai-actor-authorization".to_string(),
            "local-image-extension".to_string(),
        )]));
        let (directory, state) = account_test_state(original).await;
        let mut account = account_config("https://old.example/v1", None);
        account.name = "Renamed OpenAI".to_string();

        let response = state
            .runtime
            .update_accounts(AccountsConfigRequest {
                accounts: vec![AccountRequest {
                    id: "openai".into(),
                    source: AccountSource::Custom { config: account },
                    credentials: AccountCredentialChanges::default(),
                    connection_modes: Default::default(),
                }],
            })
            .await
            .expect("update accounts");

        assert!(response.accounts[0].has_api_key);
        assert_eq!(response.accounts[0].config.name(), "Renamed OpenAI");
        let document = mai_store::ConfigDocumentStore::new(directory.path().join("config.toml"));
        let config = document
            .load::<mai_runtime::MaiConfig>()
            .await
            .expect("load config document")
            .expect("config document");
        config.validate().expect("valid full mai config");
        assert_eq!(config.containers.turn_cancel_grace_ms, 500);
        let stored_account = config
            .models
            .accounts
            .get(&pl_model::config::AccountId::new("openai").expect("account id"))
            .expect("stored account");
        assert_eq!(stored_account.bearer_token.as_deref(), Some("secret"));
        assert_eq!(
            stored_account.http_headers,
            Some(std::collections::HashMap::from([(
                "x-openai-actor-authorization".to_string(),
                "local-image-extension".to_string(),
            )]))
        );
    }

    async fn start_account_mock(responses: Vec<Value>) -> (String, Arc<TokioMutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock server");
        let addr = listener.local_addr().expect("mock addr");
        let responses = Arc::new(TokioMutex::new(VecDeque::from(responses)));
        let requests = Arc::new(TokioMutex::new(Vec::new()));
        let server_responses = Arc::clone(&responses);
        let server_requests = Arc::clone(&requests);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let responses = Arc::clone(&server_responses);
                let requests = Arc::clone(&server_requests);
                tokio::spawn(async move {
                    let request = read_account_mock_request(&mut stream).await;
                    requests.lock().await.push(request);
                    let response = responses.lock().await.pop_front().unwrap_or_else(|| {
                        json!({
                            "id": "resp_empty",
                            "output": [],
                            "usage": { "input_tokens": 1, "output_tokens": 1, "total_tokens": 2 }
                        })
                    });
                    write_account_mock_response(&mut stream, response).await;
                });
            }
        });
        (format!("http://{addr}"), requests)
    }

    async fn read_account_mock_request(stream: &mut TcpStream) -> Value {
        let mut buffer = Vec::new();
        let mut chunk = [0; 4096];
        loop {
            let n = stream.read(&mut chunk).await.expect("read request");
            if n == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..n]);
            if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                let text = String::from_utf8_lossy(&buffer);
                let header_end = text.find("\r\n\r\n").expect("header end");
                let headers = &text[..header_end];
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        line.split_once(':')
                            .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                            .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                let body_start = header_end + 4;
                if buffer.len() >= body_start + content_length {
                    break;
                }
            }
        }
        let text = String::from_utf8_lossy(&buffer);
        let header_end = text.find("\r\n\r\n").expect("header end");
        let headers = &text[..header_end];
        let body = &buffer[header_end + 4..];
        let path = headers
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or_default();
        let authorization = headers
            .lines()
            .find_map(|line| {
                line.split_once(':')
                    .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
                    .map(|(_, value)| value.trim().to_string())
            })
            .unwrap_or_default();
        json!({
            "path": path,
            "authorization": authorization,
            "body": serde_json::from_slice::<Value>(body).unwrap_or(Value::Null),
        })
    }

    async fn write_account_mock_response(stream: &mut TcpStream, mut response: Value) {
        let status = response
            .as_object_mut()
            .and_then(|object| object.remove("__status"))
            .and_then(|value| value.as_u64())
            .unwrap_or(200);
        let reason = match status {
            200 => "OK",
            400 => "Bad Request",
            401 => "Unauthorized",
            404 => "Not Found",
            500 => "Internal Server Error",
            _ => "Status",
        };
        let body = if status == 200 {
            account_mock_sse_body(&response)
        } else {
            serde_json::to_string(&response).expect("response json")
        };
        let content_type = if status == 200 {
            "text/event-stream"
        } else {
            "application/json"
        };
        let raw = format!(
            "HTTP/1.1 {status} {reason}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        stream
            .write_all(raw.as_bytes())
            .await
            .expect("write response");
    }

    fn account_mock_sse_body(response: &Value) -> String {
        let response_id = response
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("resp_mock");
        let mut events = vec![json!({
            "type": "response.created",
            "response": { "id": response_id }
        })];
        for (index, item) in response
            .get("output")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let mut item = item.clone();
            if let Some(object) = item.as_object_mut()
                && object.get("type").and_then(Value::as_str) == Some("message")
            {
                object
                    .entry("id".to_string())
                    .or_insert_with(|| json!(format!("msg_{index}")));
                object
                    .entry("role".to_string())
                    .or_insert_with(|| json!("assistant"));
            }
            events.push(json!({
                "type": "response.output_item.done",
                "output_index": index,
                "item": item,
            }));
        }
        events.push(json!({
            "type": "response.completed",
            "response": {
                "id": response_id,
                "usage": response.get("usage").cloned().unwrap_or(Value::Null),
            }
        }));
        events
            .into_iter()
            .map(|event| {
                let kind = event
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("message");
                format!("event: {kind}\ndata: {event}\n\n")
            })
            .collect()
    }
}
