//! 按持久 Review Run 归属选取会话或已保留的轮次投影，统一提供 L1 / L2 / L3 能力。

use mai_protocol::{
    AgentId, ProjectId, ProjectReviewRunDetail, ProjectReviewRunStatus, ThreadItem,
    ThreadItemState, ThreadTextChannel, ThreadToolState, ThreadTurnHistory, TimelineRole,
};
use mai_sessions::TimelineWindow;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    Selection, Source,
    cursor::{Before, DetailRef, GroupRef, Refresh},
    detail::build_archive_detail,
    effect_detail, effect_group, effect_page,
    grouping::{RawFragment, assemble_page, assemble_work_group},
    measure_page, validate_l1_request, validate_l2_request,
    wire::{
        Channel, TimelineAvailability, TimelineConsistency, TimelineCoverage, TimelineDetail,
        TimelinePage, TimelineWorkGroupPage, ToolStatus,
    },
};
use crate::{
    AgentRuntime, Result, RuntimeError, Uuid,
    thread_projection::{timeline::INLINE_TEXT_BYTES, tool_presentation::describe_tool},
};

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewTimelineBinding {
    Waiting,
    Live { signal_thread_id: AgentId },
    Archived,
    Unavailable,
}

pub(crate) struct ReviewTimeline {
    source: Source,
    data: ReviewData,
}

enum ReviewData {
    Waiting,
    Live {
        identity: crate::projects::review::identity::ReviewTurnIdentity,
    },
    Archived(ThreadTurnHistory),
    Unavailable,
}

impl ReviewTimeline {
    fn binding(detail: &ProjectReviewRunDetail) -> ReviewTimelineBinding {
        let run = &detail.summary;
        if matches!(
            run.status,
            ProjectReviewRunStatus::Syncing | ProjectReviewRunStatus::Running
        ) {
            return match (
                run.reviewer_agent_id,
                crate::projects::review::identity::ReviewTurnIdentity::from_run(run),
            ) {
                (Some(signal_thread_id), Some(_)) => {
                    ReviewTimelineBinding::Live { signal_thread_id }
                }
                _ => ReviewTimelineBinding::Waiting,
            };
        }
        if detail.history.is_some() {
            ReviewTimelineBinding::Archived
        } else {
            ReviewTimelineBinding::Unavailable
        }
    }

    fn from_detail(detail: ProjectReviewRunDetail) -> Self {
        let run = &detail.summary;
        let scope = format!("review-{}-{}", run.project_id, run.id);
        let path = format!(
            "/projects/{}/review-runs/{}/timeline",
            run.project_id, run.id
        );
        let (id, generation, data) = match Self::binding(&detail) {
            ReviewTimelineBinding::Waiting => {
                (AgentId::nil(), "waiting".into(), ReviewData::Waiting)
            }
            ReviewTimelineBinding::Unavailable => (
                AgentId::nil(),
                "unavailable".into(),
                ReviewData::Unavailable,
            ),
            ReviewTimelineBinding::Live { signal_thread_id } => {
                let identity = crate::projects::review::identity::ReviewTurnIdentity::from_run(run)
                    .expect("绑定已检查");
                let digest = Sha256::digest(format!("{signal_thread_id}:{}", identity.key()));
                (
                    signal_thread_id,
                    format!("live-{digest:x}"),
                    ReviewData::Live { identity },
                )
            }
            ReviewTimelineBinding::Archived => (
                AgentId::nil(),
                "archived".into(),
                ReviewData::Archived(detail.history.expect("归档已检查")),
            ),
        };
        let anchor_scope = format!("{scope}-{generation}");
        Self {
            source: Source {
                id,
                scope,
                generation,
                anchor_scope,
                path,
            },
            data,
        }
    }

    fn check_anchor_generation(&self, token: &str) -> Result<()> {
        let source = &self.source;
        if token.split('.').nth(1).is_some_and(|scope| {
            scope != source.anchor_scope
                && scope
                    .strip_prefix(&source.scope)
                    .is_some_and(|suffix| suffix.starts_with('-'))
        }) {
            return Err(RuntimeError::TimelineSourceChanged);
        }
        Ok(())
    }

    async fn page(
        self,
        history: &crate::session_history::SessionHistory,
        before: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<TimelinePage> {
        validate_l1_request(before, after, limit)?;
        let source = &self.source;
        let before = before
            .map(|token| {
                self.check_anchor_generation(token)?;
                Before::parse(&source.anchor_scope, token)
            })
            .transpose()?;
        let refresh = after
            .map(|token| Refresh::parse(&source.scope, token))
            .transpose()?;
        if refresh.is_some_and(|(generation, _)| generation != source.generation) {
            let mut page = assemble_page(
                source,
                None,
                0,
                Default::default(),
                limit,
                None,
                std::iter::empty(),
            )?;
            page.consistency = TimelineConsistency::ReloadRequired;
            measure_page(&mut page)?;
            return Ok(page);
        }
        let after = refresh.map(|(_, frontier)| frontier);
        let window = before.map_or(TimelineWindow::Latest, Before::window);
        match self.data {
            ReviewData::Live { identity } => {
                let reader = history.read(source.id).await?;
                let events = reader.timeline_window(window).await?;
                let turn = resolve_review_turn(&reader, &identity).await?;
                effect_page(
                    source,
                    before,
                    events,
                    limit,
                    after,
                    Selection::Turn(turn.as_deref()),
                )
            }
            ReviewData::Archived(archive) => archive_page(source, before, limit, after, &archive),
            ReviewData::Waiting | ReviewData::Unavailable => {
                let mut page = assemble_page(
                    source,
                    before,
                    0,
                    Default::default(),
                    limit,
                    after,
                    std::iter::empty(),
                )?;
                page.availability = match self.data {
                    ReviewData::Waiting => TimelineAvailability::Waiting,
                    ReviewData::Unavailable => TimelineAvailability::Unavailable,
                    ReviewData::Live { .. } | ReviewData::Archived(_) => unreachable!(),
                };
                measure_page(&mut page)?;
                Ok(page)
            }
        }
    }

    async fn group(
        self,
        history: &crate::session_history::SessionHistory,
        token: &str,
        cursor: usize,
        limit: usize,
        failures_only: bool,
    ) -> Result<TimelineWorkGroupPage> {
        validate_l2_request(limit)?;
        self.check_anchor_generation(token)?;
        let group_ref = GroupRef::parse(&self.source.anchor_scope, token)?;
        match self.data {
            ReviewData::Live { identity } => {
                let reader = history.read(self.source.id).await?;
                let events = reader
                    .timeline_range(
                        group_ref.cut,
                        group_ref.from_sequence,
                        group_ref.to_sequence,
                    )
                    .await?;
                let turn = resolve_review_turn(&reader, &identity).await?;
                Ok(effect_group(
                    &self.source,
                    group_ref,
                    events,
                    Selection::Turn(turn.as_deref()),
                    cursor,
                    limit,
                    failures_only,
                ))
            }
            ReviewData::Archived(archive) => {
                let latest = archive.items.len() as u64;
                if group_ref.cut != latest {
                    return Err(RuntimeError::TimelineSourceChanged);
                }
                let events = (group_ref.from_sequence..=group_ref.to_sequence).map(|sequence| {
                    let frag = archive_fragment(
                        &archive,
                        &archive.items[(sequence - 1) as usize],
                        sequence,
                    );
                    (sequence, vec![frag])
                });
                Ok(assemble_work_group(
                    &self.source,
                    group_ref,
                    events,
                    cursor,
                    limit,
                    failures_only,
                ))
            }
            ReviewData::Waiting | ReviewData::Unavailable => Ok(TimelineWorkGroupPage {
                members: Vec::new(),
                total_count: 0,
                failed_count: 0,
                next_cursor: None,
            }),
        }
    }

    async fn detail(
        self,
        history: &crate::session_history::SessionHistory,
        token: &str,
        section: Option<&str>,
        offset: usize,
    ) -> Result<TimelineDetail> {
        self.check_anchor_generation(token)?;
        let detail_ref = DetailRef::parse(&self.source.anchor_scope, token)?;
        match self.data {
            ReviewData::Live { identity } => {
                let reader = history.read(self.source.id).await?;
                let turn = resolve_review_turn(&reader, &identity).await?;
                effect_detail(
                    &reader,
                    detail_ref,
                    &Selection::Turn(turn.as_deref()),
                    section,
                    offset,
                )
                .await
            }
            ReviewData::Archived(archive) => {
                let seq = match detail_ref {
                    DetailRef::Text { sequence, .. } => sequence,
                    DetailRef::Tool {
                        start_sequence,
                        end_sequence,
                        ..
                    } => {
                        if end_sequence > 0 {
                            end_sequence
                        } else {
                            start_sequence
                        }
                    }
                    DetailRef::Deferred { sequence } => sequence,
                };
                if let Some(item) = archive.items.get((seq - 1) as usize)
                    && item.turn_id == archive.turn.id
                    && item.thread_id == archive.turn.thread_id
                    && item.timeline_role != Some(TimelineRole::Hidden)
                {
                    return build_archive_detail(item, section, offset);
                }
                Ok(TimelineDetail {
                    title: None,
                    sections: Vec::new(),
                })
            }
            ReviewData::Waiting | ReviewData::Unavailable => Ok(TimelineDetail {
                title: None,
                sections: Vec::new(),
            }),
        }
    }
}

async fn resolve_review_turn(
    reader: &mai_sessions::SessionReadLease,
    identity: &crate::projects::review::identity::ReviewTurnIdentity,
) -> Result<Option<String>> {
    match identity {
        crate::projects::review::identity::ReviewTurnIdentity::Input(input) => {
            Ok(reader.turn_for_input(input).await?)
        }
        crate::projects::review::identity::ReviewTurnIdentity::Turn(turn_id) => {
            Ok(Some(turn_id.clone()))
        }
    }
}

impl ReviewTimelineBinding {
    pub fn for_run(detail: &ProjectReviewRunDetail) -> Self {
        ReviewTimeline::binding(detail)
    }
}

impl AgentRuntime {
    pub async fn review_timeline(
        &self,
        project_id: ProjectId,
        run_id: Uuid,
        before: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<TimelinePage> {
        ReviewTimeline::from_detail(self.get_project_review_run(project_id, run_id).await?)
            .page(&self.session_history, before, after, limit)
            .await
    }

    pub async fn review_timeline_group(
        &self,
        project_id: ProjectId,
        run_id: Uuid,
        group_token: &str,
        cursor: usize,
        limit: usize,
        failures_only: bool,
    ) -> Result<TimelineWorkGroupPage> {
        ReviewTimeline::from_detail(self.get_project_review_run(project_id, run_id).await?)
            .group(
                &self.session_history,
                group_token,
                cursor,
                limit,
                failures_only,
            )
            .await
    }

    pub async fn review_timeline_detail(
        &self,
        project_id: ProjectId,
        run_id: Uuid,
        source: &str,
        section: Option<&str>,
        offset: usize,
    ) -> Result<TimelineDetail> {
        ReviewTimeline::from_detail(self.get_project_review_run(project_id, run_id).await?)
            .detail(&self.session_history, source, section, offset)
            .await
    }
}

fn archive_page(
    source: &Source,
    before: Option<Before>,
    limit: usize,
    after: Option<u64>,
    archive: &ThreadTurnHistory,
) -> Result<TimelinePage> {
    let latest = archive.items.len() as u64;
    let (cut, upper) = match before.map_or(TimelineWindow::Latest, Before::window) {
        TimelineWindow::Latest => (latest, latest),
        TimelineWindow::AtCut {
            cut,
            upper_inclusive,
        } if cut == latest => (cut, upper_inclusive),
        TimelineWindow::AtCut { .. } => return Err(RuntimeError::TimelineSourceChanged),
    };
    let events = (1..=upper).rev().take(256).map(|sequence| {
        let frag = archive_fragment(archive, &archive.items[(sequence - 1) as usize], sequence);
        (sequence, vec![frag])
    });
    let coverage = TimelineCoverage {
        metadata_rows: upper.min(256) as usize,
        ..Default::default()
    };
    assemble_page(source, before, cut, coverage, limit, after, events)
}

fn archive_fragment(
    archive: &ThreadTurnHistory,
    item: &ThreadItem,
    sequence: u64,
) -> Option<RawFragment> {
    if item.turn_id != archive.turn.id
        || item.thread_id != archive.turn.thread_id
        || item.timeline_role == Some(TimelineRole::Hidden)
    {
        return None;
    }
    match &item.state {
        ThreadItemState::Text(text) => {
            let end = text
                .text
                .floor_char_boundary(text.text.len().min(INLINE_TEXT_BYTES));
            let truncated = end < text.text.len();
            Some(RawFragment::Message {
                key: format!("{sequence}.1"),
                source_sequence: sequence,
                source_position: 1,
                item_id: Some(item.id.clone()),
                turn_id: Some(item.turn_id.clone()),
                committed_at: Some(item.updated_at),
                channel: match text.channel {
                    ThreadTextChannel::User | ThreadTextChannel::ParentAgent => Channel::User,
                    ThreadTextChannel::Commentary => Channel::Commentary,
                    ThreadTextChannel::Final => Channel::Final,
                },
                text: text.text[..end].to_owned(),
                truncated,
                has_detail: truncated,
            })
        }
        ThreadItemState::Tool(tool) => {
            let call = tool.invocation();
            let args = call.arguments();
            let meta = describe_tool(&call.name, args);
            let exit_code = tool.terminal_output().and_then(|o| o.exit_code);
            Some(RawFragment::Tool {
                source_sequence: sequence,
                source_position: 1,
                call_id: call.tool_call_id.clone(),
                tool_id: call.name.clone(),
                title: meta.title,
                category: meta.category,
                summary: call
                    .summary
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(meta.summary),
                // 产品归档里的工具摘要没有原始 PL 回执，只作为展示信息。
                loaded_skill: None,
                turn_id: Some(item.turn_id.clone()),
                identity_scope: None,
                parent_call_id: call.parent_tool_call_id.clone(),
                parent_known: true,
                status: match tool.state() {
                    ThreadToolState::Succeeded(_) => ToolStatus::Succeeded,
                    ThreadToolState::Failed(_) | ThreadToolState::Denied(_) => ToolStatus::Failed,
                    ThreadToolState::Interrupted(_) => ToolStatus::Interrupted,
                    ThreadToolState::Cancelled(_) => ToolStatus::Cancelled,
                    ThreadToolState::Queued(_)
                    | ThreadToolState::Cancelling(_)
                    | ThreadToolState::Started(_)
                    | ThreadToolState::Streaming(_)
                    | ThreadToolState::AwaitingApproval(_)
                    | ThreadToolState::Approved(_)
                    | ThreadToolState::Running(_) => ToolStatus::Running,
                },
                exit_code,
                started_at: Some(item.created_at),
                committed_at: Some(item.updated_at),
                has_arguments: !args.is_empty(),
                has_delivery: tool.terminal_output().is_some(),
            })
        }
        ThreadItemState::Raw(_)
        | ThreadItemState::Thinking(_)
        | ThreadItemState::Agent(_)
        | ThreadItemState::Turn(_)
        | ThreadItemState::Inference(_)
        | ThreadItemState::Skill(_)
        | ThreadItemState::File(_)
        | ThreadItemState::ContextCompaction(_) => None,
    }
}

#[cfg(test)]
mod tests;
