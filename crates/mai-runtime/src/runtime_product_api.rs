use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProjectReviewEnqueueAdmission {
    RequireAutoReviewEnabled,
    ManualRequest,
    Replacement(ProjectReviewJobSource),
}

impl AgentRuntime {
    pub async fn list_tasks(&self) -> Vec<TaskSummary> {
        tasks::list_tasks(&self.state).await
    }

    pub async fn list_environments(&self) -> Vec<EnvironmentSummary> {
        tasks::list_environments(&self.state).await
    }

    pub async fn list_projects(&self) -> Vec<ProjectSummary> {
        projects::service::list_projects(&self.state).await
    }

    pub fn runtime_defaults(&self) -> RuntimeDefaultsResponse {
        RuntimeDefaultsResponse {
            default_docker_image: self.deps.docker.image().to_string(),
        }
    }

    pub async fn ensure_default_task(self: &Arc<Self>) -> Result<Option<TaskSummary>> {
        let tasks = self.list_tasks().await;
        if let Some(task) = tasks.first() {
            return Ok(Some(task.clone()));
        }
        match self.create_task(None, None, None).await {
            Ok(task) => Ok(Some(task)),
            Err(RuntimeError::Store(mai_store::StoreError::InvalidConfig(_))) => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub async fn ensure_default_environment(
        self: &Arc<Self>,
    ) -> Result<Option<EnvironmentSummary>> {
        let environments = self.list_environments().await;
        if let Some(environment) = environments.first() {
            return Ok(Some(environment.clone()));
        }
        if let Err(error) = self.resolve_role_agent_model(AgentRole::Planner).await {
            tracing::warn!(%error, "default environment is waiting for an available planner route");
            return Ok(None);
        }
        self.create_environment(
            tasks::DEFAULT_ENVIRONMENT_NAME.to_string(),
            Some(self.deps.docker.image().to_string()),
        )
        .await
        .map(Some)
    }

    pub async fn create_environment(
        self: &Arc<Self>,
        name: String,
        docker_image: Option<String>,
    ) -> Result<EnvironmentSummary> {
        tasks::create_environment(
            &self.state,
            self,
            tasks::CreateEnvironmentInput { name, docker_image },
        )
        .await
    }

    pub async fn get_environment(
        self: &Arc<Self>,
        environment_id: EnvironmentId,
    ) -> Result<EnvironmentDetail> {
        tasks::get_environment(&self.state, self, environment_id).await
    }

    pub async fn send_environment_message(
        self: &Arc<Self>,
        environment_id: EnvironmentId,
        message: String,
        skill_mentions: Vec<String>,
    ) -> Result<TurnId> {
        tasks::send_environment_message(&self.state, self, environment_id, message, skill_mentions)
            .await
    }

    pub async fn create_task(
        self: &Arc<Self>,
        title: Option<String>,
        initial_message: Option<String>,
        docker_image: Option<String>,
    ) -> Result<TaskSummary> {
        tasks::create_task(
            &self.state,
            self,
            tasks::CreateTaskInput {
                title,
                initial_message,
                docker_image,
            },
        )
        .await
    }

    pub(super) async fn generate_task_title(self: &Arc<Self>, message: &str) -> Result<String> {
        let selection = self
            .resolve_role_account_selection(AgentRole::Planner, None, None, None)
            .await?;
        let instructions = "Generate a concise task title of 3-8 words that captures the essence of the user's request. Output only the title text, nothing else. Do not use quotes or punctuation at the end.";
        let client = pl_model::runtime::turn_client_from_route(&selection)?;
        let input = vec![pl_model::completion::ModelContextItem::from(
            pl_model::completion::Message {
                role: pl_model::completion::MessageRole::User,
                content: pl_model::completion::MessageContent::text(message),
                presentation: Default::default(),
                reasoning_content: None,
                tool_calls: None,
                tool_result: None,
                metadata: Default::default(),
            },
        )];
        let request = pl_model::runtime::ModelTurnRequest::from_route(&selection)
            .with_system_prompt(pl_model::completion::SystemPrompt::new(instructions));
        let title = client
            .complete_text(
                &input,
                request,
                pl_model::runtime::ModelTurnOptions::default()
                    .with_cancellation(CancellationToken::new()),
            )
            .await
            .map_err(|error| RuntimeError::Model(*error.source))?;
        let title = title.trim().to_string();
        if title.is_empty() {
            return Ok("New Task".to_string());
        }
        let title = if title.len() > 100 {
            title.chars().take(100).collect()
        } else {
            title
        };
        Ok(title)
    }

    pub(super) async fn update_task_title(
        self: &Arc<Self>,
        task_id: TaskId,
        new_title: String,
    ) -> Result<()> {
        tasks::update_task_title(&self.state, self.as_ref(), task_id, new_title).await
    }

    pub async fn get_task(
        &self,
        task_id: TaskId,
        selected_agent_id: Option<AgentId>,
    ) -> Result<TaskDetail> {
        tasks::get_task(&self.state, self, task_id, selected_agent_id).await
    }

    pub async fn get_project(&self, project_id: ProjectId) -> Result<ProjectDetail> {
        projects::service::get_project(&self.state, project_id).await
    }

    pub async fn list_project_review_runs(
        &self,
        project_id: ProjectId,
        offset: usize,
        limit: usize,
    ) -> Result<ProjectReviewRunsResponse> {
        self.project(project_id).await?;
        projects::review::runs::list_project_review_runs(
            &self.deps.store,
            project_id,
            offset,
            limit,
        )
        .await
    }

    pub async fn project_review_discovery(
        &self,
        project_id: ProjectId,
    ) -> Result<ProjectReviewDiscoverySnapshot> {
        let project = self.project(project_id).await?;
        Ok(project.review_discovery.read().await.clone())
    }

    pub async fn get_project_review_run(
        self: &Arc<Self>,
        project_id: ProjectId,
        run_id: Uuid,
    ) -> Result<ProjectReviewRunDetail> {
        self.project(project_id).await?;
        let mut detail =
            projects::review::runs::get_project_review_run(&self.deps.store, project_id, run_id)
                .await?;
        if matches!(
            detail.summary.status,
            ProjectReviewRunStatus::Running | ProjectReviewRunStatus::Syncing
        ) && let (Some(agent_id), Some(input_id)) = (
            detail.summary.reviewer_agent_id,
            detail.summary.turn_id.as_deref(),
        ) {
            detail.history = self.active_review_turn_history(agent_id, input_id).await?;
            let repair_input = projects::review::history::repair_input_id(input_id);
            detail.repair_history = self
                .active_review_turn_history(agent_id, &repair_input)
                .await?;
        }
        Ok(detail)
    }

    pub async fn list_project_review_run_billing(
        self: &Arc<Self>,
        project_id: ProjectId,
        run_id: Uuid,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<ReviewInferenceBillingPage> {
        let detail = self.get_project_review_run(project_id, run_id).await?;
        let (Some(agent_id), Some(input_id)) = (
            detail.summary.reviewer_agent_id,
            detail.summary.turn_id.as_deref(),
        ) else {
            return Ok(ReviewInferenceBillingPage::default());
        };
        let host = &self.session_history.host;
        let coverage = host
            .flush_call_ledger()
            .await
            .map_err(RuntimeError::SessionStore)?;
        let incomplete_coverage = coverage
            == pl_studio_runtime::NativeCallLedgerCoverage::Incomplete
            || detail.summary.usage.has_incomplete_usage;
        let Some(history) = detail.history else {
            return Ok(ReviewInferenceBillingPage {
                incomplete_coverage,
                ..Default::default()
            });
        };
        let thread_id = agent_id.to_string();
        let repair_input = projects::review::history::repair_input_id(input_id);
        if history.turn.thread_id != thread_id
            || history.turn.input_id.as_deref() != Some(input_id)
            || detail.repair_history.as_ref().is_some_and(|repair| {
                repair.turn.thread_id != thread_id
                    || repair.turn.input_id.as_deref() != Some(repair_input.as_str())
            })
        {
            return Err(RuntimeError::InvalidInput(
                "Review billing input ownership mismatch".into(),
            ));
        }
        let reader =
            match self.session_history.reader(agent_id).await {
                Ok(reader) => Some(reader),
                Err(RuntimeError::History(pl_studio_runtime::history::HistoryError::NotFound(
                    _,
                ))) if detail.summary.finished_at.is_some() => None,
                Err(error) => return Err(error),
            };
        let mut page = projects::review::billing::page(
            host,
            reader.as_deref(),
            projects::review::billing::ReviewBillingQuery {
                agent_id,
                turn_id: &history.turn.id,
                repair_turn_id: detail
                    .repair_history
                    .as_ref()
                    .map(|repair| repair.turn.id.as_str()),
                cursor,
                limit,
                incomplete_coverage,
            },
        )
        .await?;
        if reader.is_none()
            && cursor.is_none()
            && page.records.is_empty()
            && detail.summary.usage.inference_count > 0
        {
            page.incomplete_coverage = true;
        }
        Ok(page)
    }

    pub async fn list_project_pull_request_reviews(
        &self,
        project_id: ProjectId,
        page: usize,
        page_size: usize,
    ) -> Result<ProjectPullRequestReviewPage> {
        self.project(project_id).await?;
        self.deps
            .store
            .load_project_pull_request_reviews(project_id, page, page_size)
            .await
            .map_err(Into::into)
    }

    pub async fn list_project_pull_request_review_history(
        &self,
        project_id: ProjectId,
        pr: u64,
        page: usize,
        page_size: usize,
    ) -> Result<ProjectPullRequestReviewHistoryPage> {
        self.project(project_id).await?;
        self.deps
            .store
            .load_project_pull_request_review_history(project_id, pr, page, page_size)
            .await
            .map_err(Into::into)
    }

    pub async fn get_project_review_job(
        &self,
        project_id: ProjectId,
        job_id: Uuid,
    ) -> Result<ProjectReviewJobDetail> {
        let summary = self
            .deps
            .store
            .load_project_review_job(project_id, job_id)
            .await?
            .ok_or(RuntimeError::ProjectReviewJobNotFound(job_id))?;
        let attempts = self
            .deps
            .store
            .load_project_review_job_attempts(job_id, summary.attempt_count)
            .await?;
        Ok(ProjectReviewJobDetail { summary, attempts })
    }

    pub async fn create_project(
        self: &Arc<Self>,
        request: CreateProjectRequest,
    ) -> Result<ProjectSummary> {
        let configuration = ProjectReferenceConfiguration {
            revision: u64::from(!request.reference_bindings.is_empty()),
            bindings: request.reference_bindings.clone(),
        };
        self.references
            .catalog
            .snapshot(Uuid::nil(), &configuration)
            .await?;
        projects::service::create_project(self, request).await
    }

    pub async fn update_project(
        self: &Arc<Self>,
        project_id: ProjectId,
        request: UpdateProjectRequest,
    ) -> Result<ProjectSummary> {
        projects::service::update_project(&self.state, self, project_id, request).await
    }

    pub async fn delete_project(self: &Arc<Self>, project_id: ProjectId) -> Result<()> {
        projects::service::delete_project(&self.state, self, project_id).await
    }

    pub async fn cancel_project(self: &Arc<Self>, project_id: ProjectId) -> Result<()> {
        projects::service::cancel_project(&self.state, self, project_id).await
    }

    pub async fn send_project_message(
        self: &Arc<Self>,
        project_id: ProjectId,
        request: SendMessageRequest,
    ) -> Result<TurnId> {
        projects::service::send_project_message(&self.state, self, project_id, request).await
    }

    pub async fn publish_external_event(&self, kind: MaiProductEventKind) {
        self.events.publish(kind).await;
    }

    pub async fn find_project_for_github_event(
        &self,
        installation_id: Option<u64>,
        repository_id: Option<u64>,
        repository_full_name: Option<&str>,
    ) -> Option<ProjectId> {
        projects::service::find_project_for_github_event(
            &self.state,
            installation_id,
            repository_id,
            repository_full_name,
        )
        .await
    }

    pub async fn handle_project_push_event(
        self: &Arc<Self>,
        project_id: ProjectId,
        payload: &Value,
    ) -> Result<()> {
        let project = self.project(project_id).await?;
        let summary = project.summary.read().await.clone();
        let pushed_ref = payload
            .get("ref")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let default_ref = format!("refs/heads/{}", summary.branch);
        if pushed_ref == default_ref
            && summary.status == ProjectStatus::Ready
            && summary.clone_status == ProjectCloneStatus::Ready
        {
            self.sync_project_repository(
                project_id,
                projects::workspace::ProjectRepositorySyncTarget::DefaultBranch,
            )
            .await?;
            self.refresh_project_skill_cache_from_project_repository(project_id)
                .await?;
            self.events
                .publish(MaiProductEventKind::ProjectUpdated { project: summary })
                .await;
        }
        Ok(())
    }

    pub async fn enqueue_project_review(
        self: &Arc<Self>,
        request: ProjectReviewQueueRequest,
    ) -> Result<ProjectReviewQueueSummary> {
        let project_id = request.project_id;
        let summary = self
            .enqueue_project_review_signals_with_admission(
                project_id,
                vec![ProjectReviewSignalInput {
                    pr: request.pr,
                    head_sha: request.head_sha.clone(),
                    delivery_id: request.delivery_id.clone(),
                    reason: request.reason.clone(),
                }],
                ProjectReviewEnqueueAdmission::ManualRequest,
                true,
            )
            .await?;
        tracing::info!(
            project_id = %project_id,
            pr = request.pr,
            delivery_id = request.delivery_id.as_deref().unwrap_or_default(),
            reason = %request.reason,
            queued = ?summary.queued,
            deduped = ?summary.deduped,
            ignored = ?summary.ignored,
            "queued project review signal"
        );
        Ok(summary)
    }

    pub async fn enqueue_project_review_relay_signal(
        self: &Arc<Self>,
        request: ProjectReviewQueueRequest,
    ) -> Result<ProjectReviewQueueSummary> {
        let project_id = request.project_id;
        let project = self.project(project_id).await?;
        if !project.summary.read().await.auto_review_enabled {
            return Ok(ProjectReviewQueueSummary {
                ignored: vec![request.pr],
                ..Default::default()
            });
        }
        let evaluated = projects::review::eligibility::evaluate_project_review_pr(
            self,
            project_id,
            request.pr,
            request.head_sha,
        )
        .await?;
        let evaluated_head_sha = evaluated.head_sha.clone();
        let summary = match evaluated.skip_reason.as_ref() {
            None => {
                self.enqueue_project_review_signals_with_admission(
                    project_id,
                    vec![ProjectReviewSignalInput {
                        pr: evaluated.pr,
                        head_sha: evaluated.head_sha,
                        delivery_id: request.delivery_id.clone(),
                        reason: request.reason.clone(),
                    }],
                    ProjectReviewEnqueueAdmission::RequireAutoReviewEnabled,
                    true,
                )
                .await?
            }
            Some(ProjectReviewSkipReason::CiPending) => {
                if let Some(head_sha) = evaluated_head_sha {
                    let now = Utc::now();
                    self.deps
                        .store
                        .upsert_project_review_ci_watch(mai_store::ProjectReviewCiWatch {
                            project_id,
                            pr: request.pr,
                            head_sha,
                            delivery_id: request.delivery_id.clone(),
                            reason: request.reason.clone(),
                            next_check_at: now
                                + chrono::TimeDelta::seconds(
                                    projects::review::PROJECT_REVIEW_CI_WATCH_INTERVAL_SECS as i64,
                                ),
                            created_at: now,
                            updated_at: now,
                        })
                        .await?;
                }
                tracing::info!(
                    project_id = %project_id,
                    pr = request.pr,
                    delivery_id = request.delivery_id.as_deref().unwrap_or_default(),
                    "persisted project review relay signal while CI is pending"
                );
                ProjectReviewQueueSummary {
                    ignored: vec![request.pr],
                    ..Default::default()
                }
            }
            Some(reason) => {
                if let Some(head_sha) = evaluated_head_sha {
                    let _ = self
                        .deps
                        .store
                        .delete_project_review_ci_watch(project_id, request.pr, head_sha)
                        .await;
                }
                tracing::info!(
                    project_id = %project_id,
                    pr = request.pr,
                    delivery_id = request.delivery_id.as_deref().unwrap_or_default(),
                    skip_reason = %reason,
                    "ignored ineligible project review relay signal"
                );
                ProjectReviewQueueSummary {
                    ignored: vec![request.pr],
                    ..Default::default()
                }
            }
        };
        tracing::info!(
            project_id = %project_id,
            pr = request.pr,
            delivery_id = request.delivery_id.as_deref().unwrap_or_default(),
            reason = %request.reason,
            queued = ?summary.queued,
            deduped = ?summary.deduped,
            ignored = ?summary.ignored,
            job_ids = ?summary.jobs.iter().map(|job| job.id).collect::<Vec<_>>(),
            "queued project review relay signal"
        );
        Ok(summary)
    }

    pub async fn enqueue_project_review_completed_check_signal(
        self: &Arc<Self>,
        request: ProjectReviewQueueRequest,
    ) -> Result<ProjectReviewQueueSummary> {
        let project_id = request.project_id;
        let pr = request.pr;
        let delivery_id = request.delivery_id.clone();
        let reason = request.reason.clone();
        let summary = self
            .enqueue_project_review_signals_with_admission(
                project_id,
                vec![ProjectReviewSignalInput {
                    pr,
                    head_sha: request.head_sha,
                    delivery_id: request.delivery_id,
                    reason: request.reason,
                }],
                ProjectReviewEnqueueAdmission::RequireAutoReviewEnabled,
                true,
            )
            .await?;
        tracing::info!(
            project_id = %project_id,
            pr,
            delivery_id = delivery_id.as_deref().unwrap_or_default(),
            reason,
            queued = ?summary.queued,
            deduped = ?summary.deduped,
            ignored = ?summary.ignored,
            job_ids = ?summary.jobs.iter().map(|job| job.id).collect::<Vec<_>>(),
            "queued completed check project review signal"
        );
        Ok(summary)
    }

    pub(crate) async fn enqueue_project_review_ci_watch(
        self: &Arc<Self>,
        watch: mai_store::ProjectReviewCiWatch,
        head_sha: String,
    ) -> Result<projects::review::ci_watch::ProjectReviewCiWatchAdmission> {
        let project = self.project(watch.project_id).await?;
        if !project.summary.read().await.auto_review_enabled {
            let _ = self
                .deps
                .store
                .delete_project_review_ci_watch(watch.project_id, watch.pr, watch.head_sha)
                .await?;
            return Ok(projects::review::ci_watch::ProjectReviewCiWatchAdmission::Enqueued);
        }
        let signal = ProjectReviewSignalInput {
            pr: watch.pr,
            head_sha: Some(head_sha.clone()),
            delivery_id: watch.delivery_id.clone(),
            reason: format!("{}; CI watch became eligible", watch.reason),
        };
        let source = if signal.delivery_id.is_some() {
            ProjectReviewJobSource::Webhook
        } else {
            ProjectReviewJobSource::Automatic
        };
        let queued = self
            .deps
            .store
            .enqueue_project_review_job_from_ci_watch(
                watch,
                projects::review::job::new_project_review_job(
                    projects::review::job::NewProjectReviewJob {
                        project_id: project.summary.read().await.id,
                        pr: signal.pr,
                        head_sha,
                        source,
                        delivery_id: signal.delivery_id.clone(),
                        reason: signal.reason.clone(),
                    },
                ),
            )
            .await?;
        let queued = match queued {
            mai_store::ProjectReviewCiWatchEnqueueResult::SignalChanged => {
                return Ok(
                    projects::review::ci_watch::ProjectReviewCiWatchAdmission::SignalChanged,
                );
            }
            mai_store::ProjectReviewCiWatchEnqueueResult::Enqueued(queued) => *queued,
        };
        let mut summary = ProjectReviewQueueSummary::default();
        match queued.disposition {
            mai_store::ProjectReviewJobEnqueueDisposition::Queued => {
                summary.queued.push(queued.job.pr);
            }
            mai_store::ProjectReviewJobEnqueueDisposition::Deduped => {
                summary.deduped.push(queued.job.pr);
            }
        }
        summary.jobs.push(queued.job);
        self.finish_project_review_queue(project, vec![signal], &summary, true)
            .await?;
        Ok(projects::review::ci_watch::ProjectReviewCiWatchAdmission::Enqueued)
    }

    pub async fn project_review_prs_for_head(
        &self,
        project_id: ProjectId,
        head_sha: String,
    ) -> Result<Vec<u64>> {
        let head_sha = head_sha.trim();
        if head_sha.is_empty() {
            return Ok(Vec::new());
        }
        Ok(self
            .deps
            .store
            .load_project_review_prs_for_head(project_id, head_sha.to_string())
            .await?)
    }

    #[cfg(test)]
    pub(super) async fn enqueue_project_review_signals(
        self: &Arc<Self>,
        project_id: ProjectId,
        signals: Vec<ProjectReviewSignalInput>,
        start_worker: bool,
    ) -> Result<ProjectReviewQueueSummary> {
        self.enqueue_project_review_signals_with_admission(
            project_id,
            signals,
            ProjectReviewEnqueueAdmission::RequireAutoReviewEnabled,
            start_worker,
        )
        .await
    }

    pub(super) async fn admit_project_review_discovery(
        self: &Arc<Self>,
        project_id: ProjectId,
        input: projects::review::selector::ProjectReviewDiscoveryAdmissionInput,
    ) -> Result<projects::review::selector::ProjectReviewDiscoveryAdmissionResult> {
        let project = self.project(project_id).await?;
        if !project.summary.read().await.auto_review_enabled {
            return Ok(Default::default());
        }
        let mut candidates = Vec::with_capacity(input.eligible.len());
        let mut signals = Vec::with_capacity(input.eligible.len());
        for selection in input.eligible {
            let head_sha = match selection.head_sha.as_deref().map(str::trim) {
                Some(head_sha) if !head_sha.is_empty() => head_sha.to_string(),
                Some(_) | None => {
                    projects::review::target::resolve_project_review_target(
                        self,
                        project_id,
                        projects::review::target::ProjectReviewRequest {
                            pr: selection.pr,
                            head_sha_hint: None,
                        },
                    )
                    .await?
                    .head_sha
                }
            };
            signals.push(ProjectReviewSignalInput {
                pr: selection.pr,
                head_sha: Some(head_sha.clone()),
                delivery_id: None,
                reason: "discovery".to_string(),
            });
            candidates.push(projects::review::job::new_project_review_job(
                projects::review::job::NewProjectReviewJob {
                    project_id,
                    pr: selection.pr,
                    head_sha,
                    source: ProjectReviewJobSource::Automatic,
                    delivery_id: None,
                    reason: "discovery".to_string(),
                },
            ));
        }
        let discovered_at = now();
        let watches = input
            .pending_ci
            .into_iter()
            .filter_map(|selection| {
                selection
                    .head_sha
                    .map(|head_sha| mai_store::ProjectReviewCiWatch {
                        project_id,
                        pr: selection.pr,
                        head_sha,
                        delivery_id: None,
                        reason: "discovery_ci_pending".to_string(),
                        next_check_at: discovered_at
                            + chrono::TimeDelta::seconds(
                                projects::review::PROJECT_REVIEW_CI_WATCH_INTERVAL_SECS as i64,
                            ),
                        created_at: discovered_at,
                        updated_at: discovered_at,
                    })
            })
            .collect::<Vec<_>>();
        let admission = self
            .deps
            .store
            .admit_project_review_discovery(candidates, watches)
            .await?;
        let queue = ProjectReviewQueueSummary {
            queued: admission.queued.iter().map(|job| job.pr).collect(),
            deduped: admission.deduped.iter().map(|job| job.pr).collect(),
            ignored: Vec::new(),
            jobs: admission
                .queued
                .iter()
                .chain(admission.deduped.iter())
                .cloned()
                .collect(),
        };
        self.finish_project_review_queue(project, signals, &queue, true)
            .await?;
        Ok(
            projects::review::selector::ProjectReviewDiscoveryAdmissionResult {
                queue,
                watched: admission.watched,
                suppressed: admission.suppressed,
            },
        )
    }

    pub(crate) async fn enqueue_project_review_replacement(
        self: &Arc<Self>,
        job: ProjectReviewJobSummary,
        head_sha: String,
    ) -> Result<ProjectReviewQueueSummary> {
        self.enqueue_project_review_signals_with_admission(
            job.project_id,
            vec![ProjectReviewSignalInput {
                pr: job.pr,
                head_sha: Some(head_sha),
                delivery_id: None,
                reason: "preflight_head_changed".to_string(),
            }],
            ProjectReviewEnqueueAdmission::Replacement(job.source),
            false,
        )
        .await
    }

    async fn enqueue_project_review_signals_with_admission(
        self: &Arc<Self>,
        project_id: ProjectId,
        signals: Vec<ProjectReviewSignalInput>,
        admission: ProjectReviewEnqueueAdmission,
        start_worker: bool,
    ) -> Result<ProjectReviewQueueSummary> {
        let project = self.project(project_id).await?;
        {
            let summary = project.summary.read().await;
            if !matches!(&admission, ProjectReviewEnqueueAdmission::ManualRequest)
                && !summary.auto_review_enabled
            {
                return Ok(ProjectReviewQueueSummary {
                    ignored: signals.iter().map(|signal| signal.pr).collect(),
                    ..Default::default()
                });
            }
        }
        let signals_for_events = signals.clone();
        let mut summary = ProjectReviewQueueSummary::default();
        let source = match &admission {
            ProjectReviewEnqueueAdmission::ManualRequest => ProjectReviewJobSource::Manual,
            ProjectReviewEnqueueAdmission::RequireAutoReviewEnabled => {
                ProjectReviewJobSource::Automatic
            }
            ProjectReviewEnqueueAdmission::Replacement(source) => source.clone(),
        };
        for signal in signals {
            if signal.pr == 0 {
                summary.ignored.push(signal.pr);
                continue;
            }
            if admission == ProjectReviewEnqueueAdmission::ManualRequest
                && let Some(state) = self
                    .deps
                    .store
                    .load_project_pull_request_state(project_id, signal.pr)
                    .await?
            {
                return Err(RuntimeError::PullRequestNotOpen {
                    project_id,
                    pr: signal.pr,
                    state,
                });
            }
            if admission == ProjectReviewEnqueueAdmission::ManualRequest
                && let Some(job) = self
                    .deps
                    .store
                    .load_active_project_review_job_for_pr(project_id, signal.pr)
                    .await?
            {
                summary.deduped.push(job.pr);
                summary.jobs.push(job);
                continue;
            }
            let head_sha = match signal
                .head_sha
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                Some(head_sha) => head_sha.to_string(),
                None => {
                    projects::review::target::resolve_project_review_target(
                        self,
                        project_id,
                        projects::review::target::ProjectReviewRequest {
                            pr: signal.pr,
                            head_sha_hint: None,
                        },
                    )
                    .await?
                    .head_sha
                }
            };
            let job_source = if signal.delivery_id.is_some() {
                ProjectReviewJobSource::Webhook
            } else {
                source.clone()
            };
            let candidate = projects::review::job::new_project_review_job(
                projects::review::job::NewProjectReviewJob {
                    project_id,
                    pr: signal.pr,
                    head_sha,
                    source: job_source,
                    delivery_id: signal.delivery_id,
                    reason: signal.reason,
                },
            );
            let queued = if admission == ProjectReviewEnqueueAdmission::ManualRequest {
                match self
                    .deps
                    .store
                    .enqueue_reviewable_project_review_job(candidate)
                    .await?
                {
                    mai_store::ProjectReviewReviewableJobEnqueueResult::NotOpen(state) => {
                        return Err(RuntimeError::PullRequestNotOpen {
                            project_id,
                            pr: signal.pr,
                            state,
                        });
                    }
                    mai_store::ProjectReviewReviewableJobEnqueueResult::Enqueued(queued) => *queued,
                }
            } else {
                self.deps
                    .store
                    .enqueue_project_review_job(candidate)
                    .await?
            };
            match queued.disposition {
                mai_store::ProjectReviewJobEnqueueDisposition::Queued => {
                    summary.queued.push(queued.job.pr);
                }
                mai_store::ProjectReviewJobEnqueueDisposition::Deduped => {
                    summary.deduped.push(queued.job.pr);
                }
            }
            summary.jobs.push(queued.job);
        }
        self.finish_project_review_queue(project, signals_for_events, &summary, start_worker)
            .await?;
        Ok(summary)
    }

    async fn finish_project_review_queue(
        self: &Arc<Self>,
        project: Arc<ProjectRecord>,
        signals: Vec<ProjectReviewSignalInput>,
        summary: &ProjectReviewQueueSummary,
        start_worker: bool,
    ) -> Result<()> {
        if summary.queued.is_empty() && summary.deduped.is_empty() {
            return Ok(());
        }
        let project_id = project.summary.read().await.id;
        for signal in signals
            .iter()
            .filter(|signal| summary.queued.contains(&signal.pr))
        {
            self.events
                .publish(MaiProductEventKind::ProjectReviewQueued {
                    project_id,
                    delivery_id: signal.delivery_id.clone().unwrap_or_default(),
                    pr: signal.pr,
                    reason: signal.reason.clone(),
                })
                .await;
        }
        if let Some(job) = self
            .deps
            .store
            .load_active_project_review_job(project_id)
            .await?
        {
            self.set_project_review_state(
                project_id,
                projects::review::job::project_review_status_for_job(true, Some(&job)),
                projects::review::state::ReviewStateUpdate {
                    current_reviewer_agent_id: job.reviewer_agent_id.map_or(
                        projects::review::state::ReviewerAgentUpdate::Keep,
                        projects::review::state::ReviewerAgentUpdate::Set,
                    ),
                    next_review_at: job.next_attempt_at,
                    error: job.failure.as_ref().map(|failure| failure.message.clone()),
                    ..Default::default()
                },
            )
            .await?;
        }
        project.review_notify.notify_one();
        if start_worker && let Err(err) = self.start_project_review_loop_if_ready(project_id).await
        {
            tracing::warn!(
                project_id = %project_id,
                "failed to start project review loop after queueing PR signal: {err}"
            );
        }
        Ok(())
    }

    pub async fn send_task_message(
        self: &Arc<Self>,
        task_id: TaskId,
        message: String,
        skill_mentions: Vec<String>,
    ) -> Result<TurnId> {
        tasks::send_task_message(&self.state, self, task_id, message, skill_mentions).await
    }

    pub async fn approve_task_plan(self: &Arc<Self>, task_id: TaskId) -> Result<TaskSummary> {
        tasks::approve_task_plan(&self.state, self, task_id).await
    }

    pub async fn request_plan_revision(
        self: &Arc<Self>,
        task_id: TaskId,
        feedback: String,
    ) -> Result<TaskSummary> {
        tasks::request_plan_revision(&self.state, self, task_id, feedback).await
    }
}
