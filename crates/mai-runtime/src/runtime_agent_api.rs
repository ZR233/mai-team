use super::*;

impl AgentRuntime {
    /// 等待指定已受理 revision 所需的 PL 历史事实落盘。
    pub(crate) async fn await_agent_durable(&self, agent_id: AgentId, revision: u64) -> Result<()> {
        let resident = self.ensure_thread(agent_id).await?;
        if resident.handle.snapshot().commit_sequence < revision {
            return Err(RuntimeError::InvalidInput(format!(
                "Thread `{agent_id}` has not accepted revision {revision}"
            )));
        }
        resident
            .session
            .flush_history()
            .await
            .map_err(RuntimeError::SessionStore)
    }

    pub async fn update_agent(
        &self,
        agent_id: AgentId,
        request: UpdateAgentRequest,
    ) -> Result<AgentSummary> {
        agents::update_agent(self, agent_id, request).await
    }

    pub async fn cleanup_orphaned_containers(&self) -> Result<Vec<String>> {
        let (active_agent_ids, active_project_ids) = {
            let agents = self.state.agents.read().await;
            let projects = self.state.projects.read().await;
            (
                agents
                    .keys()
                    .map(ToString::to_string)
                    .collect::<HashSet<_>>(),
                projects
                    .keys()
                    .map(ToString::to_string)
                    .collect::<HashSet<_>>(),
            )
        };
        let removed = self
            .deps
            .docker
            .cleanup_orphaned_managed_containers(&active_agent_ids, &active_project_ids)
            .await?;
        self.references.reclaim_snapshot_resources().await?;
        Ok(removed)
    }

    pub async fn get_agent(&self, agent_id: AgentId) -> Result<AgentDetail> {
        let agent = self.agent(agent_id).await?;
        let resident = self.ensure_thread(agent_id).await?;
        let state = resident.handle.snapshot();
        let (summary, thread) = self.project_agent_thread(agent.as_ref(), &state).await?;
        Ok(AgentDetail {
            thread: thread.thread,
            summary,
        })
    }

    pub async fn tool_trace(&self, agent_id: AgentId, call_id: String) -> Result<ToolTraceDetail> {
        agents::tool_trace(self, agent_id, call_id).await
    }

    pub async fn tool_output_artifact(
        &self,
        agent_id: AgentId,
        call_id: String,
        artifact_id: String,
    ) -> Result<(ToolOutputArtifactInfo, Arc<[u8]>)> {
        use pl_core::context::{ResourceReader, ResourceReference};
        let trace = self
            .canonical_tool_trace(agent_id, &call_id)
            .await?
            .ok_or(RuntimeError::ToolTraceNotFound { agent_id, call_id })?;
        let artifact = trace
            .detail
            .output_artifacts
            .into_iter()
            .find(|artifact| artifact.id == artifact_id)
            .ok_or_else(|| RuntimeError::InvalidInput("该工具调用没有此产物".to_owned()))?;
        let reference = trace
            .output
            .as_ref()
            .and_then(|output| {
                output.output_artifacts().iter().find(|value| {
                    value.get("id").and_then(serde_json::Value::as_str)
                        == Some(artifact_id.as_str())
                })
            })
            .ok_or_else(|| tool_artifact_integrity("已发布的工具产物缺少资源引用"))?;
        let reference: ResourceReference =
            serde_json::from_value(reference.clone()).map_err(tool_artifact_integrity)?;
        let store = thread_resources::MaiResourceStore::new(
            thread_resources::thread_resources_root(&self.artifact_files_root),
        );
        let bytes = store
            .read(reference, CancellationToken::new())
            .await
            .map_err(tool_artifact_integrity)?;
        Ok((artifact, bytes))
    }

    pub async fn agent_logs(
        &self,
        agent_id: AgentId,
        filter: AgentLogFilter,
    ) -> Result<AgentLogsResponse> {
        agents::agent_logs(self, agent_id, filter).await
    }

    pub async fn tool_traces(
        &self,
        agent_id: AgentId,
        filter: ToolTraceFilter,
    ) -> Result<ToolTraceListResponse> {
        agents::tool_traces(self, agent_id, filter).await
    }

    pub async fn send_message(
        self: &Arc<Self>,
        agent_id: AgentId,
        message: String,
        skill_mentions: Vec<String>,
    ) -> Result<TurnId> {
        self.submit_message_input(
            agent_id,
            Uuid::new_v4().to_string(),
            message,
            skill_mentions,
        )
        .await
    }

    pub(crate) async fn submit_message_input(
        self: &Arc<Self>,
        agent_id: AgentId,
        input_id: String,
        message: String,
        skill_mentions: Vec<String>,
    ) -> Result<TurnId> {
        let agent = self.agent(agent_id).await?;
        let summary = agent.summary.read().await.clone();
        let admission = self.references.admissions.agent(agent_id);
        if summary.resource.state != AgentResourceState::Ready || admission.is_retired() {
            return Err(RuntimeError::ThreadNotFound(summary.id.to_string()));
        }
        let resident = self.ensure_thread(agent_id).await?;
        let state = resident.handle.snapshot();
        if state.lifecycle != pl_core::thread::ThreadLifecycle::Open {
            return Err(RuntimeError::ThreadNotFound(summary.id.to_string()));
        }
        let mut input = pl_studio_runtime::native_text_input(input_id, message.clone())
            .map_err(RuntimeError::SessionStore)?;
        let binding = resident.handle.runtime_binding();
        let skills = binding
            .with_binding::<super::runtime_reference_host::ReferenceToolBinding, _>(|current| {
                current.and_then(|current| {
                    current
                        .skill_catalog
                        .as_ref()
                        .map(|catalog| (Arc::clone(catalog), current.authorization.clone()))
                })
            });
        let skill_authorization = match skills {
            Some((catalog, authorization)) => {
                let catalog = catalog
                    .discovery_sources()
                    .discover(tokio_util::sync::CancellationToken::new())
                    .await
                    .map_err(RuntimeError::Model)?;
                let loaded = catalog
                    .load_user_invocations_with_selections(
                        &message,
                        &skill_mentions,
                        &input.id,
                        tokio_util::sync::CancellationToken::new(),
                    )
                    .await
                    .map_err(RuntimeError::Model)?;
                if let Some(instruction) = loaded.instruction {
                    input.context.push(pl_core::context::ContextContent::Text {
                        text: instruction.into(),
                    });
                    Some(authorization)
                } else {
                    None
                }
            }
            None if !skill_mentions.is_empty() => {
                return Err(RuntimeError::InvalidInput(
                    "this Thread has no enabled Skill catalog".to_string(),
                ));
            }
            None => None,
        };
        // 发现和读取可跨越换代；只在受理前与项目发布串行，避免接受旧代的指令。
        let project_lock = skill_authorization
            .as_ref()
            .and(summary.project_id)
            .map(|id| self.references.project_lock(id));
        let publication = match &project_lock {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        if admission.is_retired() {
            return Err(RuntimeError::ThreadNotFound(summary.id.to_string()));
        }
        if let Some(authorization) = skill_authorization
            && (admission.pending_revision().is_some()
                || !binding.with_binding::<super::runtime_reference_host::ReferenceToolBinding, _>(
                    |current| {
                        current.is_some_and(|current| {
                            current.authorization.same_instance(&authorization)
                                && authorization.is_active()
                        })
                    },
                ))
        {
            return Err(mai_references::ReferenceError::new(
                ReferenceErrorCode::EnvironmentSuperseded,
                "读取 Skill 后执行环境已变更，请重新提交输入",
            )
            .into());
        }
        let accepted = resident
            .handle
            .submit_input(input, Some(resident.input_driver))
            .await?;
        drop(publication);
        resident
            .session
            .flush()
            .await
            .map_err(RuntimeError::SessionStore)?;
        // 受理回执的身份就是 canonical InputRecord 的身份：Turn 只在后续执行时创建，
        // 因此这里返回输入身份而不是当时的空 turn id。
        Ok(accepted.input.id)
    }

    pub async fn cancel_agent(self: &Arc<Self>, agent_id: AgentId) -> Result<()> {
        self.agent(agent_id).await?;
        let resident = self.ensure_thread(agent_id).await?;
        resident.handle.interrupt_turn(None).await?;
        Ok(())
    }

    pub async fn cancel_agent_turn(
        self: &Arc<Self>,
        agent_id: AgentId,
        turn_id: TurnId,
    ) -> Result<()> {
        self.agent(agent_id).await?;
        let resident = self.ensure_thread(agent_id).await?;
        crate::runtime_input_cancel::cancel(&resident.handle, &turn_id).await
    }

    pub async fn delete_agent(&self, agent_id: AgentId) -> Result<()> {
        agents::delete_agent(self, agent_id).await
    }

    pub(super) async fn cleanup_agent_tool_output_namespace(
        &self,
        agent_id: AgentId,
    ) -> Result<()> {
        let namespace = self
            .artifact_files_root
            .join("tool-output")
            .join(agent_id.to_string());
        match tokio::fs::remove_dir_all(namespace).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn cleanup_tool_output_namespaces(
        &self,
        cutoff: std::time::SystemTime,
        batch_size: usize,
    ) -> Result<usize> {
        let root = self.artifact_files_root.join("tool-output");
        let live_agents = self
            .list_agents()
            .await
            .into_iter()
            .map(|agent| agent.id)
            .collect::<std::collections::HashSet<_>>();
        let mut namespaces = match tokio::fs::read_dir(&root).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error.into()),
        };
        let mut removed = 0;
        while let Some(namespace) = namespaces.next_entry().await? {
            if removed >= batch_size {
                break;
            }
            let Some(name) = namespace.file_name().to_str().map(ToString::to_string) else {
                tracing::warn!(path = %namespace.path().display(), "tool-output namespace is not valid UTF-8");
                continue;
            };
            let Ok(agent_id) = Uuid::parse_str(&name) else {
                tracing::warn!(path = %namespace.path().display(), "tool-output namespace has an invalid agent id");
                continue;
            };
            if !live_agents.contains(&agent_id) {
                tokio::fs::remove_dir_all(namespace.path()).await?;
                removed += 1;
                continue;
            }
            let mut calls = match tokio::fs::read_dir(namespace.path()).await {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            while removed < batch_size {
                let Some(call) = calls.next_entry().await? else {
                    break;
                };
                if call.metadata().await?.modified()? < cutoff {
                    if call.file_type().await?.is_dir() {
                        tokio::fs::remove_dir_all(call.path()).await?;
                    } else {
                        tokio::fs::remove_file(call.path()).await?;
                    }
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    pub(super) async fn close_agent(&self, agent_id: AgentId) -> Result<()> {
        agents::close_agent(self, agent_id).await
    }

    pub(super) async fn cleanup_agent_workspace(&self, agent_id: AgentId) -> Result<()> {
        let agent = self.agent(agent_id).await?;
        let project_id = agent.summary.read().await.project_id;
        let volume = if let Some(project_id) = project_id {
            let review_context = agent.review_context.read().await.clone();
            if let Some(context) = review_context.as_deref() {
                self.cleanup_project_review_context(project_id, context)
                    .await?;
                *agent.review_context.write().await = None;
            }
            self.workspace_manager
                .cleanup_agent_workspace(project_id, agent_id)
                .await?;
            project_agent_workspace_volume(&project_id.to_string(), &agent_id.to_string())
        } else {
            agent_workspace_volume(&agent_id.to_string())
        };
        self.deps.docker.delete_volume(&volume).await?;
        Ok(())
    }

    pub async fn cancel_task(self: &Arc<Self>, task_id: TaskId) -> Result<()> {
        tasks::cancel_task(&self.state, self, task_id).await
    }

    pub async fn delete_task(self: &Arc<Self>, task_id: TaskId) -> Result<()> {
        tasks::delete_task(&self.state, self, task_id).await
    }

    pub async fn upload_file(
        &self,
        agent_id: AgentId,
        path: String,
        content_base64: String,
    ) -> Result<usize> {
        agents::upload_file(self, agent_id, path, content_base64).await
    }

    pub async fn download_file_tar(&self, agent_id: AgentId, path: String) -> Result<Vec<u8>> {
        agents::download_file_tar(self, agent_id, path).await
    }

    pub async fn save_artifact(
        self: &Arc<Self>,
        agent_id: AgentId,
        path: String,
        display_name: Option<String>,
    ) -> Result<ArtifactInfo> {
        tasks::save_artifact(&self.state, self.as_ref(), agent_id, path, display_name).await
    }

    pub fn artifact_file_path(&self, info: &ArtifactInfo) -> PathBuf {
        tasks::artifact_file_path(&self.artifact_files_root, info)
    }

    pub(super) async fn save_task_plan(
        self: &Arc<Self>,
        agent_id: AgentId,
        title: String,
        markdown: String,
    ) -> Result<TaskSummary> {
        tasks::save_task_plan(&self.state, self.as_ref(), agent_id, title, markdown).await
    }

    pub(super) async fn submit_review_result(
        self: &Arc<Self>,
        agent_id: AgentId,
        passed: bool,
        findings: String,
        summary: String,
    ) -> Result<TaskReview> {
        tasks::submit_review_result(
            &self.state,
            self.as_ref(),
            agent_id,
            passed,
            findings,
            summary,
        )
        .await
    }

    pub(super) fn spawn_task_workflow(self: &Arc<Self>, task_id: TaskId) {
        let runtime = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(err) = tasks::run_task_workflow(&runtime.state, &runtime, task_id).await
                && let Ok(task) = runtime.task(task_id).await
            {
                let _ = runtime
                    .set_task_status(&task, TaskStatus::Failed, None, Some(err.to_string()))
                    .await;
            }
        });
    }

    pub(super) async fn spawn_task_role_agent(
        self: &Arc<Self>,
        parent_agent_id: AgentId,
        role: AgentRole,
        name: Option<String>,
    ) -> Result<AgentSummary> {
        // 父 Thread 必须先驻留：child 的容器从父容器克隆，父子 Thread 关系是产品事实。
        self.ensure_thread(parent_agent_id).await?;
        let parent = self.agent(parent_agent_id).await?;
        let parent_summary = parent.summary.read().await.clone();
        let role_id = pl_model::config::AgentRoleId::new(agent_role_label(role))?;
        let profile = self
            .mai_config
            .read()
            .await
            .models
            .resolve(&role_id)
            .map_err(RuntimeError::Model)?;
        let parent_container_id = self.container_id(parent_agent_id).await?;
        // 冻结 Profile 的账号、模型、推理强度和系统指令，在创建产品记录时写入 child。
        // child 的驻留 Thread 随后由产品创建流程统一装配。
        let resource = self
            .create_agent_resource_with_container_source(
                AgentId::new_v4(),
                CreateAgentRequest {
                    name,
                    provider_id: Some(profile.account_id.to_string()),
                    model: Some(profile.model.base.slug.clone()),
                    reasoning_effort: profile.effort.map(|effort| effort.as_str().to_string()),
                    docker_image: Some(parent_summary.docker_image.clone()),
                    parent_id: Some(parent_agent_id),
                    system_prompt: Some(agents::task_role_system_prompt(role).to_string()),
                },
                agents::ContainerSource::CloneFrom {
                    parent_container_id,
                    docker_image: parent_summary.docker_image.clone(),
                    workspace_volume: None,
                },
                parent_summary.task_id,
                parent_summary.project_id,
                Some(role),
            )
            .await?;
        self.register_prepared_agent(resource).await
    }

    pub(super) async fn start_agent_turn(
        self: &Arc<Self>,
        agent_id: AgentId,
        message: String,
    ) -> Result<TurnId> {
        self.send_message(agent_id, message, Vec::new()).await
    }

    pub(super) async fn wait_agent(
        &self,
        agent_id: AgentId,
        timeout: Duration,
    ) -> Result<AgentSummary> {
        tokio::time::timeout(timeout, self.wait_thread_settled(agent_id))
            .await
            .map_err(|_| RuntimeError::InvalidInput("waiting for agent timed out".to_string()))??;
        Ok(self.get_agent(agent_id).await?.summary)
    }

    /// 等待这条输入的持久终态，允许同一 Thread 上的其他输入继续执行。
    pub(super) async fn wait_agent_turn(
        &self,
        agent_id: AgentId,
        input_id: &str,
        cancellation_token: &CancellationToken,
    ) -> Result<ThreadWaitOutcome> {
        let resident = self.ensure_thread(agent_id).await?;
        let reader = resident.session.history();
        let mut updates = resident.handle.subscribe();
        let mut checked_sequence = None;
        loop {
            let state = tokio::select! {
                state = updates.next() => state,
                () = cancellation_token.cancelled() => return Err(RuntimeError::TurnCancelled),
            }
            .ok_or_else(|| RuntimeError::ThreadNotFound(agent_id.to_string()))?;
            let status = thread_projection::status(&state);
            let settled = matches!(status, ThreadStatus::Idle | ThreadStatus::Faulted);
            let input_pending = state
                .inputs
                .iter()
                .any(|record| record.input.id == input_id)
                || state
                    .turns
                    .iter()
                    .any(|turn| turn.input_id.as_deref() == Some(input_id));
            if !settled && (input_pending || checked_sequence == Some(state.commit_sequence)) {
                continue;
            }
            let snapshot = tokio::select! {
                result = async {
                    resident.session.flush_history().await.map_err(RuntimeError::SessionStore)?;
                    projects::review::history::snapshot(&reader, agent_id, input_id).await
                } => result?,
                () = cancellation_token.cancelled() => return Err(RuntimeError::TurnCancelled),
            };
            checked_sequence = Some(state.commit_sequence);
            if snapshot.history.is_some()
                || snapshot.history_status == ProjectReviewHistoryStatus::NotStarted
            {
                return Ok(ThreadWaitOutcome {
                    last_turn: snapshot.history.map(|history| history.turn),
                });
            }
            if settled {
                return Err(RuntimeError::InvalidInput(format!(
                    "Review 输入 {input_id} 缺少可确认的终态"
                )));
            }
        }
    }

    /// 订阅一个驻留 Thread，直到它空闲或故障。
    async fn wait_thread_settled(&self, agent_id: AgentId) -> Result<()> {
        let resident = self.ensure_thread(agent_id).await?;
        let mut snapshots = resident.handle.subscribe();
        while let Some(snapshot) = snapshots.next().await {
            match thread_projection::status(&snapshot) {
                ThreadStatus::Idle | ThreadStatus::Faulted => return Ok(()),
                ThreadStatus::Closed | ThreadStatus::CloseFailed => {
                    return Err(RuntimeError::ThreadNotFound(agent_id.to_string()));
                }
                ThreadStatus::Queued
                | ThreadStatus::Running
                | ThreadStatus::WaitingInteraction
                | ThreadStatus::Cancelling
                | ThreadStatus::Closing => continue,
            }
        }
        Err(RuntimeError::ThreadNotFound(agent_id.to_string()))
    }

    /// 把一个驻留 Thread 的 canonical 状态投影成产品摘要与权威首帧。
    ///
    /// typed 累计用量来自 core 的 [`pl_core::thread::UsageSummary`]，产品摘要里不保留任何
    /// 从旧 `thread_runtime` 或 SQLite 原始表反推的用量。
    async fn project_agent_thread(
        &self,
        agent: &crate::state::AgentRecord,
        state: &pl_core::thread::ThreadSnapshot,
    ) -> Result<(AgentSummary, ThreadSnapshot)> {
        let mut summary = agent.summary.read().await.clone();
        summary.usage = canonical_usage(&state.usage_summary, summary.updated_at.timestamp());
        summary.last_turn = self.last_terminal_turn(summary.id).await?;
        let active_mcp_servers = agent.active_mcp_servers.read().await;
        let thread = project_thread_snapshot(&summary, state, &active_mcp_servers)?;
        summary.runtime = Some(thread.clone());
        Ok((summary, thread))
    }
}

fn tool_artifact_integrity(error: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::History(pl_studio_runtime::history::HistoryError::Integrity(
        format!("工具产物完整性校验失败：{error}"),
    ))
}

/// 一次“等待到稳定”的 canonical 结果。
///
/// 最近一条已提交的终态 Turn（core typed 投影，不从工具文本猜测）。
pub(crate) struct ThreadWaitOutcome {
    /// 最近一条终态 Turn；没有可读终态时为 `None`。
    pub last_turn: Option<Turn>,
}

impl ThreadWaitOutcome {
    /// 最近一条终态 Turn 是否被取消。
    pub(crate) fn last_turn_cancelled(&self) -> bool {
        matches!(
            self.last_turn.as_ref().map(|turn| &turn.state),
            Some(TurnState::Cancelled(_))
        )
    }
}

pub(crate) fn project_thread_snapshot(
    summary: &AgentSummary,
    state: &pl_core::thread::ThreadSnapshot,
    active_mcp_servers: &[String],
) -> Result<ThreadSnapshot> {
    let mode = product_thread_mode(summary);
    let (workspace_mode, workspace_path) = match summary.workspace.as_ref() {
        Some(assignment) => {
            let mode = match assignment.mode {
                pl_protocol::AgentWorkspaceMode::Worktree
                | pl_protocol::AgentWorkspaceMode::Review => {
                    pl_studio_runtime::ThreadWorkspaceMode::Worktree
                }
                pl_protocol::AgentWorkspaceMode::Unrestricted
                | pl_protocol::AgentWorkspaceMode::Directory => {
                    pl_studio_runtime::ThreadWorkspaceMode::Local
                }
            };
            (mode, assignment.root.clone())
        }
        None if summary.project_id.is_some() => (
            pl_studio_runtime::ThreadWorkspaceMode::Local,
            crate::projects::workspace::AGENT_WORKSPACE_REPO_PATH.to_string(),
        ),
        None => (
            pl_studio_runtime::ThreadWorkspaceMode::Local,
            "/workspace".to_string(),
        ),
    };
    let metadata = thread_projection::ThreadProjectionMetadata {
        mode,
        workspace_mode,
        workspace_path: &workspace_path,
        active_mcp_servers,
    };
    thread_projection::project_snapshot(summary, state, &metadata)
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))
}

/// Review 会话使用 Review Mode，Task/Project 会话使用 Task Mode，其余使用 Simple Mode。
fn product_thread_mode(summary: &AgentSummary) -> ThreadModeId {
    if summary.review_run_id.is_some() {
        return ThreadModeId::new(crate::skills::REVIEW_MODE_ID)
            .expect("mai Review Mode is a valid Thread ModeId");
    }
    ThreadModeId::auto()
}

/// 将 PL 累计用量投影到 Agent 与 Review 的共享产品结构。
pub(crate) fn canonical_usage(
    usage: &pl_core::thread::UsageSummary,
    updated_at: i64,
) -> RuntimeUsageSnapshot {
    let binding = usage.binding.as_ref();
    let totals = &usage.totals;
    RuntimeUsageSnapshot {
        has_incomplete_usage: usage.has_incomplete_usage(),
        model: binding.map_or_else(String::new, |binding| binding.model.clone()),
        context_window: binding.and_then(|binding| binding.context_window),
        latest_context_tokens: usage.context.tokens,
        prompt_tokens: totals.prompt_tokens,
        completion_tokens: totals.completion_tokens,
        cached_prompt_tokens: totals.cached_prompt_tokens,
        cache_write_tokens: totals.cache_write_tokens,
        cache_miss_tokens: usage
            .cache
            .input_tokens
            .saturating_sub(usage.cache.read_tokens),
        reasoning_tokens: totals.reasoning_tokens,
        inference_count: totals.inference_count,
        total_tokens: totals.total_tokens,
        estimated_costs: runtime_cost_amounts(&usage.pricing.estimated_costs),
        estimated_cache_savings: runtime_cost_amounts(&usage.pricing.estimated_cache_savings),
        has_unpriced_usage: usage.pricing.incomplete,
        updated_at,
    }
}

fn runtime_cost_amounts(
    costs: &[pl_core::thread::UsageCost],
) -> Vec<mai_protocol::RuntimeCostAmount> {
    costs
        .iter()
        .map(|cost| mai_protocol::RuntimeCostAmount {
            currency: cost.currency.clone(),
            amount: cost.amount,
        })
        .collect()
}

impl AgentRuntime {
    /// 从 pl-core 的 typed 持久化历史读取最近一条完整终态 Turn。
    pub(crate) async fn last_terminal_turn(&self, agent_id: AgentId) -> Result<Option<Turn>> {
        Ok(self
            .thread_turns(agent_id.to_string(), None, 1)
            .await?
            .turns
            .into_iter()
            .next()
            .map(|history| history.turn))
    }
}
