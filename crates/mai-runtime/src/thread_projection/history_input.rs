//! 用 canonical Turn→input 关联读取受理时已保存的可见用户正文。

use mai_protocol::{ThreadItem, Turn};
use pl_studio_runtime::history::{
    HistoryCut, HistoryDemand, HistoryEventKind, HistoryEventsQuery, HistoryReader, HistorySource,
    HistoryTimelineRole,
};

use super::{ProjectionError, history::read_turn_items, history_content::read_content};

/// 活动与完成轮次共用的正文读取入口；受理正文先于工具，缺少 Source 时保留原 Turn 历史。
pub(crate) async fn read_associated_turn_items(
    reader: &HistoryReader,
    turn: &Turn,
    cut: &HistoryCut,
) -> Result<Vec<ThreadItem>, ProjectionError> {
    let mut items = read_turn_items(reader, &turn.thread_id, &turn.id, cut).await?;
    if let Some(input) = read_accepted_input(reader, turn, cut).await? {
        items.retain(|item| item.id != input.id);
        items.insert(0, input);
    }
    for (index, item) in items.iter_mut().enumerate() {
        item.ordinal = index as u64 + 1;
    }
    Ok(items)
}

async fn read_accepted_input(
    reader: &HistoryReader,
    turn: &Turn,
    cut: &HistoryCut,
) -> Result<Option<ThreadItem>, ProjectionError> {
    let Some(input_id) = &turn.input_id else {
        return Ok(None);
    };
    let source = HistorySource::Input {
        input_id: input_id.clone(),
    };
    let mut cursor = None;
    loop {
        let page = reader
            .events_page(
                HistoryEventsQuery::Source {
                    source: source.clone(),
                },
                Some(cut.clone()),
                cursor,
                HistoryDemand {
                    max_rows: 128,
                    max_bytes: 1024 * 1024,
                },
            )
            .await?;
        for event in page.entries {
            if event.source.as_ref() != Some(&source) {
                return Err(ProjectionError::HistoryFact(
                    "受理正文跨越 input 所有权".into(),
                ));
            }
            if event.kind != HistoryEventKind::InputAccepted {
                continue;
            }
            match event.timeline_role {
                HistoryTimelineRole::Hidden => continue,
                HistoryTimelineRole::Boundary | HistoryTimelineRole::Work => {}
            }
            if event
                .turn_id
                .as_deref()
                .is_some_and(|owner| owner != turn.id)
            {
                return Err(ProjectionError::HistoryFact(
                    "受理正文跨越 Turn 所有权".into(),
                ));
            }
            if let Some(content) = read_content(reader, &turn.thread_id, &turn.id, &event).await? {
                let item = content.item;
                if !item.text().is_some_and(|text| {
                    matches!(
                        text.channel(),
                        mai_protocol::ThreadTextChannel::User
                            | mai_protocol::ThreadTextChannel::ParentAgent
                    )
                }) {
                    return Err(ProjectionError::HistoryFact(
                        "受理事件不是可见输入正文".into(),
                    ));
                }
                return Ok(Some(item));
            }
        }
        match page.next {
            Some(next) => cursor = Some(next),
            None => return Ok(None),
        }
    }
}
