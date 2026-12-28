use std::time::{Duration, Instant};

use any_agent::{Agent, ModelTarget, Turn};
use axum::http::StatusCode;
use mai_protocol::{ProviderTestRequest, ProviderTestResponse, ProviderTestUsage, preview};
use pl_model::config::ResolvedModelRoute;

pub(crate) struct ProviderTestResult {
    pub(crate) status: StatusCode,
    pub(crate) response: ProviderTestResponse,
}

pub(super) async fn run_provider_test(
    runtime: &mai_runtime::AgentRuntime,
    provider_id: &str,
    request: ProviderTestRequest,
) -> ProviderTestResult {
    let started = Instant::now();
    let selection = match runtime
        .resolve_provider_test_selection(
            provider_id,
            request.model.as_deref(),
            request.reasoning_effort.as_deref(),
        )
        .await
    {
        Ok(selection) => selection,
        Err(error) => {
            let provider = runtime
                .providers_response()
                .await
                .ok()
                .and_then(|response| {
                    response
                        .providers
                        .into_iter()
                        .find(|provider| provider.id == provider_id)
                });
            let model = provider.as_ref().and_then(|provider| {
                request
                    .model
                    .as_deref()
                    .and_then(|id| provider.models.iter().find(|model| model.id == id))
                    .or_else(|| {
                        provider
                            .models
                            .iter()
                            .find(|model| model.selectable_for_text)
                    })
            });
            return ProviderTestResult {
                status: StatusCode::BAD_REQUEST,
                response: ProviderTestResponse {
                    ok: false,
                    provider_id: provider_id.into(),
                    provider_name: provider
                        .as_ref()
                        .map(|provider| provider.config.name.clone())
                        .unwrap_or_default(),
                    transport: model
                        .map(|model| model.transport.clone())
                        .unwrap_or_default(),
                    model: request
                        .model
                        .or_else(|| model.map(|model| model.id.clone()))
                        .unwrap_or_default(),
                    base_url: provider
                        .map(|provider| provider.config.base_url)
                        .unwrap_or_default(),
                    latency_ms: elapsed_millis(started),
                    output_preview: String::new(),
                    usage: None,
                    error: Some(error.to_string()),
                },
            };
        }
    };

    let mut response = ProviderTestResponse {
        ok: false,
        provider_id: selection.account_id.to_string(),
        provider_name: selection.endpoint.name.clone(),
        transport: mai_runtime::transport_profile(&selection.model),
        model: selection.model.spec.metadata.model_id.clone(),
        base_url: mai_runtime::public_endpoint(&selection.endpoint.base_url),
        latency_ms: 0,
        output_preview: String::new(),
        usage: None,
        error: None,
    };
    let secrets = response_secrets(&selection);
    let check = match request.deep {
        true => Check::TwoTurns,
        false => Check::OneTurn,
    };
    match test_route(selection, check).await {
        Ok(turn) => {
            response.ok = true;
            response.output_preview = preview(&redact(&turn.text, &secrets), 1_500);
            response.usage = committed_usage(&turn);
        }
        Err(error) => response.error = Some(error.into()),
    }
    response.latency_ms = elapsed_millis(started);
    ProviderTestResult {
        status: StatusCode::OK,
        response,
    }
}

#[derive(Clone, Copy)]
enum Check {
    OneTurn,
    TwoTurns,
}

async fn test_route(selection: ResolvedModelRoute, check: Check) -> Result<Turn, &'static str> {
    // 连通性测试没有产品工具或物理执行域。
    let control = pl_tool::lua::LuaTool::new()
        .registration()
        .map_err(|_| "SDK could not initialize the account connection")?;
    let agent = Agent::builder(ModelTarget::from_route(selection))
        .register_tool(control)
        .instruction_block("你正在执行模型连通性测试。请严格只回复：ok")
        .build()
        .await
        .map_err(|_| "SDK could not initialize the account connection")?;
    let result = tokio::time::timeout(Duration::from_secs(30), async {
        match check {
            Check::OneTurn => agent.prompt("ping").await,
            Check::TwoTurns => {
                agent
                    .prompt("Provider deep connectivity test, step 1. Reply exactly: ok")
                    .await?;
                agent
                    .prompt("Provider deep connectivity test, step 2. Reply exactly: ok")
                    .await
            }
        }
    })
    .await;
    let closing = agent.close().await;
    // 远端错误可能回显认证值或请求头。HTTP 响应只返回固定失败描述。
    let turn = result
        .map_err(|_| "SDK account connection check timed out")?
        .map_err(|_| "SDK account connection check failed")?;
    closing.map_err(|_| "SDK could not close the connection check")?;
    Ok(turn)
}

fn response_secrets(route: &ResolvedModelRoute) -> Vec<String> {
    let mut secrets = route
        .endpoint
        .bearer_token
        .iter()
        .cloned()
        .collect::<Vec<_>>();
    for (name, value) in route
        .endpoint
        .http_headers
        .iter()
        .flatten()
        .chain(&route.model.spec.binding.request.headers)
    {
        secrets.push(name.clone());
        secrets.push(value.clone());
    }
    secrets.retain(|value| !value.trim().is_empty());
    secrets.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
    secrets
}

fn redact(text: &str, secrets: &[String]) -> String {
    secrets.iter().fold(text.to_owned(), |text, secret| {
        text.replace(secret, "[redacted]")
    })
}

fn committed_usage(turn: &Turn) -> Option<ProviderTestUsage> {
    let mut available = false;
    let mut snapshot = ProviderTestUsage::default();
    for record in &turn.billing {
        snapshot.inference_count = snapshot.inference_count.saturating_add(1);
        let usage = &record.accounting.usage;
        available |= [
            usage.input_tokens,
            usage.cache_read_tokens,
            usage.cache_write_tokens,
            usage.output_tokens,
            usage.reasoning_tokens,
            usage.total_tokens,
        ]
        .iter()
        .any(Option::is_some);
        snapshot.prompt_tokens = snapshot
            .prompt_tokens
            .saturating_add(usage.input_tokens.unwrap_or_default());
        snapshot.cached_prompt_tokens = snapshot
            .cached_prompt_tokens
            .saturating_add(usage.cache_read_tokens.unwrap_or_default());
        snapshot.cache_write_tokens = snapshot
            .cache_write_tokens
            .saturating_add(usage.cache_write_tokens.unwrap_or_default());
        snapshot.completion_tokens = snapshot
            .completion_tokens
            .saturating_add(usage.output_tokens.unwrap_or_default());
        snapshot.reasoning_tokens = snapshot
            .reasoning_tokens
            .saturating_add(usage.reasoning_tokens.unwrap_or_default());
        snapshot.total_tokens = snapshot
            .total_tokens
            .saturating_add(usage.total_tokens.unwrap_or_default());
    }
    available.then_some(snapshot)
}

fn elapsed_millis(started: Instant) -> u64 {
    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

#[cfg(test)]
mod tests;
