//! 项目引用应用的领域入口；配置提交前由已驻留 PL owner 确认执行保持。

use crate::admission::{AgentAdmission, ReferenceAdmissions};
use crate::catalog::storage_error;
use crate::{
    ReferenceCatalog, ReferenceEnvironmentHost, ReferenceLeaseRegistry, Result,
    check_expected_revision, normalize_bindings,
};
use mai_docker::DockerClient;
use mai_protocol::*;
use mai_store::MaiStore;
use pl_core::thread::ThreadHandle;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};
use tokio::sync::{Semaphore, broadcast};
use uuid::Uuid;

pub struct ReferenceApplications {
    pub(crate) store: Arc<MaiStore>,
    pub(crate) docker: DockerClient,
    pub catalog: Arc<ReferenceCatalog>,
    pub admissions: ReferenceAdmissions,
    pub leases: ReferenceLeaseRegistry,
    pub(crate) concurrency: Semaphore,
    pub(crate) snapshot_resources: Arc<tokio::sync::RwLock<()>>,
    workers: tokio_util::task::TaskTracker,
    shutdown: tokio_util::sync::CancellationToken,
    projects: Mutex<HashMap<ProjectId, Arc<tokio::sync::Mutex<()>>>>,
    scheduled: Arc<Mutex<HashSet<Uuid>>>,
    pub(crate) observer: Option<Arc<dyn crate::ReferenceApplicationObserver>>,
    pub(crate) changes: broadcast::Sender<(ProjectId, AgentId, u64, ReferenceApplicationState)>,
}

impl ReferenceApplications {
    pub fn new(
        store: Arc<MaiStore>,
        docker: DockerClient,
        catalog: Arc<ReferenceCatalog>,
        observer: Option<Arc<dyn crate::ReferenceApplicationObserver>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            docker,
            catalog,
            admissions: ReferenceAdmissions::default(),
            leases: ReferenceLeaseRegistry::new(),
            concurrency: Semaphore::new(2),
            snapshot_resources: Arc::default(),
            workers: tokio_util::task::TaskTracker::new(),
            shutdown: tokio_util::sync::CancellationToken::new(),
            projects: Mutex::new(HashMap::new()),
            scheduled: Arc::default(),
            observer,
            changes: broadcast::channel(256).0,
        })
    }

    /// 后台任务归属应用服务；关闭后不再启动新的调度。
    pub fn spawn_worker(&self, future: impl std::future::Future<Output = ()> + Send + 'static) {
        if !self.shutdown.is_cancelled() {
            self.workers.spawn(future);
        }
    }

    pub fn shutdown_token(&self) -> tokio_util::sync::CancellationToken {
        self.shutdown.clone()
    }

    /// 保留未完成收据并等待资源停止，避免线程已关闭后又被后台应用激活。
    pub async fn shutdown(&self) {
        self.shutdown.cancel();
        self.workers.close();
        self.workers.wait().await;
    }

    pub fn project_lock(&self, id: ProjectId) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            self.projects
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(id)
                .or_default(),
        )
    }

    pub fn subscribe(
        &self,
    ) -> broadcast::Receiver<(ProjectId, AgentId, u64, ReferenceApplicationState)> {
        self.changes.subscribe()
    }

    pub fn claim(&self, operation_id: Uuid) -> Option<ReferenceOperationClaim> {
        if !self
            .scheduled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(operation_id)
        {
            return None;
        }
        Some(ReferenceOperationClaim {
            operation_id,
            scheduled: Arc::clone(&self.scheduled),
        })
    }

    /// 原生暂停先于存储 CAS；失败只撤销这次提交引入的阻塞。
    pub async fn replace(
        &self,
        host: &impl ReferenceEnvironmentHost,
        project_id: ProjectId,
        mut request: ReplaceProjectReferencesRequest,
    ) -> Result<ProjectReferenceConfiguration> {
        let project_lock = self.project_lock(project_id);
        let _project = project_lock.lock().await;
        let current = self
            .store
            .project_reference_configuration(project_id)
            .await
            .map_err(storage_error)?;
        check_expected_revision(request.expected_revision, current.revision)?;
        request.bindings = normalize_bindings(&request.bindings).into_bindings();
        let revision = if request.bindings == current.bindings {
            current.revision
        } else {
            crate::next_revision(current.revision)?
        };
        let target = ProjectReferenceConfiguration {
            revision,
            bindings: request.bindings.clone(),
        };
        let snapshot = self.catalog.snapshot(project_id, &target).await?;
        let held = if target.revision == current.revision {
            Vec::new()
        } else {
            self.hold_project_agents(project_id, revision, |id| host.resident_thread_handle(id))
                .await?
        };
        let saved = self
            .store
            .replace_project_reference_configuration(project_id, request, snapshot)
            .await
            .map_err(storage_error);
        if saved.is_err() {
            rollback_project_holds(revision, held).await;
        }
        saved
    }

    /// 离线维护入口，仅在没有 PL owner 的进程使用。
    pub async fn request_apply(
        &self,
        project_id: ProjectId,
        request: ApplyProjectReferencesRequest,
    ) -> Result<()> {
        self.request_apply_to(project_id, request, |_| None).await
    }

    /// 在线入口保证操作收据落盘前，驻留 owner 已确认保持。
    pub async fn request_apply_with_host(
        &self,
        host: &impl ReferenceEnvironmentHost,
        project_id: ProjectId,
        request: ApplyProjectReferencesRequest,
    ) -> Result<()> {
        self.request_apply_to(project_id, request, |id| host.resident_thread_handle(id))
            .await
    }

    async fn request_apply_to(
        &self,
        project_id: ProjectId,
        request: ApplyProjectReferencesRequest,
        resident: impl Fn(AgentId) -> Option<ThreadHandle>,
    ) -> Result<()> {
        let project_lock = self.project_lock(project_id);
        let _project = project_lock.lock().await;
        let current = self
            .store
            .project_reference_configuration(project_id)
            .await
            .map_err(storage_error)?;
        check_expected_revision(request.expected_revision, current.revision)?;
        let snapshot = self.catalog.snapshot(project_id, &current).await?;
        let held = self
            .hold_project_agents(project_id, current.revision, resident)
            .await?;
        let enqueued = self
            .store
            .enqueue_reference_application(
                project_id,
                snapshot,
                request.policy,
                mai_store::ReferenceApplyScope::AllPhysicalEnvironments,
            )
            .await
            .map_err(storage_error);
        if let Err(error) = enqueued {
            rollback_project_holds(current.revision, held).await;
            return Err(error);
        }
        // 请求已持久化。取消现有 Turn 不等 Docker 并发额度，也不消耗待处理输入。
        if request.policy == ReferenceApplyPolicy::StopAndApply {
            for entry in held {
                if let Some(thread) = entry.thread {
                    entry.admission.stop_thread(&thread).await?;
                }
            }
        }
        Ok(())
    }

    // 调用方持项目短锁。这里等的是 PL 用户命令的收据，绝不等待 Turn、Docker 或 Agent 锁。
    async fn hold_project_agents(
        &self,
        project_id: ProjectId,
        revision: u64,
        resident: impl Fn(AgentId) -> Option<ThreadHandle>,
    ) -> Result<Vec<ProjectHold>> {
        let inventory = self
            .store
            .reference_agent_inventory(project_id)
            .await
            .map_err(storage_error)?;
        let mut held = Vec::new();
        for (id, physical) in inventory {
            if !physical {
                continue;
            }
            let admission = self.admissions.agent(id);
            let previous = admission.stage_block(revision);
            let thread = resident(id);
            held.push(ProjectHold {
                admission: Arc::clone(&admission),
                thread: thread.clone(),
                previous,
            });
            if let Some(thread) = thread
                && let Err(error) = admission.hold_thread(&thread).await
            {
                rollback_project_holds(revision, held).await;
                return Err(error);
            }
        }
        Ok(held)
    }

    /// 启动屏障：任何 orphan 清理、Thread 恢复和自动审查之前重建产品阻塞修订，后续 owner 发布前再取得原生保持。
    pub async fn restore_admission(&self) -> Result<()> {
        let mut latest = HashMap::new();
        for receipt in self
            .store
            .reference_operations()
            .await
            .map_err(storage_error)?
        {
            latest.insert(receipt.operation.agent_id, receipt);
        }
        let mut revisions = HashMap::new();
        for receipt in latest.into_values() {
            let operation = receipt.operation;
            let revision = match revisions.get(&operation.project_id) {
                Some(revision) => *revision,
                None => {
                    let revision = self
                        .store
                        .project_reference_configuration(operation.project_id)
                        .await
                        .map_err(storage_error)?
                        .revision;
                    revisions.insert(operation.project_id, revision);
                    revision
                }
            };
            match operation.phase {
                ReferenceApplyPhase::Succeeded | ReferenceApplyPhase::Superseded
                    if revision <= operation.target_revision => {}
                ReferenceApplyPhase::Succeeded
                | ReferenceApplyPhase::Superseded
                | ReferenceApplyPhase::WaitingIdle
                | ReferenceApplyPhase::Draining
                | ReferenceApplyPhase::Snapshotting
                | ReferenceApplyPhase::Creating
                | ReferenceApplyPhase::Verifying
                | ReferenceApplyPhase::Rebinding
                | ReferenceApplyPhase::Publishing
                | ReferenceApplyPhase::CleanupPending
                | ReferenceApplyPhase::Failed => {
                    self.admissions
                        .agent(operation.agent_id)
                        .block(revision.max(operation.target_revision));
                }
            }
        }
        Ok(())
    }
}

struct ProjectHold {
    admission: Arc<AgentAdmission>,
    thread: Option<ThreadHandle>,
    previous: Option<u64>,
}

async fn rollback_project_holds(revision: u64, held: Vec<ProjectHold>) {
    for entry in held {
        if entry.previous.is_none()
            && let Some(thread) = entry.thread
            && let Err(error) = entry.admission.release_thread(&thread).await
        {
            tracing::warn!(%error, "配置提交失败后 Thread 保持仍然有效");
            continue;
        }
        entry.admission.restore_block(revision, entry.previous);
    }
}

pub struct ReferenceOperationClaim {
    operation_id: Uuid,
    scheduled: Arc<Mutex<HashSet<Uuid>>>,
}
impl Drop for ReferenceOperationClaim {
    fn drop(&mut self) {
        self.scheduled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.operation_id);
    }
}
