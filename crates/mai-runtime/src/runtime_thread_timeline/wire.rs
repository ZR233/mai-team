//! 产品时间线 L1 / L2 / L3 协议。
//!
//! - L1（[`TimelinePage`]）：以 `Boundary`（用户消息、阶段性文本、最终回复、系统变更）为主线，
//!   连续工具活动自动封组为单条 [`TimelineItem::WorkGroup`] 摘要。
//! - L2（[`TimelineWorkGroupPage`]）：点击展开工作组时按组边界分页读取成员，支持仅看失败筛选。
//! - L3（[`TimelineDetail`]）：点开单成员或截断正文时按语义分区返回详情，大内容按 32 KiB 窗口翻页。

use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct TimelinePage {
    pub items: Vec<TimelineItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loaded_skills: Vec<String>,
    pub continuation: TimelineContinuation,
    pub consistency: TimelineConsistency,
    pub durable_through: u64,
    pub refresh_cursor: String,
    pub availability: TimelineAvailability,
    pub coverage: TimelineCoverage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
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

/// L1 主阅读线条目：优先直出正文边界，连续执行步骤折叠为工作组摘要。
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimelineItem {
    Message {
        key: String,
        source_sequence: u64,
        source_position: usize,
        item_id: Option<String>,
        turn_id: Option<String>,
        committed_at: Option<i64>,
        channel: Channel,
        text: String,
        truncated: bool,
        detail: Option<String>,
    },
    WorkGroup {
        key: String,
        from_sequence: u64,
        to_sequence: u64,
        turn_id: Option<String>,
        identity_scope: Option<String>,
        started_at: Option<i64>,
        finished_at: Option<i64>,
        duration_ms: Option<u64>,
        step_count: usize,
        running_count: usize,
        failed_count: usize,
        highlights: Vec<WorkGroupHighlight>,
        preview: Option<String>,
        members_url: String,
    },
    Notice {
        key: String,
        source_sequence: u64,
        source_position: usize,
        committed_at: Option<i64>,
        reason: Gap,
        detail: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkGroupHighlight {
    pub category: ToolCategory,
    pub label: String,
    pub count: usize,
}

/// L2 工作组成员分页响应。
#[derive(Debug, Serialize)]
pub struct TimelineWorkGroupPage {
    pub members: Vec<WorkGroupMember>,
    pub total_count: usize,
    pub failed_count: usize,
    pub next_cursor: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct WorkGroupMember {
    pub key: String,
    pub call_id: String,
    pub tool_id: String,
    pub title: String,
    pub category: ToolCategory,
    pub summary: String,
    pub status: ToolStatus,
    pub parent_call_id: Option<String>,
    pub exit_code: Option<i32>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub duration_ms: Option<u64>,
    pub detail: Option<String>,
    pub children: Vec<WorkGroupMember>,
}

/// L3 单成员或超长正文的结构化详情响应。
#[derive(Debug, Serialize)]
pub struct TimelineDetail {
    pub title: Option<String>,
    pub sections: Vec<DetailSection>,
}

#[derive(Debug, Serialize)]
pub struct DetailSection {
    pub id: String,
    pub kind: DetailSectionKind,
    pub label: String,
    pub language: Option<String>,
    pub content: Option<String>,
    pub fields: Vec<DetailField>,
    pub stats: Option<DiffStats>,
    pub truncated: bool,
    pub next_offset: Option<usize>,
    pub total_bytes: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailSectionKind {
    Markdown,
    Code,
    Diff,
    Terminal,
    Error,
    Fields,
    Text,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct DetailField {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DiffStats {
    pub files: usize,
    pub additions: usize,
    pub deletions: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCategory {
    Terminal,
    Program,
    Patch,
    Search,
    Git,
    Note,
    Skill,
    Mcp,
    Tool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    User,
    Commentary,
    Final,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}

impl ToolStatus {
    pub(crate) fn is_problem(self) -> bool {
        matches!(self, Self::Failed | Self::Cancelled | Self::Interrupted)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Gap {
    DeferredEffect,
    ContextChanged,
}
