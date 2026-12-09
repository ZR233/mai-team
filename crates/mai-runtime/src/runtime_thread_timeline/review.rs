//! 按持久 Review Run 归属选取会话或已保留的轮次投影。
use mai_protocol::{
    AgentId, ProjectId, ProjectReviewRunDetail, ProjectReviewRunStatus, ThreadItem,
    ThreadItemState, ThreadTextChannel, ThreadToolState, ThreadTurnHistory, TimelineRole,
};
use mai_sessions::{TimelineDetailEffect, TimelineWindow};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::*;
use crate::Uuid;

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
    Live { identity: crate::projects::review::identity::ReviewTurnIdentity },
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
            // 续跑轮没有受理输入，live 绑定必须沿用 Run 的真实身份（输入或 SDK turn）。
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
                let identity = crate::projects::review::identity::ReviewTurnIdentity::from_run(run).expect("绑定已检查");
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
        validate_request(before, after, limit)?;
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
                let turn = match &identity {
                    crate::projects::review::identity::ReviewTurnIdentity::Input(input) => reader.turn_for_input(input).await?,
                    crate::projects::review::identity::ReviewTurnIdentity::Turn(turn_id) => Some(turn_id.clone()),
                };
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

    async fn detail(
        self,
        history: &crate::session_history::SessionHistory,
        token: &str,
        offset: usize,
    ) -> Result<TimelineDetail> {
        self.check_anchor_generation(token)?;
        let anchor = Anchor::parse_detail(&self.source.anchor_scope, token)?;
        match self.data {
            ReviewData::Live { identity } if anchor.position > 0 => {
                let reader = history.read(self.source.id).await?;
                let effect = reader.timeline_detail(anchor.sequence).await?;
                let turn = match &identity {
                    crate::projects::review::identity::ReviewTurnIdentity::Input(input) => reader.turn_for_input(input).await?,
                    crate::projects::review::identity::ReviewTurnIdentity::Turn(turn_id) => Some(turn_id.clone()),
                };
                if let TimelineDetailEffect::Selected(event) = effect {
                    return effect_detail(
                        &self.source,
                        anchor,
                        &event,
                        offset,
                        &Selection::Turn(turn.as_deref()),
                    );
                }
            }
            ReviewData::Archived(archive) if anchor.position == 1 => {
                if let Some(item) = archive.items.get((anchor.sequence - 1) as usize)
                    && let Some(text) = archive_text(&archive, item)
                {
                    return text_detail(text, offset);
                }
            }
            ReviewData::Waiting
            | ReviewData::Unavailable
            | ReviewData::Live { .. }
            | ReviewData::Archived(_) => {}
        }
        Ok(TimelineDetail {
            rows: Vec::new(),
            result: None,
            next_offset: None,
        })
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

    pub async fn review_timeline_detail(
        &self,
        project_id: ProjectId,
        run_id: Uuid,
        source: &str,
        offset: usize,
    ) -> Result<TimelineDetail> {
        ReviewTimeline::from_detail(self.get_project_review_run(project_id, run_id).await?)
            .detail(&self.session_history, source, offset)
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
    // 这里限制投影行，JSON 快照本身已完整读取，不等同于物理分页。
    let events = (1..=upper).rev().take(128).map(|sequence| {
        let row = archive_row(
            source,
            archive,
            &archive.items[(sequence - 1) as usize],
            sequence,
        );
        (sequence, vec![row])
    });
    let coverage = TimelineCoverage {
        metadata_rows: upper.min(128) as usize,
        ..Default::default()
    };
    assemble_page(source, before, cut, coverage, limit, after, events)
}

fn archive_text<'a>(archive: &ThreadTurnHistory, item: &'a ThreadItem) -> Option<&'a str> {
    if item.turn_id != archive.turn.id
        || item.thread_id != archive.turn.thread_id
        || item.timeline_role == Some(TimelineRole::Hidden)
    {
        return None;
    }
    match &item.state {
        ThreadItemState::Text(text) => Some(&text.text),
        ThreadItemState::Tool(tool) => tool.terminal_output().map(|output| output.result()),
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

fn archive_row(
    source: &Source,
    archive: &ThreadTurnHistory,
    item: &ThreadItem,
    sequence: u64,
) -> Option<TimelineRow> {
    if item.turn_id != archive.turn.id
        || item.thread_id != archive.turn.thread_id
        || item.timeline_role == Some(TimelineRole::Hidden)
    {
        return None;
    }
    let (content, has_detail) = match &item.state {
        ThreadItemState::Text(text) => {
            let end = text.text.floor_char_boundary(text.text.len().min(1536));
            let truncated = end < text.text.len();
            (
                Content::Text {
                    channel: match text.channel {
                        ThreadTextChannel::User | ThreadTextChannel::ParentAgent => Channel::User,
                        ThreadTextChannel::Commentary => Channel::Commentary,
                        ThreadTextChannel::Final => Channel::Final,
                    },
                    text: text.text[..end].to_owned(),
                    truncated,
                },
                truncated,
            )
        }
        ThreadItemState::Tool(tool) => {
            let call = tool.invocation();
            (
                Content::Tool {
                    call_id: call.tool_call_id.clone(),
                    name: Some(call.name.clone()),
                    parent_call_id: call.parent_tool_call_id.clone(),
                    parent_known: true,
                    status: match tool.state() {
                        ThreadToolState::Succeeded(_) => ToolStatus::Succeeded,
                        ThreadToolState::Failed(_) | ThreadToolState::Denied(_) => {
                            ToolStatus::Failed
                        }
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
                },
                tool.terminal_output().is_some(),
            )
        }
        ThreadItemState::Raw(_)
        | ThreadItemState::Thinking(_)
        | ThreadItemState::Agent(_)
        | ThreadItemState::Turn(_)
        | ThreadItemState::Inference(_)
        | ThreadItemState::Skill(_)
        | ThreadItemState::File(_)
        | ThreadItemState::ContextCompaction(_) => return None,
    };
    Some(TimelineRow {
        key: format!("{sequence}.1"),
        source_sequence: sequence,
        source_position: 1,
        item_id: Some(item.id.clone()),
        identity_scope: None,
        turn_id: Some(item.turn_id.clone()),
        committed_at: Some(item.updated_at),
        detail: has_detail.then(|| source.detail(sequence, 1)),
        content,
    })
}

#[cfg(test)]
mod tests;
