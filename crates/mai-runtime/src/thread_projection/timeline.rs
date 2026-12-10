//! 投影单个已提交 effect 的可安全展示片段。不沿日志推断缺失的归属。

use std::collections::BTreeMap;

use any_agent::{
    context::{ContextContent, ContextSource},
    thread::{
        AttemptOutcome, ThreadEffectBatch, ToolDelivery, ToolDeliveryTarget, ToolOutcome,
        journal::ContextChange, task::TaskStatus,
    },
};

use crate::runtime_thread_timeline::{Channel, ToolStatus};

use super::effect_items::{completion_item_id, completion_text, context_text, response_text_id};
use super::model_text::{assistant_has_explicit_final, commentary, has_explicit_final};

/// 单条正文在 L1 主时间线中的内联字节上限（16 KiB），超长才折入 L3 按需分片读取。
pub(crate) const INLINE_TEXT_BYTES: usize = 16 * 1024;

pub(crate) enum Fragment<'a> {
    Text {
        id: String,
        turn: Option<&'a str>,
        channel: Channel,
        text: Text<'a>,
    },
    Tool {
        call: &'a str,
        name: &'a str,
        turn: Option<&'a str>,
        parent: Parent<'a>,
        status: ToolStatus,
        arguments: Option<&'a str>,
        started_at: Option<i64>,
        delivery: Option<&'a ToolDelivery>,
    },
    ContextChanged,
}

pub(crate) enum Text<'a> {
    Context(&'a [ContextContent]),
    Report(&'a str),
    Member(String),
}

#[derive(Clone, Copy)]
pub(crate) enum Parent<'a> {
    Unknown,
    Root,
    Known(&'a str),
}

pub(crate) fn fragments(effect: &ThreadEffectBatch) -> Vec<Fragment<'_>> {
    let mut parts = Vec::new();
    let mut turns = BTreeMap::new();
    let mut declared = BTreeMap::new();
    let context_changed = matches!(effect.context, Some(ContextChange::Replace(_)))
        || !effect.replacements.is_empty();
    if context_changed {
        // Replace 携带的是上下文快照，不是新增消息；不要把旧正文重放为新条目。
        parts.push(Fragment::ContextChanged);
    }
    if let Some(ContextChange::Append { records, .. }) = &effect.context {
        for record in records.iter() {
            let turn = record.turn_id.as_deref();
            let channel = match &record.source {
                ContextSource::User => Channel::User,
                ContextSource::Assistant
                    if record.tool_calls.is_empty()
                        || assistant_has_explicit_final(record, effect.attempt.as_ref()) =>
                {
                    Channel::Final
                }
                ContextSource::Assistant => Channel::Commentary,
                ContextSource::Instruction
                | ContextSource::InstructionSnapshot { .. }
                | ContextSource::Runtime { .. }
                | ContextSource::RuntimeFact { .. }
                | ContextSource::AgentMessage { .. }
                | ContextSource::ToolResult { .. } => continue,
            };
            if record
                .content
                .iter()
                .any(|part| matches!(part, ContextContent::Text { text } if !text.is_empty()))
            {
                parts.push(Fragment::Text {
                    id: record.id.clone(),
                    turn,
                    channel,
                    text: Text::Context(&record.content),
                });
            }
            for call in &record.tool_calls {
                declared.insert(call.call_id.as_str(), ());
                if let Some(turn) = turn {
                    turns.insert(call.call_id.as_str(), turn);
                }
                let args = call.arguments.content();
                parts.push(Fragment::Tool {
                    call: &call.call_id,
                    name: &call.tool_id,
                    turn,
                    parent: Parent::Unknown,
                    status: ToolStatus::Running,
                    arguments: (!args.is_empty()).then_some(args),
                    started_at: Some(effect.committed_at),
                    delivery: None,
                });
            }
        }
    }

    if let Some(attempt) = &effect.attempt {
        let output = match &attempt.outcome {
            AttemptOutcome::Committed(output) => Some((output, ToolStatus::Running)),
            AttemptOutcome::Rejected { output, .. } => Some((output, ToolStatus::Failed)),
            AttemptOutcome::Cancelled { result: Ok(output) } => {
                Some((output, ToolStatus::Cancelled))
            }
            AttemptOutcome::Running
            | AttemptOutcome::Interrupted
            | AttemptOutcome::Failed(_)
            | AttemptOutcome::Cancelled { result: Err(_) } => None,
        };
        if let Some((output, status)) = output {
            for call in &output.tool_calls {
                turns.insert(call.call_id.as_str(), &attempt.turn_id);
                if declared.contains_key(call.call_id.as_str())
                    && matches!(status, ToolStatus::Running)
                {
                    continue;
                }
                let args = call.arguments.content();
                parts.push(Fragment::Tool {
                    call: &call.call_id,
                    name: &call.tool_id,
                    turn: Some(&attempt.turn_id),
                    parent: Parent::Unknown,
                    status,
                    arguments: (!args.is_empty()).then_some(args),
                    started_at: Some(effect.committed_at),
                    delivery: None,
                });
            }
            if !matches!(status, ToolStatus::Running)
                && output
                    .content
                    .iter()
                    .any(|part| matches!(part, ContextContent::Text { text } if !text.is_empty()))
            {
                parts.push(Fragment::Text {
                    id: response_text_id(&attempt.attempt_id),
                    turn: Some(&attempt.turn_id),
                    channel: if has_explicit_final(output) {
                        Channel::Final
                    } else {
                        Channel::Commentary
                    },
                    text: Text::Context(&output.content),
                });
            }
        }
    }
    for task in effect.tasks.iter() {
        turns.insert(task.call_id.as_str(), &task.turn_id);
        let status = match task.status {
            TaskStatus::Queued | TaskStatus::Running | TaskStatus::Cancelling => {
                ToolStatus::Running
            }
            TaskStatus::Succeeded => ToolStatus::Succeeded,
            TaskStatus::Failed | TaskStatus::TimedOut => ToolStatus::Failed,
            TaskStatus::Cancelled => ToolStatus::Cancelled,
            TaskStatus::Interrupted => ToolStatus::Interrupted,
        };
        let args = task
            .invocation
            .as_ref()
            .map(|call| call.arguments.content())
            .filter(|args| !args.is_empty());
        let started_at = task
            .started_at_ms
            .and_then(|ms| i64::try_from(ms / 1000).ok())
            .or(Some(effect.committed_at));
        parts.push(Fragment::Tool {
            call: &task.call_id,
            name: &task.tool_id,
            turn: Some(&task.turn_id),
            parent: task
                .parent_call_id
                .as_deref()
                .map_or(Parent::Root, Parent::Known),
            status,
            arguments: args,
            started_at,
            delivery: None,
        });
    }
    for delivery in effect.deliveries.iter() {
        let call = delivery.call_id.as_str();
        let (parent, parent_turn) = match &delivery.target {
            ToolDeliveryTarget::Nested { parent_call_id } => (
                Parent::Known(parent_call_id),
                turns.get(parent_call_id.as_str()).copied(),
            ),
            ToolDeliveryTarget::CallResult | ToolDeliveryTarget::Inbox { .. } => {
                (Parent::Unknown, None)
            }
        };
        let turn = turns.get(call).copied().or(parent_turn);
        if let Some(text) = completion_text(delivery) {
            parts.push(Fragment::Text {
                id: completion_item_id(call),
                turn,
                channel: Channel::Final,
                text: Text::Report(text),
            });
        }
        let status = match &delivery.outcome {
            ToolOutcome::Succeeded => ToolStatus::Succeeded,
            ToolOutcome::Failed(_) | ToolOutcome::TimedOut => ToolStatus::Failed,
            ToolOutcome::Cancelled => ToolStatus::Cancelled,
            ToolOutcome::Interrupted => ToolStatus::Interrupted,
        };
        parts.push(Fragment::Tool {
            call,
            name: &delivery.tool_id,
            turn,
            parent,
            status,
            arguments: None,
            started_at: None,
            delivery: Some(delivery),
        });
    }
    // 新片段追加在既有位置之后，旧页和详情游标继续指向原片段。
    parts.extend(
        commentary(effect.model_members.iter())
            .into_iter()
            .map(|part| Fragment::Text {
                id: part.id,
                turn: Some(part.turn),
                channel: Channel::Commentary,
                text: Text::Member(part.text),
            }),
    );
    parts
}

impl Fragment<'_> {
    pub(crate) fn turn_id(&self) -> Option<&str> {
        match self {
            Self::Text { turn, .. } | Self::Tool { turn, .. } => *turn,
            Self::ContextChanged => None,
        }
    }

    pub(crate) fn full_text(&self) -> Option<String> {
        match self {
            Self::Text { text, .. } => Some(text.full()),
            Self::Tool { .. } | Self::ContextChanged => None,
        }
    }
}

impl Text<'_> {
    pub(crate) fn preview(&self) -> (String, bool) {
        let mut result = String::new();
        let mut append = |text: &str| {
            let remaining = INLINE_TEXT_BYTES.saturating_sub(result.len());
            let end = text.floor_char_boundary(remaining.min(text.len()));
            result.push_str(&text[..end]);
            end < text.len()
        };
        let truncated = match self {
            Self::Report(text) => append(text),
            Self::Member(text) => append(text),
            Self::Context(content) => content.iter().any(|part| match part {
                ContextContent::Text { text } => append(text),
                ContextContent::Resource { .. }
                | ContextContent::Media { .. }
                | ContextContent::Opaque { .. } => false,
            }),
        };
        (result, truncated)
    }

    pub(crate) fn full(&self) -> String {
        match self {
            Self::Context(content) => context_text(content),
            Self::Report(text) => (*text).to_owned(),
            Self::Member(text) => text.clone(),
        }
    }
}
