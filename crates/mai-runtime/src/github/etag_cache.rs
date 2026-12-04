use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io::Write;
use std::sync::{Arc, Mutex, Weak};

use reqwest::header::{CACHE_CONTROL, ETAG, IF_NONE_MATCH};
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, RwLock};
use tokio::time::{Duration, Instant};

use super::rate_limit::{GithubReadAuth, GithubReadCooldown};
use super::{
    decode_github_response, github_api_url, github_headers, normalize_github_api_get_path,
};
use crate::{Result, RuntimeError};

const MAX_CACHE_ENTRIES: usize = 1024;
const MAX_CACHE_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_CACHE_ENTRY_BODY_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone)]
struct CacheEntry {
    etag: Option<String>,
    value: Arc<Value>,
    body_bytes: usize,
    fetched_at: Instant,
}

impl CacheEntry {
    fn new(etag: Option<String>, value: Arc<Value>) -> Option<Self> {
        let mut counter = ByteCounter::default();
        serde_json::to_writer(&mut counter, value.as_ref()).ok()?;
        Some(Self {
            etag,
            value,
            body_bytes: counter.bytes,
            fetched_at: Instant::now(),
        })
    }
}

#[derive(Debug, Default)]
struct ByteCounter {
    bytes: usize,
}

impl Write for ByteCounter {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.bytes = self.bytes.saturating_add(buffer.len());
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
struct CacheLimits {
    entries: usize,
    total_body_bytes: usize,
    entry_body_bytes: usize,
}

impl Default for CacheLimits {
    fn default() -> Self {
        Self {
            entries: MAX_CACHE_ENTRIES,
            total_body_bytes: MAX_CACHE_BODY_BYTES,
            entry_body_bytes: MAX_CACHE_ENTRY_BODY_BYTES,
        }
    }
}

#[derive(Debug, Default)]
struct CacheState {
    entries: HashMap<String, CacheEntry>,
    access_order: VecDeque<String>,
    body_bytes: usize,
}

impl CacheState {
    fn get(&mut self, key: &str) -> Option<CacheEntry> {
        let entry = self.entries.get(key).cloned()?;
        self.access_order.retain(|cached_key| cached_key != key);
        self.access_order.push_back(key.to_string());
        Some(entry)
    }

    fn insert(&mut self, key: String, entry: CacheEntry, limits: CacheLimits) {
        self.remove(&key);
        if limits.entries == 0 || entry.body_bytes > limits.entry_body_bytes {
            return;
        }
        while self.entries.len() >= limits.entries
            || self.body_bytes.saturating_add(entry.body_bytes) > limits.total_body_bytes
        {
            let Some(oldest_key) = self.access_order.pop_front() else {
                break;
            };
            if let Some(oldest) = self.entries.remove(&oldest_key) {
                self.body_bytes = self.body_bytes.saturating_sub(oldest.body_bytes);
            }
        }
        self.body_bytes = self.body_bytes.saturating_add(entry.body_bytes);
        self.access_order.push_back(key.clone());
        self.entries.insert(key, entry);
    }

    fn remove(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.body_bytes = self.body_bytes.saturating_sub(entry.body_bytes);
        }
        self.access_order.retain(|cached_key| cached_key != key);
    }
}

/// 共享 GitHub GET 缓存。只有身份与提交 SHA 对应的 Git 对象有本地有效期。
///
/// PR、检查状态和 Review 回执每次访问仍向 GitHub 验证。响应以凭据隔离，
/// 配额冷却按安装隔离，因此安装令牌轮换后仍保留服务端要求的等待时间。
#[derive(Debug, Clone, Default)]
pub(crate) struct GithubGetCache {
    state: Arc<RwLock<CacheState>>,
    stable_reads: Arc<Mutex<HashMap<String, Weak<AsyncMutex<()>>>>>,
    cooldown: GithubReadCooldown,
    limits: CacheLimits,
}

impl GithubGetCache {
    pub(crate) async fn get(
        &self,
        client: &reqwest::Client,
        api_base_url: &str,
        auth: GithubReadAuth<'_>,
        path: &str,
    ) -> Result<Value> {
        let path = normalize_github_api_get_path(path)?;
        let url = github_api_url(api_base_url, &path);
        let key = any_agent::context::content_hash(format!("{url}\0{}", auth.token).as_bytes());
        let ttl = stable_read_ttl(&path);
        let _stable_read = if ttl.is_some() {
            let lock = {
                let mut reads = self.stable_reads.lock().expect("GitHub stable read lock");
                reads.retain(|_, lock| lock.strong_count() > 0);
                if let Some(lock) = reads.get(&key).and_then(Weak::upgrade) {
                    lock
                } else {
                    let lock = Arc::new(AsyncMutex::new(()));
                    reads.insert(key.clone(), Arc::downgrade(&lock));
                    lock
                }
            };
            Some(lock.lock_owned().await)
        } else {
            None
        };
        let cached = self.state.write().await.get(&key);
        if let Some(entry) = &cached
            && ttl.is_some_and(|ttl| entry.fetched_at.elapsed() < ttl)
        {
            return Ok(entry.value.as_ref().clone());
        }
        let (updated, value) = self
            .request(api_base_url, auth, "read project GitHub API", || {
                let cached = &cached;
                let url = &url;
                async move {
                    let mut request = client
                        .get(url)
                        .bearer_auth(auth.token)
                        .headers(github_headers());
                    if let Some(etag) = cached.as_ref().and_then(|entry| entry.etag.as_ref()) {
                        request = request.header(IF_NONE_MATCH, etag);
                    }
                    let response = request.send().await?;
                    if response.status() == reqwest::StatusCode::NOT_MODIFIED {
                        let mut entry = cached.clone().ok_or_else(|| {
                            RuntimeError::InvalidInput(
                                "GitHub returned 304 without a matching cached response"
                                    .to_string(),
                            )
                        })?;
                        entry.fetched_at = Instant::now();
                        return Ok((Some(entry.clone()), entry.value));
                    }
                    let etag = response
                        .headers()
                        .get(ETAG)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_string);
                    let no_store = response
                        .headers()
                        .get_all(CACHE_CONTROL)
                        .iter()
                        .any(|header| {
                            header.to_str().is_ok_and(|value| {
                                value.split(',').any(|directive| {
                                    directive.trim().eq_ignore_ascii_case("no-store")
                                })
                            })
                        });
                    let value = Arc::new(
                        decode_github_response(response, "read project GitHub API").await?,
                    );
                    let entry = if !no_store && (etag.is_some() || ttl.is_some()) {
                        CacheEntry::new(etag, Arc::clone(&value))
                    } else {
                        None
                    };
                    Ok((entry, value))
                }
            })
            .await?;
        {
            let mut state = self.state.write().await;
            match updated {
                Some(entry) => state.insert(key, entry, self.limits),
                None => state.remove(&key),
            }
        }
        Ok(value.as_ref().clone())
    }

    pub(crate) async fn request<T, Request, RequestFuture>(
        &self,
        api_base: &str,
        auth: GithubReadAuth<'_>,
        operation: &str,
        request: Request,
    ) -> Result<T>
    where
        Request: FnMut() -> RequestFuture,
        RequestFuture: Future<Output = Result<T>>,
    {
        self.cooldown
            .request(api_base, auth, operation, request)
            .await
    }
}

fn stable_read_ttl(path: &str) -> Option<Duration> {
    if path == "/user" {
        return Some(Duration::from_secs(10 * 60));
    }
    let mut segments = path.strip_prefix("/repos/")?.split('/');
    segments.next()?;
    segments.next()?;
    if segments.next()? != "commits" {
        return None;
    }
    let sha = segments.next()?;
    (segments.next().is_none()
        && sha.len() == 40
        && sha.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then_some(Duration::from_secs(60 * 60))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    const AUTH: GithubReadAuth<'static> = GithubReadAuth {
        token: "secret",
        installation_id: None,
    };

    #[tokio::test]
    async fn concurrent_reads_of_same_identity_use_one_request() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            assert!(request.starts_with(b"GET /user HTTP/1.1\r\n"));
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 9\r\nconnection: close\r\n\r\n{\"id\":42}",
                )
                .await
                .unwrap();
        });
        let cache = GithubGetCache::default();
        let client = reqwest::Client::new();
        let (first, second) = tokio::join!(
            cache.get(&client, &base_url, AUTH, "/user"),
            cache.get(&client, &base_url, AUTH, "/user"),
        );
        assert_eq!(
            (first.unwrap(), second.unwrap()),
            (serde_json::json!({"id": 42}), serde_json::json!({"id": 42})),
        );
        server.await.unwrap();
    }

    #[test]
    fn ttl_requires_an_exact_commit_sha_and_excludes_mutable_review_signals() {
        let sha = "1c2e81e91a23e2f2a225e2b0a3aec2a74c4687dd";
        assert!(stable_read_ttl(&format!("/repos/o/r/commits/{sha}")).is_some());
        for path in [
            format!("/repos/o/r/commits/{sha}/check-runs"),
            format!("/repos/o/r/commits/{sha}/status"),
            "/repos/o/r/commits/main".to_owned(),
            "/repos/o/r/pulls/1".to_owned(),
            "/repos/o/r/pulls/1/reviews".to_owned(),
        ] {
            assert!(stable_read_ttl(&path).is_none(), "{path}");
        }
    }

    #[tokio::test]
    async fn second_get_sends_etag_and_reuses_not_modified_body() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock GitHub API");
        let address = listener.local_addr().expect("mock address");
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for response in [
                "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\ncontent-length: 37\r\nconnection: close\r\n\r\n{\"message\":\"temporarily unavailable\"}",
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\netag: \"v1\"\r\ncontent-length: 11\r\nconnection: close\r\n\r\n{\"ok\":true}",
                "HTTP/1.1 304 Not Modified\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            ] {
                let (mut stream, _) = listener.accept().await.expect("accept request");
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                loop {
                    let read = stream.read(&mut chunk).await.expect("read request");
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                requests.push(String::from_utf8(request).expect("HTTP request is UTF-8"));
                stream
                    .write_all(response.as_bytes())
                    .await
                    .expect("write response");
            }
            requests
        });
        let cache = GithubGetCache::default();
        let client = reqwest::Client::new();
        let base_url = format!("http://{address}");

        let first = cache
            .get(&client, &base_url, AUTH, "/repos/o/r/pulls/1")
            .await
            .expect("first GitHub GET");
        let second = cache
            .get(&client, &base_url, AUTH, "/repos/o/r/pulls/1")
            .await
            .expect("conditional GitHub GET");
        let requests = server.await.expect("mock server joins");

        assert_eq!(first, serde_json::json!({"ok": true}));
        assert_eq!(second, first);
        assert_eq!(requests.len(), 3);
        assert!(
            requests[2]
                .to_ascii_lowercase()
                .contains("if-none-match: \"v1\"")
        );
    }

    #[tokio::test]
    async fn cache_evicts_old_entries_when_capacity_is_reached() {
        const REQUEST_COUNT: usize = MAX_CACHE_ENTRIES + 1;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock GitHub API");
        let address = listener.local_addr().expect("mock address");
        let server = tokio::spawn(async move {
            for index in 0..REQUEST_COUNT {
                let (mut stream, _) = listener.accept().await.expect("accept request");
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                loop {
                    let read = stream.read(&mut chunk).await.expect("read request");
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let body = format!(r#"{{"index":{index}}}"#);
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\netag: \"v{index}\"\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream
                    .write_all(response.as_bytes())
                    .await
                    .expect("write response");
            }
        });
        let cache = GithubGetCache::default();
        let client = reqwest::Client::new();
        let base_url = format!("http://{address}");

        for index in 0..REQUEST_COUNT {
            cache
                .get(
                    &client,
                    &base_url,
                    AUTH,
                    &format!("/repos/o/r/pulls/{index}"),
                )
                .await
                .expect("GitHub GET");
        }
        server.await.expect("mock server joins");

        assert!(
            cache.state.read().await.entries.len() <= MAX_CACHE_ENTRIES,
            "GitHub GET cache must stay bounded"
        );
    }

    #[test]
    fn cache_evicts_oldest_body_before_exceeding_byte_budget() {
        let limits = CacheLimits {
            entries: 10,
            total_body_bytes: 20,
            entry_body_bytes: 20,
        };
        let mut state = CacheState::default();

        state.insert(
            "first".to_string(),
            CacheEntry::new(
                Some("\"v1\"".to_string()),
                Arc::new(serde_json::json!("1234567890")),
            )
            .expect("serialize first entry"),
            limits,
        );
        state.insert(
            "second".to_string(),
            CacheEntry::new(
                Some("\"v2\"".to_string()),
                Arc::new(serde_json::json!("abcdefghij")),
            )
            .expect("serialize second entry"),
            limits,
        );

        assert_eq!(
            (
                state.entries.keys().cloned().collect::<Vec<_>>(),
                state.access_order,
                state.body_bytes,
            ),
            (
                vec!["second".to_string()],
                VecDeque::from(["second".to_string()]),
                12,
            )
        );
    }

    #[test]
    fn cache_skips_a_single_oversized_body() {
        let mut state = CacheState::default();
        state.insert(
            "oversized".to_string(),
            CacheEntry::new(
                Some("\"large\"".to_string()),
                Arc::new(serde_json::json!(
                    "x".repeat(MAX_CACHE_ENTRY_BODY_BYTES + 1)
                )),
            )
            .expect("serialize oversized entry"),
            CacheLimits::default(),
        );

        assert_eq!(
            (
                state.entries.is_empty(),
                state.access_order,
                state.body_bytes
            ),
            (true, VecDeque::new(), 0)
        );
    }
}
