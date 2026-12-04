//! 轮次时间线条目和内容投影。

use crate::{ThreadToolItem, TokenUsageSnapshot, TurnState};
use serde::{Deserialize, Serialize};

/// Timeline 的唯一持久条目。`ordinal` 在首次插入时固定。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadItem {
    pub id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub ordinal: u64,
    pub revision: u64,
    pub created_at: i64,
    pub updated_at: i64,
    pub state: ThreadItemState,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline_role: Option<TimelineRole>,
}

/// 时间线编组语义，与工具呈现契约独立。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TimelineRole {
    Hidden,
    Work,
    Boundary,
}

impl ThreadItem {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        thread_id: String,
        turn_id: String,
        ordinal: u64,
        revision: u64,
        created_at: i64,
        updated_at: i64,
        state: ThreadItemState,
    ) -> Self {
        let timeline_role = match &state {
            // 阶段性过程说明（Commentary）与最终回复（Final）同属主时间线边界，
            // 让读者无需展开折叠工具组即可跟进进展并天然切分相邻工作组。
            ThreadItemState::Text(text) => match text.channel {
                ThreadTextChannel::User
                | ThreadTextChannel::ParentAgent
                | ThreadTextChannel::Commentary
                | ThreadTextChannel::Final => TimelineRole::Boundary,
            },
            ThreadItemState::ContextCompaction(_) => TimelineRole::Boundary,
            ThreadItemState::Tool(tool)
                if matches!(tool.invocation().name(), "discover_tools" | "task") =>
            {
                TimelineRole::Hidden
            }
            ThreadItemState::Turn(_) | ThreadItemState::Inference(_) => TimelineRole::Hidden,
            ThreadItemState::Raw(_)
            | ThreadItemState::Tool(_)
            | ThreadItemState::Thinking(_)
            | ThreadItemState::Agent(_)
            | ThreadItemState::Skill(_)
            | ThreadItemState::File(_) => TimelineRole::Work,
        };
        Self {
            id,
            thread_id,
            turn_id,
            ordinal,
            revision,
            created_at,
            updated_at,
            state,
            timeline_role: Some(timeline_role),
        }
    }

    pub fn state(&self) -> &ThreadItemState {
        &self.state
    }

    pub fn text(&self) -> Option<&ThreadTextItem> {
        match &self.state {
            ThreadItemState::Text(value) => Some(value),
            ThreadItemState::Thinking(_)
            | ThreadItemState::Tool(_)
            | ThreadItemState::Agent(_)
            | ThreadItemState::Turn(_)
            | ThreadItemState::Inference(_)
            | ThreadItemState::Skill(_)
            | ThreadItemState::File(_)
            | ThreadItemState::Raw(_)
            | ThreadItemState::ContextCompaction(_) => None,
        }
    }

    pub fn tool(&self) -> Option<&ThreadToolItem> {
        match &self.state {
            ThreadItemState::Tool(value) => Some(value),
            ThreadItemState::Text(_)
            | ThreadItemState::Thinking(_)
            | ThreadItemState::Agent(_)
            | ThreadItemState::Turn(_)
            | ThreadItemState::Inference(_)
            | ThreadItemState::Skill(_)
            | ThreadItemState::File(_)
            | ThreadItemState::Raw(_)
            | ThreadItemState::ContextCompaction(_) => None,
        }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum ThreadItemState {
    Raw(ThreadRawItem),
    Text(ThreadTextItem),
    Thinking(ThreadThinkingItem),
    Tool(ThreadToolItem),
    Agent(ThreadAgentItem),
    Turn(ThreadTurnItem),
    Inference(ThreadInferenceItem),
    Skill(ThreadSkillItem),
    File(ThreadFileItem),
    ContextCompaction(ThreadContextCompactionItem),
}

/// 历史记录缺少可用解码器时展示的原始数据。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRawPayload {
    pub format: String,
    pub version: u32,
    pub content: String,
}

/// 原始历史条目的只读产品视图。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRawItem {
    pub payloads: Vec<ThreadRawPayload>,
    pub notice: String,
    pub recorded_at: i64,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTurnItem {
    pub state: TurnState,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_id: Option<String>,
}

impl ThreadTurnItem {
    pub fn new(state: TurnState) -> Self {
        Self {
            state,
            input_id: None,
        }
    }

    pub fn with_input_id(mut self, input_id: Option<String>) -> Self {
        self.input_id = input_id;
        self
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadAttachment {
    pub id: String,
    pub modality: AttachmentModality,
    pub media_type: String,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    pub byte_size: u64,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTextItem {
    pub channel: ThreadTextChannel,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ThreadAttachment>,
    pub lifecycle: ThreadContentLifecycle,
}

impl ThreadTextItem {
    pub fn new(
        channel: ThreadTextChannel,
        text: String,
        attachments: Vec<ThreadAttachment>,
        lifecycle: ThreadContentLifecycle,
    ) -> Self {
        Self {
            channel,
            text,
            attachments,
            lifecycle,
        }
    }

    pub fn channel(&self) -> ThreadTextChannel {
        self.channel
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ThreadTextChannel {
    User,
    /// 由当前 Thread 的直接父代理提交的输入。
    ParentAgent,
    Commentary,
    Final,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadThinkingItem {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub summary: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<String>,
    pub lifecycle: ThreadContentLifecycle,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum ThreadContentLifecycle {
    Streaming(StreamingThreadContent),
    Completed(CompletedThreadContent),
    Failed(FailedThreadContent),
    Cancelled(CancelledThreadContent),
}

impl ThreadContentLifecycle {
    pub fn streaming() -> Self {
        Self::Streaming(StreamingThreadContent)
    }

    pub fn completed(completed_at: i64) -> Self {
        Self::Completed(CompletedThreadContent { completed_at })
    }

    pub fn failed(failed_at: i64, error: String) -> Self {
        Self::Failed(FailedThreadContent { failed_at, error })
    }

    pub fn cancelled(cancelled_at: i64, reason: String) -> Self {
        Self::Cancelled(CancelledThreadContent {
            cancelled_at,
            reason,
        })
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StreamingThreadContent;

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CompletedThreadContent {
    pub completed_at: i64,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FailedThreadContent {
    pub failed_at: i64,
    pub error: String,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CancelledThreadContent {
    pub cancelled_at: i64,
    pub reason: String,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadFileItem {
    pub path: String,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    pub completed_at: i64,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadContextCompactionItem {
    pub before_tokens: Option<u64>,
    pub after_tokens: Option<u64>,
    pub compacted_at: i64,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadAgentItem {
    pub identity: ThreadAgentIdentity,
    pub state: ThreadAgentState,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadAgentIdentity {
    pub id: String,
    pub path: String,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_path: Option<String>,
    pub role: String,
    pub task: String,
    pub depth: u32,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum ThreadAgentState {
    Queued(QueuedThreadAgent),
    Running(RunningThreadAgent),
    Succeeded(SucceededThreadAgent),
    Denied(DeniedThreadAgent),
    Cancelled(CancelledThreadAgent),
    Failed(FailedThreadAgent),
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct QueuedThreadAgent;

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RunningThreadAgent;

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SucceededThreadAgent {
    pub completed_at: i64,
    pub summary: String,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeniedThreadAgent {
    pub denied_at: i64,
    pub reason: String,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CancelledThreadAgent {
    pub cancelled_at: i64,
    pub reason: String,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FailedThreadAgent {
    pub failed_at: i64,
    pub error: String,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadInferenceItem {
    pub inference_id: String,
    pub model: String,
    pub state: ThreadInferenceState,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum ThreadInferenceState {
    Running(RunningThreadInference),
    Completed(CompletedThreadInference),
    Failed(FailedThreadInference),
    Cancelled(CancelledThreadInference),
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RunningThreadInference;

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CompletedThreadInference {
    pub completed_at: i64,
    pub usage: TokenUsageSnapshot,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FailedThreadInference {
    pub failed_at: i64,
    pub error: String,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CancelledThreadInference {
    pub cancelled_at: i64,
    pub reason: String,
}

/// 时间线中成功加载 Skill 的记录。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSkillItem {
    pub activation: SkillActivation,
}

impl ThreadSkillItem {
    pub fn new(activation: SkillActivation) -> Self {
        Self { activation }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AttachmentModality {
    Image,
    Video,
    File,
}

/// 会话中成功加载到模型上下文的 Skill。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SkillActivation {
    pub name: String,
    pub source: String,
    pub provider_id: String,
    pub resource_base: SkillActivationResourceBase,
    pub turn_id: String,
    pub cause: SkillActivationCause,
    pub activated_at: i64,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", tag = "kind", deny_unknown_fields)]
pub enum SkillActivationResourceBase {
    Directory { path: String },
    Url { url: String },
    Opaque { description: String },
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind",
    deny_unknown_fields
)]
pub enum SkillActivationCause {
    Tool { tool_call_id: String },
    UserGesture { invocation_id: String },
}

#[cfg(test)]
mod timeline_role_tests {
    use pretty_assertions::assert_eq;

    use super::{
        CompletedThreadContent, ThreadContentLifecycle, ThreadContextCompactionItem, ThreadItem,
        ThreadItemState, ThreadTextChannel, ThreadTextItem, TimelineRole,
    };

    #[test]
    fn commentary_text_is_timeline_boundary() {
        let item = ThreadItem::new(
            "text-1".to_string(),
            "thread-1".to_string(),
            "turn-1".to_string(),
            1,
            1,
            100,
            100,
            ThreadItemState::Text(ThreadTextItem::new(
                ThreadTextChannel::Commentary,
                "先检查提示词装配与时间线投影。".to_string(),
                Vec::new(),
                ThreadContentLifecycle::Completed(CompletedThreadContent { completed_at: 100 }),
            )),
        );
        assert_eq!(item.timeline_role, Some(TimelineRole::Boundary));
    }

    #[test]
    fn context_compaction_is_timeline_boundary() {
        let item = ThreadItem::new(
            "compact-1".to_string(),
            "thread-1".to_string(),
            "turn-1".to_string(),
            2,
            1,
            200,
            200,
            ThreadItemState::ContextCompaction(ThreadContextCompactionItem {
                before_tokens: Some(120_000),
                after_tokens: Some(24_000),
                compacted_at: 200,
            }),
        );
        assert_eq!(item.timeline_role, Some(TimelineRole::Boundary));
    }
}
