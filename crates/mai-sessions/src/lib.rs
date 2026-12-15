//! Mai 为 Anywork Agent 持有 Current、History 和计费的独立持久边界。
//!
//! 运行层在同一业务 ID 的装配槽中取得 [`SessionStores::open`] 的独占租约，读取 Current，
//! 创建或恢复 SDK owner，再安装写端。`SessionLease::attach` 成功后可发布 owner 并准入执行。
//! 保存回执只证明 Current 的运行代和修订。历史读取以查询的 `durable_through` 为准。
//!
//! 持久页按宿主游标正向分页。实时投影可将 `SessionLease::history_base` 加上同代 SDK 提交序号
//! 转成同一游标。持久接续保留事件中的 SDK 原始序号、身份和运行代。

mod archive;
mod billing;
mod current;
mod directory;
mod layout;
mod lease;
pub mod maintenance;
mod read;
mod recovery;
mod sink;
mod usage;

use any_agent::{CurrentError, ThreadError};
use uuid::Uuid as AgentId;

pub use archive::{HistoryEffect, HistoryEvent, HistoryPage, HistoryQuery};
pub use archive::{
    LatestExport, TimelineDetailEffect, TimelineEffect, TimelineEffects, TimelineWindow,
};
pub use billing::{BillingBefore, BillingBeforeTurn, BillingEntry, BillingQuery};
pub use directory::SessionStores;
pub use lease::{CurrentReceipt, SessionLease};
pub use read::{DurableSubscription, SessionReadLease};
pub use recovery::SavedRecovery;

/// 宿主在业务归档完成和保留到期时分别释放的数据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionRemoval {
    ArchivedExecution,
    ExpiredSession,
}

/// 与宿主集成的存储协议版本。SDK 的 Current schema 版本由 SDK 自行验证。
pub const SESSION_API_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum SessionStoreError {
    #[error("会话目录已停止接受操作")]
    Stopped,
    #[error("Agent {0} 的会话仍有独占写端或读租约")]
    Busy(AgentId),
    #[error("会话写端已关闭或尚未安装")]
    Inactive,
    #[error("会话中的身份、格式或提交顺序无效：{0}")]
    Invalid(String),
    #[error("会话 I/O：{0}")]
    Io(#[from] std::io::Error),
    #[error(
        "Current 已替换、目录耐久性未确认（运行代 {runtime_epoch}, 修订 {revision}）：{source}"
    )]
    CurrentDurabilityUnconfirmed {
        runtime_epoch: any_agent::thread::current::RuntimeEpoch,
        revision: u64,
        #[source]
        source: std::io::Error,
    },
    #[error("会话 SQLite：{0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("会话记录编码：{0}")]
    Json(#[from] serde_json::Error),
    #[error("会话 Current：{0}")]
    Current(#[from] CurrentError),
    #[error("会话 SDK owner：{0}")]
    Owner(#[from] ThreadError),
    #[error("会话写入：{0}")]
    Write(std::sync::Arc<any_agent::thread::cold::ColdStoreError>),
    #[error("会话工作任务：{0}")]
    Task(#[from] tokio::task::JoinError),
}

impl SessionStoreError {
    /// 已读取的会话事实确定无效，重试 I/O 不能修复这些历史。
    pub fn is_invalid_history(&self) -> bool {
        match self {
            Self::Invalid(_) | Self::Json(_) => true,
            Self::Sqlite(rusqlite::Error::SqliteFailure(error, _)) => matches!(
                error.code,
                rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
            ),
            Self::Stopped
            | Self::Busy(_)
            | Self::Inactive
            | Self::Io(_)
            | Self::CurrentDurabilityUnconfirmed { .. }
            | Self::Sqlite(_)
            | Self::Current(_)
            | Self::Owner(_)
            | Self::Write(_)
            | Self::Task(_) => false,
        }
    }
}

type Result<T> = std::result::Result<T, SessionStoreError>;

#[cfg(test)]
mod tests;
