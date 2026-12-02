use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex as TokioMutex;

use super::*;

#[tokio::test]
async fn sdk_smoke_uses_the_resolved_http_route_and_keeps_turn_history() {
    let reply = |id, text, input, total| {
        json!({
            "id": id,
            "output": [{ "type": "message", "content": [{"type": "output_text", "text": text}] }],
            "usage": {"input_tokens": input, "output_tokens": 2, "total_tokens": total},
        })
    };
    let (endpoint, requests) = start_provider_mock(vec![
        reply("fixture-1", "ok", 3, 5),
        reply(
            "fixture-2",
            "ok fixture-token model-header-value account-header-value",
            5,
            7,
        ),
    ])
    .await;
    let mut route =
        ModelTarget::openai_with_base_url("fixture-token", "fixture-model", Some(endpoint))
            .resolve()
            .unwrap();
    route.endpoint.http_headers = Some(HashMap::from([(
        "x-fixture-account".into(),
        "account-header-value".into(),
    )]));
    route
        .model
        .extra
        .binding
        .request
        .headers
        .insert("x-fixture-model".into(), "model-header-value".into());
    let secrets = response_secrets(&route);
    let turn = test_route(route, Check::TwoTurns).await.unwrap();
    assert_eq!(
        redact(&turn.text, &secrets),
        "ok [redacted] [redacted] [redacted]"
    );
    assert_eq!(committed_usage(&turn).unwrap().total_tokens, 7);
    assert_eq!(committed_usage(&turn).unwrap().inference_count, 1);
    let requests = requests.lock().await;
    assert_eq!(requests.len(), 2);
    for request in &*requests {
        assert_eq!(request["path"], "/responses");
        assert_eq!(request["headers"]["authorization"], "Bearer fixture-token");
        assert_eq!(
            request["headers"]["x-fixture-account"],
            "account-header-value"
        );
        assert_eq!(request["headers"]["x-fixture-model"], "model-header-value");
        assert_eq!(request["body"]["model"], "fixture-model");
        assert!(request["body"].get("max_output_tokens").is_none());
        assert!(request["body"].get("max_tokens").is_none());
    }
    assert!(
        requests[1]["body"]["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["role"] == "assistant")
    );
}

#[tokio::test]
async fn sdk_smoke_returns_a_fixed_failure_when_the_remote_echoes_credentials() {
    let (endpoint, _) = start_provider_mock(vec![json!({
        "__status": 401, "error": { "message": "wrong token fixture-token and x-header secret" },
    })])
    .await;
    let route = ModelTarget::openai_with_base_url("fixture-token", "fixture-model", Some(endpoint))
        .resolve()
        .unwrap();
    assert_eq!(
        test_route(route, Check::OneTurn).await.unwrap_err(),
        "SDK account connection check failed"
    );
}

async fn start_provider_mock(responses: Vec<Value>) -> (String, Arc<TokioMutex<Vec<Value>>>) {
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
                let request = read_provider_mock_request(&mut stream).await;
                requests.lock().await.push(request);
                let response = responses.lock().await.pop_front().unwrap_or_else(|| {
                    json!({
                        "id": "resp_empty",
                        "output": [],
                        "usage": { "input_tokens": 1, "output_tokens": 1, "total_tokens": 2 }
                    })
                });
                write_provider_mock_response(&mut stream, response).await;
            });
        }
    });
    (format!("http://{addr}"), requests)
}

async fn read_provider_mock_request(stream: &mut TcpStream) -> Value {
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
    let headers = headers
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| {
            (
                name.to_ascii_lowercase(),
                Value::String(value.trim().to_owned()),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    json!({
        "path": path,
        "headers": headers,
        "body": serde_json::from_slice::<Value>(body).unwrap_or(Value::Null),
    })
}

async fn write_provider_mock_response(stream: &mut TcpStream, mut response: Value) {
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
        provider_mock_sse_body(&response)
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

fn provider_mock_sse_body(response: &Value) -> String {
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
