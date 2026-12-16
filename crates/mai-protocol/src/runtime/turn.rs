//! 轮次的只读状态及结构化失败。

use serde::{Deserialize, Serialize};

/// Thread 中一次由明确输入启动的执行。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    /// 本轮次对应的已受理输入。
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_id: Option<String>,
    pub id: String,
    pub thread_id: String,
    pub revision: u64,
    pub state: TurnState,
    pub updated_at: i64,
}

impl Turn {
    /// 创建排队中的 Turn。
    pub fn queued(id: impl Into<String>, thread_id: impl Into<String>, queued_at: i64) -> Self {
        Self {
            input_id: None,
            id: id.into(),
            thread_id: thread_id.into(),
            revision: 0,
            state: TurnState::Queued(QueuedTurnState { queued_at }),
            updated_at: queued_at,
        }
    }

    /// 返回失败终态携带的结构化失败。
    pub fn failure(&self) -> Option<&TurnFailure> {
        self.state.failure()
    }
}

/// Turn 执行期间的可展示活动阶段。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TurnPhase {
    Preparing,
    Thinking,
    Responding,
    Planning,
    RunningTool,
    Persisting,
}

/// Turn 正常完成的业务边界。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TurnCompletion {
    Normal,
    InteractionRequested,
}

/// Turn 被取消的强类型原因。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum TurnCancellationCause {
    /// 取消记录缺少更具体的发起原因。
    Unspecified,
    UserRequested,
    RuntimeShutdown,
    AgentClosed,
    Interrupted,
    Recovery,
    Coalesced {
        target_turn_id: String,
    },
}

/// 预算终态后的上下文压缩结果。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum TurnRolloverOutcome {
    NotAttempted,
    Succeeded,
    Failed { error: String },
}

/// 轮次的生命周期状态。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum TurnState {
    Queued(QueuedTurnState),
    Running(RunningTurnState),
    Completed(CompletedTurnState),
    Cancelled(CancelledTurnState),
    Failed(FailedTurnState),
    BudgetLimited(BudgetLimitedTurnState),
}

impl TurnState {
    pub fn failure(&self) -> Option<&TurnFailure> {
        match self {
            Self::Failed(state) => Some(state.failure()),
            Self::Queued(_)
            | Self::Running(_)
            | Self::Completed(_)
            | Self::Cancelled(_)
            | Self::BudgetLimited(_) => None,
        }
    }
}

/// 排队等待执行的 Turn。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct QueuedTurnState {
    pub queued_at: i64,
}

/// 正在执行的 Turn。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RunningTurnState {
    pub started_at: i64,
    pub phase: TurnPhase,
}

impl RunningTurnState {
    pub fn new(started_at: i64, phase: TurnPhase) -> Self {
        Self { started_at, phase }
    }
}

/// 正常结束的 Turn。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CompletedTurnState {
    pub started_at: Option<i64>,
    pub completed_at: i64,
    pub completion: TurnCompletion,
}

impl CompletedTurnState {
    pub fn new(started_at: Option<i64>, completed_at: i64, completion: TurnCompletion) -> Self {
        Self {
            started_at,
            completed_at,
            completion,
        }
    }
}

/// 被显式取消的 Turn。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CancelledTurnState {
    pub started_at: Option<i64>,
    pub requested_at: i64,
    pub completed_at: i64,
    pub cause: TurnCancellationCause,
}

impl CancelledTurnState {
    pub fn new(
        started_at: Option<i64>,
        requested_at: i64,
        completed_at: i64,
        cause: TurnCancellationCause,
    ) -> Self {
        Self {
            started_at,
            requested_at,
            completed_at,
            cause,
        }
    }
}

/// 失败结束的 Turn。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FailedTurnState {
    pub started_at: Option<i64>,
    pub completed_at: i64,
    pub failure: TurnFailure,
}

impl FailedTurnState {
    pub fn new(started_at: Option<i64>, completed_at: i64, failure: TurnFailure) -> Self {
        Self {
            started_at,
            completed_at,
            failure,
        }
    }

    pub fn failure(&self) -> &TurnFailure {
        &self.failure
    }
}

/// 达到预算上限后结束的 Turn。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BudgetLimitedTurnState {
    pub started_at: Option<i64>,
    pub completed_at: i64,
    pub limit: BudgetLimitSnapshot,
    pub rollover: TurnRolloverOutcome,
}

impl BudgetLimitedTurnState {
    pub fn new(
        started_at: Option<i64>,
        completed_at: i64,
        limit: BudgetLimitSnapshot,
        rollover: TurnRolloverOutcome,
    ) -> Self {
        Self {
            started_at,
            completed_at,
            limit,
            rollover,
        }
    }
}

/// 达到上限的预算类别。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum BudgetLimitKind {
    ModelStep,
    ToolCall,
    Wait,
    WallClock,
    AgentCount,
    AgentDepth,
    Finalization,
}

/// 轮次已消耗的预算。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BudgetUsage {
    pub model_steps: u32,
    pub tool_calls: u32,
    pub wait_calls: u32,
    pub elapsed_ms: u64,
}

/// 一次 budget 终止的类型化用量快照。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BudgetLimitSnapshot {
    pub kind: BudgetLimitKind,
    pub usage: BudgetUsage,
}

/// Provider 失败的稳定语义类别；控制流不得从 message 或 provider code 反向推断。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ProviderFailureKind {
    Authentication,
    Authorization,
    Capacity,
    OutputLimit,
    Configuration,
    Transport,
    Protocol,
    Unknown,
}

/// Turn 失败所属的稳定领域类别。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TurnFailureCategory {
    Provider,
    ProviderCapacity,
    Tool,
    Validation,
    Protocol,
    Internal,
}

/// 宿主调度器应如何处理一次 turn 失败。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum RetryDisposition {
    Retryable {
        #[cfg_attr(feature = "typescript", ts(optional))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<u64>,
    },
    Permanent,
}

impl RetryDisposition {
    /// 返回失败是否允许由宿主在新的 turn 中继续执行。
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Retryable { .. })
    }

    /// 返回 provider 建议的最短等待时间。
    pub fn retry_after_ms(&self) -> Option<u64> {
        match self {
            Self::Retryable { retry_after_ms } => *retry_after_ms,
            Self::Permanent => None,
        }
    }
}

/// 跨 runtime 与宿主边界保存的结构化 turn 失败。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TurnFailure {
    pub category: TurnFailureCategory,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_kind: Option<ProviderFailureKind>,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub message: String,
    pub retry: RetryDisposition,
}

impl TurnFailure {
    /// 构造一个不应由宿主自动重试的失败。
    pub fn permanent(category: TurnFailureCategory, message: impl Into<String>) -> Self {
        Self {
            category,
            provider_kind: None,
            code: None,
            http_status: None,
            message: message.into(),
            retry: RetryDisposition::Permanent,
        }
    }
}
