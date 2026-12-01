//! 同一原生 view 的可见实时预览；不读取或转发模型上下文。

use mai_protocol::{
    ThreadContextDisposition, ThreadItem, ThreadItemState, ThreadSnapshot, ThreadTurnHistory,
};
use pl_core::{
    model::{AggregateChannel, ObservedPartIdentity, ObservedPartKind},
    thread::{ThreadSnapshot as CoreThreadSnapshot, task::TaskStatus},
};
use pl_studio_runtime::{
    RunningThreadTool, ThreadContentLifecycle, ThreadTextChannel, ThreadTextItem,
    ThreadThinkingItem, ThreadToolInvocation, ThreadToolItem, ThreadToolState,
};

/// 预览仅包含当前模型输出文本、公开 reasoning summary 和运行中的工具调用。
/// 已提交内容由 History 读取器提供，系统提示、原始 reasoning 与 tool context 均不参与。
pub(crate) fn project_live_turn(
    state: &CoreThreadSnapshot,
    product: &ThreadSnapshot,
) -> Option<ThreadTurnHistory> {
    let turn = product.active_turn.as_ref()?;
    let mut items = Vec::new();
    let mut push = |id: String, item: ThreadItemState| {
        items.push(ThreadItem::new(
            id,
            turn.thread_id.clone(),
            turn.id.clone(),
            items.len() as u64 + 1,
            product.revision,
            turn.updated_at,
            turn.updated_at,
            item,
        ));
    };
    if let Some(preview) = state.model_progress.as_ref().filter(|preview| {
        state
            .attempts
            .iter()
            .any(|attempt| attempt.attempt_id == preview.attempt_id && attempt.turn_id == turn.id)
    }) {
        let itemized = preview
            .progress
            .parts()
            .iter()
            .any(|part| matches!(part.identity(), ObservedPartIdentity::Provider(_)));
        for part in preview.progress.parts().iter() {
            let (identity, kind) = match part.identity() {
                ObservedPartIdentity::Aggregate {
                    channel: AggregateChannel::Text,
                } if !itemized => ("aggregate:text".into(), Some(false)),
                ObservedPartIdentity::Aggregate {
                    channel: AggregateChannel::Text | AggregateChannel::Reasoning,
                } => continue,
                ObservedPartIdentity::Provider(identity) => {
                    let kind = match identity.part {
                        ObservedPartKind::OutputText => Some(false),
                        ObservedPartKind::SummaryText => Some(true),
                        ObservedPartKind::ReasoningText => None,
                    };
                    (
                        format!(
                            "{}:{}:{:?}",
                            identity.item_id, identity.content_index, identity.part
                        ),
                        kind,
                    )
                }
            };
            let Some(summary) = kind else {
                continue;
            };
            let text = part.text();
            if text.is_empty() {
                continue;
            }
            let id = format!(
                "preview:{}:{}:{identity}",
                preview.attempt_id,
                preview.progress.observation().generation
            );
            let item = if summary {
                ThreadItemState::Thinking(ThreadThinkingItem::new(
                    vec![text],
                    Vec::new(),
                    ThreadContentLifecycle::streaming(),
                ))
            } else {
                ThreadItemState::Text(ThreadTextItem::new(
                    ThreadTextChannel::Commentary,
                    text,
                    Vec::new(),
                    ThreadContentLifecycle::streaming(),
                ))
            };
            push(id, item);
        }
    }
    for task in state
        .tasks
        .values()
        .filter(|task| task.turn_id == turn.id && task.status == TaskStatus::Running)
    {
        let Some(call) = &task.invocation else {
            continue;
        };
        let invocation = ThreadToolInvocation::new(
            call.call_id.clone(),
            call.tool_id.clone(),
            call.arguments.content().to_owned(),
        );
        push(
            format!("tool:{}", task.call_id),
            ThreadItemState::Tool(ThreadToolItem::new(
                invocation,
                ThreadToolState::Running(RunningThreadTool::new(String::new())),
            )),
        );
    }
    Some(ThreadTurnHistory {
        turn: turn.clone(),
        items,
        context_disposition: ThreadContextDisposition::Active,
    })
}

#[cfg(test)]
mod tests;
