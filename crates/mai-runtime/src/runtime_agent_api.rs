use super::*;

impl AgentRuntime {
    /// 等待一个 Thread 的提交水位达到 `revision` 且已经 durable。
    ///
    /// 只观察 canonical Thread 的 typed 持久化事实（提交水位与 durable 水位），不读取旧
    /// store 的 thread runtime，也不解释任何 SQLite 原始表。
    pub(crate) async fn await_agent_durable(&self, agent_id: AgentId, revision: u64) -> Result<()> {
        let resident = self.ensure_thread(agent_id).await?;
        if durable_through(&resident.handle.snapshot(), revision) {
            return Ok(());
        }
        resident
            .handle
            .flush()
            .await
            .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
        let mut snapshots = resident.handle.subscribe();
        loop {
            let Some(snapshot) = snapshots.next().await else {
                return Err(durable_wait_closed(agent_id, revision));
            };
            if durable_through(&snapshot, revision) {
                return Ok(());
            }
            if snapshot.lifecycle == any_agent::thread::ThreadLifecycle::Closed {
                return Err(durable_wait_closed(agent_id, revision));
            }
        }
    }

    pub async fn update_agent(
        &self,
        agent_id: AgentId,
        request: UpdateAgentRequest,
    ) -> Result<AgentSummary> {
        self.update_resident_model(agent_id, request).await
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

    pub(crate) async fn tool_output_artifact(
        &self,
        agent_id: AgentId,
        call_id: &str,
        selection: agents::ArtifactSelection<'_>,
    ) -> Result<(ToolOutputArtifactInfo, PathBuf)> {
        agents::tool_output_artifact(self, agent_id, call_id, selection).await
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
    ) -> Result<mai_protocol::InputId> {
        let agent = self.agent(agent_id).await?;
        let summary = agent.summary.read().await.clone();
        if summary.resource.state != AgentResourceState::Ready {
            return Err(RuntimeError::ThreadNotFound(summary.id.to_string()));
        }
        let resident = self.ensure_thread(agent_id).await?;
        let state = resident.handle.snapshot();
        if state.lifecycle != any_agent::thread::ThreadLifecycle::Open {
            return Err(RuntimeError::ThreadNotFound(summary.id.to_string()));
        }
        let mut input = product_message_input(message.clone(), skill_mentions.clone())?;
        let catalog = agent.skill_catalog.read().await.clone();
        match catalog {
            Some(catalog) => {
                if let Some(instruction) = catalog.user_instruction(&message, &skill_mentions) {
                    input
                        .context
                        .push(any_agent::context::ContextContent::Text {
                            text: instruction.into(),
                        });
                }
            }
            None if !skill_mentions.is_empty() => {
                return Err(RuntimeError::InvalidInput(
                    "this Thread has no enabled Skill catalog".to_string(),
                ));
            }
            None => {}
        }
        // 消息依旧授权队列驱动。参考换代的 SDK hold 独立推迟执行，并在发布后唤醒原队列。
        let accepted = resident
            .handle
            .submit_input(input, Some(resident.input_driver))
            .await?;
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
        // 取消是 SDK 控制面：已有控制 owner 时按精确身份取消，
        // 不为取消去装配完整审查工具/frozen view。
        let Some(resident) = self.resident_thread(agent_id) else {
            return Err(RuntimeError::InvalidInput(format!(
                "cancel requires a live control owner for agent `{agent_id}`; no owner is resident"
            )));
        };
        // 同一身份感知流程：命中的运行轮按 turn 中断，未消费的受理输入按 input 丢弃。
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

    pub fn tool_output_artifact_file_path(
        &self,
        agent_id: AgentId,
        call_id: &str,
        artifact_id: &str,
        name: &str,
    ) -> PathBuf {
        let namespace = agent_id.to_string();
        crate::turn::container::tool_output_artifact_file_path(
            &self.artifact_files_root,
            &namespace,
            call_id,
            artifact_id,
            name,
        )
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

    pub(super) async fn create_task_phase_agent(
        self: &Arc<Self>,
        parent_agent_id: AgentId,
        role: AgentRole,
        name: Option<String>,
    ) -> Result<AgentSummary> {
        // 父 Thread 必须先驻留：child 的容器从父容器克隆，父子 Thread 关系是产品事实。
        self.ensure_thread(parent_agent_id).await?;
        let parent = self.agent(parent_agent_id).await?;
        let parent_summary = parent.summary.read().await.clone();
        let role_id = any_agent::model::AgentRoleId::new(agent_role_label(role))?;
        let profile = self
            .mai_config
            .read()
            .await
            .models
            .resolve(&role_id)
            .map_err(RuntimeError::Model)?;
        let parent_lease = self.environment_lease(parent_agent_id).await?;
        let admission = self.references.admissions.agent(parent_agent_id);
        let lifecycle = admission.lifecycle.lock().await;
        parent_lease.ensure_active()?;
        let parent_container_id = parent_lease.container_id().to_owned();
        // 冻结 Profile 的 provider/model/effort 与系统指令在创建产品记录时就写入 child，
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
                    parent_container_id: parent_container_id.clone(),
                    docker_image: parent_summary.docker_image.clone(),
                    workspace_volume: None,
                },
                parent_summary.task_id,
                parent_summary.project_id,
                Some(role),
            )
            .await?;
        // Docker commit 不包含命名卷。先复制任务文件，再发布下一阶段的 SDK Agent。
        let next_lease = self.references.leases.acquire(resource.id()).await?;
        self.deps
            .docker
            .copy_task_workspace(&parent_container_id, next_lease.container_id())
            .await?;
        drop(lifecycle);
        self.register_prepared_agent(resource).await
    }

    pub(super) async fn start_agent_turn(
        self: &Arc<Self>,
        agent_id: AgentId,
        message: String,
    ) -> Result<mai_protocol::InputId> {
        self.send_message(agent_id, message, Vec::new()).await
    }

    pub(super) async fn wait_agent(
        &self,
        agent_id: AgentId,
        timeout: Duration,
    ) -> Result<AgentSummary> {
        tokio::time::timeout(timeout, self.wait_thread_settled(agent_id, None))
            .await
            .map_err(|_| RuntimeError::InvalidInput("waiting for agent timed out".to_string()))??;
        Ok(self.get_agent(agent_id).await?.summary)
    }

    /// 等待指定轮次到达终态：普通轮按受理输入，SDK 续跑轮按真实 turn。
    ///
    /// 两种身份不可互换：续跑轮没有受理输入，绝不用 turn 冒充输入。
    pub(super) async fn wait_agent_turn(
        &self,
        agent_id: AgentId,
        identity: &crate::projects::review::ReviewTurnIdentity,
        cancellation_token: &CancellationToken,
    ) -> Result<ThreadWaitOutcome> {
        use crate::projects::review::ReviewTurnIdentity;
        use any_agent::thread::{ThreadLifecycle, TurnState as CoreState, input::InputState};
        let resident = self.ensure_thread(agent_id).await?;
        let mut snapshots = resident.handle.subscribe();
        let input_id = match identity {
            ReviewTurnIdentity::Input(input_id) => Some(input_id),
            ReviewTurnIdentity::Turn(_) => None,
        };
        loop {
            let snapshot = tokio::select! {
                biased;
                () = cancellation_token.cancelled() => return Err(RuntimeError::TurnCancelled),
                next = snapshots.next() => next.ok_or_else(|| RuntimeError::ThreadNotFound(agent_id.to_string()))?,
            };
            let turn = snapshot.turns.iter().rev().find(|turn| match identity {
                ReviewTurnIdentity::Input(input_id) => turn.input_id.as_ref() == Some(input_id),
                ReviewTurnIdentity::Turn(turn_id) => turn.turn_id == *turn_id,
            });
            let input = input_id.and_then(|input_id| {
                snapshot
                    .inputs
                    .iter()
                    .find(|entry| &entry.input.id == input_id)
                    .map(|entry| &entry.state)
                    .or_else(|| {
                        snapshot
                            .terminal_inputs
                            .iter()
                            .find(|entry| &entry.id == input_id)
                            .map(|entry| &entry.state)
                    })
            });
            if matches!(input, Some(InputState::Discarded)) && turn.is_none() {
                return Err(RuntimeError::TurnCancelled);
            }
            if turn.is_some_and(|turn| turn.state != CoreState::Running)
                || (turn.is_none() && input_id.is_some() && !matches!(input, Some(InputState::Pending)))
            {
                let history = tokio::select! {
                    biased;
                    () = cancellation_token.cancelled() => return Err(RuntimeError::TurnCancelled),
                    history = self.completed_thread_turn_by_identity(agent_id, identity) => history?,
                };
                if let Some(history) = history {
                    return Ok(ThreadWaitOutcome {
                        last_turn: Some(history.turn),
                    });
                }
                if turn.is_none() && input.is_none() && input_id.is_some() {
                    return Err(RuntimeError::InvalidInput(format!(
                        "找不到已受理输入 {}",
                        identity.key()
                    )));
                }
            }
            if snapshot.lifecycle == ThreadLifecycle::Closed {
                return Err(RuntimeError::ThreadNotFound(agent_id.to_string()));
            }
            if thread_projection::status(&snapshot) == ThreadStatus::Faulted {
                return Err(RuntimeError::InvalidInput(format!(
                    "轮次 {} 未完成：Thread 已故障",
                    identity.key()
                )));
            }
        }
    }

    /// 订阅一个驻留 Thread，直到它空闲或故障；取消令牌命中则立即返回取消。
    pub(super) async fn wait_thread_settled(
        &self,
        agent_id: AgentId,
        cancellation: Option<&CancellationToken>,
    ) -> Result<any_agent::thread::ThreadSnapshot> {
        let resident = self.ensure_thread(agent_id).await?;
        let mut snapshots = resident.handle.subscribe();
        loop {
            let next = match cancellation {
                Some(token) => tokio::select! {
                    snapshot = snapshots.next() => snapshot,
                    () = token.cancelled() => return Err(RuntimeError::TurnCancelled),
                },
                None => snapshots.next().await,
            };
            let Some(snapshot) = next else {
                return Err(RuntimeError::ThreadNotFound(agent_id.to_string()));
            };
            match thread_projection::status(&snapshot) {
                ThreadStatus::Idle | ThreadStatus::Faulted => return Ok(snapshot),
                ThreadStatus::Closed => {
                    return Err(RuntimeError::ThreadNotFound(agent_id.to_string()));
                }
                ThreadStatus::Queued
                | ThreadStatus::Running
                | ThreadStatus::WaitingTool
                | ThreadStatus::WaitingInteraction
                | ThreadStatus::Cancelling
                | ThreadStatus::Closing => continue,
            }
        }
    }

    /// 把一个驻留 Thread 的 canonical 状态投影成产品摘要与权威首帧。
    ///
    /// typed 累计用量来自 core 的 [`any_agent::thread::UsageSummary`]，产品摘要里不保留任何
    /// 从旧 `thread_runtime` 或 SQLite 原始表反推的用量。
    async fn project_agent_thread(
        &self,
        agent: &crate::state::AgentRecord,
        state: &any_agent::thread::ThreadSnapshot,
    ) -> Result<(AgentSummary, ThreadSnapshot)> {
        let mut summary = agent.summary.read().await.clone();
        summary.usage = thread_projection::project_usage_snapshot(
            &state.usage_summary,
            summary.updated_at.timestamp(),
        );
        summary.last_turn = self
            .completed_thread_turn(summary.id, None)
            .await?
            .map(|history| history.turn);
        let active_mcp_servers = agent.active_mcp_servers.read().await;
        let thread = project_thread_snapshot(&summary, state, &active_mcp_servers)?;
        summary.runtime = Some(thread.clone());
        Ok((summary, thread))
    }
}

/// 指定输入所对应的已提交终态轮次（core typed 投影）。
pub(crate) struct ThreadWaitOutcome {
    /// 最近一条终态 Turn；没有可读终态时为 `None`。
    pub last_turn: Option<Turn>,
}

impl ThreadWaitOutcome {
    /// 对应的终态 Turn 是否被取消。
    pub(crate) fn last_turn_cancelled(&self) -> bool {
        matches!(
            self.last_turn.as_ref().map(|turn| &turn.state),
            Some(TurnState::Cancelled(_))
        )
    }
}

/// 产品消息在 [`any_agent::thread::input::ThreadInput`] 中的 payload 格式。
///
/// `context` 承载模型可见的用户文本，payload 只承载产品路由事实（技能提及）。消费这条
/// payload 的 turn 准备路径由 Thread 装配所有权负责读取；它必须按格式与版本解码，不得
/// 从非类型化 metadata 猜测。
const PRODUCT_MESSAGE_FORMAT: &str = "mai.thread.message";
const PRODUCT_MESSAGE_VERSION: u32 = 1;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ProductMessagePayload<'a> {
    text: &'a str,
    skill_mentions: &'a [String],
}

/// 由一条产品消息构造 canonical [`any_agent::thread::input::ThreadInput`]。
///
/// 输入身份由产品生成，正文同时进入模型可见 context；技能提及只进入 payload，不改变模型
/// 可见文本。
fn product_message_input(
    message: String,
    skill_mentions: Vec<String>,
) -> Result<any_agent::thread::input::ThreadInput> {
    let content = serde_json::to_string(&ProductMessagePayload {
        text: &message,
        skill_mentions: &skill_mentions,
    })
    .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
    let payload = any_agent::context::OpaquePayload::new(
        PRODUCT_MESSAGE_FORMAT,
        PRODUCT_MESSAGE_VERSION,
        content,
    )
    .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
    Ok(any_agent::thread::input::ThreadInput {
        purpose: any_agent::thread::input::InputPurpose::Message,
        id: Uuid::new_v4().to_string(),
        payload,
        context: vec![any_agent::context::ContextContent::Text {
            text: message.into(),
        }],
    })
}

/// 用产品元数据与 canonical Thread 状态投影产品首帧。
///
/// 会话级位置取产品容器工作区；child 的冻结工作区收据优先于根 Agent 的项目默认路径。
pub(crate) fn project_thread_snapshot(
    summary: &AgentSummary,
    state: &any_agent::thread::ThreadSnapshot,
    active_mcp_servers: &[String],
) -> Result<ThreadSnapshot> {
    let mode = product_thread_mode(summary);
    let (workspace_mode, workspace_path) = match summary.workspace.as_ref() {
        Some(assignment) => {
            let mode = match assignment.mode {
                mai_protocol::AgentWorkspaceMode::Worktree
                | mai_protocol::AgentWorkspaceMode::Review => {
                    mai_protocol::ThreadWorkspaceMode::Worktree
                }
                mai_protocol::AgentWorkspaceMode::Unrestricted
                | mai_protocol::AgentWorkspaceMode::Directory => {
                    mai_protocol::ThreadWorkspaceMode::Local
                }
            };
            (mode, assignment.root.clone())
        }
        None if summary.project_id.is_some() => (
            mai_protocol::ThreadWorkspaceMode::Local,
            crate::projects::workspace::AGENT_WORKSPACE_REPO_PATH.to_string(),
        ),
        None => (
            mai_protocol::ThreadWorkspaceMode::Local,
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
    if summary.task_id.is_some() || summary.project_id.is_some() {
        ThreadModeId::task()
    } else {
        ThreadModeId::simple()
    }
}

/// 提交水位已覆盖 `revision`，且挂载存储时 durable 水位也已追上。
fn durable_through(snapshot: &any_agent::thread::ThreadSnapshot, revision: u64) -> bool {
    snapshot.commit_sequence >= revision
        && (!snapshot.persistence.attached || snapshot.persistence.durable_sequence >= revision)
}

fn durable_wait_closed(agent_id: AgentId, revision: u64) -> RuntimeError {
    RuntimeError::InvalidInput(format!(
        "Thread `{agent_id}` closed before revision {revision} became durable"
    ))
}
