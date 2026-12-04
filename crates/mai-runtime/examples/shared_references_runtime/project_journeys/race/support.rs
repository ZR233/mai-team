//! T29 的小型共享工具：统一操作超时。

use std::future::Future;
use std::time::Duration;

use crate::error::{DriverError, Result, error};
use crate::host::RuntimeHost;

/// provider 在发出工具调用前的真实延迟，给 CAS、应用申请和输入受理留出并发窗口。
pub(super) const PROVIDER_DELAY_SECS: u64 = 25;

/// T29 的单步硬上限。配置更短时采用配置，更长时不超过 120 秒。
pub(super) fn operation_limit(host: &RuntimeHost) -> Duration {
    host.config.operation_timeout.min(Duration::from_secs(120))
}

/// Turn 等待上限；不能超过 root 给定的 turn timeout。
pub(super) fn turn_limit(host: &RuntimeHost) -> Duration {
    host.config.turn_timeout.min(Duration::from_secs(120))
}

/// 给一个真实 Runtime 操作加硬超时；超时本身失败，不重试也不降级。
pub(super) async fn bounded<F, T, E>(host: &RuntimeHost, label: &str, future: F) -> Result<T>
where
    F: Future<Output = std::result::Result<T, E>>,
    DriverError: From<E>,
{
    let limit = operation_limit(host);
    match tokio::time::timeout(limit, future).await {
        Ok(result) => result.map_err(DriverError::from),
        Err(_) => Err(error(
            "t29_operation_timeout",
            format!("T29 操作 {label} 超过 {limit:?} 未返回"),
        )),
    }
}
