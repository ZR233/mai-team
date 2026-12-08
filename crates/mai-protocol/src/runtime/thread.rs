//! 会话元数据、快照、历史分页与实时通知。

use crate::{
    InteractionRequest, ThreadActivity, ThreadItem, ThreadModeId, ThreadRuntimeSnapshot,
    ThreadStorageState, Turn,
};
use serde::{Deserialize, Serialize};

pub const THREAD_SCHEMA_VERSION: u32 = 15;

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
    /// 非 live 观察来源：当前没有实时 SDK owner，不推断为 Idle 或已归档。
    Unobserved,
}

/// 一次读取观察的真实来源。
///
/// 来源由生命周期事实决定，不是异常兜底：`live` 只在完整发布且仍可观察的同代 owner 存在时
/// 成立；`durable` 是 archive 同事务切面；`checkpoint` 只用于水位为 0 且确有 Current 的
/// 暂停投影；`uninitialized` 表示只有产品实体元数据、尚无任何 SDK 观察事实。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind"
)]
pub enum ThreadObservation {
    /// 完整发布且仍可观察的同代 SDK owner；水位取 archive 的真实值。
    Live { epoch: String, durable_through: u64 },
    /// archive 已提交切面：持久事实，不是当前实时状态。
    Durable { epoch: String, durable_through: u64 },
    /// 水位为 0 且存在 Current 的暂停投影：不是已提交历史切面。
    Checkpoint { epoch: String, durable_through: u64 },
    /// 只有产品实体元数据，尚无 SDK 观察事实。
    Uninitialized,
}

impl ThreadObservation {
    /// SDK 运行代的 UUID 字符串；`uninitialized` 没有可观察代。
    pub fn epoch(&self) -> Option<&str> {
        match self {
            Self::Live { epoch, .. }
            | Self::Durable { epoch, .. }
            | Self::Checkpoint { epoch, .. } => Some(epoch),
            Self::Uninitialized => None,
        }
    }

    /// 宿主 archive 的单调持久游标；`uninitialized` 恒为 0。
    pub fn durable_through(&self) -> u64 {
        match self {
            Self::Live {
                durable_through, ..
            }
            | Self::Durable {
                durable_through, ..
            }
            | Self::Checkpoint {
                durable_through, ..
            } => *durable_through,
            Self::Uninitialized => 0,
        }
    }

    /// 是否来自完整发布的实时 owner。
    pub fn is_live(&self) -> bool {
        matches!(self, Self::Live { .. })
    }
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
    /// 本次观察的真实来源与持久水位；消费方不得据缺失值推断执行状态。
    pub observation: ThreadObservation,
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
            observation: ThreadObservation::Uninitialized,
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
    /// 生产端 SDK 运行代（`RuntimeEpoch` 的 UUID 字符串），与读取观察的 epoch 同源。
    pub epoch: String,
    pub base_revision: u64,
    pub revision: u64,
    pub emitted_at: i64,
    pub notification: ThreadNotification,
}

impl ThreadNotificationEnvelope {
    /// 用生产端水位构造通知；`emitted_at` 由调用方的时钟提供。
    pub fn new(
        thread_id: impl Into<String>,
        epoch: impl Into<String>,
        base_revision: u64,
        revision: u64,
        emitted_at: i64,
        notification: ThreadNotification,
    ) -> Self {
        Self {
            thread_id: thread_id.into(),
            epoch: epoch.into(),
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

/// 一次 active-turn 读取的真实观察结果。
///
/// `history` 只在 `live` 来源下作为当前活跃轮的完整载荷提供（`turn`、`items` 与
/// `context_disposition` 一次给全）；非 live 来源一律为 `None`，调用方不得据此推断
/// execution 已结束，也不得把“当前不可观察”当成“实时确认无活动轮”。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadActiveTurnObservation {
    pub observation: ThreadObservation,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<ThreadTurnHistory>,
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
