use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use mai_protocol::{
    CreateProjectRequest, CreateProjectResponse, ProjectId, ProjectPullRequestReviewHistoryPage,
    ProjectPullRequestReviewPage, ProjectPullRequestStateRefreshSummary,
    ProjectReviewDiscoverySnapshot, ProjectReviewJobDetail, ProjectReviewQueueResponse,
    ProjectReviewRunSummary, ProjectReviewRunsResponse, ReviewInferenceBillingPage,
    SendMessageRequest, SendMessageResponse, SkillsListResponse, UpdateProjectRequest,
    UpdateProjectResponse,
};
use mai_runtime::ProjectReviewQueueRequest;

use super::state::{ApiError, AppState};

const DEFAULT_REVIEW_RUNS_PAGE_SIZE: usize = 50;
const DEFAULT_PULL_REQUEST_REVIEWS_PAGE_SIZE: usize = 20;
const MAX_PULL_REQUEST_REVIEWS_PAGE_SIZE: usize = 100;
const DEFAULT_REVIEW_BILLING_PAGE_SIZE: usize = 50;
const MAX_REVIEW_BILLING_PAGE_SIZE: usize = 100;

#[derive(Debug, Deserialize)]
pub(crate) struct ProjectReviewRunsQuery {
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ProjectReviewBillingQuery {
    before_sequence: Option<u64>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ProjectPullRequestReviewsQuery {
    page: Option<usize>,
    page_size: Option<usize>,
}

pub(crate) async fn list_projects(
    State(state): State<Arc<AppState>>,
) -> std::result::Result<Json<Vec<mai_protocol::ProjectSummary>>, ApiError> {
    Ok(Json(state.runtime.list_projects().await))
}

pub(crate) async fn create_project(
    State(state): State<Arc<AppState>>,
    Json(request): Json<CreateProjectRequest>,
) -> std::result::Result<Json<CreateProjectResponse>, ApiError> {
    let project = state.runtime.create_project(request).await?;
    Ok(Json(CreateProjectResponse { project }))
}

pub(crate) async fn get_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<ProjectId>,
) -> std::result::Result<Json<mai_protocol::ProjectDetail>, ApiError> {
    Ok(Json(state.runtime.get_project(id).await?))
}

pub(crate) async fn update_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<ProjectId>,
    Json(request): Json<UpdateProjectRequest>,
) -> std::result::Result<Json<UpdateProjectResponse>, ApiError> {
    let project = state.runtime.update_project(id, request).await?;
    Ok(Json(UpdateProjectResponse { project }))
}

pub(crate) async fn send_project_message(
    State(state): State<Arc<AppState>>,
    Path(id): Path<ProjectId>,
    Json(request): Json<SendMessageRequest>,
) -> std::result::Result<Json<SendMessageResponse>, ApiError> {
    let input_id = state.runtime.send_project_message(id, request).await?;
    Ok(Json(SendMessageResponse { input_id }))
}

pub(crate) async fn list_project_review_runs(
    State(state): State<Arc<AppState>>,
    Path(id): Path<ProjectId>,
    Query(query): Query<ProjectReviewRunsQuery>,
) -> std::result::Result<Json<ProjectReviewRunsResponse>, ApiError> {
    Ok(Json(
        state
            .runtime
            .list_project_review_runs(
                id,
                query.offset.unwrap_or(0),
                query.limit.unwrap_or(DEFAULT_REVIEW_RUNS_PAGE_SIZE),
            )
            .await?,
    ))
}

pub(crate) async fn get_project_review_discovery(
    State(state): State<Arc<AppState>>,
    Path(id): Path<ProjectId>,
) -> std::result::Result<Json<ProjectReviewDiscoverySnapshot>, ApiError> {
    Ok(Json(state.runtime.project_review_discovery(id).await?))
}

#[derive(Serialize)]
pub(crate) struct ReviewRunResponse {
    #[serde(flatten)]
    summary: ProjectReviewRunSummary,
    timeline: mai_runtime::ReviewTimelineBinding,
}

pub(crate) async fn get_project_review_run(
    State(state): State<Arc<AppState>>,
    Path((id, run_id)): Path<(ProjectId, uuid::Uuid)>,
) -> Result<Json<ReviewRunResponse>, ApiError> {
    let detail = state.runtime.get_project_review_run(id, run_id).await?;
    let timeline = mai_runtime::ReviewTimelineBinding::for_run(&detail);
    Ok(Json(ReviewRunResponse {
        summary: detail.summary,
        timeline,
    }))
}

pub(crate) async fn list_review_timeline(
    State(state): State<Arc<AppState>>,
    Path((id, run_id)): Path<(ProjectId, uuid::Uuid)>,
    Query(query): Query<super::threads::TimelineQuery>,
) -> Result<Json<mai_runtime::TimelinePage>, ApiError> {
    Ok(Json(
        state
            .runtime
            .review_timeline(
                id,
                run_id,
                query.before.as_deref(),
                query.after.as_deref(),
                query.limit.unwrap_or(20),
            )
            .await?,
    ))
}

pub(crate) async fn list_review_timeline_group(
    State(state): State<Arc<AppState>>,
    Path((id, run_id, group_ref)): Path<(ProjectId, uuid::Uuid, String)>,
    Query(query): Query<super::threads::TimelineGroupQuery>,
) -> Result<Json<mai_runtime::TimelineWorkGroupPage>, ApiError> {
    Ok(Json(
        state
            .runtime
            .review_timeline_group(
                id,
                run_id,
                &group_ref,
                query.cursor.unwrap_or(0),
                query.limit.unwrap_or(32),
                query.failures_only.unwrap_or(false),
            )
            .await?,
    ))
}

pub(crate) async fn get_review_timeline_detail(
    State(state): State<Arc<AppState>>,
    Path((id, run_id, source)): Path<(ProjectId, uuid::Uuid, String)>,
    Query(query): Query<super::threads::TimelineDetailQuery>,
) -> Result<Json<mai_runtime::TimelineDetail>, ApiError> {
    Ok(Json(
        state
            .runtime
            .review_timeline_detail(
                id,
                run_id,
                &source,
                query.section.as_deref(),
                query.offset.unwrap_or(0),
            )
            .await?,
    ))
}

pub(crate) async fn list_project_review_run_billing(
    State(state): State<Arc<AppState>>,
    Path((id, run_id)): Path<(ProjectId, String)>,
    Query(query): Query<ProjectReviewBillingQuery>,
) -> std::result::Result<Json<ReviewInferenceBillingPage>, ApiError> {
    let run_id = run_id.parse().map_err(|err| ApiError {
        status: StatusCode::BAD_REQUEST,
        message: format!("invalid review run id: {err}"),
    })?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_REVIEW_BILLING_PAGE_SIZE)
        .clamp(1, MAX_REVIEW_BILLING_PAGE_SIZE);
    Ok(Json(
        state
            .runtime
            .list_project_review_run_billing(id, run_id, query.before_sequence, limit)
            .await?,
    ))
}

pub(crate) async fn list_project_pull_request_reviews(
    State(state): State<Arc<AppState>>,
    Path(id): Path<ProjectId>,
    Query(query): Query<ProjectPullRequestReviewsQuery>,
) -> std::result::Result<Json<ProjectPullRequestReviewPage>, ApiError> {
    let (page, page_size) = pull_request_review_page(query)?;
    Ok(Json(
        state
            .runtime
            .list_project_pull_request_reviews(id, page, page_size)
            .await?,
    ))
}

pub(crate) async fn list_project_pull_request_review_history(
    State(state): State<Arc<AppState>>,
    Path((id, pr)): Path<(ProjectId, u64)>,
    Query(query): Query<ProjectPullRequestReviewsQuery>,
) -> std::result::Result<Json<ProjectPullRequestReviewHistoryPage>, ApiError> {
    let (page, page_size) = pull_request_review_page(query)?;
    Ok(Json(
        state
            .runtime
            .list_project_pull_request_review_history(id, pr, page, page_size)
            .await?,
    ))
}

pub(crate) async fn refresh_project_pull_request_state(
    State(state): State<Arc<AppState>>,
    Path(id): Path<ProjectId>,
) -> std::result::Result<Json<ProjectPullRequestStateRefreshSummary>, ApiError> {
    Ok(Json(
        state.runtime.refresh_project_pull_request_state(id).await?,
    ))
}

fn pull_request_review_page(
    query: ProjectPullRequestReviewsQuery,
) -> std::result::Result<(usize, usize), ApiError> {
    let page = query.page.unwrap_or(1);
    let page_size = query
        .page_size
        .unwrap_or(DEFAULT_PULL_REQUEST_REVIEWS_PAGE_SIZE);
    if page == 0 {
        return Err(ApiError {
            status: StatusCode::BAD_REQUEST,
            message: "page must be at least 1".to_string(),
        });
    }
    if !(1..=MAX_PULL_REQUEST_REVIEWS_PAGE_SIZE).contains(&page_size) {
        return Err(ApiError {
            status: StatusCode::BAD_REQUEST,
            message: format!(
                "page_size must be between 1 and {MAX_PULL_REQUEST_REVIEWS_PAGE_SIZE}"
            ),
        });
    }
    page.checked_sub(1)
        .and_then(|index| index.checked_mul(page_size))
        .ok_or_else(|| ApiError {
            status: StatusCode::BAD_REQUEST,
            message: "page offset is too large".to_string(),
        })?;
    Ok((page, page_size))
}

pub(crate) async fn get_project_review_job(
    State(state): State<Arc<AppState>>,
    Path((id, job_id)): Path<(ProjectId, String)>,
) -> std::result::Result<Json<ProjectReviewJobDetail>, ApiError> {
    let job_id = job_id.parse().map_err(|err| ApiError {
        status: StatusCode::BAD_REQUEST,
        message: format!("invalid review job id: {err}"),
    })?;
    Ok(Json(
        state.runtime.get_project_review_job(id, job_id).await?,
    ))
}

pub(crate) async fn request_project_pull_request_review(
    State(state): State<Arc<AppState>>,
    Path((id, pr)): Path<(ProjectId, u64)>,
) -> std::result::Result<Json<ProjectReviewQueueResponse>, ApiError> {
    let summary = state
        .runtime
        .enqueue_project_review(ProjectReviewQueueRequest {
            project_id: id,
            pr,
            head_sha: None,
            delivery_id: None,
            reason: "manual_rereview".to_string(),
        })
        .await?;
    Ok(Json(ProjectReviewQueueResponse {
        queued: summary.queued,
        deduped: summary.deduped,
        ignored: summary.ignored,
        jobs: summary.jobs,
    }))
}

pub(crate) async fn list_project_skills(
    State(state): State<Arc<AppState>>,
    Path(id): Path<ProjectId>,
) -> std::result::Result<Json<SkillsListResponse>, ApiError> {
    Ok(Json(state.runtime.list_project_skills(id).await?))
}

pub(crate) async fn detect_project_skills(
    State(state): State<Arc<AppState>>,
    Path(id): Path<ProjectId>,
) -> std::result::Result<Json<SkillsListResponse>, ApiError> {
    Ok(Json(state.runtime.detect_project_skills(id).await?))
}

pub(crate) async fn cancel_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<ProjectId>,
) -> std::result::Result<StatusCode, ApiError> {
    state.runtime.cancel_project(id).await?;
    Ok(StatusCode::ACCEPTED)
}

pub(crate) async fn delete_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<ProjectId>,
) -> std::result::Result<StatusCode, ApiError> {
    state.runtime.delete_project(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{Path, State};
    use chrono::Utc;
    use mai_docker::DockerClient;
    use mai_protocol::{
        AgentId, AgentResourceSnapshot, AgentResourceState, AgentRole, ProjectCloneStatus,
        ProjectStatus,
    };
    use mai_runtime::{AgentRuntime, RuntimeConfig};
    use mai_store::MaiStore;
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;

    #[test]
    fn pull_request_review_page_defaults_and_rejects_invalid_bounds() {
        assert_eq!(
            pull_request_review_page(ProjectPullRequestReviewsQuery {
                page: None,
                page_size: None,
            })
            .expect("default page"),
            (1, 20)
        );
        assert_eq!(
            pull_request_review_page(ProjectPullRequestReviewsQuery {
                page: Some(7),
                page_size: Some(100),
            })
            .expect("maximum page size"),
            (7, 100)
        );
        for query in [
            ProjectPullRequestReviewsQuery {
                page: Some(0),
                page_size: Some(20),
            },
            ProjectPullRequestReviewsQuery {
                page: Some(1),
                page_size: Some(0),
            },
            ProjectPullRequestReviewsQuery {
                page: Some(1),
                page_size: Some(101),
            },
            ProjectPullRequestReviewsQuery {
                page: Some(usize::MAX),
                page_size: Some(100),
            },
        ] {
            assert_eq!(
                pull_request_review_page(query)
                    .expect_err("invalid page")
                    .status,
                StatusCode::BAD_REQUEST
            );
        }
    }

    #[tokio::test]
    async fn request_project_pull_request_review_queues_manual_rereview() {
        let project_id = ProjectId::new_v4();
        let maintainer_id = AgentId::new_v4();
        let (state, _dir) = test_app_state(project_id, maintainer_id).await;
        let now = Utc::now();
        let active_job = mai_protocol::ProjectReviewJobSummary {
            id: uuid::Uuid::new_v4(),
            project_id,
            pr: 17,
            head_sha: "fixed-head".to_string(),
            source: mai_protocol::ProjectReviewJobSource::Manual,
            delivery_id: None,
            reason: "existing_manual_review".to_string(),
            status: mai_protocol::ProjectReviewJobStatus::RetryWaiting,
            attempt_count: 1,
            max_attempts: 5,
            first_retryable_failure_at: Some(now),
            next_attempt_at: Some(now),
            reviewer_agent_id: Some(maintainer_id),
            active_run_id: None,
            lease_owner: None,
            lease_expires_at: None,
            failure: None,
            environment_warning: None,
            skip_reason: None,
            submission_intent: None,
            submission_receipt: None,
            created_at: now,
            updated_at: now,
            finished_at: None,
        };
        state
            .store
            .enqueue_project_review_job(active_job.clone())
            .await
            .expect("seed active review job");

        let response =
            request_project_pull_request_review(State(Arc::clone(&state)), Path((project_id, 17)))
                .await
                .expect("queue review")
                .0;

        assert_eq!(
            ProjectReviewQueueResponse {
                queued: vec![],
                deduped: vec![17],
                ignored: vec![],
                jobs: vec![active_job],
            },
            response
        );
        let queued_events = state
            .store
            .product_events_after(0, 100)
            .await
            .expect("load product events")
            .into_iter()
            .filter(|event| {
                matches!(
                    event.kind,
                    mai_protocol::MaiProductEventKind::ProjectReviewQueued { .. }
                )
            })
            .count();
        assert_eq!(
            0, queued_events,
            "deduped admission must not publish queued"
        );
    }

    #[tokio::test]
    async fn project_review_discovery_returns_runtime_snapshot() {
        let project_id = ProjectId::new_v4();
        let maintainer_id = AgentId::new_v4();
        let (state, _dir) = test_app_state(project_id, maintainer_id).await;

        let snapshot = get_project_review_discovery(State(state), Path(project_id))
            .await
            .expect("get discovery snapshot")
            .0;

        assert_eq!(
            mai_protocol::ProjectReviewDiscoverySnapshot::default(),
            snapshot
        );
    }

    #[tokio::test]
    async fn patch_review_concurrency_rejects_invalid_values_without_overwriting_settings() {
        let project_id = ProjectId::new_v4();
        let (state, _dir) = test_app_state(project_id, AgentId::new_v4()).await;
        let app = axum::Router::new()
            .route(
                "/projects/{id}",
                axum::routing::get(get_project).patch(update_project),
            )
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/projects/{project_id}",
            listener.local_addr().unwrap()
        );
        let (done, shutdown) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown.await;
                })
                .await
                .unwrap();
        });
        let client = reqwest::Client::new();
        let initial: serde_json::Value =
            client.get(&url).send().await.unwrap().json().await.unwrap();
        assert_eq!(initial["max_concurrent_reviews"], 1);
        assert_eq!(initial["current_reviewer_agent_ids"], serde_json::json!([]));
        assert!(initial.get("current_reviewer_agent_id").is_none());
        let patched: serde_json::Value = client
            .patch(&url)
            .json(&serde_json::json!({
                "max_concurrent_reviews": 16, "reviewer_extra_prompt": "保留此配置"
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(patched["project"]["max_concurrent_reviews"], 16);
        for value in [
            serde_json::Value::Null,
            0.into(),
            (-1).into(),
            1.5.into(),
            "".into(),
            17.into(),
        ] {
            let status = client
                .patch(&url)
                .json(&serde_json::json!({
                    "max_concurrent_reviews": value, "reviewer_extra_prompt": "不应写入"
                }))
                .send()
                .await
                .unwrap()
                .status();
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        }
        let updated: serde_json::Value = client
            .patch(&url)
            .json(&serde_json::json!({
                "name": "renamed"
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            (
                &updated["project"]["max_concurrent_reviews"],
                &updated["project"]["reviewer_extra_prompt"]
            ),
            (&serde_json::json!(16), &serde_json::json!("保留此配置"))
        );
        assert_eq!(
            state.store.load_projects().await.unwrap()[0]
                .max_concurrent_reviews
                .get(),
            16
        );
        let clear = client
            .patch(&url)
            .json(&serde_json::json!({
                "reviewer_extra_prompt": "", "auto_review_enabled": false
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(
            clear.json::<serde_json::Value>().await.unwrap()["project"]["reviewer_extra_prompt"],
            serde_json::Value::Null
        );
        let read = client
            .get(&url)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        assert_eq!(
            (
                &read["reviewer_extra_prompt"],
                &read["max_concurrent_reviews"]
            ),
            (&serde_json::Value::Null, &serde_json::json!(16))
        );
        done.send(()).unwrap();
        server.await.unwrap();
    }

    async fn test_app_state(
        project_id: ProjectId,
        maintainer_id: AgentId,
    ) -> (Arc<AppState>, TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Arc::new(
            MaiStore::open_with_config_and_artifact_index_path(
                dir.path().join("runtime.sqlite3"),
                dir.path().join("config.toml"),
                dir.path().join("artifacts/index"),
            )
            .await
            .expect("store"),
        );
        save_test_project(&store, project_id, maintainer_id, false).await;
        let runtime = AgentRuntime::new(
            DockerClient::new_with_binary("unused", fake_docker_path(&dir)),
            Arc::clone(&store),
            RuntimeConfig {
                reference_application_observer: None,
                references_policy_path: None,
                repo_root: dir.path().to_path_buf(),
                projects_root: dir.path().join("projects"),
                sessions_root: dir.path().join("sessions"),
                cache_root: dir.path().join("cache"),
                artifact_files_root: dir.path().join("artifacts/files"),
                sidecar_image: "sidecar:latest".to_string(),
                github_api_base_url: None,
                git_binary: None,
                system_skills_root: None,
                system_agents_root: None,
            },
        )
        .await
        .expect("runtime");
        let relay = crate::services::relay_manager::RelayManager::new(Arc::clone(&store));
        (
            Arc::new(AppState {
                runtime,
                store,
                relay,
                shutdown: tokio_util::sync::CancellationToken::new(),
            }),
            dir,
        )
    }

    async fn save_test_project(
        store: &MaiStore,
        project_id: ProjectId,
        maintainer_id: AgentId,
        auto_review_enabled: bool,
    ) {
        let now = Utc::now();
        store
            .insert_agent(
                &mai_protocol::AgentSummary {
                    id: maintainer_id,
                    parent_id: None,
                    name: "Maintainer".to_string(),
                    resource: AgentResourceSnapshot {
                        state: AgentResourceState::Ready,
                        error: None,
                    },
                    runtime: None,
                    last_turn: None,
                    task_id: None,
                    project_id: Some(project_id),
                    role: Some(AgentRole::Planner),
                    profile_id: None,
                    workspace: None,
                    review_run_id: None,
                    model: "mock-model".to_string(),
                    provider_id: "mock".to_string(),
                    provider_name: "Mock".to_string(),
                    reasoning_effort: None,
                    docker_image: "unused".to_string(),
                    container_id: None,
                    created_at: now,
                    updated_at: now,
                    usage: Default::default(),
                },
                None,
            )
            .await
            .expect("save maintainer");
        store
            .insert_project(&mai_protocol::ProjectSummary {
                id: project_id,
                name: "owner/repo".to_string(),
                status: ProjectStatus::Creating,
                owner: "owner".to_string(),
                repo: "repo".to_string(),
                repository_full_name: "owner/repo".to_string(),
                git_account_id: Some("account-1".to_string()),
                repository_id: 42,
                installation_id: 0,
                installation_account: "owner".to_string(),
                branch: "main".to_string(),
                docker_image: "unused".to_string(),
                clone_status: ProjectCloneStatus::Pending,
                maintainer_agent_id: maintainer_id,
                created_at: now,
                updated_at: now,
                last_error: None,
                auto_review_enabled,
                reviewer_extra_prompt: None,
                review_status: Default::default(),
                current_reviewer_agent_ids: Vec::new(),
                max_concurrent_reviews: Default::default(),
                last_review_started_at: None,
                last_review_finished_at: None,
                next_review_at: None,
                last_review_outcome: None,
                review_last_error: None,
            })
            .await
            .expect("save project");
    }

    fn fake_docker_path(dir: &TempDir) -> String {
        let path = dir.path().join("fake-docker.sh");
        std::fs::write(
            &path,
            r#"#!/bin/sh
case "$1" in
  ps)
    exit 0
    ;;
  version)
    echo "test-version"
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        )
        .expect("write fake docker");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&path)
                .expect("fake docker metadata")
                .permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions).expect("chmod fake docker");
        }
        path.to_string_lossy().into_owned()
    }
}

pub(crate) async fn pending_review_checks(
    State(state): State<Arc<AppState>>,
    Path((id, pr, head)): Path<(ProjectId, u64, String)>,
) -> std::result::Result<Json<Vec<mai_protocol::PendingReviewCheck>>, ApiError> {
    Ok(Json(
        state.runtime.pending_review_checks(id, pr, &head).await?,
    ))
}
