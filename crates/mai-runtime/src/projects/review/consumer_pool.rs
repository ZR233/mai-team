use crate::{Result, RuntimeError};
use chrono::{TimeDelta, Utc};
use tokio::{task::JoinSet, time::Duration};

use super::{
    job::REVIEW_JOB_LEASE_SECONDS,
    job_worker::run_claimed_project_review_job,
    ownership::repair_project_review_ownership,
    worker::{
        ProjectReviewTaskContext, ProjectReviewWorkerOps, project_still_ready,
        recover_expired_project_review_lifecycles, wait_for_project_review_signal, wait_or_cancel,
    },
};

pub(super) async fn consume_reviews(
    context: ProjectReviewTaskContext<impl ProjectReviewWorkerOps>,
) -> Result<()> {
    let mut consumers = JoinSet::new();
    let mut drain_failure = None;
    let token = &context.cancellation_token;
    while !token.is_cancelled() && !context.ops.review_shutdown_requested() {
        if !project_still_ready(&context).await {
            break;
        }
        while let Some(completed) = consumers.try_join_next() {
            retain_drain_failure(&mut drain_failure, completed);
        }
        let pass = async {
            recover_expired_project_review_lifecycles(&context.ops, context.project_id, Utc::now())
                .await?
                .log();
            repair_project_review_ownership(&context.ops, context.project_id).await
        };
        if let Err(error) = pass.await {
            tracing::warn!(project_id = %context.project_id, %error, "修复审查所有权失败，暂缓领取");
            wait_or_cancel(token, Duration::from_secs(1)).await;
            continue;
        }
        if token.is_cancelled() || context.ops.review_shutdown_requested() {
            break;
        }
        let owner = format!("mai-review:{}:{}", std::process::id(), uuid::Uuid::new_v4());
        let now = Utc::now();
        // 不在 select! 中丢弃领取：SQL 事务可能已经提交，必须收下 owner 并负责排空。
        match context
            .ops
            .claim_due_project_review_job(
                context.project_id,
                owner.clone(),
                now,
                now + TimeDelta::seconds(REVIEW_JOB_LEASE_SECONDS),
            )
            .await
        {
            Ok(Some(job)) => {
                let context = context.clone();
                consumers.spawn(async move {
                    run_claimed_project_review_job(&context, job, owner).await
                });
            }
            Ok(None) => tokio::select! {
                Some(completed) = consumers.join_next(), if !consumers.is_empty() => {
                    retain_drain_failure(&mut drain_failure, completed);
                }
                _ = wait_for_project_review_signal(&context.ops, context.project_id, token) => {}
            },
            Err(error) => {
                tracing::warn!(project_id = %context.project_id, %error, "领取审查任务失败");
                wait_or_cancel(token, Duration::from_secs(1)).await;
            }
        }
    }
    token.cancel();
    while let Some(completed) = consumers.join_next().await {
        retain_drain_failure(&mut drain_failure, completed);
    }
    drain_failure.map_or(Ok(()), Err)
}

fn retain_drain_failure(
    failure: &mut Option<RuntimeError>,
    completed: std::result::Result<Result<bool>, tokio::task::JoinError>,
) {
    let error = match completed {
        Ok(Ok(_)) => return,
        Ok(Err(error)) => error,
        Err(error) => RuntimeError::InvalidInput(format!("审查消费者异常退出：{error}")),
    };
    tracing::error!(%error, "审查消费者未确认排空");
    failure.get_or_insert(error);
}
