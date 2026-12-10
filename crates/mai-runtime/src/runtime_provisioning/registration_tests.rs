use any_agent::Agent;
use pretty_assertions::assert_eq;
use serde_json::to_value;

use super::*;
use crate::projects::review::{
    context::{
        ProjectRepositoryView, ProjectReviewContext, ProjectReviewContextInit,
        ReviewManifestSnapshot,
    },
    target::ResolvedProjectReviewTarget,
};
use crate::projects::workspace::ProjectRepositoryRevision;

#[tokio::test]
async fn reviewer_becomes_public_after_thread_registration() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = Arc::new(MaiStore::open_in_data_dir(root).await.unwrap());
    let runtime = AgentRuntime::new(
        DockerClient::new_with_binary("ubuntu:latest", "true"),
        Arc::clone(&store),
        RuntimeConfig {
            references_policy_path: None,
            reference_application_observer: None,
            repo_root: root.to_path_buf(),
            projects_root: root.join("projects"),
            sessions_root: root.join("sessions"),
            cache_root: root.join("cache"),
            artifact_files_root: root.join("artifacts/files"),
            sidecar_image: "sidecar:latest".into(),
            github_api_base_url: None,
            git_binary: None,
            system_skills_root: None,
            system_agents_root: None,
        },
    )
    .await
    .unwrap();
    let project_id = ProjectId::new_v4();
    let project = ProjectSummary {
        id: project_id,
        name: "fixture".into(),
        status: ProjectStatus::Creating,
        owner: "owner".into(),
        repo: "repo".into(),
        repository_full_name: "owner/repo".into(),
        git_account_id: None,
        repository_id: 1,
        installation_id: 1,
        installation_account: "owner".into(),
        branch: "main".into(),
        docker_image: "ubuntu:latest".into(),
        clone_status: ProjectCloneStatus::Pending,
        maintainer_agent_id: AgentId::new_v4(),
        created_at: now(),
        updated_at: now(),
        last_error: None,
        auto_review_enabled: false,
        reviewer_extra_prompt: None,
        review_status: ProjectReviewStatus::Disabled,
        current_reviewer_agent_ids: Vec::new(),
        max_concurrent_reviews: Default::default(),
        last_review_started_at: None,
        last_review_finished_at: None,
        next_review_at: None,
        last_review_outcome: None,
        review_last_error: None,
    };
    runtime
        .state
        .projects
        .write()
        .await
        .insert(project_id, Arc::new(ProjectRecord::new(project)));

    let id = AgentId::new_v4();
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
        repository_view: ProjectRepositoryView::for_job("cache".into(), run_id, "base".into()),
        manifest: ReviewManifestSnapshot::default(),
        root: root.join("context"),
        skills_cache_dir: root.join("context/skills"),
        workspace_instructions: "冻结的工作区约束".into(),
    }));
    let mut stream = runtime.subscribe();
    let created = agents::create_agent_record(
        runtime.as_ref(),
        CreateAgentRequest {
            name: Some("reviewer".into()),
            provider_id: None,
            model: None,
            reasoning_effort: None,
            docker_image: None,
            parent_id: None,
            system_prompt: None,
        },
        agents::CreateAgentRecordContext {
            id,
            task_id: None,
            project_id: Some(project_id),
            role: Some(AgentRole::Reviewer),
            review_context: Some(Arc::clone(&context)),
            profile_id: "project-reviewer".into(),
            workspace: None,
        },
    )
    .await
    .unwrap();
    runtime
        .set_agent_resource_state(&created.record, AgentResourceState::Provisioning, None)
        .await
        .unwrap();
    let pending = created.record.summary.read().await.clone();
    let expected = to_value([&pending]).unwrap();
    let project_agents = projects::service::project_agents(&runtime.state, project_id).await;
    assert_eq!(
        (
            to_value(runtime.list_agents().await).unwrap(),
            to_value(project_agents).unwrap()
        ),
        (expected.clone(), expected.clone())
    );
    let record = runtime.agent(id).await.unwrap();
    assert!(Arc::ptr_eq(
        record.review_context.read().await.as_ref().unwrap(),
        &context
    ));
    assert!(runtime.list_registered_agents().await.is_empty());
    assert!(
        runtime
            .get_project(project_id)
            .await
            .unwrap()
            .agents
            .is_empty()
    );
    assert!(
        matches!(runtime.get_agent(id).await, Err(RuntimeError::ThreadNotFound(thread)) if thread == id.to_string())
    );
    assert!(matches!(
        stream.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
    assert!(store.product_events_after(0, 10).await.unwrap().is_empty());

    // 用已有的 SDK 会话恢复路径完成 canonical 注册，避免启动真实容器或调用模型。
    let lease = runtime.session_history.open(id).await.unwrap();
    let agent = Agent::start_without_model(id.to_string()).unwrap();
    lease.attach(agent.host()).await.unwrap();
    lease.save_current().await.unwrap();
    lease.close().await.unwrap();
    runtime.mai_config.write().await.models.accounts.clear();
    let mut resource =
        runtime_agent_creation::PreparedAgentResource::new(&runtime, pending.clone());
    let registered = runtime.register_prepared_thread(&mut resource).await;
    assert!(registered.is_ok(), "{registered:?}");
    assert!(runtime.list_registered_agents().await.is_empty());
    assert!(
        runtime
            .get_project(project_id)
            .await
            .unwrap()
            .agents
            .is_empty()
    );
    runtime
        .finish_agent_registration(resource, registered)
        .await
        .unwrap();
    let created_event = to_value(MaiProductEventKind::AgentCreated { agent: pending }).unwrap();
    assert_eq!(
        (
            to_value(runtime.list_registered_agents().await).unwrap(),
            to_value(runtime.get_project(project_id).await.unwrap().agents).unwrap(),
            to_value(stream.try_recv().unwrap().kind).unwrap(),
        ),
        (expected.clone(), expected, created_event.clone(),)
    );
    runtime
        .set_agent_resource_state(&record, AgentResourceState::Ready, None)
        .await
        .unwrap();
    let updated_event = to_value(MaiProductEventKind::AgentUpdated {
        agent: record.summary.read().await.clone(),
    })
    .unwrap();
    assert_eq!(
        to_value(stream.try_recv().unwrap().kind).unwrap(),
        updated_event
    );
    let persisted = store
        .product_events_after(0, 10)
        .await
        .unwrap()
        .into_iter()
        .map(|event| to_value(event.kind).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(persisted, vec![created_event, updated_event]);
    runtime.shutdown().await.unwrap();
}
