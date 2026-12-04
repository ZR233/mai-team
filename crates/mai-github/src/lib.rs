//! GitHub Actions 日志的协议边界：显式区分文本与 ZIP，限制下载和展开体积。

mod archive;
mod endpoint;
mod reader;

pub use endpoint::{ActionsLogFormat, ActionsLogTarget};
pub use reader::{ActionsLogError, github_retry_after_seconds, read_actions_log};

/// 单次日志下载、ZIP 展开后的文本分别使用的硬上限。
pub const MAX_ACTIONS_LOG_BYTES: usize = 64 * 1024 * 1024;

#[cfg(test)]
mod tests;
