use super::*;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

impl AgentRuntime {
    /// 等待 Runtime 进入不可继续的 fail-stop 状态。
    ///
    /// 新 PL 架构把存储故障表达为每个 Thread 的 typed `PersistenceState`，core 会在故障世代内暂停
    /// 该 Thread 的准入；进程级退出信号统一由 [`crate::thread_host`] 的 fatal latch 上报，调用方
    /// 应终止当前 Runtime 并从 durable 状态重新启动。
    pub async fn wait_for_fatal_error(&self) -> RuntimeError {
        thread_host::wait_for_fatal().await
    }

    /// 在信号分支同步关闭新的本地 Review 领取和 GitHub 提交。
    pub fn begin_review_shutdown(&self) {
        self.review_shutdown_token.cancel();
    }

    pub(crate) fn is_review_shutdown_requested(&self) -> bool {
        self.review_shutdown_token.is_cancelled()
    }

    /// 等待全部本地审查消费者及其心跳退出；可与 HTTP 和 relay 排空并行。
    pub async fn drain_review_workers(&self) -> Result<()> {
        self.begin_review_shutdown();
        let projects = self.state.projects.read().await.values().cloned().collect();
        projects::review::worker::shutdown_review_workers(projects).await
    }

    /// 停止审查准入并排空消费者，再关闭驻留 Thread、排空会话持久化 writer。
    ///
    /// Thread 关闭失败或 writer 停止失败都会保留对应 owner/句柄并返回错误，调用方可以重试同一
    /// `shutdown`，不会丢失释放责任。
    pub async fn shutdown(&self) -> Result<()> {
        self.drain_review_workers().await?;
        self.review_discovery_scheduler.shutdown().await?;
        self.review_ci_watch_scheduler.shutdown().await?;

        self.references.shutdown().await;
        let thread_failures = self.agent_registry.shutdown().await;
        if !thread_failures.is_empty() {
            let detail = thread_failures
                .iter()
                .map(|(id, error)| format!("{id}: {error}"))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(RuntimeError::InvalidInput(format!(
                "Thread shutdown left {} owner(s) requiring retry: {detail}",
                thread_failures.len()
            )));
        }

        let session_failures = self.session_history.shutdown().await;
        if !session_failures.is_empty() {
            let detail = session_failures
                .iter()
                .map(|(agent_id, error)| format!("{agent_id}: {error}"))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(RuntimeError::InvalidInput(format!(
                "session store shutdown left {} writer(s) requiring retry: {detail}",
                session_failures.len()
            )));
        }
        Ok(())
    }

    pub async fn new(
        docker: DockerClient,
        store: Arc<MaiStore>,
        config: RuntimeConfig,
    ) -> Result<Arc<Self>> {
        Self::new_with_github_backend(docker, store, config, None).await
    }

    pub async fn new_with_github_backend(
        docker: DockerClient,
        store: Arc<MaiStore>,
        config: RuntimeConfig,
        github_backend: Option<Arc<dyn GithubAppBackend>>,
    ) -> Result<Arc<Self>> {
        let docker = docker.with_snapshot_owner(mai_references::reference_snapshot_owner(&store)?);
        let skills = SkillCatalogService::new_with_system_root(
            &config.repo_root,
            config.system_skills_root.as_ref(),
        );
        let agent_profiles = AgentProfilesManager::new_with_system_root(
            &config.repo_root,
            config.system_agents_root.as_ref(),
        );
        let snapshot = store.load_runtime_snapshot(RECENT_EVENT_LIMIT).await?;
        let mut agents = HashMap::new();
        for persisted in snapshot.agents {
            let summary = persisted.summary;
            let agent = Arc::new(AgentRecord {
                summary: RwLock::new(summary.clone()),
                registration_pending: AtomicBool::new(false),
                container: RwLock::new(None),
                mcp: RwLock::new(None),
                active_mcp_servers: RwLock::new(Vec::new()),
                command_processes: Default::default(),
                review_context: RwLock::new(None),
                skill_catalog: RwLock::new(None),
                system_prompt: persisted.system_prompt,
            });
            agents.insert(summary.id, agent);
        }
        let mut tasks = HashMap::new();
        for persisted in snapshot.tasks {
            let mut summary = persisted.summary;
            let mut agent_count = 0;
            for agent in agents.values() {
                if agent.summary.read().await.task_id == Some(summary.id) {
                    agent_count += 1;
                }
            }
            summary.agent_count = agent_count;
            summary.review_rounds = persisted.reviews.len() as u64;
            let task = Arc::new(TaskRecord {
                summary: RwLock::new(summary.clone()),
                plan: RwLock::new(persisted.plan),
                plan_history: RwLock::new(persisted.plan_history),
                reviews: RwLock::new(persisted.reviews),
                artifacts: RwLock::new(persisted.artifacts),
                workflow_lock: Mutex::new(()),
            });
            tasks.insert(summary.id, task);
        }
        let mut projects = HashMap::new();
        for mut summary in snapshot.projects {
            let project_id = summary.id;
            let project_agents = agents
                .values()
                .filter(|agent| {
                    agent
                        .summary
                        .try_read()
                        .ok()
                        .and_then(|summary| summary.project_id)
                        == Some(project_id)
                })
                .count();
            if project_agents == 0 && summary.status != ProjectStatus::Deleting {
                summary.status = ProjectStatus::Failed;
                summary.clone_status = ProjectCloneStatus::Failed;
                summary.last_error = Some("maintainer agent is missing".to_string());
                store.save_project(&summary).await?;
            }
            projects.insert(summary.id, Arc::new(ProjectRecord::new(summary)));
        }
        let sidecar_image = runtime_sidecar_image(config.sidecar_image);
        let github_api_base_url = config
            .github_api_base_url
            .as_deref()
            .unwrap_or(DEFAULT_GITHUB_API_BASE_URL)
            .to_string();
        let git_binary = config
            .git_binary
            .clone()
            .unwrap_or_else(|| "git".to_string());
        let projects_root = config.projects_root;
        let workspace_manager = projects::workspace::LocalProjectWorkspaceManager::new(
            git_binary.clone(),
            projects_root.clone(),
        );
        let github_http = reqwest::Client::builder()
            .timeout(Duration::from_secs(GITHUB_HTTP_TIMEOUT_SECS))
            .build()?;
        let github_backend = github_backend.unwrap_or_else(|| {
            Arc::new(DirectGithubAppBackend::new(
                Arc::clone(&store),
                github_http.clone(),
                github_api_base_url.clone(),
            ))
        });
        let git_accounts = Arc::new(github::GitAccountService::new(
            Arc::clone(&store),
            github_http.clone(),
            github_api_base_url.clone(),
            Arc::clone(&github_backend),
        ));
        let mai_config = Arc::new(RwLock::new(config::load_or_initialize(&store).await?));
        let sessions_root = config.sessions_root.clone();

        let reference_policy = config
            .references_policy_path
            .as_deref()
            .map(mai_references::load_reference_deployment_policy)
            .transpose()?;
        if reference_policy.is_some() {
            docker.probe_capabilities().await?;
        }
        let reference_catalog =
            mai_references::ReferenceCatalog::new(Arc::clone(&store), reference_policy);
        let references = mai_references::ReferenceApplications::new(
            Arc::clone(&store),
            docker.clone(),
            reference_catalog,
            config.reference_application_observer.clone(),
        );
        references.restore_admission().await?;
        let runtime = Arc::new(Self {
            references,
            self_ref: OnceLock::new(),
            deps: RuntimeDeps {
                docker,
                store: Arc::clone(&store),
                skills,
                agent_profiles,
                github_http,
                github_backend,
                git_accounts,
            },
            state: RuntimeState::new(agents, tasks, projects),
            events: RuntimeEvents::new(
                Arc::clone(&store),
                snapshot.next_sequence,
                snapshot.recent_events,
            ),
            mai_config: Arc::clone(&mai_config),
            agent_registry: agent_registry::AgentRegistry::default(),
            session_history: session_history::SessionHistory::new(sessions_root),
            local_review_attempts: Default::default(),
            review_shutdown_token: Default::default(),
            review_discovery_scheduler:
                projects::review::discovery::ProjectReviewDiscoveryScheduler::new(),
            review_ci_watch_scheduler:
                projects::review::ci_watch::ProjectReviewCiWatchScheduler::new(),
            cache_root: config.cache_root,
            artifact_files_root: config.artifact_files_root,
            sidecar_image,
            github_api_base_url,
            github_get_cache: github::GithubGetCache::default(),
            pull_request_state_refreshes: github::PullRequestStateRefreshCoordinator::default(),
            workspace_manager,
        });
        runtime
            .self_ref
            .set(Arc::downgrade(&runtime))
            .expect("a new runtime has no prior self reference");
        if let Err(error) = crate::turn::sweep_archived_raw(&runtime.artifact_files_root).await {
            tracing::warn!(%error, "命令捕获启动扫尾未完成");
        }
        runtime.start_reference_services().await?;
        // 收据恢复先保护仍被引用的资源；孤儿清理必须在任何审查 worker 启动之前完成。
        let cleaned = runtime.cleanup_orphaned_containers().await?;
        if !cleaned.is_empty() {
            tracing::info!(
                count = cleaned.len(),
                "removed orphaned mai-team containers before review startup"
            );
        }
        runtime.reconcile_project_workspaces().await?;
        runtime.restore_project_repositories().await;
        runtime
            .cleanup_orphan_project_review_repository_views()
            .await;
        runtime.cleanup_orphan_project_review_host_contexts().await;
        let cleanup_runtime = Arc::clone(&runtime);
        projects::review::cleanup::cleanup_project_review_history(&cleanup_runtime).await?;
        tokio::spawn(async move {
            projects::review::cleanup::run_project_review_cleanup_loop(&cleanup_runtime).await;
        });
        let resource_cleanup_runtime = Arc::clone(&runtime);
        tokio::spawn(async move {
            projects::review::cleanup::run_project_review_resource_cleanup_loop(
                &resource_cleanup_runtime,
            )
            .await;
        });
        runtime
            .review_ci_watch_scheduler
            .start(Arc::clone(&runtime))
            .await;
        runtime
            .review_discovery_scheduler
            .start(Arc::clone(&runtime))
            .await;
        runtime.start_enabled_project_review_workers().await;
        Ok(runtime)
    }
}
