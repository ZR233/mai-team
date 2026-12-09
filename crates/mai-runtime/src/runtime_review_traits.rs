use super::*;

impl projects::review::runs::ReviewRunSnapshotSource for AgentRuntime {
    async fn snapshot(
        &self,
        reviewer_agent_id: AgentId,
        identity: Option<&projects::review::ReviewTurnIdentity>,
    ) -> Result<projects::review::runs::ReviewRunSnapshot> {
        if let Some(resident) = self.resident_thread(reviewer_agent_id) {
            crate::session_history::flush_resident_history(&resident).await?;
        }
        let reader = self.session_history.read(reviewer_agent_id).await?;
        projects::review::history::snapshot(&reader, identity).await
    }
}

impl projects::review::state::ProjectReviewStateOps for AgentRuntime {
    fn project(
        &self,
        project_id: ProjectId,
    ) -> impl std::future::Future<Output = Result<Arc<ProjectRecord>>> + Send {
        AgentRuntime::project(self, project_id)
    }

    async fn save_project(&self, project: ProjectSummary) -> Result<()> {
        self.deps.store.save_project(&project).await?;
        Ok(())
    }

    async fn publish_project_updated(&self, project: ProjectSummary) {
        self.events
            .publish(MaiProductEventKind::ProjectUpdated { project })
            .await;
    }
}

impl projects::review::cleanup::ProjectReviewCleanupOps for Arc<AgentRuntime> {
    async fn retention_config(&self) -> MaiRetentionConfig {
        self.mai_config.read().await.retention.clone()
    }

    async fn prune_retired_agent_sessions_before(
        &self,
        cutoff: DateTime<Utc>,
        batch_size: usize,
    ) -> Result<usize> {
        let ids = self
            .deps
            .store
            .expired_agent_sessions(cutoff, batch_size)
            .await?;
        for id in &ids {
            if self.resident_thread(*id).is_some() {
                return Err(RuntimeError::InvalidInput(format!(
                    "retired Agent `{id}` still has a resident Thread"
                )));
            }
            self.session_history.delete(*id).await.map_err(|error| {
                RuntimeError::InvalidInput(format!(
                    "could not delete PL session for retired Agent `{id}`: {error}"
                ))
            })?;
            self.deps
                .store
                .complete_agent_session_retirement(*id)
                .await?;
        }
        Ok(ids.len())
    }

    async fn prune_project_review_jobs_before(
        &self,
        cutoff: DateTime<Utc>,
        batch_size: usize,
    ) -> Result<usize> {
        Ok(self
            .deps
            .store
            .prune_project_review_jobs_before_batch(cutoff, Utc::now(), batch_size)
            .await?)
    }

    async fn prune_orphan_project_review_runs_before(
        &self,
        cutoff: DateTime<Utc>,
        batch_size: usize,
    ) -> Result<usize> {
        Ok(self
            .deps
            .store
            .prune_orphan_project_review_runs_before_batch(cutoff, batch_size)
            .await?)
    }

    async fn prune_product_events_before(
        &self,
        cutoff: DateTime<Utc>,
        batch_size: usize,
    ) -> Result<usize> {
        Ok(self
            .deps
            .store
            .prune_product_events_before_batch(cutoff, batch_size)
            .await?)
    }

    async fn prune_product_events_to_limit(
        &self,
        limit: usize,
        batch_size: usize,
    ) -> Result<usize> {
        Ok(self
            .deps
            .store
            .prune_product_events_to_limit_batch(limit, batch_size)
            .await?)
    }

    async fn prune_agent_logs_before(
        &self,
        cutoff: DateTime<Utc>,
        batch_size: usize,
    ) -> Result<usize> {
        Ok(self
            .deps
            .store
            .prune_agent_logs_before_batch(cutoff, batch_size)
            .await?)
    }

    async fn prune_tool_traces_before(
        &self,
        cutoff: DateTime<Utc>,
        batch_size: usize,
    ) -> Result<usize> {
        Ok(self
            .deps
            .store
            .prune_tool_traces_before_batch(cutoff, batch_size)
            .await?)
    }

    async fn cleanup_tool_output_namespaces(
        &self,
        cutoff: std::time::SystemTime,
        batch_size: usize,
    ) -> Result<usize> {
        AgentRuntime::cleanup_tool_output_namespaces(self.as_ref(), cutoff, batch_size).await
    }

    async fn retain_events_since(&self, cutoff: DateTime<Utc>) {
        self.events.retain_since(cutoff).await;
    }

    async fn reconcile_project_volumes(&self) -> Result<()> {
        let projects = AgentRuntime::list_projects(self.as_ref()).await;
        let agents = AgentRuntime::list_agents(self.as_ref()).await;
        let _ = projects::workspace::docker_reconcile::reconcile_project_volumes(
            &self.deps.docker,
            &projects,
            &agents,
        )
        .await?;
        Ok(())
    }

    async fn claim_due_project_review_cleanup_task(
        &self,
        owner: String,
        now: DateTime<Utc>,
        lease_expires_at: DateTime<Utc>,
    ) -> Result<Option<mai_store::ProjectReviewCleanupTask>> {
        Ok(self
            .deps
            .store
            .claim_due_project_review_cleanup_task(owner, now, lease_expires_at)
            .await?)
    }

    async fn execute_project_review_cleanup_task(
        &self,
        task: mai_store::ProjectReviewCleanupTask,
    ) -> Result<()> {
        match task.resource_kind {
            mai_store::ProjectReviewCleanupResourceKind::ReviewerAgent => {
                let agent_id = Uuid::parse_str(&task.resource_id).map_err(|error| {
                    RuntimeError::InvalidInput(format!(
                        "invalid cleanup reviewer agent id {}: {error}",
                        task.resource_id
                    ))
                })?;
                match AgentRuntime::delete_agent(self.as_ref(), agent_id).await {
                    Ok(()) | Err(RuntimeError::AgentNotFound(_)) => Ok(()),
                    Err(error) => Err(error),
                }
            }
            mai_store::ProjectReviewCleanupResourceKind::ReviewContext => {
                let run_id = Uuid::parse_str(&task.resource_id).map_err(|error| {
                    RuntimeError::InvalidInput(format!(
                        "invalid cleanup review run id {}: {error}",
                        task.resource_id
                    ))
                })?;
                self.cleanup_project_review_context_by_run_id(task.project_id, run_id)
                    .await
            }
            mai_store::ProjectReviewCleanupResourceKind::ToolOutputNamespace => {
                let agent_id = Uuid::parse_str(&task.resource_id).map_err(|error| {
                    RuntimeError::InvalidInput(format!(
                        "invalid cleanup tool-output agent id {}: {error}",
                        task.resource_id
                    ))
                })?;
                self.cleanup_agent_tool_output_namespace(agent_id).await
            }
        }
    }

    async fn complete_project_review_cleanup_task(
        &self,
        task_id: String,
        owner: String,
        finished_at: DateTime<Utc>,
    ) -> Result<bool> {
        Ok(self
            .deps
            .store
            .complete_project_review_cleanup_task(task_id, owner, finished_at)
            .await?)
    }

    async fn retry_project_review_cleanup_task(
        &self,
        task_id: String,
        owner: String,
        next_attempt_at: DateTime<Utc>,
        error: String,
    ) -> Result<bool> {
        Ok(self
            .deps
            .store
            .retry_project_review_cleanup_task(task_id, owner, next_attempt_at, error)
            .await?)
    }
}

impl projects::review::target::ProjectReviewTargetOps for Arc<AgentRuntime> {
    async fn project_summary(&self, project_id: ProjectId) -> Result<ProjectSummary> {
        let project = AgentRuntime::project(self.as_ref(), project_id).await?;
        Ok(project.summary.read().await.clone())
    }

    async fn github_api_get_json(&self, project_id: ProjectId, path: String) -> Result<Value> {
        let token = self.project_git_token_details(project_id).await?;
        self.project_github_api_get(token.as_ref(), &path).await
    }
}

impl projects::review::reviewer::ProjectReviewerAgentOps for Arc<AgentRuntime> {
    async fn agent_summary(&self, agent_id: AgentId) -> Result<AgentSummary> {
        let agent = AgentRuntime::agent(self.as_ref(), agent_id).await?;
        Ok(agent.summary.read().await.clone())
    }

    async fn agent_system_prompt(&self, agent_id: AgentId) -> Result<Option<String>> {
        let agent = AgentRuntime::agent(self.as_ref(), agent_id).await?;
        Ok(agent.system_prompt.clone())
    }

    async fn reviewer_model(&self) -> Result<AgentModelPreference> {
        self.resolve_role_agent_model(AgentRole::Reviewer).await
    }

    fn project_reviewer_agents(
        &self,
        project_id: ProjectId,
    ) -> impl std::future::Future<Output = Vec<AgentSummary>> + Send {
        AgentRuntime::project_auto_reviewer_agents(self.as_ref(), project_id)
    }

    async fn sync_project_repository_for_review(
        &self,
        project_id: ProjectId,
        target: projects::review::target::ResolvedProjectReviewTarget,
    ) -> Result<projects::workspace::ProjectRepositoryRevision> {
        AgentRuntime::sync_project_repository(
            self.as_ref(),
            project_id,
            projects::workspace::ProjectRepositorySyncTarget::Review(
                projects::workspace::ProjectRepositoryReviewTarget {
                    pr: target.pr,
                    head_sha: target.head_sha,
                },
            ),
        )
        .await
    }

    fn create_project_review_context(
        &self,
        project_id: ProjectId,
        run_id: Uuid,
        target: projects::review::target::ResolvedProjectReviewTarget,
        project_revision: projects::workspace::ProjectRepositoryRevision,
    ) -> impl std::future::Future<
        Output = Result<Arc<projects::review::context::ProjectReviewContext>>,
    > + Send {
        AgentRuntime::prepare_project_review_context(
            self.as_ref(),
            project_id,
            run_id,
            target,
            project_revision,
        )
    }

    fn create_agent_with_container_source(
        &self,
        request: CreateAgentRequest,
        source: agents::ContainerSource,
        task_id: Option<TaskId>,
        project_id: Option<ProjectId>,
        role: Option<AgentRole>,
    ) -> impl std::future::Future<Output = Result<AgentSummary>> + Send {
        AgentRuntime::create_agent_with_container_source(
            self, request, source, task_id, project_id, role,
        )
    }

    async fn attach_project_review_context(
        &self,
        agent_id: AgentId,
        context: Arc<projects::review::context::ProjectReviewContext>,
    ) -> Result<()> {
        let agent = AgentRuntime::agent(self.as_ref(), agent_id).await?;
        let summary = agent.summary.read().await;
        if summary.role != Some(AgentRole::Reviewer) {
            return Err(RuntimeError::InvalidInput(format!(
                "project review context cannot be attached to non-reviewer agent `{agent_id}`"
            )));
        }
        drop(summary);
        *agent.review_context.write().await = Some(context);
        Ok(())
    }

    async fn rebuild_project_review_context(
        &self,
        job_id: Uuid,
        reviewer_id: AgentId,
        request: projects::review::target::ProjectReviewRequest,
    ) -> Result<Arc<projects::review::context::ProjectReviewContext>> {
        let head_sha = request.head_sha_hint.ok_or_else(|| {
            RuntimeError::InvalidInput(format!(
                "review resume requires the job head for PR #{}",
                request.pr
            ))
        })?;
        let agent = AgentRuntime::agent(self.as_ref(), reviewer_id).await?;
        let project_id = agent.summary.read().await.project_id.ok_or_else(|| {
            RuntimeError::InvalidInput(format!("reviewer `{reviewer_id}` has no project"))
        })?;
        self.restore_project_review_context_from_snapshot(
            job_id,
            project_id,
            projects::review::target::ResolvedProjectReviewTarget {
                pr: request.pr,
                head_sha,
            },
            reviewer_id,
        )
        .await
    }

    async fn attached_project_review_context(
        &self,
        agent_id: AgentId,
    ) -> Result<Option<Arc<projects::review::context::ProjectReviewContext>>> {
        let agent = AgentRuntime::agent(self.as_ref(), agent_id).await?;
        Ok(agent.review_context.read().await.clone())
    }

    async fn ensure_project_reviewer_thread(&self, agent_id: AgentId) -> Result<()> {
        self.ensure_thread(agent_id).await.map(|_| ())
    }

    async fn ensure_project_reviewer_container(
        &self,
        agent_id: AgentId,
        context: Arc<projects::review::context::ProjectReviewContext>,
    ) -> Result<()> {
        let agent = AgentRuntime::agent(self.as_ref(), agent_id).await?;
        let project_id = agent.summary.read().await.project_id.ok_or_else(|| {
            RuntimeError::InvalidInput("project reviewer is not attached to a project".to_string())
        })?;
        let source = self
            .agent_container_source_for_project(
                agent_id,
                Some(project_id),
                agents::ContainerSource::ProjectReviewWorkspace { context },
            )
            .await?;
        agents::ensure_agent_container_with_source(self.as_ref(), &agent, &source)
            .await
            .map(|_| ())
    }

    async fn delete_project_review_context(
        &self,
        project_id: ProjectId,
        context: Arc<projects::review::context::ProjectReviewContext>,
    ) -> Result<()> {
        AgentRuntime::cleanup_project_review_context(self.as_ref(), project_id, &context).await
    }

    fn delete_agent(
        &self,
        agent_id: AgentId,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        AgentRuntime::delete_agent(self.as_ref(), agent_id)
    }

    fn start_agent_turn(
        &self,
        agent_id: AgentId,
        message: String,
        skill_mentions: Vec<String>,
    ) -> impl std::future::Future<Output = Result<mai_protocol::InputId>> + Send {
        AgentRuntime::send_message(self, agent_id, message, skill_mentions)
    }

    async fn last_turn_response(
        &self,
        agent_id: AgentId,
        identity: &projects::review::ReviewTurnIdentity,
    ) -> Result<Option<String>> {
        Ok(self
            .completed_thread_turn_by_identity(agent_id, identity)
            .await?
            .and_then(|history| last_final_text(&history.items)))
    }
}

/// 返回一条已提交 Turn history 中最后一条 Final 文本。
fn last_final_text(items: &[mai_protocol::ThreadItem]) -> Option<String> {
    items.iter().rev().find_map(|item| {
        let text = item.text()?;
        (text.channel() == mai_protocol::ThreadTextChannel::Final).then(|| text.text().to_string())
    })
}

impl projects::review::selector::ProjectReviewSelectorOps for Arc<AgentRuntime> {
    fn admit_project_review_discovery(
        &self,
        project_id: ProjectId,
        input: projects::review::selector::ProjectReviewDiscoveryAdmissionInput,
    ) -> impl std::future::Future<
        Output = Result<projects::review::selector::ProjectReviewDiscoveryAdmissionResult>,
    > + Send {
        AgentRuntime::admit_project_review_discovery(self, project_id, input)
    }
}

impl projects::review::discovery::ProjectReviewDiscoveryOps for Arc<AgentRuntime> {
    async fn project_review_discovery_project_ids(&self) -> Vec<ProjectId> {
        let projects = self.state.projects.read().await;
        projects.keys().copied().collect()
    }

    async fn project_review_discovery_enabled(&self, project_id: ProjectId) -> Result<bool> {
        let project = AgentRuntime::project(self.as_ref(), project_id).await?;
        let summary = project.summary.read().await.clone();
        if !summary.auto_review_enabled
            || summary.status != ProjectStatus::Ready
            || summary.clone_status != ProjectCloneStatus::Ready
        {
            return Ok(false);
        }
        let Some(account_id) = summary.git_account_id else {
            return Ok(false);
        };
        let provider = self.deps.git_accounts.summary(&account_id).await?.provider;
        Ok(matches!(
            provider,
            GitProvider::Github | GitProvider::GithubAppRelay
        ))
    }

    fn run_project_review_discovery(
        &self,
        project_id: ProjectId,
        cancellation_token: CancellationToken,
    ) -> impl std::future::Future<
        Output = Result<projects::review::selector::ProjectReviewSelectorRunResult>,
    > + Send {
        projects::review::selector::run_project_review_selector(
            self,
            project_id,
            cancellation_token,
        )
    }

    async fn project_review_discovery_snapshot(
        &self,
        project_id: ProjectId,
    ) -> Result<ProjectReviewDiscoverySnapshot> {
        let project = self.project(project_id).await?;
        Ok(project.review_discovery.read().await.clone())
    }

    async fn update_project_review_discovery_snapshot(
        &self,
        project_id: ProjectId,
        snapshot: ProjectReviewDiscoverySnapshot,
    ) -> Result<()> {
        let project = self.project(project_id).await?;
        *project.review_discovery.write().await = snapshot;
        self.events
            .publish(MaiProductEventKind::ProjectReviewDiscoveryUpdated { project_id })
            .await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use mai_protocol::{ThreadContentLifecycle, ThreadTextItem};
    use mai_protocol::{ThreadItem, ThreadItemState, ThreadTextChannel};
    use pretty_assertions::assert_eq;

    use super::last_final_text;

    #[test]
    fn final_response_uses_last_final_text_channel() {
        let items = vec![
            text_item("user", ThreadTextChannel::User, "question"),
            text_item("final-1", ThreadTextChannel::Final, "first"),
            text_item("commentary", ThreadTextChannel::Commentary, "working"),
            text_item("final-2", ThreadTextChannel::Final, "second"),
        ];

        assert_eq!(Some("second".to_string()), last_final_text(&items));
    }

    fn text_item(id: &str, channel: ThreadTextChannel, text: &str) -> ThreadItem {
        ThreadItem::new(
            id.to_string(),
            "reviewer".to_string(),
            "turn".to_string(),
            0,
            0,
            0,
            0,
            ThreadItemState::Text(ThreadTextItem::new(
                channel,
                text.to_string(),
                Vec::new(),
                ThreadContentLifecycle::completed(0),
            )),
        )
    }
}

impl projects::review::cycle::ProjectReviewCycleOps for Arc<AgentRuntime> {
    #[cfg(test)]
    async fn set_project_review_state(
        &self,
        project_id: ProjectId,
        status: ProjectReviewStatus,
        update: ReviewStateUpdate,
    ) -> Result<ProjectSummary> {
        AgentRuntime::set_project_review_state(self.as_ref(), project_id, status, update).await
    }

    async fn save_project_review_run_status(&self, summary: ProjectReviewRunSummary) -> Result<()> {
        projects::review::runs::save_project_review_run_status(&self.deps.store, summary, None)
            .await
    }

    async fn load_project_review_run(
        &self,
        project_id: ProjectId,
        run_id: Uuid,
    ) -> Result<Option<ProjectReviewRunDetail>> {
        Ok(self
            .deps
            .store
            .load_project_review_run(project_id, run_id)
            .await?)
    }

    async fn bind_project_review_run_input(
        &self,
        project_id: ProjectId,
        run_id: Uuid,
        reviewer_agent_id: AgentId,
        input_id: mai_protocol::InputId,
    ) -> Result<()> {
        projects::review::runs::bind_project_review_run_input(
            &self.deps.store,
            project_id,
            run_id,
            reviewer_agent_id,
            input_id,
        )
        .await
    }

    async fn bind_project_review_run_turn(
        &self,
        project_id: ProjectId,
        run_id: Uuid,
        reviewer_agent_id: AgentId,
        turn_id: mai_protocol::TurnId,
    ) -> Result<()> {
        projects::review::runs::bind_project_review_run_turn(
            &self.deps.store,
            project_id,
            run_id,
            reviewer_agent_id,
            turn_id,
        )
        .await
    }

    async fn finish_project_review_run(&self, request: FinishReviewRun) -> Result<()> {
        projects::review::runs::finish_project_review_run(&self.deps.store, self.as_ref(), request)
            .await
    }

    #[cfg(test)]
    fn prepare_project_reviewer(
        &self,
        project_id: ProjectId,
        run_id: Uuid,
        request: projects::review::target::ProjectReviewRequest,
    ) -> impl std::future::Future<
        Output = Result<projects::review::reviewer::PreparedProjectReviewer>,
    > + Send {
        projects::review::reviewer::prepare_project_reviewer(self, project_id, run_id, request)
    }

    fn project_reviewer_initial_message(
        &self,
        project_id: ProjectId,
        reviewer_id: AgentId,
        target: projects::review::target::ResolvedProjectReviewTarget,
        project_revision: projects::workspace::ProjectRepositoryRevision,
    ) -> impl std::future::Future<Output = Result<String>> + Send {
        projects::review::reviewer::project_reviewer_initial_message(
            self,
            project_id,
            reviewer_id,
            target,
            project_revision,
        )
    }

    fn start_reviewer_turn(
        &self,
        reviewer_id: AgentId,
        message: String,
    ) -> impl std::future::Future<Output = Result<mai_protocol::InputId>> + Send {
        projects::review::reviewer::start_reviewer_turn(self, reviewer_id, message)
    }

    fn wait_agent_turn(
        &self,
        agent_id: AgentId,
        identity: &projects::review::ReviewTurnIdentity,
        cancellation_token: &CancellationToken,
    ) -> impl std::future::Future<Output = Result<crate::runtime_agent_api::ThreadWaitOutcome>> + Send
    {
        AgentRuntime::wait_agent_turn(self.as_ref(), agent_id, identity, cancellation_token)
    }

    async fn cancel_reviewer_turn(&self, reviewer_id: AgentId, turn_id: TurnId) -> Result<()> {
        AgentRuntime::cancel_agent_turn(self, reviewer_id, turn_id).await?;
        self.wait_thread_settled(reviewer_id, None).await?;
        Ok(())
    }

    fn reviewer_final_response(
        &self,
        reviewer_id: AgentId,
        identity: &projects::review::ReviewTurnIdentity,
    ) -> impl std::future::Future<Output = Result<String>> + Send {
        projects::review::reviewer::last_turn_response(self, reviewer_id, identity)
    }

    async fn reviewer_target_is_stale(&self, reviewer_id: AgentId) -> Result<bool> {
        let agent = AgentRuntime::agent(self.as_ref(), reviewer_id).await?;
        Ok(agent
            .review_context
            .read()
            .await
            .as_ref()
            .is_some_and(|context| context.target_is_stale()))
    }

    #[cfg(test)]
    fn delete_agent(
        &self,
        agent_id: AgentId,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        AgentRuntime::delete_agent(self.as_ref(), agent_id)
    }
}

impl projects::review::job_attempt::ProjectReviewJobAttemptOps for Arc<AgentRuntime> {
    async fn saved_project_reviewer_recovery(
        &self,
        reviewer_id: AgentId,
        job: &mai_protocol::ProjectReviewJobSummary,
    ) -> Result<projects::review::job_attempt::ReviewerRecovery> {
        let reader = self
            .session_history
            .read(reviewer_id)
            .await
            .map_err(RuntimeError::from)?;
        let state = reader
            .load_state()
            .await
            .map_err(RuntimeError::from)?;
        let Some(state) = state.as_ref() else {
            return Ok(projects::review::job_attempt::ReviewerRecovery::None);
        };
        let Some(recovery) = mai_sessions::SavedRecovery::from_state(state) else {
            return Ok(projects::review::job_attempt::ReviewerRecovery::None);
        };
        let attempts = self
            .deps
            .store
            .load_project_review_job_attempts(job.id, job.attempt_count)
            .await
            .map_err(RuntimeError::from)?;
        // 共享 reviewer agent 的旧 checkpoint 不得被当前 Job 接管。
        let ownership = projects::review::job_attempt::recovery_ownership(
            job,
            reviewer_id,
            &attempts,
            state,
            &recovery,
        );
        if matches!(
            ownership,
            projects::review::job_attempt::ReviewerRecovery::Foreign { .. }
        ) {
            tracing::warn!(
                %reviewer_id,
                job_id = %job.id,
                source_turn_id = ?recovery.point.source_turn_id,
                "恢复点归属不明或属于其他 Job，禁止在其上重发任务"
            );
        }
        Ok(ownership)
    }

    async fn resume_project_reviewer_turn(
        &self,
        reviewer_id: AgentId,
        recovery: mai_sessions::SavedRecovery,
    ) -> Result<Option<mai_protocol::TurnId>> {
        let resident = self.ensure_thread(reviewer_id).await?;
        Ok(self
            .resume_saved_execution(reviewer_id, &resident, &recovery)
            .await?
            .map(|operation| operation.turn_id))
    }

    async fn load_project_review_job(
        &self,
        project_id: ProjectId,
        job_id: Uuid,
    ) -> Result<Option<ProjectReviewJobSummary>> {
        Ok(self
            .deps
            .store
            .load_project_review_job(project_id, job_id)
            .await?)
    }

    async fn save_claimed_project_review_job(
        &self,
        job: ProjectReviewJobSummary,
        owner: String,
    ) -> Result<bool> {
        Ok(self
            .deps
            .store
            .save_claimed_project_review_job(job, owner)
            .await?)
    }

    async fn begin_claimed_project_review_attempt(
        &self,
        job_id: Uuid,
        owner: String,
        run_id: Uuid,
        started_at: DateTime<Utc>,
    ) -> Result<ProjectReviewJobSummary> {
        Ok(self
            .deps
            .store
            .begin_claimed_project_review_attempt(job_id, owner, run_id, started_at)
            .await?)
    }

    fn resume_project_reviewer(
        &self,
        job: ProjectReviewJobSummary,
        reviewer_id: AgentId,
    ) -> impl std::future::Future<
        Output = Result<projects::review::reviewer::PreparedProjectReviewer>,
    > + Send {
        projects::review::reviewer::resume_project_reviewer(
            self,
            job.project_id,
            job.id,
            reviewer_id,
            projects::review::target::ProjectReviewRequest {
                pr: job.pr,
                head_sha_hint: Some(job.head_sha),
            },
        )
    }

    async fn prepare_project_reviewer_image(
        &self,
        project_id: ProjectId,
    ) -> Result<projects::review::reviewer::PreparedProjectReviewerImage> {
        const IMAGE_REFRESH_TIMEOUT: Duration = Duration::from_secs(15 * 60);
        let project = AgentRuntime::project(self.as_ref(), project_id).await?;
        let project = project.summary.read().await.clone();
        let maintainer = AgentRuntime::agent(self.as_ref(), project.maintainer_agent_id).await?;
        let maintainer = maintainer.summary.read().await.clone();
        let outcome = self
            .deps
            .docker
            .refresh_floating_latest_image(&maintainer.docker_image, IMAGE_REFRESH_TIMEOUT)
            .await?;
        let (docker_image, environment_warning) = match outcome {
            mai_docker::ImageRefreshOutcome::NotRequired { image } => {
                tracing::debug!(project_id = %project_id, image, "reviewer image refresh not required");
                (image, None)
            }
            mai_docker::ImageRefreshOutcome::UpToDate {
                image,
                image_id,
                elapsed,
            } => {
                tracing::info!(
                    project_id = %project_id,
                    image,
                    image_id,
                    elapsed_ms = elapsed.as_millis(),
                    "reviewer latest image is up to date"
                );
                (image, None)
            }
            mai_docker::ImageRefreshOutcome::Updated {
                image,
                previous_image_id,
                image_id,
                elapsed,
            } => {
                tracing::info!(
                    project_id = %project_id,
                    image,
                    previous_image_id,
                    image_id,
                    elapsed_ms = elapsed.as_millis(),
                    "reviewer latest image was updated"
                );
                (image, None)
            }
            mai_docker::ImageRefreshOutcome::CachedFallback {
                image,
                image_id,
                elapsed,
                error,
            } => {
                let message = sanitize_review_environment_warning(&error);
                tracing::warn!(
                    project_id = %project_id,
                    image,
                    image_id,
                    elapsed_ms = elapsed.as_millis(),
                    error = message,
                    "reviewer latest image refresh failed; using cached image"
                );
                let cached_image_id = image_id.clone();
                (
                    cached_image_id.clone(),
                    Some(ProjectReviewEnvironmentWarning {
                        code: "latest_image_refresh_failed".to_string(),
                        image,
                        cached_image_id,
                        message,
                        observed_at: now(),
                    }),
                )
            }
        };
        Ok(projects::review::reviewer::PreparedProjectReviewerImage {
            docker_image,
            environment_warning,
        })
    }

    fn prepare_project_reviewer_with_image(
        &self,
        project_id: ProjectId,
        run_id: Uuid,
        request: projects::review::target::ProjectReviewRequest,
        docker_image: String,
    ) -> impl std::future::Future<
        Output = Result<projects::review::reviewer::PreparedProjectReviewer>,
    > + Send {
        projects::review::reviewer::prepare_project_reviewer_with_image(
            self,
            project_id,
            run_id,
            request,
            docker_image,
        )
    }

    async fn cleanup_timed_out_review_preparation(&self, project_id: ProjectId) -> Result<()> {
        for reviewer in self.project_auto_reviewer_agents(project_id).await {
            AgentRuntime::delete_agent(self.as_ref(), reviewer.id).await?;
        }
        Ok(())
    }

    async fn refresh_project_review_job_projection(&self, job: ProjectReviewJobSummary) {
        projects::review::job_worker::refresh_project_review_job_projection(
            self,
            job.project_id,
            &job,
            None,
            None,
        )
        .await;
    }
}

fn sanitize_review_environment_warning(error: &str) -> String {
    const MAX_WARNING_CHARS: usize = 512;
    let mut redact_next = false;
    let compact = error
        .split_whitespace()
        .map(|word| {
            if redact_next {
                redact_next = false;
                return "[redacted]".to_string();
            }
            let lowercase = word.to_ascii_lowercase();
            if lowercase == "bearer" || lowercase == "authorization:" {
                redact_next = true;
                return word.to_string();
            }
            if lowercase.contains("token=")
                || lowercase.contains("password=")
                || lowercase.starts_with("ghp_")
                || lowercase.starts_with("github_pat_")
                || lowercase.starts_with("gho_")
                || lowercase.starts_with("ghs_")
                || lowercase.starts_with("glpat-")
            {
                return "[redacted]".to_string();
            }
            redact_url_userinfo(word)
        })
        .collect::<Vec<_>>()
        .join(" ");
    compact.chars().take(MAX_WARNING_CHARS).collect()
}

fn redact_url_userinfo(word: &str) -> String {
    let Some(scheme_end) = word.find("://").map(|index| index + 3) else {
        return word.to_string();
    };
    let Some(relative_at) = word[scheme_end..].find('@') else {
        return word.to_string();
    };
    let at = scheme_end + relative_at;
    format!("{}[redacted]{}", &word[..scheme_end], &word[at..])
}

impl projects::review::ci_watch::ProjectReviewCiWatchOps for Arc<AgentRuntime> {
    async fn load_due_project_review_ci_watches(
        &self,
        now: DateTime<Utc>,
        limit: usize,
    ) -> Result<Vec<mai_store::ProjectReviewCiWatch>> {
        Ok(self
            .deps
            .store
            .load_due_project_review_ci_watches(now, limit)
            .await?)
    }

    fn evaluate_project_review_pr(
        &self,
        project_id: ProjectId,
        pr: u64,
        head_sha_hint: Option<String>,
    ) -> impl std::future::Future<
        Output = Result<projects::review::eligibility::EvaluatedProjectReviewPr>,
    > + Send {
        projects::review::eligibility::evaluate_project_review_pr(
            self,
            project_id,
            pr,
            head_sha_hint,
        )
    }

    fn enqueue_project_review_ci_watch(
        &self,
        watch: mai_store::ProjectReviewCiWatch,
        head_sha: String,
    ) -> impl std::future::Future<
        Output = Result<projects::review::ci_watch::ProjectReviewCiWatchAdmission>,
    > + Send {
        AgentRuntime::enqueue_project_review_ci_watch(self, watch, head_sha)
    }

    async fn replace_project_review_ci_watch_head(
        &self,
        watch: mai_store::ProjectReviewCiWatch,
        head_sha: String,
        next_check_at: DateTime<Utc>,
        updated_at: DateTime<Utc>,
    ) -> Result<bool> {
        Ok(self
            .deps
            .store
            .replace_project_review_ci_watch_head(
                watch.project_id,
                watch.pr,
                watch.head_sha,
                head_sha,
                next_check_at,
                updated_at,
            )
            .await?)
    }

    async fn reschedule_project_review_ci_watch(
        &self,
        watch: mai_store::ProjectReviewCiWatch,
        next_check_at: DateTime<Utc>,
        updated_at: DateTime<Utc>,
    ) -> Result<bool> {
        Ok(self
            .deps
            .store
            .reschedule_project_review_ci_watch(
                watch.project_id,
                watch.pr,
                watch.head_sha,
                next_check_at,
                updated_at,
            )
            .await?)
    }

    async fn delete_project_review_ci_watch(
        &self,
        watch: mai_store::ProjectReviewCiWatch,
    ) -> Result<bool> {
        Ok(self
            .deps
            .store
            .delete_project_review_ci_watch(watch.project_id, watch.pr, watch.head_sha)
            .await?)
    }
}

impl projects::review::worker::ProjectReviewWorkerOps for Arc<AgentRuntime> {
    fn project(
        &self,
        project_id: ProjectId,
    ) -> impl std::future::Future<Output = Result<Arc<ProjectRecord>>> + Send {
        AgentRuntime::project(self.as_ref(), project_id)
    }

    async fn project_ids(&self) -> Vec<ProjectId> {
        let projects = self.state.projects.read().await;
        projects.keys().copied().collect()
    }

    fn project_auto_reviewer_agents(
        &self,
        project_id: ProjectId,
    ) -> impl std::future::Future<Output = Vec<AgentSummary>> + Send {
        AgentRuntime::project_auto_reviewer_agents(self.as_ref(), project_id)
    }

    async fn load_active_project_review_runs(
        &self,
        project_id: ProjectId,
    ) -> Result<Vec<ProjectReviewRunSummary>> {
        Ok(self
            .deps
            .store
            .load_active_project_review_runs(project_id)
            .await?)
    }

    async fn finish_expired_project_review_run(&self, request: FinishReviewRun) -> Result<()> {
        projects::review::runs::finish_expired_project_review_run(
            &self.deps.store,
            self.as_ref(),
            request,
        )
        .await
    }

    async fn cancel_active_project_review_runs(
        &self,
        project_id: ProjectId,
        reviewer_agent_id: Option<AgentId>,
    ) -> Result<()> {
        projects::review::runs::cancel_active_project_review_runs(
            &self.deps.store,
            self.as_ref(),
            project_id,
            reviewer_agent_id,
        )
        .await
    }

    async fn record_project_review_startup_failure(
        &self,
        project_id: ProjectId,
        error: String,
    ) -> Result<()> {
        projects::review::runs::record_project_review_startup_failure(
            &self.deps.store,
            project_id,
            error,
        )
        .await
    }

    async fn set_project_review_state(
        &self,
        project_id: ProjectId,
        status: ProjectReviewStatus,
        update: ReviewStateUpdate,
    ) -> Result<ProjectSummary> {
        AgentRuntime::set_project_review_state(self.as_ref(), project_id, status, update).await
    }

    fn ensure_project_repository_ready(
        &self,
        project_id: ProjectId,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        AgentRuntime::ensure_project_repository_ready(self.as_ref(), project_id)
    }

    #[cfg(test)]
    fn select_project_review_pr(
        &self,
        project_id: ProjectId,
        pr: u64,
        head_sha_hint: Option<String>,
    ) -> impl std::future::Future<
        Output = Result<Option<projects::review::eligibility::SelectedProjectReviewPr>>,
    > + Send {
        projects::review::eligibility::select_project_review_pr(self, project_id, pr, head_sha_hint)
    }

    #[cfg(test)]
    fn enqueue_project_review_signals(
        &self,
        project_id: ProjectId,
        signals: Vec<ProjectReviewSignalInput>,
    ) -> impl std::future::Future<Output = Result<ProjectReviewQueueSummary>> + Send {
        AgentRuntime::enqueue_project_review_signals(self, project_id, signals, false)
    }

    #[cfg(test)]
    fn run_project_review_once(
        &self,
        project_id: ProjectId,
        cancellation_token: CancellationToken,
        request: projects::review::target::ProjectReviewRequest,
    ) -> impl std::future::Future<Output = Result<ProjectReviewCycleResult>> + Send {
        AgentRuntime::run_project_review_once(self, project_id, cancellation_token, request)
    }

    async fn project_has_active_review_jobs(&self, project_id: ProjectId) -> Result<bool> {
        Ok(self
            .deps
            .store
            .project_has_active_review_jobs(project_id)
            .await?)
    }

    async fn evaluate_project_review_pr(
        &self,
        project_id: ProjectId,
        pr: u64,
        head_sha_hint: Option<String>,
    ) -> Result<projects::review::eligibility::EvaluatedProjectReviewPr> {
        projects::review::eligibility::evaluate_project_review_pr(
            self,
            project_id,
            pr,
            head_sha_hint,
        )
        .await
    }

    async fn enqueue_project_review_replacement(
        &self,
        job: ProjectReviewJobSummary,
        head_sha: String,
    ) -> Result<ProjectReviewQueueSummary> {
        AgentRuntime::enqueue_project_review_replacement(self, job, head_sha).await
    }

    async fn claim_due_project_review_job(
        &self,
        project_id: ProjectId,
        owner: String,
        now: DateTime<Utc>,
        lease_expires_at: DateTime<Utc>,
    ) -> Result<Option<ProjectReviewJobSummary>> {
        Ok(self
            .deps
            .store
            .claim_due_project_review_job(project_id, owner, now, lease_expires_at)
            .await?)
    }

    async fn load_project_review_job(
        &self,
        project_id: ProjectId,
        job_id: Uuid,
    ) -> Result<Option<ProjectReviewJobSummary>> {
        Ok(self
            .deps
            .store
            .load_project_review_job(project_id, job_id)
            .await?)
    }

    async fn load_active_project_review_job(
        &self,
        project_id: ProjectId,
    ) -> Result<Option<ProjectReviewJobSummary>> {
        Ok(self
            .deps
            .store
            .load_active_project_review_job(project_id)
            .await?)
    }

    async fn load_reviewer_owned_active_project_review_job(
        &self,
        project_id: ProjectId,
    ) -> Result<Option<ProjectReviewJobSummary>> {
        Ok(self
            .deps
            .store
            .load_reviewer_owned_active_project_review_job(project_id)
            .await?)
    }

    async fn save_claimed_project_review_job(
        &self,
        job: ProjectReviewJobSummary,
        owner: String,
    ) -> Result<bool> {
        Ok(self
            .deps
            .store
            .save_claimed_project_review_job(job, owner)
            .await?)
    }

    async fn skip_claimed_project_review_job_for_ci_pending(
        &self,
        job_id: Uuid,
        owner: String,
        expected_delivery_id: Option<String>,
        updated_at: DateTime<Utc>,
        next_check_at: DateTime<Utc>,
    ) -> Result<mai_store::ProjectReviewCiPendingSkipResult> {
        Ok(self
            .deps
            .store
            .skip_claimed_project_review_job_for_ci_pending(
                job_id,
                owner,
                expected_delivery_id,
                updated_at,
                next_check_at,
            )
            .await?)
    }

    async fn heartbeat_project_review_job(
        &self,
        job_id: Uuid,
        owner: String,
        updated_at: DateTime<Utc>,
        lease_expires_at: DateTime<Utc>,
    ) -> Result<bool> {
        Ok(self
            .deps
            .store
            .heartbeat_project_review_job(job_id, owner, updated_at, lease_expires_at)
            .await?)
    }

    async fn recover_expired_project_review_jobs(
        &self,
        project_id: ProjectId,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        Ok(self
            .deps
            .store
            .recover_expired_project_review_jobs(project_id, now)
            .await?)
    }

    async fn archive_expired_project_review_runs(
        &self,
        project_id: ProjectId,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        projects::review::runs::archive_expired_project_review_runs(
            &self.deps.store,
            self.as_ref(),
            project_id,
            now,
        )
        .await
    }

    async fn release_expired_archived_terminal_project_review_ownership(
        &self,
        project_id: ProjectId,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        Ok(self
            .deps
            .store
            .release_expired_archived_terminal_project_review_ownership(project_id, now)
            .await?)
    }

    async fn recover_expired_terminal_project_review_runs(
        &self,
        project_id: ProjectId,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        projects::review::runs::recover_expired_terminal_project_review_runs(
            &self.deps.store,
            self.as_ref(),
            project_id,
            now,
        )
        .await
    }

    async fn finish_owned_terminal_project_review_run(
        &self,
        job: ProjectReviewJobSummary,
        owner: String,
        now: DateTime<Utc>,
    ) -> Result<()> {
        projects::review::runs::finish_owned_terminal_project_review_run(
            &self.deps.store,
            self.as_ref(),
            job,
            owner,
            now,
        )
        .await
    }

    async fn cancel_active_project_review_jobs(
        &self,
        project_id: ProjectId,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        Ok(self
            .deps
            .store
            .cancel_active_project_review_jobs(project_id, now)
            .await?)
    }

    fn run_project_review_job_attempt(
        &self,
        job: ProjectReviewJobSummary,
        owner: String,
        cancellation_token: CancellationToken,
    ) -> impl std::future::Future<Output = Result<ProjectReviewCycleResult>> + Send {
        AgentRuntime::run_project_review_job_attempt(self, job, owner, cancellation_token)
    }

    async fn reconcile_project_review_job(
        &self,
        job: ProjectReviewJobSummary,
    ) -> Result<Option<ProjectReviewSubmissionReceipt>> {
        let intent = job.submission_intent.as_ref().ok_or_else(|| {
            RuntimeError::InvalidInput(format!(
                "review job {} has no submission intent to reconcile",
                job.id
            ))
        })?;
        let project = AgentRuntime::project(self.as_ref(), job.project_id).await?;
        let project_summary = project.summary.read().await.clone();
        let token = self
            .project_git_token_details(job.project_id)
            .await?
            .ok_or_else(|| {
                RuntimeError::InvalidInput(
                    "project git account token is not configured".to_string(),
                )
            })?;
        self.reconcile_project_review_submission(&token, &project_summary, intent)
            .await
    }

    async fn reviewer_recovery_resumable(&self, agent_id: AgentId) -> bool {
        let Ok(reader) = self.session_history.read(agent_id).await else {
            return false;
        };
        let Ok(state) = reader.load_state().await else {
            return false;
        };
        state
            .as_ref()
            .and_then(mai_sessions::SavedRecovery::from_state)
            .is_some_and(|recovery| crate::session_continuation::resumable(&recovery))
    }

    fn cancel_agent_turn(
        &self,
        agent_id: AgentId,
        turn_id: TurnId,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        AgentRuntime::cancel_agent_turn(self, agent_id, turn_id)
    }

    async fn find_project_review_job_reviewer(
        &self,
        job: ProjectReviewJobSummary,
    ) -> Result<Option<AgentId>> {
        if job.reviewer_agent_id.is_some() {
            return Ok(job.reviewer_agent_id);
        }
        let request = projects::review::target::ProjectReviewRequest {
            pr: job.pr,
            head_sha_hint: Some(job.head_sha.clone()),
        };
        for reviewer in self.project_auto_reviewer_agents(job.project_id).await {
            if projects::review::reviewer::reviewer_belongs_to_job(
                self,
                reviewer.id,
                job.id,
                &request,
            )
            .await?
            {
                return Ok(Some(reviewer.id));
            }
        }
        Ok(None)
    }

    fn delete_agent(
        &self,
        agent_id: AgentId,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        AgentRuntime::delete_agent(self.as_ref(), agent_id)
    }
}

#[cfg(test)]
mod image_warning_tests {
    use super::sanitize_review_environment_warning;

    #[test]
    fn image_warning_diagnostic_is_bounded_and_redacts_credentials() {
        let message = sanitize_review_environment_warning(
            "pull https://user:secret@registry.example failed Authorization: Bearer-secret token=abc ghp_secret",
        );

        assert_eq!(
            "pull https://[redacted]@registry.example failed Authorization: [redacted] [redacted] [redacted]",
            message
        );
    }
}
