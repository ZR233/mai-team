//! 真实 SDK、持久 Run、项目排空和心跳的集成边界。只替换模型响应和外部基础设施。
use std::sync::Arc;

use any_agent::{
    AgentHost, ModelStepLimit, ThreadError,
    context::OpaquePayload,
    control::ProgramTiming,
    model::{
        DynModelSession, ModelError, ModelRequest, ModelSession, ModelStepOutput, ModelToolCall,
        PreparedModelCall,
    },
    thread::{
        TurnInput,
        input::{InputDriverOptions, InputPurpose, ThreadInput},
        interactions::InteractionState,
    },
    tool::{
        ToolOutput,
        opaque::{CallContext, Registration, ToolError},
    },
};
use mai_docker::DockerClient;
use mai_protocol::{
    AgentId, AgentSummary, ProjectReviewJobSource, ProjectReviewJobStatus, ProjectReviewRunStatus,
    ProjectSummary, TurnState,
};
use mai_store::MaiStore;
use serde_json::json;
use tokio::sync::RwLock;
use uuid::Uuid;

use super::*;
use crate::projects::review::{
    ReviewTurnIdentity,
    cycle::ProjectReviewCycleOps,
    job::{NewProjectReviewJob, new_project_review_job},
    runs::FinishReviewRun,
};
use crate::{
    AgentRuntime, RuntimeConfig,
    agent_registry::ResidentAgent,
    state::{AgentRecord, ProjectRecord, ProjectReviewWorker},
};

const WAIT: Duration = Duration::from_secs(10);

struct Probe {
    definition: pl_agent_tool::ToolDefinition,
    cancelled: CancellationToken,
    finish_cleanup: CancellationToken,
    cleaned: CancellationToken,
}

impl pl_agent_tool::Tool for Probe {
    type Input = OpaquePayload;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;

    fn definition(&self) -> &pl_agent_tool::ToolDefinition {
        &self.definition
    }

    async fn execute(
        &self,
        _: OpaquePayload,
        context: CallContext,
    ) -> std::result::Result<ToolOutput, ToolError> {
        // 原生 pending interaction 把探针留在该轮，不靠时间窗口碰撞后台任务。
        let _ = context
            .tasks
            .expect("探针必须是 SDK 托管任务")
            .call_nested(
                "request_user_input".into(),
                OpaquePayload::new(
                    "application/json",
                    1,
                    r#"{"questions":[{"id":"probe","header":"审查","question":"等待停服"}]}"#,
                )
                .unwrap(),
                context.cancellation.clone(),
            )
            .await;
        context.cancellation.cancelled().await;
        self.cancelled.cancel();
        self.finish_cleanup.cancelled().await;
        self.cleaned.cancel();
        Err(ToolError::new(ThreadError::Cancelled))
    }
}

struct RunProbeOnce(bool);
impl ModelSession for RunProbeOnce {
    async fn prepare(
        &mut self,
        request: ModelRequest,
    ) -> std::result::Result<PreparedModelCall, ModelError> {
        let first = !std::mem::replace(&mut self.0, true);
        Ok(PreparedModelCall::new(async move {
            if !first {
                // 禁止测试模型比探针收尾更早结束轮次。
                request.cancellation.cancelled().await;
                return Err(ModelError {
                    context_recovery: None,
                    kind: any_agent::model::ModelFailureKind::Cancelled,
                    details: None,
                    usage: Box::default(),
                    source: None,
                });
            }
            Ok(ModelStepOutput {
                attempt_id: request.attempt_id,
                base_context_revision: request.context.revision,
                tool_calls: vec![ModelToolCall {
                    call_id: "slow-review-tool".into(),
                    tool_id: "run_code".into(),
                    arguments: OpaquePayload::text(
                        r#"{"code":"test cleanup","wakeIntervalMs":-1}"#,
                    ),
                    presentation_contract: None,
                    rejection: None,
                }],
                content: Vec::new(),
                private_context: None,
                usage: Default::default(),
                turn_action: Default::default(),
            })
        }))
    }

    async fn close(&mut self) -> std::result::Result<(), ModelError> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_shutdown_drains_real_sdk_turn_and_tool_before_releasing_lease() {
    for by_input in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let store = Arc::new(MaiStore::open_in_data_dir(root).await.unwrap());
        let runtime = AgentRuntime::new(
            DockerClient::new_with_binary("fixture", "true"),
            store.clone(),
            RuntimeConfig {
                references_policy_path: None,
                reference_application_observer: None,
                repo_root: root.into(),
                projects_root: root.join("projects"),
                sessions_root: root.join("sessions"),
                cache_root: root.join("cache"),
                artifact_files_root: root.join("artifacts"),
                sidecar_image: "fixture".into(),
                github_api_base_url: None,
                git_binary: None,
                system_skills_root: None,
                system_agents_root: None,
            },
        )
        .await
        .unwrap();
        let project: ProjectSummary = serde_json::from_value(json!({
            "id": Uuid::new_v4(), "name": "Review 停服", "status":"ready", "owner":"fixture",
            "repo":"repo", "repository_id":42, "installation_id":0, "installation_account":"fixture",
            "docker_image":"fixture", "clone_status":"ready", "maintainer_agent_id":Uuid::new_v4(),
            "created_at":Utc::now(), "updated_at":Utc::now()
        })).unwrap();
        store.insert_project(&project).await.unwrap();
        let project_id = project.id;
        let project_record = Arc::new(ProjectRecord::new(project));
        runtime
            .state
            .projects
            .write()
            .await
            .insert(project_id, project_record.clone());
        let job = new_project_review_job(NewProjectReviewJob {
            project_id,
            pr: 1,
            head_sha: "old".into(),
            source: ProjectReviewJobSource::Manual,
            delivery_id: None,
            reason: "shutdown fixture".into(),
        });
        store.enqueue_project_review_job(job.clone()).await.unwrap();
        let owner = "review-owner".to_owned();
        let now = Utc::now();
        let claim = store
            .claim_due_project_review_job(
                project_id,
                owner.clone(),
                now,
                now + TimeDelta::seconds(60),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.id, job.id);
        let run_id = Uuid::new_v4();
        let mut active = store
            .begin_claimed_project_review_attempt(job.id, owner.clone(), run_id, now)
            .await
            .unwrap();
        let reviewer = AgentId::new_v4();
        let summary: AgentSummary = serde_json::from_value(json!({
            "id":reviewer, "project_id":project_id, "role":"reviewer", "review_run_id":job.id,
            "name":"Reviewer", "resource":{"state":"ready"}, "provider_id":"fixture",
            "provider_name":"Fixture", "model":"fixture", "created_at":now, "updated_at":now
        }))
        .unwrap();
        store.insert_agent(&summary, None).await.unwrap();
        runtime.state.agents.write().await.insert(
            reviewer,
            Arc::new(AgentRecord {
                summary: RwLock::new(summary),
                registration_pending: false.into(),
                container: Default::default(),
                mcp: Default::default(),
                active_mcp_servers: Default::default(),
                command_processes: Default::default(),
                review_context: Default::default(),
                skill_catalog: Default::default(),
                system_prompt: None,
            }),
        );

        let host = AgentHost::start(
            reviewer.to_string(),
            DynModelSession::new(RunProbeOnce(false)),
        )
        .unwrap();
        let cancelled = CancellationToken::new();
        let finish_cleanup = CancellationToken::new();
        let _release_fixture_on_error = finish_cleanup.clone().drop_guard();
        let cleaned = CancellationToken::new();
        let definition = pl_tool_lua::run_code_definition();
        let reg = Registration::prepare("run_code".into(), definition.clone(), false)
            .unwrap()
            .attach(pl_agent_tool::ToolHandle::new(Probe {
                definition,
                cancelled: cancelled.clone(),
                finish_cleanup: finish_cleanup.clone(),
                cleaned: cleaned.clone(),
            }));
        host.register_tools(vec![
            any_agent::control::register_run_code(reg, |_| {
                Ok(ProgramTiming {
                    wake: any_agent::control::ProgramWake::Disabled,
                    timeout: None,
                })
            })
            .unwrap(),
            any_agent::control::api::register().unwrap(),
            any_agent::control::task_control::register().unwrap(),
            any_agent::control::return_control_now::register().unwrap(),
            any_agent::control::wait::register().unwrap(),
            any_agent::control::request_user_input::register().unwrap(),
        ])
        .await
        .unwrap();
        let storage = Arc::new(runtime.session_history.open(reviewer).await.unwrap());
        storage.attach(&host).await.unwrap();
        let driver = InputDriverOptions {
            max_model_steps: ModelStepLimit::Unlimited,
        };
        let resident_host = host.clone();
        runtime
            .agent_registry
            .get_or_start(reviewer, async move {
                Ok(ResidentAgent {
                    handle: resident_host,
                    input_driver: driver,
                    storage: Some(storage),
                })
            })
            .await
            .unwrap();

        active.status = ProjectReviewJobStatus::Running;
        active.reviewer_agent_id = Some(reviewer);
        assert!(
            store
                .save_claimed_project_review_job(active, owner.clone())
                .await
                .unwrap()
        );
        let direct = if by_input {
            host.submit_input(
                ThreadInput {
                    id: "review-input".into(),
                    purpose: InputPurpose::Queued,
                    payload: OpaquePayload::text("Review PR"),
                    context: vec![],
                },
                Some(driver),
            )
            .await
            .unwrap();
            store
                .bind_active_project_review_run_input(
                    project_id,
                    run_id,
                    reviewer,
                    "review-input".into(),
                )
                .await
                .unwrap();
            None
        } else {
            store
                .bind_active_project_review_run_turn(
                    project_id,
                    run_id,
                    reviewer,
                    "review-turn".into(),
                )
                .await
                .unwrap();
            let host = host.clone();
            Some(tokio::spawn(async move {
                host.run_turn(TurnInput {
                    turn_id: "review-turn".into(),
                    attempt_prefix: "review-attempt".into(),
                    content: vec![],
                    max_model_steps: ModelStepLimit::Unlimited,
                    cancellation: CancellationToken::new(),
                })
                .await
            }))
        };
        let identity = if by_input {
            ReviewTurnIdentity::Input("review-input".into())
        } else {
            ReviewTurnIdentity::Turn("review-turn".into())
        };
        let mut snapshots = host.subscribe();
        tokio::time::timeout(WAIT, async {
            while let Some(snapshot) = snapshots.next().await {
                if snapshot
                    .interactions
                    .values()
                    .any(|interaction| interaction.state == InteractionState::Pending)
                {
                    let turn_id = snapshot
                        .execution
                        .as_ref()
                        .and_then(|execution| execution.turn_id.as_deref())
                        .expect("交互必须仍由真实 execution 持有");
                    assert!(snapshot.turns.iter().any(|turn| {
                        turn.turn_id == turn_id
                            && match &identity {
                                ReviewTurnIdentity::Input(id) => turn.input_id.as_ref() == Some(id),
                                ReviewTurnIdentity::Turn(id) => &turn.turn_id == id,
                            }
                    }));
                    return;
                }
            }
            panic!("未观测到真实 SDK 交互");
        })
        .await
        .expect("真实 SDK 工具进入待回答状态");
        // 探针尚未收到取消，退场必须由下面的产品停服边界触发。
        assert!(!cancelled.is_cancelled());

        let worker_token = runtime.review_shutdown_token.child_token();
        let context = ProjectReviewTaskContext {
            ops: runtime.clone(),
            project_id,
            cancellation_token: worker_token.clone(),
        };
        let st = store.clone();
        let job_id = job.id;
        let expected_owner = owner.clone();
        // 装配阶段已由夹具完成；生产心跳、等待、取消、SQLite 归档和项目 JoinHandle 均真实执行。
        let task = tokio::spawn(async move {
            let runtime = &context.ops;
            with_review_heartbeat(
                &context,
                job_id,
                claim.lease_expires_at,
                owner.clone(),
                |cancel| async move {
                    match ProjectReviewCycleOps::wait_agent_turn(
                        runtime, reviewer, &identity, &cancel,
                    )
                    .await
                    {
                        Err(RuntimeError::TurnCancelled) => {}
                        Err(error) => return Err(error),
                        Ok(_) => panic!("夹具轮只能由停服取消"),
                    }
                    ProjectReviewCycleOps::finish_project_review_run(
                        runtime,
                        FinishReviewRun {
                            run_id,
                            project_id,
                            reviewer_agent_id: Some(reviewer),
                            status: ProjectReviewRunStatus::Interrupted,
                            outcome: None,
                            review_event: None,
                            pr: Some(1),
                            summary_text: None,
                            error: None,
                            failure: None,
                        },
                    )
                    .await?;
                    let mut archived = st
                        .load_project_review_job(project_id, job_id)
                        .await?
                        .unwrap();
                    archived.status = ProjectReviewJobStatus::RetryWaiting;
                    archived.active_run_id = None;
                    archived.lease_owner = None;
                    archived.lease_expires_at = None;
                    archived.next_attempt_at = Some(Utc::now() + TimeDelta::hours(1));
                    archived.updated_at = Utc::now();
                    assert!(st.save_claimed_project_review_job(archived, owner).await?);
                    Ok(true)
                },
            )
            .await?;
            Ok(())
        });
        *project_record.review_worker.lock().await = Some(ProjectReviewWorker {
            cancellation_token: worker_token,
            pool_task: task,
            relay_selector_abort_handle: None,
        });
        let drain = tokio::spawn({
            let runtime = runtime.clone();
            async move { runtime.drain_review_workers().await }
        });
        tokio::time::timeout(WAIT, cancelled.cancelled())
            .await
            .expect("停服须真实送达 SDK 托管工具");
        assert!(!drain.is_finished());
        assert!(!cleaned.is_cancelled());
        let still_owned = store
            .load_project_review_job(project_id, job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (still_owned.lease_owner, still_owned.active_run_id),
            (Some(expected_owner.clone()), Some(run_id))
        );
        assert!(
            store
                .load_project_review_run(project_id, run_id)
                .await
                .unwrap()
                .unwrap()
                .summary
                .finished_at
                .is_none()
        );

        finish_cleanup.cancel();
        tokio::time::timeout(WAIT, drain)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(cleaned.is_cancelled());
        assert!(project_record.review_worker.lock().await.is_none());
        assert!(
            host.snapshot()
                .tasks
                .values()
                .all(|task| task.status.is_terminal())
        );
        assert!(host.snapshot().execution.is_none());
        let run = store
            .load_project_review_run(project_id, run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.summary.status, ProjectReviewRunStatus::Interrupted);
        assert!(matches!(
            run.history.unwrap().turn.state,
            TurnState::Cancelled(_)
        ));
        let finished = store
            .load_project_review_job(project_id, job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                finished.status,
                finished.lease_owner,
                finished.active_run_id
            ),
            (ProjectReviewJobStatus::RetryWaiting, None, None)
        );
        assert!(
            !store
                .heartbeat_project_review_job(
                    job_id,
                    expected_owner,
                    Utc::now(),
                    Utc::now() + TimeDelta::seconds(60)
                )
                .await
                .unwrap()
        );
        if let Some(turn) = direct {
            assert!(matches!(turn.await.unwrap(), Err(ThreadError::Cancelled)));
        }
        runtime.shutdown().await.unwrap();
    }
}
