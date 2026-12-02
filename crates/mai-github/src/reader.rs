use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE, USER_AGENT};

use crate::{ActionsLogFormat, ActionsLogTarget, MAX_ACTIONS_LOG_BYTES};

/// 下载、完整性或预算失败；没有成功的文本时，不能伪造 CI 证据。
#[derive(Debug, thiserror::Error)]
pub enum ActionsLogError {
    #[error("GitHub Actions 日志路径或 ID 无效")]
    InvalidEndpoint,
    #[error("GitHub Actions 日志下载失败: {0}")]
    Transport(#[source] reqwest::Error),
    #[error("GitHub Actions 日志接口返回 HTTP {status}")]
    HttpStatus {
        status: u16,
        retry_after_seconds: Option<u64>,
    },
    #[error("GitHub Actions 日志的 Content-Type 与端点编码不符: {0}")]
    ContentType(String),
    #[error(
        "GitHub Actions 日志超过 {limit} 字节硬上限；下载或解压已停止，没有把不完整内容当成完整日志"
    )]
    TooLarge { limit: usize },
    #[error("GitHub Actions 日志不是有效 UTF-8: {0}")]
    Utf8(#[from] std::string::FromUtf8Error),
    #[error("GitHub Actions 日志 ZIP 损坏或不支持: {0}")]
    Archive(#[from] zip::result::ZipError),
    #[error("GitHub Actions ZIP 包含不允许的路径或非普通日志文件")]
    ArchiveEntry,
    #[error("GitHub Actions ZIP 文件数超过 4096")]
    TooManyFiles,
    #[error("GitHub Actions 日志读取失败: {0}")]
    Io(#[from] std::io::Error),
    #[error("GitHub Actions 日志解压任务没有正常结束")]
    Worker,
}

/// 按 GitHub 官方日志端点下载完整文本；重定向由 reqwest 处理并去掉跨来源认证头。
///
/// job/step 返回原始 UTF-8 文本；run ZIP 在阻塞线程内展开成带文件名的文本，不写宿主文件。
/// 下载和展开各有 64MiB 硬上限，任何超限或损坏都返回错误，不把截断内容用作完整证据。
pub async fn read_actions_log(
    client: &reqwest::Client,
    api_base: &str,
    token: &str,
    target: &ActionsLogTarget,
) -> Result<String, ActionsLogError> {
    let url = format!("{}{}", api_base.trim_end_matches('/'), target.path());
    let response = client
        .get(url)
        .bearer_auth(token)
        .header(ACCEPT, "application/vnd.github+json")
        .header(USER_AGENT, "mai-team")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|error| ActionsLogError::Transport(error.without_url()))?;
    decode(response, target.format(), MAX_ACTIONS_LOG_BYTES).await
}

pub(crate) async fn decode(
    mut response: reqwest::Response,
    format: ActionsLogFormat,
    limit: usize,
) -> Result<String, ActionsLogError> {
    if !response.status().is_success() {
        return Err(ActionsLogError::HttpStatus {
            status: response.status().as_u16(),
            retry_after_seconds: github_retry_after_seconds(response.headers()),
        });
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("missing");
    let media = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let supported = match format {
        ActionsLogFormat::Text => {
            matches!(media.as_str(), "text/plain" | "application/octet-stream")
        }
        ActionsLogFormat::Zip => matches!(
            media.as_str(),
            "application/zip" | "application/x-zip-compressed" | "application/octet-stream"
        ),
    };
    if !supported {
        return Err(ActionsLogError::ContentType(content_type.to_owned()));
    }
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(ActionsLogError::TooLarge { limit });
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| ActionsLogError::Transport(error.without_url()))?
    {
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            return Err(ActionsLogError::TooLarge { limit });
        }
        bytes.extend_from_slice(&chunk);
    }
    match format {
        ActionsLogFormat::Text => Ok(String::from_utf8(bytes)?),
        ActionsLogFormat::Zip => {
            tokio::task::spawn_blocking(move || crate::archive::expand(bytes, limit))
                .await
                .map_err(|_| ActionsLogError::Worker)?
        }
    }
}

/// 读取 GitHub 指定的重试时间。安装额度耗尽时使用重置时间。
pub fn github_retry_after_seconds(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let seconds = |name| headers.get(name)?.to_str().ok()?.parse::<u64>().ok();
    let retry_after = seconds("retry-after");
    let reset_delay = if seconds("x-ratelimit-remaining") == Some(0) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|duration| duration.as_secs());
        seconds("x-ratelimit-reset")
            .zip(now)
            .map(|(reset, now)| reset.saturating_sub(now))
    } else {
        None
    };
    retry_after.max(reset_delay)
}
