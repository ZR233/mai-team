//! Effect/context typed 事实到产品条目状态与 identity 的纯映射。
//!
//! 这些函数只做类型转换，不读存储、不持有状态；归并逻辑见 [`super::history`]。

use std::collections::{BTreeMap, BTreeSet};

use any_agent::context::{ContextContent, OpaquePayload};
use any_agent::thread::{
    ToolDelivery, ToolOutcome,
    task::{TaskRecord, TaskStatus},
};
use mai_protocol::{
    AgentId, AttachmentModality, CancelledThreadTool, FailedThreadTool, InterruptedThreadTool,
    RunningThreadTool, SucceededThreadTool, ThreadAttachment, ThreadContentLifecycle,
    ThreadItemState, ThreadRawPayload, ThreadTextChannel, ThreadTextItem, ThreadToolFailure,
    ThreadToolFailureKind, ThreadToolOutput, ThreadToolState,
};
use pl_tool::skill::{SkillActivation, SkillActivationCause, saved_skill_activation};

/// 成功交付的正文回执才进入历史；旧版回执和参考文件仍可展示为普通工具记录。
pub(crate) fn delivered_skill(delivery: &ToolDelivery, turn_id: &str) -> Option<SkillActivation> {
    if delivery.tool_id != "skill_view" || !matches!(delivery.outcome, ToolOutcome::Succeeded) {
        return None;
    }
    saved_skill_activation(
        delivery.output.data(),
        turn_id.to_owned(),
        SkillActivationCause::Tool {
            tool_call_id: delivery.call_id.clone(),
        },
    )
    .ok()
    .flatten()
}

/// 从 canonical content 拼接可见正文；非文本内容不参与拼接。
pub(super) fn context_text(content: &[ContextContent]) -> String {
    content
        .iter()
        .filter_map(|part| match part {
            ContextContent::Text { text } => Some(text.as_ref()),
            ContextContent::Resource { .. }
            | ContextContent::Media { .. }
            | ContextContent::Opaque { .. } => None,
        })
        .collect()
}

/// 生成文本条目 state；正文为空时返回 `None`，不产生空正文条目。
pub(super) fn text_state(
    channel: ThreadTextChannel,
    content: &[ContextContent],
    lifecycle: ThreadContentLifecycle,
) -> Option<ThreadItemState> {
    let text = context_text(content);
    (!text.is_empty())
        .then(|| ThreadItemState::Text(ThreadTextItem::new(channel, text, Vec::new(), lifecycle)))
}

pub(super) fn running_tool() -> ThreadToolState {
    ThreadToolState::Running(RunningThreadTool::new(String::new()))
}

pub(super) fn succeeded(at: i64, result: String) -> ThreadToolState {
    ThreadToolState::Succeeded(SucceededThreadTool::new(
        at,
        ThreadToolOutput::new(result, Vec::new(), Vec::new(), None),
    ))
}

pub(super) fn failed_tool(at: i64, message: String) -> ThreadToolState {
    ThreadToolState::Failed(FailedThreadTool::new(
        at,
        ThreadToolFailure::new(ThreadToolFailureKind::Execution, message),
        None,
    ))
}

/// task 生命周期 → 产品工具状态；工具结果到达前只表示“正在执行”。
pub(super) fn task_state(task: &TaskRecord, at: i64) -> ThreadToolState {
    match task.status {
        TaskStatus::Running | TaskStatus::Succeeded => running_tool(),
        TaskStatus::Queued => ThreadToolState::Queued(mai_protocol::QueuedThreadTool),
        TaskStatus::Cancelling => ThreadToolState::Cancelling(mai_protocol::CancellingThreadTool {
            streamed_output: String::new(),
        }),
        TaskStatus::TimedOut => failed_tool(at, "工具任务超时".to_owned()),
        TaskStatus::Failed => failed_tool(at, "tool task failed".to_owned()),
        TaskStatus::Cancelled => ThreadToolState::Cancelled(CancelledThreadTool::new(
            at,
            "tool task cancelled".to_owned(),
        )),
        TaskStatus::Interrupted => ThreadToolState::Interrupted(InterruptedThreadTool::new(
            at,
            "tool task interrupted".to_owned(),
        )),
    }
}

/// delivery 是 core 对工具终态的权威描述。
pub(super) fn delivery_state(
    delivery: &ToolDelivery,
    at: i64,
    thread_id: &str,
    exec_task_calls: Option<&BTreeMap<String, String>>,
) -> ThreadToolState {
    match &delivery.outcome {
        ToolOutcome::Succeeded => ThreadToolState::Succeeded(SucceededThreadTool::new(
            at,
            tool_output(delivery, at, thread_id, exec_task_calls),
        )),
        ToolOutcome::Cancelled => ThreadToolState::Cancelled(CancelledThreadTool::new(
            at,
            "tool call cancelled".to_owned(),
        )),
        ToolOutcome::Interrupted => ThreadToolState::Interrupted(InterruptedThreadTool::new(
            at,
            "tool call interrupted".to_owned(),
        )),
        ToolOutcome::TimedOut => ThreadToolState::Failed(FailedThreadTool::new(
            at,
            ThreadToolFailure::new(ThreadToolFailureKind::Execution, "工具调用超时".to_owned()),
            Some(tool_output(delivery, at, thread_id, exec_task_calls)),
        )),
        ToolOutcome::Failed(error) => ThreadToolState::Failed(FailedThreadTool::new(
            at,
            ThreadToolFailure::new(ThreadToolFailureKind::Execution, error.to_string()),
            Some(tool_output(delivery, at, thread_id, exec_task_calls)),
        )),
    }
}

fn tool_output(
    delivery: &ToolDelivery,
    at: i64,
    thread_id: &str,
    exec_task_calls: Option<&BTreeMap<String, String>>,
) -> ThreadToolOutput {
    let mut seen = BTreeSet::new();
    let attachments = delivery
        .output
        .content()
        .iter()
        .chain(&delivery.delivered_context)
        .filter_map(|content| match content {
            ContextContent::Resource { reference } if seen.insert(reference.id()) => {
                Some(ThreadAttachment {
                    id: reference.id().to_owned(),
                    modality: AttachmentModality::File,
                    media_type: reference.media_type().to_owned(),
                    filename: None,
                    width: None,
                    height: None,
                    byte_size: reference.byte_len(),
                })
            }
            ContextContent::Text { .. }
            | ContextContent::Resource { .. }
            | ContextContent::Media { .. }
            | ContextContent::Opaque { .. } => None,
        })
        .collect();
    let mut artifacts = Vec::new();
    if let (Ok(agent), Some(created_at)) = (
        thread_id.parse::<AgentId>(),
        chrono::DateTime::from_timestamp(at, 0),
    ) {
        artifacts.extend(
            super::command_artifacts(delivery, agent, created_at)
                .filter_map(|(artifact, _)| serde_json::to_value(artifact).ok()),
        );
    }
    if let Ok(agent) = thread_id.parse::<AgentId>()
        && let Ok(Some(receipt)) = super::artifact_receipt(delivery)
    {
        artifacts.extend(
            receipt
                .artifacts
                .iter()
                .filter(|artifact| {
                    artifact.agent_id == agent
                        && receipt.authorizes(&artifact.call_id, artifact, exec_task_calls)
                })
                .filter_map(|artifact| serde_json::to_value(artifact).ok()),
        );
    }
    let exit_code = (delivery.tool_id == "exec")
        .then(|| {
            delivery
                .output
                .data()?
                .get("exitCode")?
                .as_i64()?
                .try_into()
                .ok()
        })
        .flatten();
    ThreadToolOutput::new(delivery_text(delivery), attachments, artifacts, exit_code)
}

pub(crate) fn delivery_text(delivery: &ToolDelivery) -> String {
    let delivered = context_text(&delivery.delivered_context);
    if delivered.is_empty() {
        delivery.output.data().map_or_else(String::new, |data| {
            data.as_str()
                .map_or_else(|| data.to_string(), str::to_owned)
        })
    } else {
        delivered
    }
}

pub(super) fn raw_payload(payload: &OpaquePayload) -> ThreadRawPayload {
    ThreadRawPayload {
        format: payload.format().to_owned(),
        version: payload.version(),
        content: payload.content().to_owned(),
    }
}

pub(super) fn turn_item_id(turn_id: &str) -> String {
    format!("turn:{}:{turn_id}", turn_id.len())
}

pub(super) fn tool_item_id(call_id: &str) -> String {
    format!("tool:{}:{call_id}", call_id.len())
}

pub(super) fn skill_item_id(call_id: &str) -> String {
    format!("skill:{}:{call_id}", call_id.len())
}

pub(super) fn completion_item_id(call_id: &str) -> String {
    format!("completion:{}:{call_id}", call_id.len())
}

pub(super) fn response_text_id(attempt_id: &str) -> String {
    format!("model:{}:{attempt_id}:text", attempt_id.len())
}

/// 报告工具交付中的产品 Final 正文，不解释其他工具的数据。
pub(super) fn completion_text(delivery: &ToolDelivery) -> Option<&str> {
    if !matches!(delivery.outcome, ToolOutcome::Succeeded)
        || delivery.output.control() != any_agent::tool::ToolControl::EndTurn
        || delivery.tool_id != crate::turn::tool_sets::TOOL_FINISH_TURN
    {
        return None;
    }
    delivery.output.data().and_then(serde_json::Value::as_str)
}
