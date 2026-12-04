use schemars::JsonSchema;
use serde::Deserialize;

pub(crate) const QUEUE_PROJECT_REVIEW_PRS_DESCRIPTION: &str = "将一个或多个 Pull Request 加入当前 Mai 项目的自动审查队列。\
     服务端会根据调用方 Agent 自动推断所属项目，无需传入项目 ID。\
     仅在项目 PR 选择器或审查工作流中使用。";

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct QueueProjectReviewPrsInput {
    /// Pull requests to queue for review.
    pub(crate) prs: Vec<QueueProjectReviewPr>,
}

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct QueueProjectReviewPr {
    /// GitHub pull request number.
    #[validate(range(min = 1))]
    pub(crate) number: u64,
    /// Optional current PR head commit SHA.
    pub(crate) head_sha: Option<String>,
    /// Optional short reason this PR was selected.
    pub(crate) reason: Option<String>,
}
