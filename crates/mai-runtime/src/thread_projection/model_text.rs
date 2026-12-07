//! 只公开 SDK 已完成的 Commentary 正文；不把可用性通知或结算副本当作新成员。

use std::collections::{BTreeMap, BTreeSet};

use any_agent::{
    context::{ContextContent, ContextRecord},
    model::{
        ModelCompletedMember, ModelStepOutput, ModelTextChannel,
        presentation::{PresentationPart, presentation_item_id},
    },
    thread::{AttemptOutcome, ThreadEffectBatch, journal::AttemptUpdate},
};
use pl_model::{
    completion::{CompletionPresentationItemKind, CompletionPresentationPartKind},
    runtime::{ModelMemberState, model_member_receipt, model_response_receipt},
};

// Turn history 已按 effect 数量分页；对额外的模型正文解码也设独立的字节预算。
// 普通时间线则在归档选中的 effect 内工作（列表和单条详情各有原有预算）。
const HISTORY_RECEIPT_BYTES: usize = 512 * 1024;

pub(super) struct Commentary<'a> {
    pub id: String,
    pub turn: &'a str,
    pub text: String,
}

pub(super) fn commentary<'a>(
    members: impl IntoIterator<Item = &'a ModelCompletedMember>,
) -> Vec<Commentary<'a>> {
    let mut items = Vec::new();
    let mut seen = BTreeSet::new();
    for member in members {
        let Ok(receipt) = model_member_receipt(member) else {
            continue;
        };
        if receipt.state != ModelMemberState::Completed
            || receipt.item.kind != CompletionPresentationItemKind::Text(ModelTextChannel::Commentary)
        {
            continue;
        }
        for part in receipt.item.parts {
            if part.kind != CompletionPresentationPartKind::OutputText || part.text.trim().is_empty()
            {
                continue;
            }
            let provider_id = presentation_item_id(
                &member.attempt_id,
                member.generation,
                &member.member_id,
                Some(PresentationPart::OutputText(part.content_index)),
            );
            let id = format!(
                "turn:{}:{}:{provider_id}",
                member.turn_id.len(),
                member.turn_id,
            );
            if seen.insert(id.clone()) {
                items.push(Commentary {
                    id,
                    turn: &member.turn_id,
                    text: part.text,
                });
            }
        }
    }
    items
}

/// 复用调用方已分页读到的 effect；先按归属、大小选最近的 receipt，再解码。
/// 键仍是原提交序号，归并时按正向提交顺序恢复位置。
pub(super) fn history_commentary<'a>(
    effects_newest_first: impl IntoIterator<Item = (u64, &'a ThreadEffectBatch)>,
    selected_turn: Option<&str>,
) -> BTreeMap<u64, Vec<Commentary<'a>>> {
    let mut remaining = HISTORY_RECEIPT_BYTES;
    let mut items = BTreeMap::new();
    for (sequence, effect) in effects_newest_first {
        let parts = commentary(effect.model_members.iter().filter(|member| {
            if selected_turn.is_some_and(|turn| member.turn_id != turn) {
                return false;
            }
            let len = member.payload.content().len();
            if len > remaining {
                return false;
            }
            remaining -= len;
            true
        }));
        if !parts.is_empty() {
            items.insert(sequence, parts);
        }
        if remaining == 0 {
            break;
        }
    }
    items
}

/// 只使用同一提交里 SDK 绑定到此 Assistant 记录的 attempt，不猜其它轮次或旧快照的身份。
pub(super) fn assistant_has_explicit_final(
    record: &ContextRecord,
    attempt: Option<&AttemptUpdate>,
) -> bool {
    attempt.is_some_and(|attempt| {
        record.turn_id.as_deref() == Some(attempt.turn_id.as_str())
            && record.id == format!("{}:output", attempt.attempt_id)
            && matches!(&attempt.outcome, AttemptOutcome::Committed(output) if has_explicit_final(output))
    })
}

/// SDK 的标准 response.content 只聚合 Final parts，Commentary 不进入这个聚合正文。
/// 保留这个既有 Final 条目身份，不再从终态 receipt 展开独立成员的副本。
pub(super) fn has_explicit_final(output: &ModelStepOutput) -> bool {
    if !output.content.iter().any(|part| {
        matches!(part, ContextContent::Text { text } if !text.is_empty())
    }) {
        return false;
    }
    let mut remaining = HISTORY_RECEIPT_BYTES;
    for content in &output.content {
        if let ContextContent::Opaque { payload } = content {
            let len = payload.content().len();
            if len > remaining {
                return false;
            }
            remaining -= len;
        }
    }
    model_response_receipt(output)
        .ok()
        .flatten()
        .is_some_and(|receipt| {
            receipt.response.presentation_items.iter().any(|item| {
                item.kind == CompletionPresentationItemKind::Text(ModelTextChannel::Final)
                    && item.parts.iter().any(|part| {
                        part.kind == CompletionPresentationPartKind::OutputText
                            && !part.text.is_empty()
                    })
            })
        })
}
