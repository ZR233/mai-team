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
        Ok(self.observe_thread_read(agent_id).await?.into_detail())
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
                // 此时 canonical Turn 尚未创建。仅把用户已选正文加入输入，不将接受前的
                // 加载结果当作本 Thread 已提交的 Skill 激活。
                let loaded = catalog
                    .load_user_invocations_with_selections(
                        &message,
                        &skill_mentions,
                        &input.id,
                        tokio_util::sync::CancellationToken::new(),
                    )
                    .await?;
                if let Some(instruction) = loaded.instruction {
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
        // 取消是 SDK 控制面：常驻 owner 直接按精确身份取消；没有常驻 owner 时
        // 由仅控制 owner 打开同一会话表达取消，两种情况都不装配完整审查工具/frozen view。
        // 同一身份感知流程：命中的运行轮按 turn 中断，未消费的受理输入按 input 丢弃。
        if let Some(resident) = self.resident_thread(agent_id) {
            return crate::runtime_input_cancel::cancel(&resident.handle, &turn_id).await;
        }
        self.cancel_without_resident(agent_id, &turn_id).await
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
        let role_id = pl_model::config::AgentRoleId::new(agent_role_label(role))?;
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
                    model: Some(profile.model.spec.metadata.model_id.clone()),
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
    /// 完成条件直接来自既有持久终态（[`Self::completed_thread_turn_by_identity`] →
    /// `SessionReadLease::completed_turn` → archive `terminal_turns`），不以该轮是否仍在 SDK
    /// 活动窗口、是否存在 `input_id` 或是否仍 `Running` 为门槛：新 SDK 的活动窗口只保留
    /// Running，恢复轮结束后就离开窗口，但终态事实仍在 SQLite。
    ///
    /// 两个身份都先登记 archive 水位通知再查询；SDK 观察或 durable 通知到达后重查，避免 SDK
    /// 终态已发布而 SQLite 尚未落盘时错过最后一次提交。Input 的显式丢弃与 Consumed 都不算
    /// 执行完成；真实取消、故障与存储失败仍按原语义返回。这里不为等待创建执行 owner。
    pub(super) async fn wait_agent_turn(
        &self,
        agent_id: AgentId,
        identity: &crate::projects::review::ReviewTurnIdentity,
        cancellation_token: &CancellationToken,
    ) -> Result<ThreadWaitOutcome> {
        let agent = self.agent(agent_id).await?;
        crate::runtime_thread_events::ensure_readable_product_thread(&*agent.summary.read().await)?;

        // 先登记两个真实通知源：archive 水位（权威完成事实）与 registry 发布变化（owner 换代）。
        let mut durable = {
            let reader = self.session_history.read(agent_id).await?;
            let subscription = reader.subscribe_durable().await?;
            // 读租约只用于登记；守卫单独保留 Slot 身份，不占读锁、不持 writer。
            reader.release();
            subscription
        };
        let mut publications = self.agent_registry.subscribe_publication();
        let mut durable_open = true;
        let mut publications_open = true;
        // 最近一次取到的已发布代端口；每代只在建立时读取一次原子基线。
        let mut live = None;
        loop {
            // 1. 持久终态：Input/Turn 两类身份都直接按真实持久事实查询。
            if let Some(history) = self
                .completed_thread_turn_by_identity(agent_id, identity)
                .await?
            {
                return Ok(ThreadWaitOutcome {
                    last_turn: Some(history.turn),
                });
            }
            // 显式丢弃是真实取消，即使当前没有 live owner 也要从持久切面识别；它不等于完成。
            if let crate::projects::review::ReviewTurnIdentity::Input(input_id) = identity
                && durable_input_discarded(self, agent_id, input_id).await?
            {
                return Err(RuntimeError::TurnCancelled);
            }

            // 2. 取一次当前已发布代的原子视图；半装配或已撤销发布不会出现。
            if live.is_none()
                && let Some(observation) = self.agent_registry.observe_published(agent_id)
            {
                live_turn_failure(&observation.snapshot.view, identity, agent_id)?;
                live = Some(observation);
            }

            // 3. 等下一个真实事件：取消、archive 水位前进、发布代变化或同代 SDK 快照。
            let mut ended = false;
            {
                // 没有同代端口时这一支永远挂起；有端口时只跟随它自己的合并快照流。
                let subscription = live
                    .as_mut()
                    .map(|observation| &mut observation.subscription);
                let wait_snapshot = async {
                    match subscription {
                        Some(subscription) => subscription.next().await,
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    biased;
                    () = cancellation_token.cancelled() => return Err(RuntimeError::TurnCancelled),
                    result = durable.changed(), if durable_open => {
                        if !result {
                            // 写端已释放：保留已登记事实，后续只依赖 SDK 与发布变化。
                            durable_open = false;
                        }
                    }
                    result = publication_changed(&mut publications), if publications_open => {
                        match result {
                            // 全局发布信号只是失效通知：任何变化都要重查目标 Agent 的真实
                            // 状态，不能按最后一次变化的身份过滤，否则会漏掉被覆盖的发布。
                            Ok(()) => ended = true,
                            Err(_) => publications_open = false,
                        }
                    }
                    snapshot = wait_snapshot => {
                        match snapshot {
                            Some(snapshot) => live_turn_failure(&snapshot, identity, agent_id)?,
                            None => ended = true,
                        }
                    }
                }
            }
            if ended {
                live = None;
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
                | ThreadStatus::Closing
                // 驻留订阅只投影 live 状态；冷态来源不会走到这里。
                | ThreadStatus::Unobserved => continue,
            }
        }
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

/// 从 SDK 实时视图解释非完成语义：显式丢弃输入、Thread 关闭与故障。
///
/// 终态一律由持久事实决定，这里不把“活动窗口里该轮已终态”当成完成：SDK 终态可能先于
/// SQLite append，提前放行会漏掉最后一次提交。`Consumed` 只说明输入被消费，不是执行完成。
fn live_turn_failure(
    snapshot: &any_agent::thread::ThreadSnapshot,
    identity: &crate::projects::review::ReviewTurnIdentity,
    agent_id: AgentId,
) -> Result<()> {
    use crate::projects::review::ReviewTurnIdentity;
    use any_agent::thread::{ThreadLifecycle, input::InputState};

    let turn = snapshot.turns.iter().rev().find(|turn| match identity {
        ReviewTurnIdentity::Input(input_id) => turn.input_id.as_ref() == Some(input_id),
        ReviewTurnIdentity::Turn(turn_id) => turn.turn_id == *turn_id,
    });
    if let ReviewTurnIdentity::Input(input_id) = identity {
        let input = snapshot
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
            });
        // 显式丢弃是产品取消，不是执行完成。
        if matches!(input, Some(InputState::Discarded)) && turn.is_none() {
            return Err(RuntimeError::TurnCancelled);
        }
    }
    if snapshot.lifecycle == ThreadLifecycle::Closed {
        return Err(RuntimeError::ThreadNotFound(agent_id.to_string()));
    }
    if thread_projection::status(snapshot) == ThreadStatus::Faulted {
        return Err(RuntimeError::InvalidInput(format!(
            "轮次 {} 未完成：Thread 已故障",
            identity.key()
        )));
    }
    Ok(())
}

/// 等待下一次发布状态变化。
///
/// 通道是电平触发的失效通知，不携带身份：任何变化都返回，由调用方重读目标 Agent 的真实
/// registry 状态。按“最后一次变化的 AgentId”过滤，会在两次唤醒之间被其他 Agent 覆盖时
/// 漏掉目标自己的发布，只能靠 feed EOF 收敛。
async fn publication_changed(
    publications: &mut tokio::sync::watch::Receiver<()>,
) -> std::result::Result<(), tokio::sync::watch::error::RecvError> {
    publications.changed().await
}

/// 持久切面中该输入是否已被显式丢弃。
///
/// 只读 archive 最新一次提交的 SDK 快照：`Consumed` 是消费事实，不是丢弃，也不是执行完成；
/// 没有持久切面时返回 `false`，不推断任何取消。
pub(super) async fn durable_input_discarded(
    runtime: &AgentRuntime,
    agent_id: AgentId,
    input_id: &str,
) -> Result<bool> {
    let Some(latest) = runtime
        .session_history
        .read(agent_id)
        .await?
        .latest_export()
        .await?
    else {
        return Ok(false);
    };
    use any_agent::thread::input::InputState;
    let state = &latest.export.state;
    let discarded = |state: &InputState| matches!(state, InputState::Discarded);
    Ok(state
        .inputs
        .iter()
        .find(|entry| entry.input.id == input_id)
        .is_some_and(|entry| discarded(&entry.state))
        || state
            .terminal_inputs
            .iter()
            .find(|entry| entry.id == input_id)
            .is_some_and(|entry| discarded(&entry.state)))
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
    observation: &mai_protocol::ThreadObservation,
    active_mcp_servers: Option<&[String]>,
) -> Result<ThreadSnapshot> {
    let (workspace_mode, workspace_path) = product_workspace(summary);
    let metadata = thread_projection::ThreadProjectionMetadata {
        mode: product_thread_mode(summary),
        workspace_mode,
        workspace_path: &workspace_path,
        active_mcp_servers,
    };
    thread_projection::project_snapshot(summary, state, observation, &metadata)
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))
}

/// 尚未建立任何 SDK 观察事实时的产品元数据快照。
///
/// 只使用产品自身已知的实体元数据；不调用 SDK 空快照，也不伪造 usage/interaction。
pub(crate) fn project_uninitialized_thread_snapshot(
    summary: &AgentSummary,
) -> Result<ThreadSnapshot> {
    let (workspace_mode, workspace_path) = product_workspace(summary);
    let metadata = thread_projection::ThreadProjectionMetadata {
        mode: product_thread_mode(summary),
        workspace_mode,
        workspace_path: &workspace_path,
        active_mcp_servers: None,
    };
    Ok(thread_projection::project_uninitialized_snapshot(
        summary, &metadata,
    ))
}

/// 会话级工作区位置：child 的冻结工作区收据优先于根 Agent 的项目默认路径。
fn product_workspace(summary: &AgentSummary) -> (mai_protocol::ThreadWorkspaceMode, String) {
    match summary.workspace.as_ref() {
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
    }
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
