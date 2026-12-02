use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use reqwest::StatusCode;
use tokio::time::{Duration, Instant};

use super::retry_github_request;
use crate::{Result, RuntimeError};

const DEFAULT_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
pub(crate) struct GithubReadAuth<'a> {
    pub(crate) token: &'a str,
    pub(crate) installation_id: Option<u64>,
}

impl<'a> From<&'a super::GitAccountToken> for GithubReadAuth<'a> {
    fn from(account: &'a super::GitAccountToken) -> Self {
        Self {
            token: &account.token,
            installation_id: account.installation_id,
        }
    }
}

pub(super) fn response_delay(
    status: StatusCode,
    delay: Option<Duration>,
    message: &str,
) -> Option<Duration> {
    let is_rate_limit = status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN
            && (delay.is_some() || message.to_ascii_lowercase().contains("rate limit")));
    is_rate_limit.then(|| {
        delay
            .unwrap_or(DEFAULT_COOLDOWN)
            .max(Duration::from_secs(1))
    })
}

pub(crate) fn github_rate_limit_delay(error: &RuntimeError) -> Option<Duration> {
    match error {
        RuntimeError::GithubUnavailable {
            status,
            retry_after,
            message,
            ..
        } => response_delay(*status, *retry_after, message),
        _ => None,
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct GithubReadCooldown {
    blocked: Arc<Mutex<HashMap<(String, Quota), Instant>>>,
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
enum Quota {
    Installation(u64),
    Token(String),
}

impl GithubReadCooldown {
    pub(super) async fn request<T, Request, RequestFuture>(
        &self,
        api_base: &str,
        auth: GithubReadAuth<'_>,
        operation: &str,
        mut request: Request,
    ) -> Result<T>
    where
        Request: FnMut() -> RequestFuture,
        RequestFuture: Future<Output = Result<T>>,
    {
        let quota = auth.installation_id.map_or_else(
            || Quota::Token(any_agent::context::content_hash(auth.token.as_bytes())),
            Quota::Installation,
        );
        let scope = (api_base.trim().trim_end_matches('/').to_owned(), quota);
        retry_github_request(operation, || {
            let now = Instant::now();
            let blocked = {
                let mut limits = self.blocked.lock().expect("GitHub rate limit lock");
                limits.retain(|_, until| *until > now);
                limits.get(&scope).map(|until| *until - now)
            };
            let request = blocked.is_none().then(&mut request);
            let scope = &scope;
            async move {
                let result = match request {
                    Some(request) => request.await,
                    None => {
                        return Err(RuntimeError::GithubUnavailable {
                            operation: operation.to_owned(),
                            status: StatusCode::TOO_MANY_REQUESTS,
                            message: "GitHub quota is cooling down".to_owned(),
                            retry_after: blocked,
                        });
                    }
                };
                if let Err(error) = &result
                    && let Some(delay) = github_rate_limit_delay(error)
                    && let Some(until) = Instant::now().checked_add(delay)
                {
                    let mut limits = self.blocked.lock().expect("GitHub rate limit lock");
                    let entry = limits.entry(scope.clone()).or_insert(until);
                    *entry = (*entry).max(until);
                    tracing::warn!(
                        operation,
                        cooldown_seconds = delay.as_secs(),
                        "GitHub read quota limited"
                    );
                }
                result
            }
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn quota_cooldown_does_not_retry_and_survives_installation_token_rotation() {
        let cooldown = GithubReadCooldown::default();
        let first_auth = GithubReadAuth {
            token: "first",
            installation_id: Some(1),
        };
        let rotated_auth = GithubReadAuth {
            token: "rotated",
            installation_id: Some(1),
        };
        let other_installation = GithubReadAuth {
            token: "other",
            installation_id: Some(2),
        };
        let calls = AtomicUsize::new(0);
        let base = "https://github.example.invalid";
        let supplied_delay = Duration::from_secs(90);
        let rate_limit_error = cooldown
            .request(base, first_auth, "first path", || {
                calls.fetch_add(1, Ordering::SeqCst);
                async {
                    Err::<(), _>(RuntimeError::GithubUnavailable {
                        operation: "first path".to_owned(),
                        status: StatusCode::FORBIDDEN,
                        message: "API rate limit exceeded".to_owned(),
                        retry_after: Some(supplied_delay),
                    })
                }
            })
            .await
            .unwrap_err();
        assert_eq!(
            github_rate_limit_delay(&rate_limit_error),
            Some(supplied_delay)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        tokio::time::advance(Duration::from_secs(89)).await;
        let blocked = cooldown
            .request::<(), _, _>(base, rotated_auth, "other path", || async {
                panic!("same installation must not contact GitHub again during cooldown")
            })
            .await
            .unwrap_err();
        assert_eq!(
            github_rate_limit_delay(&blocked),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            cooldown
                .request(base, other_installation, "other installation", || async {
                    Ok(42)
                })
                .await
                .unwrap(),
            42
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(
            cooldown
                .request(base, rotated_auth, "other path", || async { Ok(43) })
                .await
                .unwrap(),
            43
        );
    }

    #[test]
    fn only_rate_limit_responses_use_the_fallback_wait() {
        assert_eq!(
            [
                response_delay(StatusCode::FORBIDDEN, None, "secondary rate limit"),
                response_delay(StatusCode::TOO_MANY_REQUESTS, None, ""),
                response_delay(StatusCode::FORBIDDEN, None, "Resource not accessible"),
                response_delay(StatusCode::SERVICE_UNAVAILABLE, None, ""),
            ],
            [Some(DEFAULT_COOLDOWN), Some(DEFAULT_COOLDOWN), None, None]
        );
    }
}
