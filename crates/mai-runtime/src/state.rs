use std::collections::HashMap;
use std::sync::{Arc, atomic::AtomicBool};

use crate::mcp::ContainerMcpRuntime;
use mai_docker::ContainerHandle;
use mai_protocol::{
    AgentId, AgentSummary, ArtifactInfo, PlanHistoryEntry, ProjectId,
    ProjectReviewDiscoverySnapshot, ProjectReviewDiscoveryState, ProjectSummary, TaskId, TaskPlan,
    TaskReview, TaskSummary,
};
use tokio::sync::{Mutex, Notify, RwLock};
use tokio_util::sync::CancellationToken;

use crate::projects::review::context::ProjectReviewContext;
use crate::projects::review::pool::ProjectReviewPool;
#[cfg(test)]
use crate::projects::review::relay_queue::ProjectReviewRelayQueue;

pub(crate) struct RuntimeState {
    pub(crate) agents: RwLock<HashMap<AgentId, Arc<AgentRecord>>>,
    pub(crate) tasks: RwLock<HashMap<TaskId, Arc<TaskRecord>>>,
    pub(crate) projects: RwLock<HashMap<ProjectId, Arc<ProjectRecord>>>,
    pub(crate) project_skill_locks: RwLock<HashMap<ProjectId, Arc<RwLock<()>>>>,
    pub(crate) thread_subscriptions: crate::thread_subscriptions::ThreadSubscriptionRegistry,
}

impl RuntimeState {
    pub(crate) fn new(
        agents: HashMap<AgentId, Arc<AgentRecord>>,
        tasks: HashMap<TaskId, Arc<TaskRecord>>,
        projects: HashMap<ProjectId, Arc<ProjectRecord>>,
    ) -> Self {
        Self {
            agents: RwLock::new(agents),
            tasks: RwLock::new(tasks),
            projects: RwLock::new(projects),
            project_skill_locks: RwLock::new(HashMap::new()),
            thread_subscriptions: Default::default(),
        }
    }
}

pub(crate) struct ProjectRecord {
    pub(crate) summary: RwLock<ProjectSummary>,
    pub(crate) review_discovery: RwLock<ProjectReviewDiscoverySnapshot>,
    pub(crate) sidecar: RwLock<Option<ContainerHandle>>,
    pub(crate) repo_sync_lock: Mutex<()>,
    #[cfg(test)]
    pub(crate) review_cycle_lock: Mutex<()>,
    pub(crate) settings_lock: Mutex<()>,
    pub(crate) review_worker: Mutex<Option<ProjectReviewWorker>>,
    pub(crate) review_pool: Mutex<ProjectReviewPool>,
    pub(crate) review_notify: Arc<Notify>,
    #[cfg(test)]
    pub(crate) relay_review_queue: Mutex<ProjectReviewRelayQueue>,
    #[cfg(test)]
    pub(crate) relay_review_notify: Arc<Notify>,
}

impl ProjectRecord {
    pub(crate) fn new(summary: ProjectSummary) -> Self {
        let discovery_state = if summary.auto_review_enabled {
            ProjectReviewDiscoveryState::Scanning
        } else {
            ProjectReviewDiscoveryState::Disabled
        };
        Self {
            summary: RwLock::new(summary),
            review_discovery: RwLock::new(ProjectReviewDiscoverySnapshot {
                state: discovery_state,
                ..Default::default()
            }),
            sidecar: RwLock::new(None),
            repo_sync_lock: Mutex::new(()),
            #[cfg(test)]
            review_cycle_lock: Mutex::new(()),
            settings_lock: Mutex::new(()),
            review_worker: Mutex::new(None),
            review_pool: Mutex::new(ProjectReviewPool::default()),
            review_notify: Arc::new(Notify::new()),
            #[cfg(test)]
            relay_review_queue: Mutex::new(ProjectReviewRelayQueue::default()),
            #[cfg(test)]
            relay_review_notify: Arc::new(Notify::new()),
        }
    }
}

pub(crate) struct ProjectReviewWorker {
    pub(crate) cancellation_token: CancellationToken,
    pub(crate) pool_task: tokio::task::JoinHandle<crate::Result<()>>,
    #[cfg(test)]
    pub(crate) relay_selector_abort_handle: Option<futures::future::AbortHandle>,
}

pub(crate) struct TaskRecord {
    pub(crate) summary: RwLock<TaskSummary>,
    pub(crate) plan: RwLock<TaskPlan>,
    pub(crate) plan_history: RwLock<Vec<PlanHistoryEntry>>,
    pub(crate) reviews: RwLock<Vec<TaskReview>>,
    pub(crate) artifacts: RwLock<Vec<ArtifactInfo>>,
    pub(crate) workflow_lock: Mutex<()>,
}

pub(crate) struct AgentRecord {
    pub(crate) summary: RwLock<AgentSummary>,
    /// 新建 Agent 的产品资源尚未移交给 canonical Thread owner。
    pub(crate) registration_pending: AtomicBool,
    pub(crate) container: RwLock<Option<ContainerHandle>>,
    pub(crate) mcp: RwLock<Option<Arc<ContainerMcpRuntime>>>,
    /// 当前驻留 Thread 装配时冻结的 MCP generation 所含服务。
    pub(crate) active_mcp_servers: RwLock<Vec<String>>,
    /// 同一容器代次的运行包共享命令回执。驻留工具释放后不再持有进程表。
    pub(crate) command_processes: Mutex<Option<crate::thread_host::CommandWorkspaceGeneration>>,
    pub(crate) review_context: RwLock<Option<Arc<ProjectReviewContext>>>,
    /// 与当前驻留 Agent 的 `skill_view` 工具共用的冻结目录。
    pub(crate) skill_catalog: RwLock<Option<Arc<pl_tool::skill::FrozenSkillCatalog>>>,
    pub(crate) system_prompt: Option<String>,
}

impl AgentRecord {
    pub(crate) fn is_registered(&self) -> bool {
        !self
            .registration_pending
            .load(std::sync::atomic::Ordering::Acquire)
    }
}
