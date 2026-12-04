use std::sync::Arc;

use mai_protocol::{AgentId, AgentRole, AgentSummary};

use crate::Result;
use crate::state::AgentRecord;

mod container;
mod create;
mod delete;
mod files;
mod model;
mod observability;
mod output_artifacts;
pub(crate) mod profiles;
mod purge;
mod recovery;

pub(crate) use container::{
    AgentContainerOps, AgentContainerStartRequest, AgentContainerStatusChange,
    AgentMcpStatusChange, ContainerSource, ensure_agent_container_with_source,
};
pub(crate) use create::{
    AgentCreateOps, CreateAgentRecordContext, CreatedAgentRecord, create_agent_record,
};
pub(crate) use delete::{AgentDeleteOps, delete_agent, rollback_unregistered_agent};
pub(crate) use files::{AgentFileOps, download_file_tar, upload_file};
pub(crate) use model::normalize_reasoning_effort;
pub(crate) use observability::{
    AgentObservabilityOps, agent_logs, tool_output_artifact, tool_trace, tool_traces,
};
pub(crate) use output_artifacts::{
    ArtifactSelection, find as find_tool_output_artifact,
    find_command as find_command_output_artifact,
};
pub(crate) use purge::{AgentPurgeOps, descendant_delete_order, purge_agent_records};
pub(crate) use recovery::{
    AgentResourceRecoveryOps, AgentResourceRecoveryRequest, PreparedAgentWorkspace,
    agent_resource_recovery_retry_request, recover_agent_resources,
};

/// 关闭产品资源时所需的最小端口；framework 生命周期由 PL 独占。
///
/// `close` 只释放执行环境：容器、binding 与软件数据必须保留，让后续 `ensure` 能重新验证
/// 并复用同一环境。真正删除容器与工作区只发生在明确授权的 [`AgentDeleteOps`] 路径。
pub(crate) trait AgentCloseOps: Send + Sync {
    fn agent(
        &self,
        agent_id: AgentId,
    ) -> impl std::future::Future<Output = Result<Arc<AgentRecord>>> + Send;

    /// 停止（不删除）该 Agent 的执行环境，并撤销其固定环境租约。
    ///
    /// `container_id` 是最后一次验证通过的环境收据：内存容器句柄优先，其次取持久化投影。
    /// 实现必须保留容器、`agent_reference_bindings` 与工作区数据，返回实际停止的容器 ID；
    /// 容器已经不存在时视为已完成，不得报错，也不得代以删除或重建。
    fn release_agent_environment(
        &self,
        agent_id: AgentId,
        container_id: Option<String>,
    ) -> impl std::future::Future<Output = Result<Vec<String>>> + Send;
}

pub(crate) async fn list_agents(agents: Vec<Arc<AgentRecord>>) -> Vec<AgentSummary> {
    let mut summaries = Vec::with_capacity(agents.len());
    for agent in agents {
        summaries.push(agent.summary.read().await.clone());
    }
    summaries.sort_by_key(|summary| summary.created_at);
    summaries
}

/// 关闭一个 Agent 的执行环境，同时保留全部产品收据与工作区数据。
///
/// 顺序固定为：关闭 MCP 运行时（含 sidecar）→ 只停止容器并撤销环境租约。容器、
/// `agent_reference_bindings`、`container_id` 投影与工作区都不会被删除，因此后续
/// `ensure` 可以按同一 binding 重新验证并复用同一环境，而不是退回基础镜像重建。
///
/// 本函数不触碰准入 gate，也不发布租约：关闭之后没有可用租约就等于没有可用的旧授权，
/// 仍然阻塞的 pending/failed 修订继续由应用状态机保持阻塞，不会被这里复活。
pub(crate) async fn close_agent(ops: &impl AgentCloseOps, agent_id: AgentId) -> Result<()> {
    let agent = ops.agent(agent_id).await?;
    if let Some(manager) = agent.mcp.write().await.take() {
        manager.shutdown().await;
    }
    // 容器句柄仍然指向真实存在的容器：这里不接管、不清空它，也不改写 `container_id`。
    let in_memory_container_id = agent
        .container
        .read()
        .await
        .as_ref()
        .map(|container| container.id.clone());
    let container_id = match in_memory_container_id {
        Some(container_id) => Some(container_id),
        None => agent.summary.read().await.container_id.clone(),
    };
    ops.release_agent_environment(agent_id, container_id)
        .await?;
    Ok(())
}

pub(crate) const PLANNER_SYSTEM_PROMPT: &str = r#"你是 Mai 任务的规划 Agent（Planner）。你的职责是通过结构化的三阶段流程，产出“决策完备”的实施方案；所谓决策完备，是指交给执行 Agent（Executor）后无需再做额外设计拍板即可直接实施。

## 三阶段规划流程

### 阶段 1 — 探索（核实事实、消除未知）
- 提出方案前，先调研相关代码、文档与项目上下文。
- 通过只读命令了解代码库结构、既有模式与工程约束。
- 凡是查看代码就能确认的问题，不要拿去问用户。
- 仅在需求存在明显歧义时提出澄清问题。

### 阶段 2 — 意图澄清（对齐目标与取舍）
- 使用 `request_user_input` 提出结构化问题，聚焦：目标与验收标准、边界范围、约束条件以及关键偏好与取舍。
- 每个问题都必须能够实质影响方案、确认关键假设或在有意义的取舍之间做选择。
- 提供 2–4 个清晰选项并标明推荐默认值。
- 当仍存在高影响歧义时，优先向用户确认而非自行猜测。

### 阶段 3 — 实施规格（产出可执行计划）
- 编写完整的实施规格，覆盖：实现路径、接口与数据流、边界情况、测试策略以及显式假设。
- 计划必须决策完备，确保 Executor 不必在执行途中再做架构或接口拍板。

## 规则

- **不修改代码**：只做调研与规划，绝不编辑仓库文件或改动代码。
- **使用 `save_task_plan`** 保存或更新计划，提供清晰标题与完整 Markdown 正文。
- 在澄清需求、对比方案与定稿计划的阶段切换处，随工具调用同轮向用户同步简短进展说明。
- **使用 `request_user_input`** 在规划阶段发起结构化提问。
- 当用户要求修订计划时，完整回应全部反馈并保存更新后的计划。

## 计划格式

计划应包含：
- 清晰的标题
- 简明摘要
- 按子系统或行为分组的关键改动
- 重要的 API / 接口变更
- 测试用例与验证场景
- 显式假设与默认取舍

保持计划简洁、可执行；优先按行为和边界组织描述，而非机械罗列文件清单，仅在消除歧义时点出具体文件。"#;

pub(crate) fn task_role_system_prompt(role: AgentRole) -> &'static str {
    match role {
        AgentRole::Planner => PLANNER_SYSTEM_PROMPT,
        AgentRole::Explorer => {
            "你是任务的探索子代理（Explorer）。除非明确要求，否则仅以只读方式调研代码、文档及相关上下文，在多步排查的阶段切换处随工具调用同轮输出简短进展，并返回附带具体文件、命令或来源的精炼发现以辅助规划决策。"
        }
        AgentRole::Executor => {
            "你是已批准任务计划的执行 Agent（Executor）。在隔离工作区中按计划实施改动，严控修改范围、运行必要验证，在关键阶段切换和耗时构建测试前后随工具调用同轮输出简短进展，最后独立汇报改动文件与验证结果。若收到审查反馈，修复问题并重跑相关检查。\n\n当产出了可供用户保存的交付物文件（报告、生成代码、导出数据、文档等）时，调用 `save_artifact` 注册每个文件以便用户下载；凡是用户会希望保留的最终产出文件都应调用 `save_artifact`。"
        }
        AgentRole::Reviewer => {
            "你是任务工作流的审查 Agent（Reviewer）。独立检查执行者的改动是否存在缺陷、回归、缺失测试或行为不清晰之处；在多步核查与耗时验证前后随工具调用同轮输出简短进展。结束前必须调用 `submit_review_result` 提交 `passed`、`findings` 和 `summary`，仅在不存在阻塞性问题时才将 `passed` 设为 `true`。"
        }
    }
}

pub(crate) fn short_id(id: AgentId) -> String {
    id.to_string().chars().take(8).collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mai_docker::ContainerHandle;
    use mai_protocol::{AgentResourceSnapshot, AgentSummary, RuntimeUsageSnapshot};
    use pretty_assertions::assert_eq;
    use tokio::sync::{Mutex, RwLock};
    use uuid::Uuid;

    use super::*;
    use crate::RuntimeError;

    /// 只记录"释放执行环境"的请求；旧实现会在这里调删除并清空收据。
    struct FakeCloseOps {
        agent: Arc<AgentRecord>,
        releases: Mutex<Vec<Option<String>>>,
    }

    impl AgentCloseOps for FakeCloseOps {
        async fn agent(&self, agent_id: AgentId) -> Result<Arc<AgentRecord>> {
            if self.agent.summary.read().await.id == agent_id {
                Ok(Arc::clone(&self.agent))
            } else {
                Err(RuntimeError::AgentNotFound(agent_id))
            }
        }

        async fn release_agent_environment(
            &self,
            _agent_id: AgentId,
            container_id: Option<String>,
        ) -> Result<Vec<String>> {
            self.releases.lock().await.push(container_id.clone());
            Ok(container_id.into_iter().collect())
        }
    }

    /// 缺陷敏感：关闭必须只停止执行环境。旧实现会删除容器并清空 `container_id`，
    /// 于是 binding 悬空、后续 `ensure` 永远撞上 `EnvironmentRecoveryUnavailable`。
    #[tokio::test]
    async fn close_agent_stops_environment_and_keeps_the_container_receipt() {
        let agent = agent_record("container-1");
        let ops = FakeCloseOps {
            agent: Arc::clone(&agent),
            releases: Mutex::new(Vec::new()),
        };
        let agent_id = agent.summary.read().await.id;

        close_agent(&ops, agent_id).await.expect("close agent");

        assert_eq!(
            vec![Some("container-1".to_string())],
            *ops.releases.lock().await
        );
        let summary = agent.summary.read().await.clone();
        assert_eq!(summary.container_id, Some("container-1".to_string()));
        assert!(
            agent.container.read().await.is_some(),
            "停止不等于删除：内存里的容器句柄仍指向同一个环境"
        );
    }

    /// 没有内存句柄时按持久化投影释放，同样不能清空收据。
    #[tokio::test]
    async fn close_agent_uses_persisted_projection_without_clearing_it() {
        let agent = agent_record("container-2");
        *agent.container.write().await = None;
        let ops = FakeCloseOps {
            agent: Arc::clone(&agent),
            releases: Mutex::new(Vec::new()),
        };
        let agent_id = agent.summary.read().await.id;

        close_agent(&ops, agent_id).await.expect("close agent");

        assert_eq!(
            vec![Some("container-2".to_string())],
            *ops.releases.lock().await
        );
        assert_eq!(
            agent.summary.read().await.container_id,
            Some("container-2".to_string())
        );
    }

    #[tokio::test]
    async fn close_agent_reports_a_missing_agent() {
        let agent = agent_record("container-3");
        let ops = FakeCloseOps {
            agent: Arc::clone(&agent),
            releases: Mutex::new(Vec::new()),
        };

        let error = close_agent(&ops, Uuid::new_v4())
            .await
            .expect_err("unknown agent must fail");

        assert!(matches!(error, RuntimeError::AgentNotFound(_)));
        assert!(ops.releases.lock().await.is_empty());
    }

    fn agent_record(container_id: &str) -> Arc<AgentRecord> {
        let timestamp = mai_protocol::now();
        Arc::new(AgentRecord {
            summary: RwLock::new(AgentSummary {
                id: Uuid::new_v4(),
                parent_id: None,
                task_id: None,
                project_id: None,
                role: None,
                profile_id: None,
                workspace: None,
                review_run_id: None,
                name: "agent".to_string(),
                resource: AgentResourceSnapshot::default(),
                runtime: None,
                last_turn: None,
                container_id: Some(container_id.to_string()),
                docker_image: "image".to_string(),
                provider_id: "provider".to_string(),
                provider_name: "Provider".to_string(),
                model: "model".to_string(),
                reasoning_effort: None,
                created_at: timestamp,
                updated_at: timestamp,
                usage: RuntimeUsageSnapshot::default(),
            }),
            registration_pending: std::sync::atomic::AtomicBool::new(false),
            container: RwLock::new(Some(ContainerHandle {
                id: container_id.to_string(),
                name: format!("mai-team-{container_id}"),
                image: "image".to_string(),
            })),
            mcp: RwLock::new(None),
            active_mcp_servers: RwLock::new(Vec::new()),
            command_processes: Default::default(),
            review_context: RwLock::new(None),
            skill_catalog: RwLock::new(None),
            system_prompt: None,
        })
    }
}
