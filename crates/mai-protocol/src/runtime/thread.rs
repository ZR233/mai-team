//! 会话元数据、快照、历史分页与实时通知。

use crate::{
    InteractionRequest, ThreadActivity, ThreadItem, ThreadModeId, ThreadRuntimeSnapshot,
    ThreadStorageState, Turn,
};
use serde::{Deserialize, Serialize};

pub const THREAD_SCHEMA_VERSION: u32 = 14;

/// 会话的工作目录是当前项目根目录还是独立 Git worktree。
///
/// [`crate::AgentWorkspaceMode`] 另行描述 Agent 冻结的隔离与写入策略。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadWorkspaceMode {
    /// 使用 Project 根目录（默认）。
    #[default]
    Local,
    /// 从 Project 的 Git 仓库 `HEAD` 派生独立 worktree 并在其中工作。
    Worktree,
}

/// 一个 agent 独占的对话和执行队列。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub mode: ThreadModeId,
    /// 会话工作区模式，历史数据缺失时取 `local`。
    #[serde(default)]
    pub workspace_mode: ThreadWorkspaceMode,
    /// 会话工作区地址，历史数据缺失时取空字符串。
    #[serde(default)]
    pub workspace_path: String,
    pub root_thread_id: String,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_thread_id: Option<String>,
    pub role: String,
    pub agent_path: String,
    pub status: ThreadStatus,
    pub created_at: i64,
    pub updated_at: i64,
    /// 服务端最近一次成功受理用户消息的时间（Unix 秒）。
    ///
    /// 已受理的排队输入也计入。字段缺失时，列表排序使用 `created_at`。
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_user_message_at: Option<i64>,
    #[serde(default)]
    pub archived: bool,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ThreadStatus {
    Idle,
    Queued,
    Running,
    WaitingTool,
    WaitingInteraction,
    Cancelling,
    Closing,
    Closed,
    Faulted,
}

/// Timeline 记录是否仍属于后续模型的有效上下文。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ThreadContextDisposition {
    #[default]
    Active,
    RolledBack,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSnapshot {
    pub schema_version: u32,
    pub revision: u64,
    pub thread: Thread,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn: Option<Turn>,
    #[serde(default)]
    pub interactions: Vec<InteractionRequest>,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<ThreadRuntimeSnapshot>,
    /// 当前执行活动的摘要，空值表示没有活动。
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<ThreadActivity>,
    /// 当前会话存储状态，缺失表示未知。
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<ThreadStorageState>,
}

impl ThreadSnapshot {
    pub fn empty(thread_id: impl Into<String>) -> Self {
        let thread_id = thread_id.into();
        Self {
            schema_version: THREAD_SCHEMA_VERSION,
            revision: 0,
            thread: Thread {
                project_id: String::new(),
                title: String::new(),
                mode: ThreadModeId::simple(),
                workspace_mode: ThreadWorkspaceMode::Local,
                workspace_path: String::new(),
                root_thread_id: thread_id.clone(),
                parent_thread_id: None,
                role: String::new(),
                agent_path: String::new(),
                status: ThreadStatus::Idle,
                created_at: 0,
                updated_at: 0,
                last_user_message_at: None,
                archived: false,
                id: thread_id,
            },
            active_turn: None,
            interactions: Vec::new(),
            runtime: None,
            activity: None,
            storage: None,
        }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "type"
)]
pub enum ThreadNotification {
    ThreadStatusChanged {
        status: ThreadStatus,
    },
    TurnStarted {
        turn: Turn,
    },
    TurnUpdated {
        turn: Turn,
    },
    TurnCompleted {
        turn: Turn,
    },
    InteractionChanged {
        interaction: Box<InteractionRequest>,
    },
    ThreadRuntimeUpdated {
        runtime: Box<ThreadRuntimeSnapshot>,
    },
    /// 当前执行活动变化，空值表示活动已清除。
    ActivityChanged {
        activity: Option<Box<ThreadActivity>>,
    },
    /// 当前存储状态变化，空值表示未知。
    StorageChanged {
        storage: Option<Box<ThreadStorageState>>,
    },
    Lagged {
        dropped: u64,
    },
}

/// 一条实时增量通知的封套。
///
/// `epoch` 是生产端一次连续广播生命周期的标识：重订阅、owner 重建或数据库重同步后
/// 递增，客户端据此丢弃旧生命周期的迟到帧。`base_revision` 是本通知之前的状态水位，
/// `revision` 是应用本通知之后的状态水位；`base_revision != 上一条 revision`（或两帧间
/// `revision` 出现跳变）即表示缺口，客户端必须重同步而不是继续拼接增量。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadNotificationEnvelope {
    pub thread_id: String,
    pub epoch: u64,
    pub base_revision: u64,
    pub revision: u64,
    pub emitted_at: i64,
    pub notification: ThreadNotification,
}

impl ThreadNotificationEnvelope {
    /// 用生产端水位构造通知；`emitted_at` 由调用方的时钟提供。
    pub fn new(
        thread_id: impl Into<String>,
        epoch: u64,
        base_revision: u64,
        revision: u64,
        emitted_at: i64,
        notification: ThreadNotification,
    ) -> Self {
        Self {
            thread_id: thread_id.into(),
            epoch,
            base_revision,
            revision,
            emitted_at,
            notification,
        }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "type"
)]
pub enum ThreadSubscriptionUpdate {
    Snapshot {
        snapshot: Box<ThreadSnapshot>,
    },
    Notification {
        notification: Box<ThreadNotificationEnvelope>,
    },
    /// 独立于快照 revision 的持久归档水位，不能用于代替 SSE 重连 ID。
    HistoryAdvanced {
        thread_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        durable_through: u64,
    },
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTurnPage {
    pub turns: Vec<ThreadTurnHistory>,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTurnHistory {
    pub turn: Turn,
    pub items: Vec<ThreadItem>,
    #[serde(default)]
    pub context_disposition: ThreadContextDisposition,
}
