//! 历史时间线读协调：固定持久切面，逆向扫描，正向交付。

mod cursor;
mod refresh;
#[cfg(test)]
mod tests;
mod wire;

pub(crate) use wire::{Channel, Content, Gap, ToolStatus};
pub use wire::{
    TimelineConsistency, TimelineContinuation, TimelineCoverage, TimelineDetail, TimelinePage,
    TimelineRow,
};

use cursor::{Anchor, Before};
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
// 固定字段、最多两个 UUID 宿主游标和小整数的保守空间；最终检查包括 JSON 转义。
const ENVELOPE_BYTES: usize = 1024;
const ROW_BUDGET: usize = MAX_WIRE_BYTES - ENVELOPE_BYTES;

impl AgentRuntime {
    /// 读取已持久化的产品展示片段；不会刷新或启动运行中的所有者。
    pub async fn thread_timeline(
        &self,
        thread_id: &str,
        before: Option<&str>,
        after: Option<u64>,
        limit: usize,
    ) -> Result<TimelinePage> {
        if before.is_some() && after.is_some() {
            return Err(invalid("时间线 before 与 after 互斥"));
        }
        if after.is_some_and(|frontier| frontier > i64::MAX as u64) {
            return Err(invalid("时间线 after 超出持久序号范围"));
        }
        let id = parse_thread_agent_id(thread_id)?;
        let agent = self.agent(id).await?;
        ensure_readable_product_thread(&*agent.summary.read().await)?;
        if !(1..=MAX_ROWS).contains(&limit) {
            return Err(invalid("时间线 limit 必须在 1..=80 内"));
        }
        let before = before.map(|token| Before::parse(id, token)).transpose()?;
        let reader = self.session_history.read(id).await?;
        let window = reader
            .timeline_window(before.map_or(TimelineWindow::Latest, Before::window))
            .await?;
        build_page(id, before, window, limit, after)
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
        let anchor = Anchor::parse_detail(id, source)?;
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
    let parts = fragments(&event.effect);
    if anchor.position != 0 {
        let part = parts
            .get(anchor.position - 1)
            .ok_or_else(|| invalid("无效的时间线详情身份"))?;
        // 交付从已验证的来源获取；仅根据 call_id 点查会在不同运行代重用 ID 时拿到另一条交付。
        let text = part
            .detail_text()
            .ok_or_else(|| invalid("该展示片段没有独立详情"))?;
        if offset > text.len() || !text.is_char_boundary(offset) {
            return Err(invalid("无效的详情字节偏移"));
        }
        // 最坏每字节可转义为六个 JSON 字节。
        let end = text.floor_char_boundary(offset.saturating_add(32 * 1024).min(text.len()));
        return Ok(TimelineDetail {
            rows: Vec::new(),
            result: Some(text[offset..end].to_owned()),
            next_offset: (end < text.len()).then_some(end),
        });
    }
    if offset > parts.len() {
        return Err(invalid("无效的详情片段偏移"));
    }
    let mut rows = Vec::new();
    let mut wire_bytes = 0;
    for (index, part) in parts.iter().enumerate().skip(offset).take(MAX_ROWS) {
        let row = bounded_row(id, part.row(id, event, index + 1))?;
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
    let cut = window.durable_through;
    if before.is_some_and(|before| before.cut != cut) {
        return Err(invalid("时间线游标切面不再可读"));
    }
    let mut page = TimelinePage {
        rows: Vec::new(),
        continuation: TimelineContinuation::End,
        consistency: TimelineConsistency::Mergeable,
        durable_through: cut,
        coverage: TimelineCoverage {
            metadata_rows: window.metadata_rows,
            selected_bytes: window.selected_bytes,
            ..Default::default()
        },
    };
    let mut anchor = before.map(|before| before.anchor);
    let mut wire_bytes = 0;
    let mut context_changed = false;
    let mut validate_position = before.is_some_and(|before| before.anchor.position != 0);
    'effects: for entry in window.events {
        if page.rows.len() == limit {
            break;
        }
        let sequence = match &entry {
            TimelineEffect::Selected(event) => event.cursor,
            TimelineEffect::Deferred { cursor } => *cursor,
        };
        let upper_position = if validate_position {
            let edge = anchor.expect("同 effect 游标");
            if sequence != edge.sequence {
                return Err(invalid("时间线游标来源未找到"));
            }
            validate_position = false;
            Some(edge.position)
        } else {
            None
        };
        match entry {
            TimelineEffect::Selected(event) => {
                let parts = fragments(&event.effect);
                if upper_position.is_some_and(|pos| pos > parts.len()) {
                    return Err(invalid("时间线游标片段不存在"));
                }
                let count = upper_position.map_or(parts.len(), |pos| pos - 1);
                for (index, part) in parts[..count].iter().enumerate().rev() {
                    let position = index + 1;
                    let row = bounded_row(id, part.row(id, &event, position))?;
                    let size = json_len(&row)? + 1;
                    if page.rows.len() == limit || wire_bytes + size > ROW_BUDGET {
                        break 'effects;
                    }
                    // 已观察窗口中的历史标记不阻塞后续增量。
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
                    anchor = Some(Anchor { sequence, position });
                }
            }
            TimelineEffect::Deferred { .. } => {
                if upper_position.is_some() {
                    return Err(invalid("时间线游标不指向已投影片段"));
                }
                let row = deferred(id, sequence, 0);
                let size = json_len(&row)? + 1;
                if wire_bytes + size > ROW_BUDGET {
                    break;
                }
                page.rows.push(row);
                wire_bytes += size;
            }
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
            before: Before { cut, anchor }.encode(id),
        };
    }
    // response_bytes 本身是响应的一部分，需要计入其十进制位数。
    loop {
        let measured = json_len(&page)?;
        if measured > MAX_WIRE_BYTES {
            return Err(invalid("时间线超出响应预算"));
        }
        if measured == page.coverage.response_bytes {
            break;
        }
        page.coverage.response_bytes = measured;
    }
    Ok(page)
}

fn bounded_row(id: AgentId, row: TimelineRow) -> Result<TimelineRow> {
    if json_len(&row)? < ROW_BUDGET {
        Ok(row)
    } else {
        Ok(deferred(id, row.source_sequence, row.source_position))
    }
}

fn deferred(id: AgentId, sequence: u64, position: usize) -> TimelineRow {
    TimelineRow {
        key: format!("{sequence}.{position}"),
        source_sequence: sequence,
        source_position: position,
        item_id: None,
        identity_scope: None,
        turn_id: None,
        committed_at: None,
        detail: Some(detail_path(id, sequence, position)),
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
