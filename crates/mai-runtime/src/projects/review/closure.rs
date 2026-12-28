//! 把按项目规则评论并关闭与正式 Review 分开核实。普通评论携带独立任务标记。
//! 只读取固定仓库、PR 和当前审查身份的证据，不接受模型提供的链接作为凭证。
use chrono::{DateTime, Utc};
use mai_protocol::ProjectReviewJobSummary;
use serde_json::Value;
use uuid::Uuid;

use super::eligibility::ProjectReviewEligibilityOps;
use crate::{Result, RuntimeError, github::github_path_segment};

fn marker(job_id: Uuid) -> String {
    format!("<!-- mai-review-comment:{job_id} -->")
}

pub(crate) fn mark_comment(method: &str, path: &str, pr: u64, job_id: Uuid, body: &mut Value) {
    if method != "POST"
        || !super::github_api_path_without_query(path)
            .trim_end_matches('/')
            .ends_with(&format!("/issues/{pr}/comments"))
    {
        return;
    }
    let Some(Value::String(text)) = body.get_mut("body") else {
        return;
    };
    let marker = marker(job_id);
    if !text.trim().is_empty() && !text.contains(&marker) {
        text.push_str("\n\n");
        text.push_str(&marker);
    }
}

struct Closure {
    actor: u64,
    marker: String,
    since: DateTime<Utc>,
    closed_at: DateTime<Utc>,
}

impl Closure {
    fn comment(&self, record: &Value) -> bool {
        record["user"]["id"].as_u64() == Some(self.actor)
            && record["body"].as_str().is_some_and(|text| {
                text.contains(&self.marker) && !text.replace(&self.marker, "").trim().is_empty()
            })
            && record["created_at"]
                .as_str()
                .and_then(|s| s.parse::<DateTime<Utc>>().ok())
                .is_some_and(|at| at.timestamp() >= self.since.timestamp() && at <= self.closed_at)
    }

    fn event(&self, record: &Value) -> bool {
        record["event"] == "closed"
            && record["actor"]["id"].as_u64() == Some(self.actor)
            && record["created_at"]
                .as_str()
                .and_then(|s| s.parse::<DateTime<Utc>>().ok())
                == Some(self.closed_at)
    }
}

pub(super) async fn verify(
    ops: &impl ProjectReviewEligibilityOps,
    job: &ProjectReviewJobSummary,
) -> Result<()> {
    let project = ops.project_summary(job.project_id).await?;
    let actor = ops.project_review_identity(job.project_id).await?.user_id;
    let root = format!(
        "/repos/{}/{}",
        github_path_segment(&project.owner),
        github_path_segment(&project.repo)
    );
    let detail = ops
        .github_api_get_json(job.project_id, format!("{root}/pulls/{}", job.pr))
        .await?;
    if detail["number"].as_u64() != Some(job.pr) || detail["head"]["sha"] != job.head_sha {
        return Err(RuntimeError::InvalidInput(format!(
            "{} for PR #{}",
            super::REVIEW_TARGET_HEAD_CHANGED,
            job.pr
        )));
    }
    let closed_at = detail["closed_at"]
        .as_str()
        .and_then(|s| s.parse::<DateTime<Utc>>().ok())
        .filter(|_| detail["state"] == "closed" && detail["merged"] == false)
        .ok_or_else(|| RuntimeError::InvalidInput("未确认目标 PR 已关闭且未合并".into()))?;
    let proof = Closure {
        actor,
        marker: marker(job.id),
        since: job.created_at,
        closed_at,
    };
    for (collection, validate) in [
        ("comments", Closure::comment as fn(&Closure, &Value) -> bool),
        ("events", Closure::event),
    ] {
        for page in 1.. {
            let list = ops
                .github_api_get_json(
                    job.project_id,
                    format!(
                        "{root}/issues/{}/{collection}?per_page=100&page={page}",
                        job.pr
                    ),
                )
                .await?;
            let items = list
                .as_array()
                .ok_or_else(|| RuntimeError::InvalidInput("无效的 GitHub 记录列表".into()))?;
            if items.iter().any(|item| validate(&proof, item)) {
                break;
            }
            if items.len() < 100 {
                return Err(RuntimeError::InvalidInput(format!(
                    "缺少当前任务的评论或关闭凭证 ({collection})"
                )));
            }
        }
    }
    Ok(())
}
