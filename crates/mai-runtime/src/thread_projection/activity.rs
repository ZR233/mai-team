//! 即时活动与时间线独立：只读 SDK 的运行阶段、模型预览和任务表。

use any_agent::{
    model::{AggregateChannel, ObservedPartIdentity, ObservedPartKind},
    thread::{
        ModelExecutionPhase, ThreadSnapshot, input::InputExecution, permissions::PermissionState,
        task::TaskStatus,
    },
};
use mai_protocol::{
    ThreadActivity, ThreadActivityArguments, ThreadActivityKind, ThreadActivityToolEntry,
    ThreadActivityToolState, ThreadActivityTools, Turn,
};

use super::tool_presentation;

pub(super) fn project(state: &ThreadSnapshot, turn: &Turn) -> ThreadActivity {
    let attempt = state
        .attempts
        .iter()
        .rev()
        .find(|attempt| attempt.turn_id == turn.id);
    let progress = state.model_progress.as_ref().filter(|progress| {
        attempt.is_some_and(|attempt| attempt.attempt_id == progress.attempt_id)
    });
    let mut active: Vec<_> = state
        .tasks
        .values()
        .filter(|task| task.turn_id == turn.id && !task.status.is_terminal())
        .map(|task| {
            let pending = state.permissions.values().any(|permission| {
                permission.task_id == task.id && permission.state == PermissionState::Pending
            });
            let (summary, command) = tool_presentation::summary(
                &task.tool_id,
                task.invocation
                    .as_ref()
                    .map_or("", |call| call.arguments.content()),
            );
            ThreadActivityToolEntry {
                call_id: task.call_id.clone(),
                task_id: Some(task.id.clone()),
                name: task.tool_id.clone(),
                summary,
                arguments: if command {
                    ThreadActivityArguments::CommandLine
                } else if task.invocation.is_some() {
                    ThreadActivityArguments::Opaque
                } else {
                    ThreadActivityArguments::Unavailable
                },
                state: if task.status == TaskStatus::Cancelling || task.cancel_requested {
                    ThreadActivityToolState::Cancelling
                } else if pending {
                    ThreadActivityToolState::AwaitingApproval
                } else {
                    ThreadActivityToolState::Running
                },
                ordinal: task.started_sequence,
                started_at: task
                    .started_at_ms
                    .and_then(|ms| (ms / 1000).try_into().ok()),
            }
        })
        .collect();
    active.sort_by_key(|tool| tool.ordinal);

    let latest_started = active.last().cloned();
    let mut streamed_text = None;
    let (kind, summary, summary_truncated) =
        if matches!(state.input_execution, InputExecution::Interrupting { .. }) {
            (ThreadActivityKind::Stopping, "正在停止".to_owned(), false)
        } else if !state.interactions.is_empty() {
            (
                ThreadActivityKind::AwaitingInput,
                "等待用户答复".to_owned(),
                false,
            )
        } else if let Some(tool) = active
            .iter()
            .rev()
            .find(|tool| tool.state == ThreadActivityToolState::AwaitingApproval)
        {
            (
                ThreadActivityKind::AwaitingApproval,
                tool.summary.clone(),
                false,
            )
        } else if let Some(part) = progress.and_then(|progress| {
            progress
                .progress
                .parts()
                .iter()
                .rfind(|part| !part.is_empty())
        }) {
            let kind = match part.identity() {
                ObservedPartIdentity::Aggregate {
                    channel: AggregateChannel::Text,
                } => ThreadActivityKind::Responding,
                ObservedPartIdentity::Aggregate {
                    channel: AggregateChannel::Reasoning,
                } => ThreadActivityKind::Thinking,
                ObservedPartIdentity::Provider(identity) => match identity.part {
                    ObservedPartKind::OutputText => ThreadActivityKind::Responding,
                    ObservedPartKind::ReasoningText | ObservedPartKind::SummaryText => {
                        ThreadActivityKind::Thinking
                    }
                },
            };
            // 不向活动摘要另行传送模型内部推理正文。
            let (summary, truncated) = if kind == ThreadActivityKind::Responding {
                let text = part.text();
                streamed_text = bounded_streamed_text(&text);
                tool_presentation::single_line(
                    text.lines()
                        .rev()
                        .find(|line| !line.trim().is_empty())
                        .unwrap_or("正在回复"),
                )
            } else {
                ("正在思考".to_owned(), false)
            };
            (kind, summary, truncated)
        } else if state.model_execution == Some(ModelExecutionPhase::Running) {
            (
                ThreadActivityKind::WaitingApi,
                "等待模型响应".to_owned(),
                false,
            )
        } else if let Some(tool) = latest_started.as_ref() {
            let kind = if tool.state == ThreadActivityToolState::Cancelling {
                ThreadActivityKind::Stopping
            } else {
                ThreadActivityKind::RunningTool
            };
            (kind, tool.summary.clone(), false)
        } else {
            (ThreadActivityKind::Preparing, "正在准备".to_owned(), false)
        };
    let count = u32::try_from(active.len()).unwrap_or(u32::MAX);
    let attempt_id = attempt.map(|attempt| attempt.attempt_id.clone());
    ThreadActivity {
        thread_id: turn.thread_id.clone(),
        identity: format!(
            "activity:{}:{}:{kind:?}",
            turn.id,
            attempt_id.as_deref().unwrap_or("preparing")
        ),
        revision: 0,
        turn_id: turn.id.clone(),
        input_id: turn.input_id.clone(),
        attempt_id,
        kind,
        summary,
        summary_truncated,
        streamed_text,
        tools: ThreadActivityTools {
            count,
            background: if kind == ThreadActivityKind::RunningTool {
                0
            } else {
                count
            },
            active,
            latest_started,
        },
    }
}

fn bounded_streamed_text(text: &str) -> Option<String> {
    const MAX_STREAMED_BYTES: usize = 6 * 1024;
    if text.trim().is_empty() {
        return None;
    }
    if text.len() <= MAX_STREAMED_BYTES {
        return Some(text.to_owned());
    }
    let start = text.ceil_char_boundary(text.len() - MAX_STREAMED_BYTES);
    Some(format!("…\n{}", &text[start..]))
}
