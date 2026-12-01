//! 新建 Agent 的真实记录发布边界，防止只有恢复流程拿到 Review 上下文。

use super::*;
use crate::projects::review::{
    context::{
        ProjectRepositoryView, ProjectReviewContext, ProjectReviewContextInit,
        ReviewManifestSnapshot,
    },
    target::ResolvedProjectReviewTarget,
};
use crate::projects::workspace::ProjectRepositoryRevision;
use pl_model::{
    config::{AgentRoleId, ProviderId, ResolvedModelRoute},
    model::ModelInfo,
    provider::ProviderEndpoint,
};
use pretty_assertions::assert_eq;
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
struct PublishedReview {
    identity: Option<Uuid>,
    context: Option<(Uuid, String)>,
}

#[derive(Default)]
struct RecordSink {
    published: Mutex<Vec<PublishedReview>>,
}

impl AgentCreateOps for RecordSink {
    fn default_docker_image(&self) -> String {
        "test-image".into()
    }

    async fn resolve_provider(
        &self,
        _role: AgentRole,
        _provider_id: Option<&str>,
        _model: Option<&str>,
    ) -> Result<ResolvedModelRoute> {
        Ok(ResolvedModelRoute {
            pricing_mode: pl_protocol::PricingMode::Disabled,
            role: AgentRoleId::new("reviewer").unwrap(),
            provider_id: ProviderId::new("test-provider").unwrap(),
            endpoint: ProviderEndpoint::openai(None),
            model: ModelInfo::compatible("test-model"),
            auto_compact_limit: None,
            effort: None,
        })
    }

    async fn insert_agent_row(&self, _summary: &AgentSummary, _prompt: Option<&str>) -> Result<()> {
        Ok(())
    }

    async fn insert_agent(&self, agent: Arc<AgentRecord>) {
        let identity = agent.summary.read().await.review_run_id;
        let context = agent.review_context.read().await.as_ref().map(|context| {
            (
                context.run_id,
                context.repository_view.container_path.clone(),
            )
        });
        self.published
            .lock()
            .await
            .push(PublishedReview { identity, context });
    }
}

#[tokio::test]
async fn new_reviewer_publishes_frozen_context_with_its_identity() {
    let temp = tempfile::tempdir().unwrap();
    let run_id = Uuid::new_v4();
    let context = Arc::new(ProjectReviewContext::new(ProjectReviewContextInit {
        run_id,
        target: ResolvedProjectReviewTarget {
            pr: 42,
            head_sha: "head".into(),
        },
        project_revision: ProjectRepositoryRevision {
            branch: "main".into(),
            base_sha: "base".into(),
        },
        repository_view: ProjectRepositoryView::for_job(
            "project-cache".into(),
            run_id,
            "base".into(),
        ),
        manifest: ReviewManifestSnapshot::default(),
        root: temp.path().join("context"),
        skills_cache_dir: temp.path().join("context/skills"),
        workspace_instructions: "frozen constraints".into(),
    }));
    let sink = RecordSink::default();
    create_agent_record(
        &sink,
        CreateAgentRequest {
            name: Some("fresh reviewer".into()),
            provider_id: None,
            model: None,
            reasoning_effort: None,
            docker_image: None,
            parent_id: None,
            system_prompt: None,
        },
        CreateAgentRecordContext {
            id: AgentId::new_v4(),
            task_id: None,
            project_id: Some(ProjectId::new_v4()),
            role: Some(AgentRole::Reviewer),
            review_context: Some(Arc::clone(&context)),
            profile_id: "project-reviewer".into(),
            workspace: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        *sink.published.lock().await,
        vec![PublishedReview {
            identity: Some(context.run_id),
            context: Some((context.run_id, "/project/repo".into())),
        }],
        "新记录发布时必须已有与 Review 身份一致的冻结上下文，工具装配不能依赖事后附加"
    );
}
