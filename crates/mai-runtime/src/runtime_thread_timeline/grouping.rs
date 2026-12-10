//! L1 天然封组投影与 L2 工作组成员树装配。

use std::collections::{BTreeMap, HashMap};

use super::{
    ROW_BUDGET, Source,
    cursor::{Anchor, Before, DetailRef, GroupRef},
    json_len, measure_page, refresh,
    wire::{
        Channel, Gap, TimelineAvailability, TimelineConsistency, TimelineContinuation,
        TimelineCoverage, TimelineItem, TimelinePage, TimelineWorkGroupPage, ToolCategory,
        ToolStatus, WorkGroupHighlight, WorkGroupMember,
    },
};
use crate::{Result, thread_projection::tool_presentation::category_label};

pub(super) enum RawFragment {
    Message {
        key: String,
        source_sequence: u64,
        source_position: usize,
        item_id: Option<String>,
        turn_id: Option<String>,
        committed_at: Option<i64>,
        channel: Channel,
        text: String,
        truncated: bool,
        has_detail: bool,
    },
    Tool {
        source_sequence: u64,
        source_position: usize,
        call_id: String,
        tool_id: String,
        title: String,
        category: ToolCategory,
        summary: String,
        turn_id: Option<String>,
        identity_scope: Option<String>,
        parent_call_id: Option<String>,
        parent_known: bool,
        status: ToolStatus,
        exit_code: Option<i32>,
        started_at: Option<i64>,
        committed_at: Option<i64>,
        has_arguments: bool,
        has_delivery: bool,
    },
    Notice {
        key: String,
        source_sequence: u64,
        source_position: usize,
        committed_at: Option<i64>,
        reason: Gap,
        has_detail: bool,
    },
}

struct PendingCall {
    category: ToolCategory,
    summary: String,
    has_rich_summary: bool,
    status: ToolStatus,
    started_at: Option<i64>,
    finished_at: Option<i64>,
    newest_order: (u64, usize),
}

struct PendingGroup {
    turn_id: Option<String>,
    identity_scope: Option<String>,
    to_sequence: u64,
    to_position: usize,
    from_sequence: u64,
    from_position: usize,
    oldest_anchor: Anchor,
    calls: BTreeMap<String, PendingCall>,
}

impl PendingGroup {
    fn new(
        sequence: u64,
        position: usize,
        turn_id: Option<String>,
        identity_scope: Option<String>,
    ) -> Self {
        Self {
            turn_id,
            identity_scope,
            to_sequence: sequence,
            to_position: position,
            from_sequence: sequence,
            from_position: position,
            oldest_anchor: Anchor { sequence, position },
            calls: BTreeMap::new(),
        }
    }

    fn compatible(&self, turn_id: Option<&str>, identity_scope: Option<&str>) -> bool {
        if self.identity_scope.as_deref() != identity_scope {
            return false;
        }
        match (self.turn_id.as_deref(), turn_id) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_tool(
        &mut self,
        sequence: u64,
        position: usize,
        call_id: String,
        category: ToolCategory,
        summary: String,
        has_arguments: bool,
        turn_id: Option<String>,
        status: ToolStatus,
        started_at: Option<i64>,
        committed_at: Option<i64>,
    ) {
        if self.turn_id.is_none() {
            self.turn_id = turn_id;
        }
        self.from_sequence = sequence;
        self.from_position = position;
        self.oldest_anchor = Anchor { sequence, position };

        // 逆向扫描：后遇到的是更早的观察（如 start / task），先遇到的是更新的观察（如 delivery）。
        match self.calls.get_mut(&call_id) {
            Some(existing) => {
                if existing.status == ToolStatus::Running && status != ToolStatus::Running {
                    existing.status = status;
                }
                if has_arguments && !existing.has_rich_summary && !summary.is_empty() {
                    existing.summary = summary;
                    existing.has_rich_summary = true;
                } else if existing.summary.is_empty() && !summary.is_empty() {
                    existing.summary = summary;
                }
                let earliest = started_at.or(committed_at);
                existing.started_at = match (existing.started_at, earliest) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                existing.finished_at = match (existing.finished_at, committed_at) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
            }
            None => {
                self.calls.insert(
                    call_id,
                    PendingCall {
                        category,
                        summary,
                        has_rich_summary: has_arguments,
                        status,
                        started_at: started_at.or(committed_at),
                        finished_at: committed_at,
                        newest_order: (sequence, position),
                    },
                );
            }
        }
    }

    fn seal_sequence(&mut self, sequence: u64) {
        self.from_sequence = sequence;
        self.from_position = 0;
        self.oldest_anchor = Anchor {
            sequence,
            position: 0,
        };
    }

    fn into_item(self, source: &Source, cut: u64) -> TimelineItem {
        let mut counts: BTreeMap<ToolCategory, usize> = BTreeMap::new();
        let mut running_count = 0;
        let mut failed_count = 0;
        let mut started_at: Option<i64> = None;
        let mut finished_at: Option<i64> = None;
        let mut latest_preview: Option<((u64, usize), String)> = None;

        for call in self.calls.values() {
            *counts.entry(call.category).or_insert(0) += 1;
            if call.status == ToolStatus::Running {
                running_count += 1;
            } else if call.status.is_problem() {
                failed_count += 1;
            }
            if let Some(s) = call.started_at {
                started_at = Some(started_at.map_or(s, |cur| cur.min(s)));
            }
            if let Some(f) = call.finished_at {
                finished_at = Some(finished_at.map_or(f, |cur| cur.max(f)));
            }
            if !call.summary.is_empty()
                && latest_preview
                    .as_ref()
                    .is_none_or(|(ord, _)| call.newest_order > *ord)
            {
                latest_preview = Some((call.newest_order, call.summary.clone()));
            }
        }

        let mut highlights: Vec<WorkGroupHighlight> = counts
            .into_iter()
            .map(|(category, count)| WorkGroupHighlight {
                category,
                label: category_label(category).to_owned(),
                count,
            })
            .collect();
        highlights.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.category.cmp(&b.category)));
        highlights.truncate(3);

        let duration_ms = match (started_at, finished_at) {
            (Some(start), Some(end)) if end > start => {
                u64::try_from(end - start).ok().map(|secs| secs * 1000)
            }
            _ => None,
        };

        let group_ref = GroupRef {
            cut,
            from_sequence: self.from_sequence,
            from_position: self.from_position,
            to_sequence: self.to_sequence,
            to_position: self.to_position,
        };

        TimelineItem::WorkGroup {
            key: format!("wg:{}.{}", self.from_sequence, self.from_position),
            from_sequence: self.from_sequence,
            to_sequence: self.to_sequence,
            turn_id: self.turn_id,
            identity_scope: self.identity_scope,
            started_at,
            finished_at,
            duration_ms,
            step_count: self.calls.len(),
            running_count,
            failed_count,
            highlights,
            preview: latest_preview.map(|(_, text)| text),
            members_url: source.group(group_ref),
        }
    }
}

pub(super) fn assemble_page(
    source: &Source,
    before: Option<Before>,
    cut: u64,
    coverage: TimelineCoverage,
    limit: usize,
    after: Option<u64>,
    events: impl Iterator<Item = (u64, Vec<Option<RawFragment>>)>,
) -> Result<TimelinePage> {
    if before.is_some_and(|before| before.cut != cut) {
        return Err(super::invalid("时间线游标切面不再可读"));
    }
    let mut page = TimelinePage {
        items: Vec::new(),
        loaded_skills: Vec::new(),
        continuation: TimelineContinuation::End,
        consistency: TimelineConsistency::Mergeable,
        durable_through: cut,
        refresh_cursor: super::cursor::Refresh::encode(&source.scope, &source.generation, cut),
        coverage,
        availability: TimelineAvailability::Ready,
    };
    let mut loaded_skills = std::collections::BTreeSet::new();
    let mut anchor = before.map(|before| before.anchor);
    let mut wire_bytes = 0;
    let mut context_changed = false;
    let mut validate_position = before.is_some_and(|before| before.anchor.position != 0);
    let mut pending: Option<PendingGroup> = None;

    'effects: for (sequence, mut parts) in events {
        if page.items.len() == limit {
            break;
        }
        if validate_position {
            let edge = anchor.expect("同 effect 游标");
            if sequence != edge.sequence
                || edge.position > parts.len()
                || parts[edge.position - 1].is_none()
            {
                return Err(super::invalid("时间线游标来源未找到"));
            }
            validate_position = false;
            parts.truncate(edge.position - 1);
        }

        for (index, raw) in parts.into_iter().enumerate().rev() {
            let Some(raw) = raw else { continue };
            let position = index + 1;
            match raw {
                RawFragment::Tool {
                    source_sequence,
                    source_position,
                    call_id,
                    tool_id,
                    category,
                    summary,
                    turn_id,
                    identity_scope,
                    status,
                    started_at,
                    committed_at,
                    has_arguments,
                    ..
                } => {
                    if tool_id == "skill_view"
                        && status != ToolStatus::Failed
                        && status != ToolStatus::Cancelled
                        && !summary.is_empty()
                        && summary != "读取技能"
                    {
                        loaded_skills.insert(summary.clone());
                    }
                    let needs_flush = pending.as_ref().is_some_and(|group| {
                        !group.compatible(turn_id.as_deref(), identity_scope.as_deref())
                    });
                    if needs_flush
                        && let Some(group) = pending.take()
                    {
                        let group_anchor = group.oldest_anchor;
                        let item = group.into_item(source, cut);
                        let size = json_len(&item)? + 1;
                        if page.items.len() == limit || wire_bytes + size > ROW_BUDGET {
                            break 'effects;
                        }
                        page.items.push(item);
                        wire_bytes += size;
                        anchor = Some(group_anchor);
                        if page.items.len() == limit {
                            break 'effects;
                        }
                    }
                    let group = pending.get_or_insert_with(|| {
                        PendingGroup::new(
                            source_sequence,
                            source_position,
                            turn_id.clone(),
                            identity_scope,
                        )
                    });
                    group.push_tool(
                        source_sequence,
                        source_position,
                        call_id,
                        category,
                        summary,
                        has_arguments,
                        turn_id,
                        status,
                        started_at,
                        committed_at,
                    );
                    page.coverage.scanned_through.get_or_insert(sequence);
                    page.coverage.scanned_from = Some(sequence);
                }
                RawFragment::Message { .. } | RawFragment::Notice { .. } => {
                    if let Some(group) = pending.take() {
                        let group_anchor = group.oldest_anchor;
                        let item = group.into_item(source, cut);
                        let size = json_len(&item)? + 1;
                        if page.items.len() == limit || wire_bytes + size > ROW_BUDGET {
                            break 'effects;
                        }
                        page.items.push(item);
                        wire_bytes += size;
                        anchor = Some(group_anchor);
                        if page.items.len() == limit {
                            break 'effects;
                        }
                    }
                    let is_context_change = matches!(
                        raw,
                        RawFragment::Notice {
                            reason: Gap::ContextChanged,
                            ..
                        }
                    );
                    let item = build_boundary_item(source, raw)?;
                    let size = json_len(&item)? + 1;
                    if page.items.len() == limit || wire_bytes + size > ROW_BUDGET {
                        break 'effects;
                    }
                    context_changed |= after.is_some_and(|frontier| sequence > frontier)
                        && is_context_change;
                    page.items.push(item);
                    page.coverage.scanned_through.get_or_insert(sequence);
                    page.coverage.scanned_from = Some(sequence);
                    wire_bytes += size;
                    anchor = Some(Anchor { sequence, position });
                    if page.items.len() == limit {
                        break 'effects;
                    }
                }
            }
        }

        page.coverage.scanned_through.get_or_insert(sequence);
        page.coverage.scanned_from = Some(sequence);
        if let Some(group) = pending.as_mut() {
            group.seal_sequence(sequence);
        } else {
            anchor = Some(Anchor {
                sequence,
                position: 0,
            });
        }
    }

    if validate_position {
        return Err(super::invalid("时间线游标来源未找到"));
    }

    if let Some(group) = pending.take() {
        let group_anchor = group.oldest_anchor;
        let item = group.into_item(source, cut);
        let size = json_len(&item)? + 1;
        if page.items.len() < limit && wire_bytes + size <= ROW_BUDGET {
            page.items.push(item);
            anchor = Some(group_anchor);
        }
    }

    page.items.reverse();
    page.loaded_skills = loaded_skills.into_iter().collect();
    page.consistency = refresh::classify(after, cut, anchor, context_changed);
    if let Some(anchor) = anchor.filter(|anchor| anchor.sequence > 1 || anchor.position > 1) {
        page.continuation = TimelineContinuation::Earlier {
            before: Before { cut, anchor }.encode(&source.anchor_scope),
        };
    }
    measure_page(&mut page)?;
    Ok(page)
}

fn build_boundary_item(source: &Source, raw: RawFragment) -> Result<TimelineItem> {
    let item = match raw {
        RawFragment::Message {
            key,
            source_sequence,
            source_position,
            item_id,
            turn_id,
            committed_at,
            channel,
            text,
            truncated,
            has_detail,
        } => TimelineItem::Message {
            key,
            source_sequence,
            source_position,
            item_id,
            turn_id,
            committed_at,
            channel,
            text,
            truncated,
            detail: has_detail.then(|| {
                source.detail(DetailRef::Text {
                    sequence: source_sequence,
                    position: source_position,
                })
            }),
        },
        RawFragment::Notice {
            key,
            source_sequence,
            source_position,
            committed_at,
            reason,
            has_detail,
        } => TimelineItem::Notice {
            key,
            source_sequence,
            source_position,
            committed_at,
            reason,
            detail: has_detail.then(|| source.detail(DetailRef::Deferred { sequence: source_sequence })),
        },
        RawFragment::Tool { .. } => unreachable!("tool is handled in group accumulator"),
    };
    if json_len(&item)? < ROW_BUDGET {
        return Ok(item);
    }
    let (seq, pos) = match &item {
        TimelineItem::Message {
            source_sequence,
            source_position,
            ..
        }
        | TimelineItem::Notice {
            source_sequence,
            source_position,
            ..
        } => (*source_sequence, *source_position),
        TimelineItem::WorkGroup { .. } => unreachable!(),
    };
    Ok(TimelineItem::Notice {
        key: format!("{seq}.{pos}"),
        source_sequence: seq,
        source_position: pos,
        committed_at: None,
        reason: Gap::DeferredEffect,
        detail: Some(source.detail(DetailRef::Deferred { sequence: seq })),
    })
}

struct MergedTool {
    key: String,
    call_id: String,
    tool_id: String,
    title: String,
    category: ToolCategory,
    summary: String,
    has_rich_summary: bool,
    status: ToolStatus,
    parent_call_id: Option<String>,
    parent_known: bool,
    exit_code: Option<i32>,
    started_at: Option<i64>,
    finished_at: Option<i64>,
    start_ref: (u64, usize),
    end_ref: (u64, usize),
}

/// L2：按升序消费工作组区间内的工具片段，归并起止记录并构造父子嵌套与分页。
pub(super) fn assemble_work_group(
    source: &Source,
    group_ref: GroupRef,
    events: impl Iterator<Item = (u64, Vec<Option<RawFragment>>)>,
    cursor: usize,
    limit: usize,
    failures_only: bool,
) -> TimelineWorkGroupPage {
    let mut order: Vec<String> = Vec::new();
    let mut calls: HashMap<String, MergedTool> = HashMap::new();

    for (sequence, parts) in events {
        for (index, raw) in parts.into_iter().enumerate() {
            let Some(raw) = raw else { continue };
            let position = index + 1;
            if !group_ref.includes(sequence, position) {
                continue;
            }
            let RawFragment::Tool {
                source_sequence,
                source_position,
                call_id,
                tool_id,
                title,
                category,
                summary,
                parent_call_id,
                parent_known,
                status,
                exit_code,
                started_at,
                committed_at,
                has_arguments,
                has_delivery,
                ..
            } = raw
            else {
                continue;
            };

            match calls.get_mut(&call_id) {
                Some(existing) => {
                    if !tool_id.is_empty() {
                        existing.tool_id = tool_id;
                    }
                    if has_arguments && !existing.has_rich_summary && !summary.is_empty() {
                        existing.title = title;
                        existing.category = category;
                        existing.summary = summary;
                        existing.has_rich_summary = true;
                    } else if existing.summary.is_empty() && !summary.is_empty() {
                        existing.summary = summary;
                    }
                    if parent_known {
                        existing.parent_known = true;
                        existing.parent_call_id = parent_call_id;
                    }
                    if status != ToolStatus::Running {
                        existing.status = status;
                    }
                    if exit_code.is_some() {
                        existing.exit_code = exit_code;
                    }
                    if let Some(s) = started_at.or(committed_at) {
                        existing.started_at = Some(existing.started_at.map_or(s, |cur| cur.min(s)));
                    }
                    if let Some(f) = committed_at {
                        existing.finished_at =
                            Some(existing.finished_at.map_or(f, |cur| cur.max(f)));
                    }
                    if has_arguments && existing.start_ref == (0, 0) {
                        existing.start_ref = (source_sequence, source_position);
                    }
                    if has_delivery {
                        existing.end_ref = (source_sequence, source_position);
                    }
                }
                None => {
                    order.push(call_id.clone());
                    calls.insert(
                        call_id.clone(),
                        MergedTool {
                            key: format!("{source_sequence}.{source_position}"),
                            call_id,
                            tool_id,
                            title,
                            category,
                            summary,
                            has_rich_summary: has_arguments,
                            status,
                            parent_call_id,
                            parent_known,
                            exit_code,
                            started_at: started_at.or(committed_at),
                            finished_at: committed_at,
                            start_ref: if has_arguments {
                                (source_sequence, source_position)
                            } else {
                                (0, 0)
                            },
                            end_ref: if has_delivery {
                                (source_sequence, source_position)
                            } else {
                                (0, 0)
                            },
                        },
                    );
                }
            }
        }
    }

    let total_count = order.len();
    let failed_count = calls.values().filter(|c| c.status.is_problem()).count();

    // 构造父子嵌套树（环路保护）。
    let mut children_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut roots: Vec<String> = Vec::new();
    for call_id in &order {
        let node = &calls[call_id];
        let parent = node
            .parent_known
            .then_some(node.parent_call_id.as_deref())
            .flatten()
            .filter(|pid| *pid != call_id.as_str() && calls.contains_key(*pid));
        let mut has_cycle = false;
        if let Some(mut anc) = parent {
            let mut visited = 0usize;
            while visited <= calls.len() {
                if anc == call_id.as_str() {
                    has_cycle = true;
                    break;
                }
                match calls
                    .get(anc)
                    .and_then(|c| c.parent_known.then_some(c.parent_call_id.as_deref()).flatten())
                {
                    Some(next) if calls.contains_key(next) => {
                        anc = next;
                        visited += 1;
                    }
                    _ => break,
                }
            }
        }
        if let Some(pid) = parent.filter(|_| !has_cycle) {
            children_map
                .entry(pid.to_owned())
                .or_default()
                .push(call_id.clone());
        } else {
            roots.push(call_id.clone());
        }
    }

    let mut built_roots: Vec<WorkGroupMember> = roots
        .iter()
        .map(|id| build_member_tree(source, id, &calls, &children_map))
        .collect();

    if failures_only {
        built_roots.retain(member_has_problem);
    }

    let filtered_len = built_roots.len();
    let start = cursor.min(filtered_len);
    let end = start.saturating_add(limit).min(filtered_len);
    let next_cursor = (end < filtered_len).then_some(end);
    let members = built_roots.drain(start..end).collect();

    TimelineWorkGroupPage {
        members,
        total_count,
        failed_count,
        next_cursor,
    }
}

fn build_member_tree(
    source: &Source,
    id: &str,
    calls: &HashMap<String, MergedTool>,
    children_map: &HashMap<String, Vec<String>>,
) -> WorkGroupMember {
    let tool = &calls[id];
    let duration_ms = match (tool.started_at, tool.finished_at) {
        (Some(start), Some(end)) if end > start && tool.status != ToolStatus::Running => {
            u64::try_from(end - start).ok().map(|secs| secs * 1000)
        }
        _ => None,
    };
    let detail = (tool.start_ref != (0, 0) || tool.end_ref != (0, 0)).then(|| {
        source.detail(DetailRef::Tool {
            start_sequence: tool.start_ref.0,
            start_position: tool.start_ref.1,
            end_sequence: tool.end_ref.0,
            end_position: tool.end_ref.1,
        })
    });
    let children = children_map
        .get(id)
        .map(|kids| {
            kids.iter()
                .map(|kid| build_member_tree(source, kid, calls, children_map))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let summary = if tool.tool_id == "run_code"
        && (tool.summary.is_empty() || tool.summary == "执行 Lua 程序")
        && let Some(first_child) = children.first()
    {
        if !first_child.summary.is_empty() && first_child.summary != first_child.title {
            first_child.summary.clone()
        } else {
            first_child.title.clone()
        }
    } else {
        tool.summary.clone()
    };
    WorkGroupMember {
        key: tool.key.clone(),
        call_id: tool.call_id.clone(),
        tool_id: tool.tool_id.clone(),
        title: tool.title.clone(),
        category: tool.category,
        summary,
        status: tool.status,
        parent_call_id: tool.parent_call_id.clone(),
        exit_code: tool.exit_code,
        started_at: tool.started_at,
        finished_at: tool.finished_at,
        duration_ms,
        detail,
        children,
    }
}

fn member_has_problem(member: &WorkGroupMember) -> bool {
    member.status.is_problem() || member.children.iter().any(member_has_problem)
}
