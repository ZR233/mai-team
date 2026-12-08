//! 产品时间线协议；来源序号只用于合并片段，不是 SSE 重连凭据。

use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct TimelinePage {
    pub rows: Vec<TimelineRow>,
    pub continuation: TimelineContinuation,
    pub consistency: TimelineConsistency,
    pub durable_through: u64,
    pub refresh_cursor: String,
    pub availability: TimelineAvailability,
    pub coverage: TimelineCoverage,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineAvailability {
    Ready,
    Waiting,
    Unavailable,
}

/// 继续沿本页冻结切面向前读，或已到达归档起点。
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimelineContinuation {
    Earlier { before: String },
    End,
}

/// 最新页能否与请求方已观察的持久窗口合并。
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineConsistency {
    Mergeable,
    ReloadRequired,
}

#[derive(Debug, Default, Serialize)]
pub struct TimelineCoverage {
    pub metadata_rows: usize,
    pub selected_bytes: usize,
    pub response_bytes: usize,
    pub scanned_through: Option<u64>,
    pub scanned_from: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct TimelineDetail {
    pub rows: Vec<TimelineRow>,
    pub result: Option<String>,
    pub next_offset: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct TimelineRow {
    pub key: String,
    pub source_sequence: u64,
    pub source_position: usize,
    pub item_id: Option<String>,
    /// 仅用于显示 identity 消歧，不是持久游标。
    pub identity_scope: Option<String>,
    pub turn_id: Option<String>,
    pub committed_at: Option<i64>,
    pub detail: Option<String>,
    #[serde(flatten)]
    pub content: Content,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Content {
    Text {
        channel: Channel,
        text: String,
        truncated: bool,
    },
    Tool {
        call_id: String,
        name: Option<String>,
        parent_call_id: Option<String>,
        parent_known: bool,
        status: ToolStatus,
    },
    Gap {
        reason: Gap,
    },
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    User,
    Commentary,
    Final,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Gap {
    DeferredEffect,
    ContextChanged,
}
