use std::collections::HashSet;

use chrono::Utc;
use mai_protocol::{AgentId, ProjectId, ProjectReviewRunStatus};

use super::{identity::ReviewTurnIdentity, runs::FinishReviewRun, worker::ProjectReviewWorkerOps};
use crate::{Result, RuntimeError};

/// 所有权来自 durable Job；项目展示字段与 Run 记录都不能授予 Reviewer 所有权。
pub(super) async fn repair_project_review_ownership(
    ops: &impl ProjectReviewWorkerOps,
    project_id: ProjectId,
) -> Result<()> {
    // 先记录待清理的 Agent，再读 Job，防止基于旧 Job 快照删除刚创建的 Reviewer。
    let reviewers = ops.project_auto_reviewer_agents(project_id).await;
    let runs = ops.load_active_project_review_runs(project_id).await?;
    let jobs = ops
        .load_project_review_ownership_jobs(project_id, Utc::now())
        .await?;
    let protected_jobs: HashSet<_> = jobs.iter().map(|job| job.id).collect();
    let mut retained = HashSet::new();
    for job in jobs {
        // 未回写 ID 的 Reviewer 也必须按精确 marker 保护，直到 Job 结束且租约释放。
        if let Some(id) = ops.find_project_review_job_reviewer(job).await? {
            retained.insert(id);
        }
    }
    let mut orphan_ids: HashSet<AgentId> = reviewers
        .into_iter()
        .map(|agent| agent.id)
        .filter(|id| !retained.contains(id))
        .collect();
    // 有 Job 的过期 Run 由带租约条件写入的恢复流程处理；修复只处理旧版孤立 Run。
    for run in runs
        .into_iter()
        .filter(|run| run.job_id.is_none_or(|id| !protected_jobs.contains(&id)))
    {
        if run.job_id.is_some()
            || run
                .reviewer_agent_id
                .is_some_and(|id| retained.contains(&id))
        {
            continue;
        }
        if let Some(id) = run.reviewer_agent_id {
            if let Some(identity) = ReviewTurnIdentity::from_run(&run) {
                ops.cancel_agent_turn(id, identity.key().to_owned()).await?;
            }
            orphan_ids.insert(id);
        }
        ops.finish_expired_project_review_run(FinishReviewRun {
            run_id: run.id,
            project_id,
            reviewer_agent_id: run.reviewer_agent_id,
            status: ProjectReviewRunStatus::Interrupted,
            outcome: None,
            review_event: None,
            pr: run.pr,
            summary_text: run.summary,
            error: Some("审查 Run 没有关联 Job".into()),
            failure: None,
        })
        .await?;
    }
    for id in orphan_ids {
        match ops.delete_agent(id).await {
            Ok(()) | Err(RuntimeError::AgentNotFound(_)) => {}
            Err(error) => return Err(error),
        }
    }
    ops.refresh_project_review_projection(project_id, None)
        .await?;
    Ok(())
}
