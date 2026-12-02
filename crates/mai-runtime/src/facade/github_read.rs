//! GitHub 只读工具的响应投影；JSON 查询仍使用条件请求缓存。

use crate::github::{GithubGetCache, GithubReadAuth};
use crate::turn::product_tools::{GithubApiExecution, GithubApiRequest, GithubOutputKind};
use crate::{Result, RuntimeError};

pub(super) async fn execute(
    cache: &GithubGetCache,
    client: &reqwest::Client,
    api_base: &str,
    auth: GithubReadAuth<'_>,
    request: &GithubApiRequest,
) -> Result<GithubApiExecution> {
    let path = crate::github::normalize_github_api_get_path(&request.path)?;
    if let Some(target) = mai_github::ActionsLogTarget::parse(&path)
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?
    {
        if !request.fields.is_empty() {
            return Err(RuntimeError::InvalidInput("Actions 日志是文本；fields 仅用于 JSON 响应，完整日志请通过 read_tool_artifact 分段读取".to_owned()));
        }
        let text = cache
            .request(api_base, auth, "read Actions logs", || async {
                mai_github::read_actions_log(client, api_base, auth.token, &target)
                    .await
                    .map_err(log_error)
            })
            .await?;
        return Ok(GithubApiExecution::new(text, GithubOutputKind::ActionsLog));
    }
    let value = cache.get(client, api_base, auth, &path).await?;
    let full_output = serde_json::to_string(&super::project_github::select_github_fields(
        value,
        &request.fields,
    ))
    .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
    Ok(GithubApiExecution::new(full_output, GithubOutputKind::Json))
}

fn log_error(error: mai_github::ActionsLogError) -> RuntimeError {
    match error {
        mai_github::ActionsLogError::Transport(error) => RuntimeError::Http(error),
        mai_github::ActionsLogError::HttpStatus {
            status,
            retry_after_seconds,
        } if matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
            || (status == 403 && retry_after_seconds.is_some()) =>
        {
            RuntimeError::GithubUnavailable {
                operation: "read Actions logs".to_owned(),
                status: reqwest::StatusCode::from_u16(status)
                    .expect("HTTP response status is valid"),
                message: "GitHub Actions 日志暂时不可用".to_owned(),
                retry_after: retry_after_seconds.map(std::time::Duration::from_secs),
            }
        }
        error => RuntimeError::InvalidInput(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn workflow_job_plain_text_logs_are_readable_through_the_product_get_boundary() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            let body = "2026-12-01T00:00:00Z required_case PASSED\n";
            let header = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(header.as_bytes()).await.unwrap();
            socket.write_all(body.as_bytes()).await.unwrap();
        });
        let request = serde_json::from_value(serde_json::json!({
            "method": "GET", "path": "/repos/owner/repo/actions/jobs/42/logs",
        }))
        .unwrap();
        let result = execute(
            &GithubGetCache::default(),
            &reqwest::Client::new(),
            &format!("http://{address}"),
            GithubReadAuth {
                token: "test-token",
                installation_id: None,
            },
            &request,
        )
        .await
        .expect("Actions 的真实文本日志必须能够通过产品工具读取");
        assert_eq!(
            result.full_output,
            "2026-12-01T00:00:00Z required_case PASSED\n"
        );
        server.await.unwrap();
    }
}
