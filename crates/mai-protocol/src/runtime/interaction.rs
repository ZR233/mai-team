//! 会话对外展示的交互及其状态。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// 交互请求的业务用途。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum InteractionPurpose {
    #[default]
    General,
    AgentSessionPlanConfirmation(AgentSessionPlanConfirmationPurpose),
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InteractionScope {
    pub thread_id: String,
    pub turn_id: String,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_path: Option<String>,
    #[serde(default)]
    pub purpose: InteractionPurpose,
}

/// 交互完成后生成下一条用户消息所需的预设。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InteractionContinuationPreset {
    pub message: InteractionContinuationMessage,
    pub presentation: MessagePresentation,
}

/// 后续用户消息的内容来源。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum InteractionContinuationMessage {
    /// 通用 typed resolution envelope。
    Resolution,
    /// 复用某个 UserInput question 的完整正文。
    Question { question_id: String },
}

/// 每种交互携带各自的内容和状态。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum InteractionContent {
    UserInput(UserInputInteraction),
    ToolApproval(ToolApprovalInteraction),
}

/// 一个有 identity、revision 与 typed content 的 Interaction 聚合。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InteractionRequest {
    pub interaction_id: String,
    pub scope: InteractionScope,
    pub revision: u64,
    pub content: InteractionContent,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation: Option<InteractionContinuationPreset>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl InteractionRequest {
    pub fn user_input(
        interaction_id: impl Into<String>,
        scope: InteractionScope,
        questions: Vec<UserQuestion>,
        created_at: i64,
    ) -> Self {
        let interaction_id = interaction_id.into();
        Self {
            content: InteractionContent::UserInput(UserInputInteraction {
                questions,
                state: UserInputState::Pending(PendingInteractionState {
                    operation_id: interaction_id.clone(),
                }),
            }),
            interaction_id,
            scope,
            revision: 0,
            continuation: None,
            created_at,
            updated_at: created_at,
        }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ToolApprovalResolution {
    Approved,
    Denied,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PendingInteractionState {
    pub operation_id: String,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CancelledInteractionState {
    pub operation_id: String,
    pub cancelled_at: i64,
    pub reason: String,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExpiredInteractionState {
    pub operation_id: String,
    pub expired_at: i64,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UserInputInteraction {
    pub questions: Vec<UserQuestion>,
    pub state: UserInputState,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum UserInputState {
    Pending(PendingInteractionState),
    Resolved(ResolvedUserInputState),
    Cancelled(CancelledInteractionState),
    Expired(ExpiredInteractionState),
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedUserInputState {
    pub operation_id: String,
    pub resolved_at: i64,
    pub answers: HashMap<String, UserInputAnswer>,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalRequest {
    pub name: String,
    pub arguments: serde_json::Value,
    pub working_directory: Option<String>,
    pub parent_agent_id: Option<String>,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalInteraction {
    pub request: ToolApprovalRequest,
    pub state: ToolApprovalState,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum ToolApprovalState {
    Pending(PendingInteractionState),
    Resolved(ResolvedToolApprovalState),
    Cancelled(CancelledInteractionState),
    Expired(ExpiredInteractionState),
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedToolApprovalState {
    pub operation_id: String,
    pub resolved_at: i64,
    pub decision: ToolApprovalResolution,
    pub reason: Option<String>,
}

/// Plan confirmation Interaction 与状态机 submit 命令的 typed 绑定。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionPlanConfirmationPurpose {
    pub expected_revision: u64,
    pub operation_id: String,
    pub argument_hash: String,
    pub plan_hash: String,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UserQuestionOption {
    pub label: String,
    pub description: String,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UserQuestion {
    pub id: String,
    pub header: String,
    pub question: String,
    #[serde(default)]
    pub is_other: bool,
    #[serde(default)]
    pub is_secret: bool,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<UserQuestionOption>>,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UserInputAnswer {
    pub answers: Vec<String>,
}

/// 一条模型消息是否应投影到产品 GUI。
///
/// `Hidden` 只影响产品展示；消息仍属于 canonical AgentSession，必须照常持久化并发送给 provider。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MessagePresentation {
    #[default]
    Visible,
    Hidden,
}

impl MessagePresentation {
    pub const fn is_visible(&self) -> bool {
        matches!(self, Self::Visible)
    }
}
