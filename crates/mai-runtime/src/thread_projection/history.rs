//! PL History 的只读分页与轮次读取；不重放 effect，也不查询存储表。

use super::{
    ProjectionError, history_content::read_content, history_input::read_associated_turn_items,
};
use mai_protocol::{ThreadItem, ThreadItemState, ThreadTurnHistory, ThreadTurnPage, Turn};
use pl_studio_runtime::{
    ThreadTurnItem,
    history::{
        HistoryBusinessRowHead, HistoryCut, HistoryDemand, HistoryEventsQuery, HistoryReader,
        HistoryTimelineRole, HistoryTurnHead, HistoryTurnState, read_event_body_bytes,
    },
};
use std::collections::BTreeMap;

const PAGE_ROWS: u32 = 128;
const PAGE_BYTES: u32 = 1024 * 1024;

/// 输入必须是目标 Thread 的 reader；输出保留 PL 的不透明游标和 context disposition。
/// 历史读失败、缺少终态详情、内容格式不受支持或所有权不匹配时显式返回错误。
pub(crate) async fn read_turn_page(
    reader: &HistoryReader,
    thread_id: &str,
    cursor: Option<&str>,
    limit: usize,
) -> Result<ThreadTurnPage, ProjectionError> {
    let mut cursor = cursor.map(str::to_owned);
    let mut cut = None;
    let mut turns = Vec::new();
    let limit = limit.clamp(1, 256);
    loop {
        // 按剩余需求读取，避免截断一页后丢失 PL 的不透明游标。
        let page = reader
            .turns_page(
                cut.clone(),
                cursor,
                HistoryDemand {
                    max_rows: (limit - turns.len()) as u32,
                    max_bytes: PAGE_BYTES,
                },
            )
            .await?;
        cut = Some(page.cut.clone());
        for entry in page.entries {
            let HistoryBusinessRowHead::Turn(head) = entry.head else {
                return Err(ProjectionError::HistoryFact("Turn 页含非 Turn 事实".into()));
            };
            match head.state {
                HistoryTurnState::Completed
                | HistoryTurnState::Cancelled
                | HistoryTurnState::Failed
                | HistoryTurnState::BudgetLimited => {
                    turns.push(read_turn(reader, thread_id, &head, &page.cut).await?);
                }
                HistoryTurnState::Queued | HistoryTurnState::Running => {}
                HistoryTurnState::Unknown => {
                    return Err(ProjectionError::HistoryFact("Turn 状态未知".into()));
                }
            }
        }
        if turns.len() == limit || page.next.is_none() {
            return Ok(ThreadTurnPage {
                turns,
                next_cursor: page.next,
            });
        }
        cursor = page.next;
    }
}

/// 按 PL 的 canonical Turn head 与不可变详情读取历史，适用于 Thread 和 Review。
pub(crate) async fn read_turn(
    reader: &HistoryReader,
    thread_id: &str,
    head: &HistoryTurnHead,
    cut: &HistoryCut,
) -> Result<ThreadTurnHistory, ProjectionError> {
    let event_id = head.detail_event_id.as_ref().ok_or_else(|| {
        ProjectionError::HistoryFact(format!("Turn {} 缺少详情身份", head.turn_id))
    })?;
    let event = reader
        .read_event(
            event_id.clone(),
            HistoryDemand {
                max_rows: 1,
                max_bytes: PAGE_BYTES,
            },
        )
        .await?;
    if event.turn_id.as_deref() != Some(head.turn_id.as_str()) {
        return Err(ProjectionError::HistoryFact("Turn 详情所有权不匹配".into()));
    }
    let bytes = read_event_body_bytes(reader, &event, "turn_detail", None)
        .await?
        .ok_or_else(|| ProjectionError::HistoryFact(format!("Turn {} 缺少详情", head.turn_id)))?;
    let turn: Turn = serde_json::from_slice(&bytes)?;
    if turn.thread_id != thread_id || turn.id != head.turn_id || turn.input_id != head.input_id {
        return Err(ProjectionError::HistoryFact(
            "Turn 详情跨越 Thread 或输入身份".into(),
        ));
    }
    let detail_state = match &turn.state {
        mai_protocol::TurnState::Queued(_) => HistoryTurnState::Queued,
        mai_protocol::TurnState::Running(_) => HistoryTurnState::Running,
        mai_protocol::TurnState::Completed(_) => HistoryTurnState::Completed,
        mai_protocol::TurnState::Cancelled(_) => HistoryTurnState::Cancelled,
        mai_protocol::TurnState::Failed(_) => HistoryTurnState::Failed,
        mai_protocol::TurnState::BudgetLimited(_) => HistoryTurnState::BudgetLimited,
    };
    if detail_state != head.state {
        return Err(ProjectionError::HistoryFact(
            "Turn 详情与历史终态不一致".into(),
        ));
    }
    let mut items = read_associated_turn_items(reader, &turn, cut).await?;
    let at = turn.updated_at;
    items.push(ThreadItem::new(
        format!("turn:{}", turn.id),
        thread_id.into(),
        turn.id.clone(),
        items.len() as u64 + 1,
        turn.revision,
        at,
        at,
        ThreadItemState::Turn(
            ThreadTurnItem::new(turn.state.clone()).with_input_id(turn.input_id.clone()),
        ),
    ));
    Ok(ThreadTurnHistory {
        turn,
        items,
        context_disposition: head.context_disposition,
    })
}

/// 读取一个轮次在同一 History cut 中的可见内容，按 canonical entity 归并最新状态。
pub(crate) async fn read_turn_items(
    reader: &HistoryReader,
    thread_id: &str,
    turn_id: &str,
    cut: &HistoryCut,
) -> Result<Vec<ThreadItem>, ProjectionError> {
    let mut cursor = None;
    let mut items: BTreeMap<String, (u64, ThreadItem)> = BTreeMap::new();
    loop {
        let page = reader
            .events_page(
                HistoryEventsQuery::Turn {
                    turn_id: turn_id.into(),
                },
                Some(cut.clone()),
                cursor,
                HistoryDemand {
                    max_rows: PAGE_ROWS,
                    max_bytes: PAGE_BYTES,
                },
            )
            .await?;
        for event in page.entries {
            if event.turn_id.as_deref() != Some(turn_id) {
                return Err(ProjectionError::HistoryFact(
                    "历史事件跨越 Turn 所有权".into(),
                ));
            }
            match event.timeline_role {
                HistoryTimelineRole::Hidden => continue,
                HistoryTimelineRole::Boundary | HistoryTimelineRole::Work => {}
            }
            if let Some(content) = read_content(reader, thread_id, turn_id, &event).await? {
                let item = content.item;
                let first = event.seq;
                items
                    .entry(item.id.clone())
                    .and_modify(|(ordinal, _)| *ordinal = (*ordinal).min(first))
                    .or_insert((first, item));
            }
        }
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    let mut ordered: Vec<_> = items.into_values().collect();
    ordered.sort_by_key(|(first, _)| *first);
    Ok(ordered
        .into_iter()
        .enumerate()
        .map(|(index, (_, mut item))| {
            item.ordinal = index as u64 + 1;
            item
        })
        .collect())
}

#[cfg(test)]
pub(super) mod tests;
