//! 历史时间线读协调：固定持久切面，逆向扫描，正向交付。

mod cursor;
mod refresh;
mod review;
#[cfg(test)]
mod tests;
mod wire;

pub use review::ReviewTimelineBinding;
pub(crate) use wire::{Channel, Content, Gap, ToolStatus};
pub use wire::{
    TimelineAvailability, TimelineConsistency, TimelineContinuation, TimelineCoverage,
    TimelineDetail, TimelinePage, TimelineRow,
};

use cursor::{Anchor, Before, Refresh};
use mai_protocol::AgentId;
use mai_sessions::{
    HistoryEffect, TimelineDetailEffect, TimelineEffect, TimelineEffects, TimelineWindow,
};
use serde::Serialize;

use crate::{
    AgentRuntime, Result, RuntimeError,
    runtime_thread_events::{ensure_readable_product_thread, parse_thread_agent_id},
    thread_projection::timeline::fragments,
};

const MAX_ROWS: usize = 80;
const MAX_WIRE_BYTES: usize = 256 * 1024;
// 为固定字段、来源作用域与水位预留空间；最终检查包括 JSON 转义。
const ENVELOPE_BYTES: usize = 1024;
const ROW_BUDGET: usize = MAX_WIRE_BYTES - ENVELOPE_BYTES;

impl AgentRuntime {
    /// 读取已持久化的产品展示片段；不会刷新或启动运行中的所有者。
    pub async fn thread_timeline(
        &self,
        thread_id: &str,
        before: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<TimelinePage> {
        validate_request(before, after, limit)?;
        let id = parse_thread_agent_id(thread_id)?;
        let agent = self.agent(id).await?;
        ensure_readable_product_thread(&*agent.summary.read().await)?;
        let scope = id.to_string();
        let after = after
            .map(|token| Refresh::parse(&scope, token))
            .transpose()?;
        if after.is_some_and(|(generation, _)| generation != "thread") {
            return Err(invalid("无效的 Thread 时间线来源代"));
        }
        let before = before
            .map(|token| Before::parse(&scope, token))
            .transpose()?;
        let reader = self.session_history.read(id).await?;
        let window = reader
            .timeline_window(before.map_or(TimelineWindow::Latest, Before::window))
            .await?;
        build_page(
            id,
            before,
            window,
            limit,
            after.map(|(_, frontier)| frontier),
        )
    }

    /// 只展开匹配该 Thread 的单条来源。详情分段不会借道全量 Turn history。
    pub async fn thread_timeline_detail(
        &self,
        thread_id: &str,
        source: &str,
        offset: usize,
    ) -> Result<TimelineDetail> {
        let id = parse_thread_agent_id(thread_id)?;
        let agent = self.agent(id).await?;
        ensure_readable_product_thread(&*agent.summary.read().await)?;
        let anchor = Anchor::parse_detail(&id.to_string(), source)?;
        let reader = self.session_history.read(id).await?;
        let event = match reader.timeline_detail(anchor.sequence).await? {
            TimelineDetailEffect::Selected(event) => event,
            TimelineDetailEffect::Missing => return Err(invalid("时间线详情不存在")),
            TimelineDetailEffect::TooLarge => {
                return Err(invalid("单条详情超出 16 MiB 安全恢复预算"));
            }
        };
        build_detail(id, anchor, &event, offset)
    }
}

fn build_detail(
    id: AgentId,
    anchor: Anchor,
    event: &HistoryEffect,
    offset: usize,
) -> Result<TimelineDetail> {
    effect_detail(&Source::thread(id), anchor, event, offset, &Selection::All)
}

fn effect_detail(
    source: &Source,
    anchor: Anchor,
    event: &HistoryEffect,
    offset: usize,
    selection: &Selection<'_>,
) -> Result<TimelineDetail> {
    let parts = fragments(&event.effect);
    if anchor.position != 0 {
        let text = parts
            .get(anchor.position - 1)
            .filter(|part| selection.includes(part.turn_id()))
            .and_then(|part| part.detail_text())
            .ok_or_else(|| invalid("该展示片段没有可用详情"))?;
        return text_detail(&text, offset);
    }
    if offset > parts.len() {
        return Err(invalid("无效的详情片段偏移"));
    }
    let mut rows = Vec::new();
    let mut wire_bytes = 0;
    for (index, part) in parts.iter().enumerate().skip(offset).take(MAX_ROWS) {
        if !selection.includes(part.turn_id()) {
            return Err(invalid("该展示片段没有可用详情"));
        }
        let row = bounded_row(source, part.row(source.id, event, index + 1))?;
        let size = json_len(&row)? + 1;
        if wire_bytes + size > ROW_BUDGET {
            break;
        }
        wire_bytes += size;
        rows.push(row);
    }
    let end = offset + rows.len();
    Ok(TimelineDetail {
        rows,
        result: None,
        next_offset: (end < parts.len()).then_some(end),
    })
}

fn build_page(
    id: AgentId,
    before: Option<Before>,
    window: TimelineEffects,
    limit: usize,
    after: Option<u64>,
) -> Result<TimelinePage> {
    let source = Source::thread(id);
    effect_page(&source, before, window, limit, after, Selection::All)
}

struct Source {
    id: AgentId,
    scope: String,
    generation: String,
    anchor_scope: String,
    path: String,
}

impl Source {
    fn thread(id: AgentId) -> Self {
        Self {
            id,
            scope: id.to_string(),
            generation: "thread".into(),
            anchor_scope: id.to_string(),
            path: format!("/threads/{id}/timeline"),
        }
    }

    fn detail(&self, sequence: u64, position: usize) -> String {
        format!(
            "{}/details/v1.{}.{sequence}.{position}",
            self.path, self.anchor_scope
        )
    }
}

enum Selection<'a> {
    All,
    Turn(Option<&'a str>),
}

impl Selection<'_> {
    fn includes(&self, turn: Option<&str>) -> bool {
        match self {
            Self::All => true,
            Self::Turn(target) => target.is_some() && *target == turn,
        }
    }
}

fn effect_page(
    source: &Source,
    before: Option<Before>,
    window: TimelineEffects,
    limit: usize,
    after: Option<u64>,
    selection: Selection<'_>,
) -> Result<TimelinePage> {
    let events = window.events.into_iter().map(|entry| match entry {
        TimelineEffect::Selected(event) => (
            event.cursor,
            fragments(&event.effect)
                .iter()
                .enumerate()
                .map(|(index, part)| {
                    selection
                        .includes(part.turn_id())
                        .then(|| part.row(source.id, &event, index + 1))
                })
                .collect(),
        ),
        TimelineEffect::Deferred { cursor } => (
            cursor,
            if matches!(selection, Selection::All) {
                vec![Some(deferred(source, cursor, 0))]
            } else {
                Vec::new()
            },
        ),
    });
    assemble_page(
        source,
        before,
        window.durable_through,
        TimelineCoverage {
            metadata_rows: window.metadata_rows,
            selected_bytes: window.selected_bytes,
            ..Default::default()
        },
        limit,
        after,
        events,
    )
}

fn assemble_page(
    source: &Source,
    before: Option<Before>,
    cut: u64,
    coverage: TimelineCoverage,
    limit: usize,
    after: Option<u64>,
    events: impl Iterator<Item = (u64, Vec<Option<TimelineRow>>)>,
) -> Result<TimelinePage> {
    if before.is_some_and(|before| before.cut != cut) {
        return Err(invalid("时间线游标切面不再可读"));
    }
    let mut page = TimelinePage {
        rows: Vec::new(),
        continuation: TimelineContinuation::End,
        consistency: TimelineConsistency::Mergeable,
        durable_through: cut,
        refresh_cursor: Refresh::encode(&source.scope, &source.generation, cut),
        coverage,
        availability: TimelineAvailability::Ready,
    };
    let mut anchor = before.map(|before| before.anchor);
    let mut wire_bytes = 0;
    let mut context_changed = false;
    let mut validate_position = before.is_some_and(|before| before.anchor.position != 0);
    'effects: for (sequence, mut parts) in events {
        if page.rows.len() == limit {
            break;
        }
        if validate_position {
            let edge = anchor.expect("同 effect 游标");
            if sequence != edge.sequence
                || edge.position > parts.len()
                || parts[edge.position - 1].is_none()
            {
                return Err(invalid("时间线游标来源未找到"));
            }
            validate_position = false;
            parts.truncate(edge.position - 1);
        }
        for (index, row) in parts.into_iter().enumerate().rev() {
            let Some(row) = row else { continue };
            let row = bounded_row(source, row)?;
            let size = json_len(&row)? + 1;
            if page.rows.len() == limit || wire_bytes + size > ROW_BUDGET {
                break 'effects;
            }
            context_changed |= after.is_none_or(|frontier| sequence > frontier)
                && matches!(
                    row.content,
                    Content::Gap {
                        reason: Gap::ContextChanged
                    }
                );
            page.rows.push(row);
            page.coverage.scanned_through.get_or_insert(sequence);
            page.coverage.scanned_from = Some(sequence);
            wire_bytes += size;
            anchor = Some(Anchor {
                sequence,
                position: index + 1,
            });
        }
        // 记录实际交付或消费的范围，而不是碰到预算而留到下一页的 effect。
        page.coverage.scanned_through.get_or_insert(sequence);
        page.coverage.scanned_from = Some(sequence);
        // 记录最后已消费 effect，即使没有可见行也推进。
        anchor = Some(Anchor {
            sequence,
            position: 0,
        });
    }
    if validate_position {
        return Err(invalid("时间线游标来源未找到"));
    }
    page.rows.reverse();
    page.consistency = refresh::classify(after, cut, anchor, context_changed);
    if let Some(anchor) = anchor.filter(|anchor| anchor.sequence > 1 || anchor.position > 1) {
        page.continuation = TimelineContinuation::Earlier {
            before: Before { cut, anchor }.encode(&source.anchor_scope),
        };
    }
    measure_page(&mut page)?;
    Ok(page)
}

fn validate_request(before: Option<&str>, after: Option<&str>, limit: usize) -> Result<()> {
    if before.is_some() && after.is_some() {
        return Err(invalid("时间线 before 与 after 互斥"));
    }
    if !(1..=MAX_ROWS).contains(&limit) {
        return Err(invalid("时间线 limit 必须在 1..=80 内"));
    }
    Ok(())
}

fn measure_page(page: &mut TimelinePage) -> Result<()> {
    // response_bytes 本身是响应的一部分，需要计入其十进制位数。
    loop {
        let measured = json_len(page)?;
        if measured > MAX_WIRE_BYTES {
            return Err(invalid("时间线超出响应预算"));
        }
        if measured == page.coverage.response_bytes {
            break;
        }
        page.coverage.response_bytes = measured;
    }
    Ok(())
}

fn text_detail(text: &str, offset: usize) -> Result<TimelineDetail> {
    if offset > text.len() || !text.is_char_boundary(offset) {
        return Err(invalid("无效的详情字节偏移"));
    }
    let end = text.floor_char_boundary(offset.saturating_add(32 * 1024).min(text.len()));
    Ok(TimelineDetail {
        rows: Vec::new(),
        result: Some(text[offset..end].to_owned()),
        next_offset: (end < text.len()).then_some(end),
    })
}

fn bounded_row(source: &Source, mut row: TimelineRow) -> Result<TimelineRow> {
    if row.detail.is_some() {
        row.detail = Some(source.detail(row.source_sequence, row.source_position));
    }
    if json_len(&row)? < ROW_BUDGET {
        Ok(row)
    } else {
        Ok(deferred(source, row.source_sequence, row.source_position))
    }
}

fn deferred(source: &Source, sequence: u64, position: usize) -> TimelineRow {
    TimelineRow {
        key: format!("{sequence}.{position}"),
        source_sequence: sequence,
        source_position: position,
        item_id: None,
        identity_scope: None,
        turn_id: None,
        committed_at: None,
        detail: Some(source.detail(sequence, position)),
        content: Content::Gap {
            reason: Gap::DeferredEffect,
        },
    }
}

fn json_len(value: &impl Serialize) -> Result<usize> {
    serde_json::to_vec(value)
        .map(|json| json.len())
        .map_err(|_| invalid("时间线序列化失败"))
}

fn invalid(message: &str) -> RuntimeError {
    RuntimeError::InvalidInput(message.to_owned())
}

pub(crate) fn detail_path(id: AgentId, sequence: u64, position: usize) -> String {
    format!("/threads/{id}/timeline/details/v1.{id}.{sequence}.{position}")
}
