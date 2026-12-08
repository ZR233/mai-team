//! 投影单个已提交 effect 的可安全展示片段。不沿日志推断缺失的归属。

use std::collections::BTreeMap;

use any_agent::{
    context::{ContextContent, ContextSource},
    thread::{
        AttemptOutcome, ThreadEffectBatch, ToolDelivery, ToolDeliveryTarget, ToolOutcome,
        journal::ContextChange, task::TaskStatus,
    },
};
use mai_protocol::AgentId;
use mai_sessions::HistoryEffect;

use crate::runtime_thread_timeline::{Channel, Content, Gap, TimelineRow, ToolStatus, detail_path};

use super::effect_items::{
    completion_item_id, completion_text, context_text, delivery_text, response_text_id,
    tool_item_id,
};
use super::model_text::{assistant_has_explicit_final, commentary, has_explicit_final};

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
                parts.push(Fragment::Tool {
                    call: &call.call_id,
                    name: &call.tool_id,
                    turn,
                    parent: Parent::Unknown,
                    status: ToolStatus::Running,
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
                parts.push(Fragment::Tool {
                    call: &call.call_id,
                    name: &call.tool_id,
                    turn: Some(&attempt.turn_id),
                    parent: Parent::Unknown,
                    status,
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
        parts.push(Fragment::Tool {
            call: &task.call_id,
            name: &task.tool_id,
            turn: Some(&task.turn_id),
            parent: task
                .parent_call_id
                .as_deref()
                .map_or(Parent::Root, Parent::Known),
            status,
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

    pub(crate) fn row(
        &self,
        thread: AgentId,
        event: &HistoryEffect,
        position: usize,
    ) -> TimelineRow {
        let sequence = event.cursor;
        let (item_id, turn_id, detail, content) = match self {
            Self::Text {
                id,
                turn,
                channel,
                text,
            } => {
                let (text, truncated) = text.preview();
                (
                    Some(id.clone()),
                    *turn,
                    truncated.then(|| detail_path(thread, sequence, position)),
                    Content::Text {
                        channel: *channel,
                        text,
                        truncated,
                    },
                )
            }
            Self::Tool {
                call,
                name,
                turn,
                parent,
                status,
                delivery,
            } => (
                Some(tool_item_id(call)),
                *turn,
                delivery.map(|_| detail_path(thread, sequence, position)),
                Content::Tool {
                    call_id: (*call).to_owned(),
                    name: Some((*name).to_owned()),
                    parent_call_id: match parent {
                        Parent::Known(call) => Some((*call).to_owned()),
                        Parent::Unknown | Parent::Root => None,
                    },
                    parent_known: !matches!(parent, Parent::Unknown),
                    status: *status,
                },
            ),
            Self::ContextChanged => (
                None,
                None,
                None,
                Content::Gap {
                    reason: Gap::ContextChanged,
                },
            ),
        };
        TimelineRow {
            key: format!("{sequence}.{position}"),
            source_sequence: sequence,
            source_position: position,
            item_id,
            identity_scope: Some(event.runtime_epoch.to_string()),
            turn_id: turn_id.map(str::to_owned),
            committed_at: Some(event.effect.committed_at),
            detail,
            content,
        }
    }

    pub(crate) fn detail_text(&self) -> Option<String> {
        match self {
            Self::Text { text, .. } => Some(match text {
                Text::Context(content) => context_text(content),
                Text::Report(text) => (*text).to_owned(),
                Text::Member(text) => text.clone(),
            }),
            Self::Tool { delivery, .. } => delivery.map(delivery_text),
            Self::ContextChanged => None,
        }
    }
}

impl Text<'_> {
    fn preview(&self) -> (String, bool) {
        const PREVIEW_BYTES: usize = 1536;
        let mut result = String::new();
        let mut append = |text: &str| {
            let end = text.floor_char_boundary((PREVIEW_BYTES - result.len()).min(text.len()));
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
}
