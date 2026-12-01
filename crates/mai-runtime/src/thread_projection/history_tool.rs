//! 当前 anywork.event/1 工具展示描述到 typed 工具事实的转换。

use super::{ProjectionError, history_content::read_text};
use pl_studio_runtime::{
    ApprovedThreadTool, AwaitingApprovalThreadTool, CancelledThreadTool, CancellingThreadTool,
    DeniedThreadTool, FailedThreadTool, InterruptedThreadTool, QueuedThreadTool, RunningThreadTool,
    StartedThreadTool, StreamingThreadTool, SucceededThreadTool, ThreadAttachment,
    ThreadToolFailure, ThreadToolInvocation, ThreadToolItem, ThreadToolOutput, ThreadToolState,
    ThreadWaitPresentation,
    history::{
        EventPayloadEnvelope, HistoryBodyRole, HistoryEventRecord, HistoryReader,
        read_event_body_bytes,
    },
};
use serde::Deserialize;

pub(super) async fn read_tool(
    reader: &HistoryReader,
    event: &HistoryEventRecord,
    envelope: &EventPayloadEnvelope,
) -> Result<ThreadToolItem, ProjectionError> {
    let data: ToolData = serde_json::from_value(envelope.data.clone())?;
    let arguments = read_text(reader, event, envelope, HistoryBodyRole::ToolArguments).await?;
    let output = read_text(reader, event, envelope, HistoryBodyRole::ToolOutput).await?;
    let mut invocation = ThreadToolInvocation::new(
        data.invocation.tool_call_id,
        data.invocation.name,
        arguments,
    )
    .with_provider_identity(data.invocation.call_id, data.invocation.provider_item_id)
    .with_working_directory(data.invocation.working_directory);
    if let Some(task_id) = data.invocation.task_id {
        invocation = invocation.with_task_id(task_id);
    }
    let artifacts =
        match read_event_body_bytes(reader, event, "tool.output-artifacts", None).await? {
            Some(bytes) => serde_json::from_slice::<Vec<serde_json::Value>>(&bytes)?,
            None => Vec::new(),
        };
    let state = match data.state {
        ToolState::Queued => ThreadToolState::Queued(QueuedThreadTool),
        ToolState::Cancelling(state) => ThreadToolState::Cancelling(state),
        ToolState::Started => ThreadToolState::Started(StartedThreadTool),
        ToolState::Streaming => ThreadToolState::Streaming(StreamingThreadTool),
        ToolState::AwaitingApproval => {
            ThreadToolState::AwaitingApproval(AwaitingApprovalThreadTool)
        }
        ToolState::Approved => ThreadToolState::Approved(ApprovedThreadTool),
        ToolState::Running(state) => ThreadToolState::Running(state),
        ToolState::Succeeded {
            completed_at,
            output: descriptor,
        } => ThreadToolState::Succeeded(SucceededThreadTool::new(
            completed_at,
            descriptor.materialize(output, artifacts)?,
        )),
        ToolState::Failed {
            failed_at,
            failure,
            output: descriptor,
        } => ThreadToolState::Failed(FailedThreadTool::new(
            failed_at,
            failure,
            descriptor
                .map(|value| value.materialize(output, artifacts))
                .transpose()?,
        )),
        ToolState::Interrupted {
            interrupted_at,
            reason,
            output: descriptor,
        } => ThreadToolState::Interrupted(InterruptedThreadTool::new(
            interrupted_at,
            reason,
            descriptor
                .map(|value| value.materialize(output, artifacts))
                .transpose()?,
        )),
        ToolState::Cancelled {
            cancelled_at,
            reason,
            output: descriptor,
        } => ThreadToolState::Cancelled(CancelledThreadTool::new(
            cancelled_at,
            reason,
            descriptor
                .map(|value| value.materialize(output, artifacts))
                .transpose()?,
        )),
        ToolState::Denied { denied_at, reason } => {
            ThreadToolState::Denied(DeniedThreadTool::new(denied_at, reason))
        }
    };
    Ok(ThreadToolItem::new(invocation, state).with_wait(data.wait.map(|value| *value)))
}

#[derive(Deserialize)]
struct ToolData {
    invocation: Invocation,
    state: ToolState,
    wait: Option<Box<ThreadWaitPresentation>>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Invocation {
    tool_call_id: String,
    name: String,
    call_id: Option<String>,
    provider_item_id: Option<String>,
    working_directory: Option<String>,
    task_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum ToolState {
    Queued,
    Cancelling(CancellingThreadTool),
    Started,
    Streaming,
    AwaitingApproval,
    Approved,
    Running(RunningThreadTool),
    Succeeded {
        completed_at: i64,
        output: Output,
    },
    Failed {
        failed_at: i64,
        failure: ThreadToolFailure,
        output: Option<Output>,
    },
    Interrupted {
        interrupted_at: i64,
        reason: String,
        output: Option<Output>,
    },
    Cancelled {
        cancelled_at: i64,
        reason: String,
        output: Option<Output>,
    },
    Denied {
        denied_at: i64,
        reason: String,
    },
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Output {
    attachments: Vec<ThreadAttachment>,
    exit_code: Option<i32>,
    #[serde(default)]
    forwarded_call_ids: Vec<String>,
}
impl Output {
    fn materialize(
        self,
        text: String,
        artifacts: Vec<serde_json::Value>,
    ) -> Result<ThreadToolOutput, serde_json::Error> {
        serde_json::from_value(serde_json::json!({
            "result": text, "attachments": self.attachments, "outputArtifacts": artifacts,
            "exitCode": self.exit_code, "forwardedCallIds": self.forwarded_call_ids,
        }))
    }
}
