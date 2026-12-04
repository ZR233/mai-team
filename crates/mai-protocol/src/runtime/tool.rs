//! 时间线工具调用、执行状态与输出。

use crate::ThreadAttachment;
use serde::{Deserialize, Serialize};

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadToolItem {
    pub invocation: ThreadToolInvocation,
    pub state: ThreadToolState,
}

impl ThreadToolItem {
    pub fn new(invocation: ThreadToolInvocation, state: ThreadToolState) -> Self {
        Self { invocation, state }
    }

    pub fn invocation(&self) -> &ThreadToolInvocation {
        &self.invocation
    }

    pub fn state(&self) -> &ThreadToolState {
        &self.state
    }

    pub fn terminal_output(&self) -> Option<&ThreadToolOutput> {
        match &self.state {
            ThreadToolState::Queued(_)
            | ThreadToolState::Cancelling(_)
            | ThreadToolState::Interrupted(_) => None,
            ThreadToolState::Succeeded(state) => Some(&state.output),
            ThreadToolState::Failed(state) => state.output.as_ref(),
            ThreadToolState::Started(_)
            | ThreadToolState::Streaming(_)
            | ThreadToolState::AwaitingApproval(_)
            | ThreadToolState::Approved(_)
            | ThreadToolState::Running(_)
            | ThreadToolState::Denied(_)
            | ThreadToolState::Cancelled(_) => None,
        }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadToolInvocation {
    pub tool_call_id: String,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_item_id: Option<String>,
    pub name: String,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation_contract: Option<String>,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub arguments: String,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

impl ThreadToolInvocation {
    pub fn new(tool_call_id: String, name: String, arguments: String) -> Self {
        Self {
            tool_call_id,
            call_id: None,
            provider_item_id: None,
            name,
            presentation_contract: None,
            summary: None,
            parent_tool_call_id: None,
            arguments,
            working_directory: None,
            task_id: None,
        }
    }

    pub fn tool_call_id(&self) -> &str {
        &self.tool_call_id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn arguments(&self) -> &str {
        &self.arguments
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum ThreadToolState {
    Queued(QueuedThreadTool),
    Cancelling(CancellingThreadTool),
    Interrupted(InterruptedThreadTool),
    Started(StartedThreadTool),
    Streaming(StreamingThreadTool),
    AwaitingApproval(AwaitingApprovalThreadTool),
    Approved(ApprovedThreadTool),
    Running(RunningThreadTool),
    Succeeded(SucceededThreadTool),
    Failed(FailedThreadTool),
    Denied(DeniedThreadTool),
    Cancelled(CancelledThreadTool),
}

impl ThreadToolState {
    pub fn failure(&self) -> Option<&str> {
        match self {
            Self::Interrupted(state) => Some(&state.reason),
            Self::Failed(state) => Some(&state.failure.message),
            Self::Queued(_)
            | Self::Cancelling(_)
            | Self::Started(_)
            | Self::Streaming(_)
            | Self::AwaitingApproval(_)
            | Self::Approved(_)
            | Self::Running(_)
            | Self::Succeeded(_)
            | Self::Denied(_)
            | Self::Cancelled(_) => None,
        }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct QueuedThreadTool;

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CancellingThreadTool {
    pub streamed_output: String,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InterruptedThreadTool {
    pub interrupted_at: i64,
    pub reason: String,
}

impl InterruptedThreadTool {
    pub fn new(interrupted_at: i64, reason: String) -> Self {
        Self {
            interrupted_at,
            reason,
        }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StartedThreadTool;

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StreamingThreadTool;

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AwaitingApprovalThreadTool;

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ApprovedThreadTool;

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RunningThreadTool {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub streamed_output: String,
}

impl RunningThreadTool {
    pub fn new(streamed_output: String) -> Self {
        Self { streamed_output }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SucceededThreadTool {
    pub completed_at: i64,
    pub output: ThreadToolOutput,
}

impl SucceededThreadTool {
    pub fn new(completed_at: i64, output: ThreadToolOutput) -> Self {
        Self {
            completed_at,
            output,
        }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FailedThreadTool {
    pub failed_at: i64,
    pub failure: ThreadToolFailure,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<ThreadToolOutput>,
}

impl FailedThreadTool {
    pub fn new(
        failed_at: i64,
        failure: ThreadToolFailure,
        output: Option<ThreadToolOutput>,
    ) -> Self {
        Self {
            failed_at,
            failure,
            output,
        }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeniedThreadTool {
    pub denied_at: i64,
    pub reason: String,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CancelledThreadTool {
    pub cancelled_at: i64,
    pub reason: String,
}

impl CancelledThreadTool {
    pub fn new(cancelled_at: i64, reason: String) -> Self {
        Self {
            cancelled_at,
            reason,
        }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadToolOutput {
    pub result: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ThreadAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_artifacts: Vec<serde_json::Value>,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

impl ThreadToolOutput {
    pub fn new(
        result: String,
        attachments: Vec<ThreadAttachment>,
        output_artifacts: Vec<serde_json::Value>,
        exit_code: Option<i32>,
    ) -> Self {
        Self {
            result,
            attachments,
            output_artifacts,
            exit_code,
        }
    }

    pub fn result(&self) -> &str {
        &self.result
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadToolFailure {
    pub kind: ThreadToolFailureKind,
    pub message: String,
}

impl ThreadToolFailure {
    pub fn new(kind: ThreadToolFailureKind, message: String) -> Self {
        Self { kind, message }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ThreadToolFailureKind {
    Execution,
    TimedOut,
    BudgetLimited,
}
