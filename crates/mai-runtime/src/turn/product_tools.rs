use std::sync::Arc;

use mai_protocol::{AgentId, AgentRole, AgentSummary};
use pl_agent_tool::{ToolHandle, typed::TypedTool};
use pl_core::{
    context::ContextContent,
    tool::{
        ToolOutput,
        opaque::{CallContext, Registration, ToolError},
    },
};
use pl_tool::binding::{ToolCallPolicy, prepare_native_tool, prepare_registration};
use serde::Serialize;
use serde_json::json;

use crate::state::AgentRecord;
use crate::turn::product_tool_schemas::definitions::{
    GITHUB_API_REQUEST_DESCRIPTION, QUEUE_PROJECT_REVIEW_PRS_DESCRIPTION,
    QueueProjectReviewPrsInput, READ_TOOL_ARTIFACT_DESCRIPTION, ReadToolArtifactInput,
    SAVE_ARTIFACT_DESCRIPTION, SAVE_TASK_PLAN_DESCRIPTION, SUBMIT_REVIEW_RESULT_DESCRIPTION,
    SaveArtifactInput, SaveTaskPlanInput, SubmitReviewResultInput,
};
use crate::turn::product_tool_schemas::{
    TOOL_GITHUB_API_REQUEST, TOOL_QUEUE_PROJECT_REVIEW_PRS, TOOL_READ_TOOL_ARTIFACT,
    TOOL_SAVE_ARTIFACT, TOOL_SAVE_TASK_PLAN, TOOL_SUBMIT_REVIEW_RESULT,
};
use crate::{AgentRuntime, ProjectReviewQueueRequest, RuntimeError};

pub(crate) use crate::turn::product_tool_schemas::definitions::{
    GithubApiRequest, GithubHttpMethod,
};

/// GitHub 产品动作的完整输出与模型可见投影。
///
/// 调用方保留原始响应文本，由产品工具在拥有 call identity 后决定是否落盘 artifact。
pub(crate) struct GithubApiExecution {
    pub(crate) full_output: String,
    pub(crate) model_output: String,
}

/// 将 mai-team 产品动作注册到 pl-core Thread 的本地工具注册表。
///
/// 该注册器只承载 GitHub、review queue、artifact 和 task plan 等产品语义；
/// 工具生命周期、trace、tool result history 和模型回合调度仍由 pl-core 统一处理。
#[derive(Clone)]
pub(crate) struct MaiProductTools {
    runtime: Arc<AgentRuntime>,
    agent: Arc<AgentRecord>,
    agent_id: AgentId,
}

impl MaiProductTools {
    pub(crate) fn new(
        runtime: Arc<AgentRuntime>,
        agent: Arc<AgentRecord>,
        agent_id: AgentId,
    ) -> Self {
        Self {
            runtime,
            agent,
            agent_id,
        }
    }

    /// 按当前 Agent 角色构造产品动作注册项。
    ///
    /// 注册项所有权会转移给唯一一个 Thread；调用方不得缓存或重复安装同一批实例。
    pub(crate) fn registrations(&self, summary: &AgentSummary) -> crate::Result<Vec<Registration>> {
        [
            TOOL_SAVE_TASK_PLAN,
            TOOL_SUBMIT_REVIEW_RESULT,
            TOOL_SAVE_ARTIFACT,
            TOOL_READ_TOOL_ARTIFACT,
            TOOL_GITHUB_API_REQUEST,
            TOOL_QUEUE_PROJECT_REVIEW_PRS,
        ]
        .into_iter()
        .filter(|name| product_tool_is_installed(name, summary))
        .map(|name| self.registration(name))
        .collect()
    }

    fn registration(&self, name: &str) -> crate::Result<Registration> {
        match name {
            TOOL_SAVE_TASK_PLAN => register_product(SaveTaskPlanTool(self.clone())),
            TOOL_SUBMIT_REVIEW_RESULT => register_product(SubmitReviewResultTool(self.clone())),
            TOOL_SAVE_ARTIFACT => register_product(SaveArtifactTool(self.clone())),
            TOOL_READ_TOOL_ARTIFACT => register_product(ReadToolArtifactTool(self.clone())),
            TOOL_GITHUB_API_REQUEST => register_product(GithubApiTool(self.clone())),
            TOOL_QUEUE_PROJECT_REVIEW_PRS => {
                register_product(QueueProjectReviewsTool(self.clone()))
            }
            unknown => Err(RuntimeError::InvalidInput(format!(
                "tool `{unknown}` is not a mai-team product tool"
            ))),
        }
    }

    async fn save_task_plan(&self, input: SaveTaskPlanInput) -> crate::Result<ToolOutput> {
        let task = self
            .runtime
            .save_task_plan(self.agent_id, input.title, input.markdown)
            .await?;
        json_tool_output(task)
    }

    async fn submit_review_result(
        &self,
        input: SubmitReviewResultInput,
    ) -> crate::Result<ToolOutput> {
        let review = self
            .runtime
            .submit_review_result(self.agent_id, input.passed, input.findings, input.summary)
            .await?;
        json_tool_output(review)
    }

    async fn save_artifact(&self, input: SaveArtifactInput) -> crate::Result<ToolOutput> {
        let artifact = self
            .runtime
            .save_artifact(self.agent_id, input.path, input.name)
            .await?;
        json_tool_output(artifact)
    }

    async fn read_tool_artifact(&self, input: ReadToolArtifactInput) -> crate::Result<ToolOutput> {
        let output = super::tool_artifact::read(&self.runtime, self.agent_id, input).await?;
        json_tool_output(output)
    }

    async fn github_api_request(
        &self,
        request: GithubApiRequest,
        context: CallContext,
    ) -> crate::Result<ToolOutput> {
        if request.method != GithubHttpMethod::Get {
            self.runtime
                .await_agent_durable(self.agent_id, context.history_fence)
                .await?;
        }

        let execution = self
            .runtime
            .execute_project_github_api_request(&self.agent, &request)
            .await?;
        let mut content = vec![ContextContent::Text {
            text: Arc::from(execution.model_output.as_str()),
        }];
        if execution.full_output != execution.model_output {
            let store = crate::thread_resources::MaiResourceStore::new(
                crate::thread_resources::thread_resources_root(&self.runtime.artifact_files_root),
            );
            let reference = store
                .retain_bytes(
                    Arc::from(execution.full_output.as_bytes()),
                    "application/json",
                )
                .await
                .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
            content.push(ContextContent::Resource { reference });
        }

        let payload = GithubApiToolPayload {
            output: execution.full_output,
        };
        let data = serde_json::to_value(payload).map_err(|error| {
            RuntimeError::InvalidInput(format!("failed to encode GitHub output: {error}"))
        })?;
        Ok(ToolOutput::from_data(data, content))
    }

    async fn queue_project_review_prs(
        &self,
        input: QueueProjectReviewPrsInput,
    ) -> crate::Result<ToolOutput> {
        let agent_summary = self.agent.summary.read().await.clone();
        let project_id = agent_summary.project_id.ok_or_else(|| {
            RuntimeError::InvalidInput(
                "queue_project_review_prs is only available to project agents".to_string(),
            )
        })?;
        if !matches!(
            agent_summary.role,
            Some(AgentRole::Explorer | AgentRole::Reviewer)
        ) {
            return Err(RuntimeError::InvalidInput(
                "queue_project_review_prs is only available to project selector and reviewer agents"
                    .to_string(),
            ));
        }

        let mut queued = Vec::new();
        let mut deduped = Vec::new();
        let mut ignored = Vec::new();
        for pr in input.prs {
            if pr.number == 0 {
                return Err(RuntimeError::InvalidInput(
                    "each `prs` item must include positive integer field `number`".to_string(),
                ));
            }
            let reason = pr
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("selector")
                .to_string();
            let summary = self
                .runtime
                .enqueue_project_review(ProjectReviewQueueRequest {
                    project_id,
                    pr: pr.number,
                    head_sha: pr.head_sha,
                    delivery_id: None,
                    reason,
                })
                .await?;
            queued.extend(summary.queued);
            deduped.extend(summary.deduped);
            ignored.extend(summary.ignored);
        }
        json_tool_output(json!({
            "queued": queued,
            "deduped": deduped,
            "ignored": ignored,
        }))
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GithubApiToolPayload {
    output: String,
}

// 每个作者绑定一组静态声明和输入类型，JSON 解码与声明校验交给 PL typed 边界。
macro_rules! product_author {
    ($author:ident, $name:ident, $description:ident, $args:ty, $method:ident) => {
        struct $author(MaiProductTools);

        impl TypedTool for $author {
            const NAME: &'static str = $name;
            const DESCRIPTION: &'static str = $description;
            type Args = $args;
            type Context = CallContext;
            type Output = ToolOutput;
            type Error = ToolError;

            async fn execute(
                &self,
                input: Self::Args,
                context: CallContext,
            ) -> Result<ToolOutput, ToolError> {
                if context.cancellation.is_cancelled() {
                    return Err(ToolError::new(RuntimeError::TurnCancelled));
                }
                self.0.$method(input).await.map_err(ToolError::new)
            }
        }
    };
}

product_author!(
    SaveTaskPlanTool,
    TOOL_SAVE_TASK_PLAN,
    SAVE_TASK_PLAN_DESCRIPTION,
    SaveTaskPlanInput,
    save_task_plan
);
product_author!(
    SubmitReviewResultTool,
    TOOL_SUBMIT_REVIEW_RESULT,
    SUBMIT_REVIEW_RESULT_DESCRIPTION,
    SubmitReviewResultInput,
    submit_review_result
);
product_author!(
    SaveArtifactTool,
    TOOL_SAVE_ARTIFACT,
    SAVE_ARTIFACT_DESCRIPTION,
    SaveArtifactInput,
    save_artifact
);
product_author!(
    ReadToolArtifactTool,
    TOOL_READ_TOOL_ARTIFACT,
    READ_TOOL_ARTIFACT_DESCRIPTION,
    ReadToolArtifactInput,
    read_tool_artifact
);
product_author!(
    QueueProjectReviewsTool,
    TOOL_QUEUE_PROJECT_REVIEW_PRS,
    QUEUE_PROJECT_REVIEW_PRS_DESCRIPTION,
    QueueProjectReviewPrsInput,
    queue_project_review_prs
);

struct GithubApiTool(MaiProductTools);

impl TypedTool for GithubApiTool {
    const NAME: &'static str = TOOL_GITHUB_API_REQUEST;
    const DESCRIPTION: &'static str = GITHUB_API_REQUEST_DESCRIPTION;
    type Args = GithubApiRequest;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;

    async fn execute(
        &self,
        input: Self::Args,
        context: CallContext,
    ) -> Result<ToolOutput, ToolError> {
        if context.cancellation.is_cancelled() {
            return Err(ToolError::new(RuntimeError::TurnCancelled));
        }
        self.0
            .github_api_request(input, context)
            .await
            .map_err(ToolError::new)
    }
}

fn register_product<T>(author: T) -> crate::Result<Registration>
where
    T: TypedTool<Context = CallContext, Output = ToolOutput, Error = ToolError>,
{
    let adapter = prepare_native_tool::<T>().map_err(|error| {
        RuntimeError::InvalidInput(format!("invalid product tool `{}`: {error}", T::NAME))
    })?;
    let prepared = prepare_registration(T::NAME, adapter.definition(), ToolCallPolicy::DirectOnly)
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
    Ok(prepared.attach(ToolHandle::new(adapter.attach(author))))
}

fn json_tool_output(value: impl Serialize) -> crate::Result<ToolOutput> {
    serde_json::to_value(value)
        .map(ToolOutput::json)
        .map_err(|error| {
            RuntimeError::InvalidInput(format!("failed to encode tool output: {error}"))
        })
}

/// 测试直接读取实际 typed 作者的声明，避免另外维护一份 schema。
#[cfg(test)]
pub(crate) fn definitions() -> Vec<pl_agent_tool::ToolDefinition> {
    vec![
        prepare_native_tool::<SaveTaskPlanTool>()
            .unwrap()
            .definition()
            .clone(),
        prepare_native_tool::<SubmitReviewResultTool>()
            .unwrap()
            .definition()
            .clone(),
        prepare_native_tool::<SaveArtifactTool>()
            .unwrap()
            .definition()
            .clone(),
        prepare_native_tool::<ReadToolArtifactTool>()
            .unwrap()
            .definition()
            .clone(),
        prepare_native_tool::<GithubApiTool>()
            .unwrap()
            .definition()
            .clone(),
        prepare_native_tool::<QueueProjectReviewsTool>()
            .unwrap()
            .definition()
            .clone(),
    ]
}

fn product_tool_is_installed(name: &str, summary: &AgentSummary) -> bool {
    match name {
        TOOL_SAVE_TASK_PLAN => {
            summary.task_id.is_some() && matches!(summary.role, Some(AgentRole::Planner))
        }
        TOOL_SUBMIT_REVIEW_RESULT => {
            summary.task_id.is_some() && matches!(summary.role, Some(AgentRole::Reviewer))
        }
        TOOL_QUEUE_PROJECT_REVIEW_PRS => {
            summary.project_id.is_some()
                && matches!(
                    summary.role,
                    Some(AgentRole::Explorer | AgentRole::Reviewer)
                )
        }
        TOOL_SAVE_ARTIFACT | TOOL_READ_TOOL_ARTIFACT | TOOL_GITHUB_API_REQUEST => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn product_registration_allowlist_preserves_task_and_project_roles() {
        let mut summary = AgentSummary {
            id: uuid::Uuid::nil(),
            parent_id: None,
            task_id: None,
            project_id: None,
            role: None,
            profile_id: None,
            workspace: None,
            review_run_id: None,
            name: "测试".into(),
            resource: mai_protocol::AgentResourceSnapshot {
                state: mai_protocol::AgentResourceState::Ready,
                error: None,
            },
            runtime: None,
            last_turn: None,
            container_id: None,
            docker_image: String::new(),
            provider_id: String::new(),
            provider_name: String::new(),
            model: String::new(),
            reasoning_effort: None,
            created_at: mai_protocol::now(),
            updated_at: mai_protocol::now(),
            usage: Default::default(),
        };
        let common = vec![
            TOOL_SAVE_ARTIFACT,
            TOOL_READ_TOOL_ARTIFACT,
            TOOL_GITHUB_API_REQUEST,
        ];
        let declarations = definitions();
        let installed = |summary: &AgentSummary| {
            declarations
                .iter()
                .map(|tool| tool.name())
                .filter(|name| product_tool_is_installed(name, summary))
                .collect::<Vec<_>>()
        };
        assert_eq!(installed(&summary), common);

        summary.task_id = Some(uuid::Uuid::nil());
        summary.role = Some(AgentRole::Planner);
        assert_eq!(
            installed(&summary),
            vec![
                TOOL_SAVE_TASK_PLAN,
                TOOL_SAVE_ARTIFACT,
                TOOL_READ_TOOL_ARTIFACT,
                TOOL_GITHUB_API_REQUEST
            ]
        );
        summary.role = Some(AgentRole::Reviewer);
        assert_eq!(
            installed(&summary),
            vec![
                TOOL_SUBMIT_REVIEW_RESULT,
                TOOL_SAVE_ARTIFACT,
                TOOL_READ_TOOL_ARTIFACT,
                TOOL_GITHUB_API_REQUEST
            ]
        );
        summary.role = Some(AgentRole::Executor);
        assert_eq!(installed(&summary), common);

        summary.task_id = None;
        summary.project_id = Some(uuid::Uuid::nil());
        summary.role = Some(AgentRole::Explorer);
        assert_eq!(
            installed(&summary),
            vec![
                TOOL_SAVE_ARTIFACT,
                TOOL_READ_TOOL_ARTIFACT,
                TOOL_GITHUB_API_REQUEST,
                TOOL_QUEUE_PROJECT_REVIEW_PRS
            ]
        );
        summary.review_run_id = Some(uuid::Uuid::nil());
        summary.role = Some(AgentRole::Reviewer);
        assert_eq!(
            installed(&summary),
            vec![
                TOOL_SAVE_ARTIFACT,
                TOOL_READ_TOOL_ARTIFACT,
                TOOL_GITHUB_API_REQUEST,
                TOOL_QUEUE_PROJECT_REVIEW_PRS
            ]
        );
    }

    #[test]
    fn github_api_request_input_rejects_json_string_body() {
        let err = serde_json::from_value::<GithubApiRequest>(json!({
            "method": "POST",
            "path": "/repos/owner/repo/pulls/42/reviews",
            "body": r#"{"event":"COMMENT","body":"Looks good."}"#
        }))
        .expect_err("JSON string body should be rejected");

        assert!(
            err.to_string()
                .contains("field `body` must be a JSON object or null")
        );
    }

    #[test]
    fn github_api_request_input_rejects_non_object_body() {
        let err = serde_json::from_value::<GithubApiRequest>(json!({
            "method": "POST",
            "path": "/repos/owner/repo/issues/42/comments",
            "body": "[\"not\", \"an\", \"object\"]"
        }))
        .expect_err("body array should be rejected");

        assert!(
            err.to_string()
                .contains("field `body` must be a JSON object or null")
        );
    }

    #[test]
    fn queue_project_review_prs_uses_camel_case_head_sha() {
        let input = serde_json::from_value::<QueueProjectReviewPrsInput>(json!({
            "prs": [
                { "number": 42, "headSha": "abc123", "reason": "ready" }
            ]
        }))
        .expect("queue input");

        assert_eq!(
            input.prs,
            vec![
                crate::turn::product_tool_schemas::definitions::QueueProjectReviewPr {
                    number: 42,
                    head_sha: Some("abc123".to_string()),
                    reason: Some("ready".to_string()),
                }
            ]
        );
    }

    #[test]
    fn queue_project_review_prs_rejects_snake_case_head_sha() {
        let err = serde_json::from_value::<QueueProjectReviewPrsInput>(json!({
            "prs": [
                { "number": 42, "head_sha": "abc123" }
            ]
        }))
        .expect_err("snake_case field should be rejected");

        assert!(err.to_string().contains("unknown field `head_sha`"));
    }
}
