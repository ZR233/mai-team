//! 历史时间线 L1 / L2 / L3 读协调：固定持久切面，天然封组，按需分层读取。

mod cursor;
mod detail;
mod grouping;
mod refresh;
mod review;
#[cfg(test)]
mod tests;
mod wire;

pub use review::ReviewTimelineBinding;
pub(crate) use wire::{Channel, Gap, ToolCategory, ToolStatus};
pub use wire::{
    DetailField, DetailSection, DetailSectionKind, DiffStats, TimelineAvailability,
    TimelineConsistency, TimelineContinuation, TimelineCoverage, TimelineDetail, TimelineItem,
    TimelinePage, TimelineWorkGroupPage, WorkGroupHighlight, WorkGroupMember,
};

use cursor::{Before, DetailRef, GroupRef, Refresh};
use grouping::{RawFragment, assemble_page, assemble_work_group};
use mai_protocol::AgentId;
use mai_sessions::{
    HistoryEffect, TimelineDetailEffect, TimelineEffect, TimelineEffects, TimelineWindow,
};
use serde::Serialize;

use crate::{
    AgentRuntime, Result, RuntimeError,
    runtime_thread_events::{ensure_readable_product_thread, parse_thread_agent_id},
    thread_projection::{
        delivered_skill,
        timeline::{Fragment, Parent, fragments},
        tool_presentation::describe_tool,
    },
};

const MAX_L1_ITEMS: usize = 40;
const MAX_L2_MEMBERS: usize = 64;
const MAX_WIRE_BYTES: usize = 512 * 1024;
const ENVELOPE_BYTES: usize = 1024;
const ROW_BUDGET: usize = MAX_WIRE_BYTES - ENVELOPE_BYTES;

impl AgentRuntime {
    /// L1：读取已持久化的主阅读流（Boundary + 折叠工作组摘要）；不触发或启动运行中的所有者。
    pub async fn thread_timeline(
        &self,
        thread_id: &str,
        before: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<TimelinePage> {
        validate_l1_request(before, after, limit)?;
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
        effect_page(
            &Source::thread(id),
            before,
            window,
            limit,
            after.map(|(_, frontier)| frontier),
            Selection::All,
        )
    }

    /// L2：按需展开指定工作组的成员列表（支持分页与仅看失败筛选）。
    pub async fn thread_timeline_group(
        &self,
        thread_id: &str,
        group_token: &str,
        cursor: usize,
        limit: usize,
        failures_only: bool,
    ) -> Result<TimelineWorkGroupPage> {
        validate_l2_request(limit)?;
        let id = parse_thread_agent_id(thread_id)?;
        let agent = self.agent(id).await?;
        ensure_readable_product_thread(&*agent.summary.read().await)?;
        let source = Source::thread(id);
        let group_ref = GroupRef::parse(&source.anchor_scope, group_token)?;
        let reader = self.session_history.read(id).await?;
        let window = reader
            .timeline_range(
                group_ref.cut,
                group_ref.from_sequence,
                group_ref.to_sequence,
            )
            .await?;
        Ok(effect_group(
            &source,
            group_ref,
            window,
            Selection::All,
            cursor,
            limit,
            failures_only,
        ))
    }

    /// L3：按需读取单条工具调用或截断正文的结构化详情，支持按分区 32 KiB 窗口翻页。
    pub async fn thread_timeline_detail(
        &self,
        thread_id: &str,
        source_token: &str,
        section: Option<&str>,
        offset: usize,
    ) -> Result<TimelineDetail> {
        let id = parse_thread_agent_id(thread_id)?;
        let agent = self.agent(id).await?;
        ensure_readable_product_thread(&*agent.summary.read().await)?;
        let detail_ref = DetailRef::parse(&id.to_string(), source_token)?;
        let reader = self.session_history.read(id).await?;
        effect_detail(&reader, detail_ref, &Selection::All, section, offset).await
    }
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

    fn group(&self, group_ref: GroupRef) -> String {
        format!(
            "{}/groups/{}",
            self.path,
            group_ref.encode(&self.anchor_scope)
        )
    }

    fn detail(&self, detail_ref: DetailRef) -> String {
        format!(
            "{}/details/{}",
            self.path,
            detail_ref.encode(&self.anchor_scope)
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
        TimelineEffect::Selected(event) => {
            (event.cursor, raw_fragments_for_effect(&event, &selection))
        }
        TimelineEffect::Deferred { cursor } => (
            cursor,
            if matches!(selection, Selection::All) {
                vec![Some(RawFragment::Notice {
                    key: format!("{cursor}.0"),
                    source_sequence: cursor,
                    source_position: 0,
                    committed_at: None,
                    reason: Gap::DeferredEffect,
                    has_detail: true,
                })]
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

fn effect_group(
    source: &Source,
    group_ref: GroupRef,
    window: TimelineEffects,
    selection: Selection<'_>,
    cursor: usize,
    limit: usize,
    failures_only: bool,
) -> TimelineWorkGroupPage {
    let events = window.events.into_iter().map(|entry| match entry {
        TimelineEffect::Selected(event) => {
            (event.cursor, raw_fragments_for_effect(&event, &selection))
        }
        TimelineEffect::Deferred { cursor } => (cursor, Vec::new()),
    });
    assemble_work_group(source, group_ref, events, cursor, limit, failures_only)
}

async fn effect_detail(
    reader: &mai_sessions::SessionReadLease,
    detail_ref: DetailRef,
    selection: &Selection<'_>,
    section: Option<&str>,
    offset: usize,
) -> Result<TimelineDetail> {
    match detail_ref {
        DetailRef::Text { sequence, position } => {
            let event = load_detail_effect(reader, sequence).await?;
            let parts = fragments(&event.effect);
            let text = parts
                .get(position - 1)
                .filter(|part| selection.includes(part.turn_id()))
                .and_then(Fragment::full_text)
                .ok_or_else(|| invalid("该展示片段没有可用详情"))?;
            detail::build_text_detail(None, &text, section, offset)
        }
        DetailRef::Deferred { sequence } => {
            let event = load_detail_effect(reader, sequence).await?;
            let parts: Vec<_> = fragments(&event.effect)
                .into_iter()
                .filter(|part| selection.includes(part.turn_id()))
                .collect();
            detail::build_deferred_detail(&parts, section, offset)
        }
        DetailRef::Tool {
            start_sequence,
            start_position,
            end_sequence,
            end_position,
        } => {
            let start_event = if start_sequence > 0 {
                Some(load_detail_effect(reader, start_sequence).await?)
            } else {
                None
            };
            let end_event = if end_sequence > 0 && end_sequence != start_sequence {
                Some(load_detail_effect(reader, end_sequence).await?)
            } else {
                None
            };
            let start_parts = start_event.as_ref().map(|e| fragments(&e.effect));
            let end_parts = end_event.as_ref().map(|e| fragments(&e.effect));
            let start_frag = start_parts
                .as_deref()
                .and_then(|parts| parts.get(start_position - 1))
                .filter(|part| selection.includes(part.turn_id()));
            let end_frag = if end_sequence > 0 {
                let parts_ref = if end_sequence == start_sequence {
                    start_parts.as_deref()
                } else {
                    end_parts.as_deref()
                };
                parts_ref
                    .and_then(|parts| parts.get(end_position - 1))
                    .filter(|part| selection.includes(part.turn_id()))
            } else {
                None
            };

            let (mut tool_id, mut arguments, mut delivery) = (None, None, None);
            if let Some(Fragment::Tool {
                name,
                arguments: args,
                delivery: del,
                ..
            }) = start_frag
            {
                tool_id = Some(*name);
                arguments = *args;
                delivery = *del;
            }
            if let Some(Fragment::Tool {
                name,
                arguments: args,
                delivery: del,
                ..
            }) = end_frag
            {
                if tool_id.is_none() {
                    tool_id = Some(*name);
                }
                if arguments.is_none() {
                    arguments = *args;
                }
                if del.is_some() {
                    delivery = *del;
                }
            }
            let Some(tool_id) = tool_id else {
                return Err(invalid("该工具调用没有可用详情"));
            };
            detail::build_tool_detail(tool_id, arguments, delivery, section, offset)
        }
    }
}

async fn load_detail_effect(
    reader: &mai_sessions::SessionReadLease,
    sequence: u64,
) -> Result<HistoryEffect> {
    match reader.timeline_detail(sequence).await? {
        TimelineDetailEffect::Selected(event) => Ok(event),
        TimelineDetailEffect::Missing => Err(invalid("时间线详情不存在")),
        TimelineDetailEffect::TooLarge => Err(invalid("单条详情超出 16 MiB 安全恢复预算")),
    }
}

fn raw_fragments_for_effect(
    event: &HistoryEffect,
    selection: &Selection<'_>,
) -> Vec<Option<RawFragment>> {
    let sequence = event.cursor;
    let scope = event.runtime_epoch.to_string();
    let committed_at = Some(event.effect.committed_at);
    fragments(&event.effect)
        .into_iter()
        .enumerate()
        .map(|(index, part)| {
            if !selection.includes(part.turn_id()) {
                return None;
            }
            let position = index + 1;
            Some(match part {
                Fragment::Text {
                    id,
                    turn,
                    channel,
                    text,
                } => {
                    let (preview, truncated) = text.preview();
                    RawFragment::Message {
                        key: format!("{sequence}.{position}"),
                        source_sequence: sequence,
                        source_position: position,
                        item_id: Some(id),
                        turn_id: turn.map(str::to_owned),
                        committed_at,
                        channel,
                        text: preview,
                        truncated,
                        has_detail: truncated,
                    }
                }
                Fragment::Tool {
                    call,
                    name,
                    turn,
                    parent,
                    status,
                    arguments,
                    started_at,
                    delivery,
                } => {
                    let mut meta = describe_tool(name, arguments.unwrap_or(""));
                    let loaded_skill = delivery
                        .zip(turn)
                        .and_then(|(delivery, turn)| delivered_skill(delivery, turn))
                        .map(|skill| skill.name);
                    if let Some(name) = &loaded_skill {
                        meta.summary = name.clone();
                    }
                    let exit_code = delivery
                        .and_then(|d| d.output.data())
                        .and_then(|v| v.get("exitCode").or_else(|| v.get("code")))
                        .and_then(serde_json::Value::as_i64)
                        .and_then(|code| i32::try_from(code).ok());
                    RawFragment::Tool {
                        source_sequence: sequence,
                        source_position: position,
                        call_id: call.to_owned(),
                        tool_id: name.to_owned(),
                        title: meta.title,
                        category: meta.category,
                        summary: meta.summary,
                        loaded_skill,
                        turn_id: turn.map(str::to_owned),
                        identity_scope: Some(scope.clone()),
                        parent_call_id: match parent {
                            Parent::Known(pid) => Some(pid.to_owned()),
                            Parent::Unknown | Parent::Root => None,
                        },
                        parent_known: !matches!(parent, Parent::Unknown),
                        status,
                        exit_code,
                        started_at,
                        committed_at,
                        has_arguments: arguments.is_some(),
                        has_delivery: delivery.is_some(),
                    }
                }
                Fragment::ContextChanged => RawFragment::Notice {
                    key: format!("{sequence}.{position}"),
                    source_sequence: sequence,
                    source_position: position,
                    committed_at,
                    reason: Gap::ContextChanged,
                    has_detail: false,
                },
            })
        })
        .collect()
}

fn validate_l1_request(before: Option<&str>, after: Option<&str>, limit: usize) -> Result<()> {
    if before.is_some() && after.is_some() {
        return Err(invalid("时间线 before 与 after 互斥"));
    }
    if !(1..=MAX_L1_ITEMS).contains(&limit) {
        return Err(invalid("时间线 limit 必须在 1..=40 内"));
    }
    Ok(())
}

fn validate_l2_request(limit: usize) -> Result<()> {
    if !(1..=MAX_L2_MEMBERS).contains(&limit) {
        return Err(invalid("工作组成员分页 limit 必须在 1..=64 内"));
    }
    Ok(())
}

fn measure_page(page: &mut TimelinePage) -> Result<()> {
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

fn json_len(value: &impl Serialize) -> Result<usize> {
    serde_json::to_vec(value)
        .map(|json| json.len())
        .map_err(|_| invalid("时间线序列化失败"))
}

fn invalid(message: &str) -> RuntimeError {
    RuntimeError::InvalidInput(message.to_owned())
}
