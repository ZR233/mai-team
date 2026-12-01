//! mai 产品 Thread 的装配与驻留注册器。
//!
//! 注册器串行发布产品 Agent 的 PL 原生会话，并保留关闭失败的所有者以供重试。

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use pl_core::{
    context::{ContextRecord, ContextSnapshot, OpaquePayload},
    model::ModelFactory,
    thread::{
        ContextCapacity, ContextReplacementReason, ReplaceContext, RuntimeBundle, RuntimeModel,
        RuntimeTools, ThreadError, ThreadHandle, ThreadLifecycle,
        context_preparation::ContextPreparer, extensions::ExtensionMutation,
        input::InputDriverOptions,
    },
};
use pl_model::{
    PureError,
    config::ResolvedModelRoute,
    runtime::{HostedTool, ThreadModel},
};
use pl_studio_runtime::{NativeSession, NativeSessionHost, NativeSessionOptions};
use tokio::sync::Notify;

/// 产品层已经解析完成的 Thread 装配输入。
///
/// `registrations` 中的工具执行器会在装配时一次性转移给 Thread，不能复制或复用。
/// `route` 由产品层负责解析；已持久化 Thread 的模型配置不可用时为 `None`，
/// 仍可恢复历史并等待后续模型替换。新 Thread 必须提供可用路由。
pub struct ThreadSpec {
    pub host: NativeSessionHost,
    pub session: NativeSessionOptions,
    pub route: Option<ResolvedModelRoute>,
    pub hosted_tools: Vec<HostedTool>,
    pub context_preparation: Option<ContextPreparer>,
    pub initial_context: Vec<ContextRecord>,
    pub initial_extensions: BTreeMap<String, OpaquePayload>,
    pub tools: RuntimeTools,
    pub admission: Arc<mai_references::AgentAdmission>,
    pub reference_publication_lock: Option<Arc<tokio::sync::Mutex<()>>>,
    pub capacity: ContextCapacity,
    pub input_driver: InputDriverOptions,
    pub cold_inputs: ColdInputPolicy,
}

/// 批准恢复已受理工作所需的产品所有权。
#[derive(Debug, Clone, Copy)]
pub enum ColdInputPolicy {
    Resume,
    AwaitReviewJob,
}

impl fmt::Debug for ThreadSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ThreadSpec")
            .field("id", &self.session.thread_id)
            .field("model_available", &self.route.is_some())
            .field("hosted_tools", &self.hosted_tools.len())
            .field("initial_context", &self.initial_context.len())
            .field("initial_extensions", &self.initial_extensions.len())
            .field("registrations", &self.tools.registrations.len())
            .finish_non_exhaustive()
    }
}

/// 一个已经完整发布的驻留 Thread 访问记录。
///
/// `handle` 是指向同一 owner incarnation 的克隆；注册器仍保留一份句柄，保证
/// 实际关闭失败时资源不会被提前丢弃。`input_driver` 是产品层为该 Thread 选择的
/// 队列执行参数，调用方应在提交输入时显式使用它，而不是让注册器额外驱动输入。
#[derive(Debug, Clone)]
pub struct ResidentThread {
    pub handle: ThreadHandle,
    pub session: Arc<NativeSession>,
    pub input_driver: InputDriverOptions,
}

/// Thread 装配、驻留访问和关闭过程中的错误。
#[derive(Debug, thiserror::Error)]
pub enum ThreadKernelError {
    #[error("Thread kernel is closed")]
    Closed,
    #[error("Thread identity is invalid or already resident: {0}")]
    Identity(String),
    #[error("a new Thread requires an available model route")]
    NewThreadWithoutModel,
    #[error("Thread is still being assembled: {0}")]
    Preparing(String),
    #[error("model binding construction failed")]
    Binding(#[from] PureError),
    #[error("model session construction failed")]
    Model(#[from] pl_core::model::ModelError),
    #[error("Thread setup or close failed: {0}")]
    Thread(#[from] ThreadError),
    #[error("原生会话打开、持久化或关闭失败：{0:#}")]
    Session(#[source] anyhow::Error),
    #[error("参考源码换代的执行保持失败：{0}")]
    Reference(#[from] mai_references::ReferenceError),
    #[error("Thread {id} setup failed ({setup}); cleanup also failed ({cleanup})")]
    Cleanup {
        id: String,
        setup: Box<ThreadKernelError>,
        cleanup: anyhow::Error,
    },
}

#[derive(Debug)]
struct Entry {
    incarnation: Arc<()>,
    input_driver: InputDriverOptions,
    ready: bool,
    session: Arc<NativeSession>,
}

#[derive(Debug, Default)]
struct State {
    closing: bool,
    creating: BTreeSet<String>,
    entries: BTreeMap<String, Entry>,
}

#[derive(Debug, Default)]
struct Registry {
    state: Mutex<State>,
    changed: Notify,
}

impl Registry {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Reservation {
    registry: Arc<Registry>,
    id: String,
}

enum AssemblySlot {
    Resident(ResidentThread),
    Reserved(Reservation),
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.registry.state().creating.remove(&self.id);
        self.registry.changed.notify_waiters();
    }
}

/// 按产品 Thread id 装配并驻留唯一 owner 的注册器。
///
/// 克隆 `ThreadKernel` 只共享同一个注册表。注册器自身不提供旧 AgentRuntime 或
/// TurnEngine 兼容门面；执行入口由调用方使用返回的 `ThreadHandle` 接线。
#[derive(Debug, Clone, Default)]
pub struct ThreadKernel(Arc<Registry>);

impl ThreadKernel {
    /// 校验输入、打开模型会话、绑定资源并发布一个 Thread。
    ///
    /// 装配遵循 canonical 顺序：context preparation、resources、capacity、工具注册、
    /// 冷存储、扩展和初始 context。任何一步失败都会先关闭未发布 owner；关闭失败时
    /// 保留注册项供调用方重试，避免掩盖资源清理错误。
    ///
    /// # Errors
    /// 拒绝空 id、重复/并发 id、checkpoint 身份不匹配、恢复时携带 initial context，
    /// 以及模型、Thread 或工具注册失败。装配失败清理失败会以 [`ThreadKernelError::Cleanup`]
    /// 返回并保留驻留项。
    pub async fn assemble(&self, spec: ThreadSpec) -> Result<ResidentThread, ThreadKernelError> {
        let reservation = self.reserve(&spec.session.thread_id)?;
        self.assemble_reserved(spec, &reservation).await
    }

    /// 恢复普通产品 Thread 时，同一 id 的并发读取和注册共用已发布 owner。
    ///
    /// 协作 child 的首次装配必须使用 [`Self::assemble`]，因为它携带调用方冻结的
    /// 继承 context，不能复用一个由普通恢复路径提前构造的 owner。
    pub async fn assemble_or_get(
        &self,
        spec: ThreadSpec,
    ) -> Result<ResidentThread, ThreadKernelError> {
        match self.reserve_or_lookup(&spec.session.thread_id).await? {
            AssemblySlot::Resident(resident) => Ok(resident),
            AssemblySlot::Reserved(reservation) => self.assemble_reserved(spec, &reservation).await,
        }
    }

    /// 只返回已经完整发布且仍处于 Open 生命周期的驻留 Thread。
    ///
    /// 关闭中的内核、未完成装配的 entry 或已经关闭的 owner 都不会暴露给调用方。
    pub fn lookup(&self, id: &str) -> Option<ResidentThread> {
        let state = self.0.state();
        if state.closing {
            return None;
        }
        state
            .entries
            .get(id)
            .filter(|entry| {
                entry.ready && entry.session.thread().snapshot().lifecycle == ThreadLifecycle::Open
            })
            .map(|entry| ResidentThread {
                handle: entry.session.thread().clone(),
                session: entry.session.clone(),
                input_driver: entry.input_driver,
            })
    }

    /// 关闭并移除一个驻留 Thread。
    ///
    /// # Errors
    /// 返回仍在装配中的 id 或实际 Thread 关闭失败。关闭失败时 entry 会保留，
    /// 后续可以用同一个方法重试。
    pub async fn close(&self, id: &str) -> Result<(), ThreadKernelError> {
        if self.0.state().creating.contains(id) {
            return Err(ThreadKernelError::Preparing(id.to_owned()));
        }
        let candidate = {
            let mut state = self.0.state();
            state.entries.get_mut(id).map(|entry| {
                entry.ready = false;
                (entry.incarnation.clone(), entry.session.clone())
            })
        };
        let Some((incarnation, session)) = candidate else {
            return Ok(());
        };

        session.close().await.map_err(ThreadKernelError::Session)?;
        let removed = {
            let mut state = self.0.state();
            if state
                .entries
                .get(id)
                .is_some_and(|entry| Arc::ptr_eq(&entry.incarnation, &incarnation))
            {
                state.entries.remove(id)
            } else {
                None
            }
        };
        drop(removed);
        Ok(())
    }

    /// 封闭装配入口，等待在途装配结束，并按 id 顺序关闭全部驻留 Thread。
    ///
    /// 返回所有仍需重试的失败项；失败项会继续保留在注册器中。内核保持封闭状态，
    /// 后续再次调用 `shutdown` 只会重试剩余 entry。
    pub async fn shutdown(&self) -> Vec<(String, ThreadKernelError)> {
        self.0.state().closing = true;
        loop {
            let changed = self.0.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.0.state().creating.is_empty() {
                break;
            }
            changed.await;
        }

        let ids = self.0.state().entries.keys().cloned().collect::<Vec<_>>();
        let mut failures = Vec::new();
        for id in ids {
            if let Err(error) = self.close(&id).await {
                failures.push((id, error));
            }
        }
        failures
    }

    fn reserve(&self, id: &str) -> Result<Reservation, ThreadKernelError> {
        if id.is_empty() {
            return Err(ThreadKernelError::Identity(id.to_owned()));
        }
        let mut state = self.0.state();
        if state.closing {
            return Err(ThreadKernelError::Closed);
        }
        if state.creating.contains(id) || state.entries.contains_key(id) {
            return Err(ThreadKernelError::Identity(id.to_owned()));
        }
        state.creating.insert(id.to_owned());
        Ok(Reservation {
            registry: self.0.clone(),
            id: id.to_owned(),
        })
    }

    async fn reserve_or_lookup(&self, id: &str) -> Result<AssemblySlot, ThreadKernelError> {
        if id.is_empty() {
            return Err(ThreadKernelError::Identity(id.to_owned()));
        }
        loop {
            let changed = self.0.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut state = self.0.state();
                if state.closing {
                    return Err(ThreadKernelError::Closed);
                }
                if let Some(entry) = state.entries.get(id) {
                    if entry.ready
                        && entry.session.thread().snapshot().lifecycle == ThreadLifecycle::Open
                    {
                        return Ok(AssemblySlot::Resident(ResidentThread {
                            handle: entry.session.thread().clone(),
                            session: entry.session.clone(),
                            input_driver: entry.input_driver,
                        }));
                    }
                    if !state.creating.contains(id) {
                        return Err(ThreadKernelError::Identity(id.to_owned()));
                    }
                }
                if !state.creating.contains(id) {
                    state.creating.insert(id.to_owned());
                    return Ok(AssemblySlot::Reserved(Reservation {
                        registry: self.0.clone(),
                        id: id.to_owned(),
                    }));
                }
            }
            changed.await;
        }
    }

    async fn assemble_reserved(
        &self,
        spec: ThreadSpec,
        reservation: &Reservation,
    ) -> Result<ResidentThread, ThreadKernelError> {
        let ThreadSpec {
            host,
            session,
            route,
            hosted_tools,
            context_preparation,
            initial_context,
            initial_extensions,
            tools,
            admission,
            reference_publication_lock,
            capacity,
            input_driver,
            cold_inputs,
        } = spec;
        if session.thread_id != reservation.id {
            return Err(ThreadKernelError::Identity(session.thread_id));
        }
        let thread_id = session.thread_id.clone();
        let model = route
            .as_ref()
            .map(|route| {
                pl_model::runtime::from_route(route).map(|runtime| {
                    let model = ThreadModel::new(runtime, route.reasoning_config())
                        .with_hosted_tools(hosted_tools);
                    RuntimeModel::new(
                        format!("mai:{thread_id}"),
                        ModelFactory::new(model),
                        context_preparation,
                    )
                })
            })
            .transpose()?;
        let session = Arc::new(
            host.open_session(session)
                .await
                .map_err(ThreadKernelError::Session)?,
        );
        if !session.restored() && model.is_none() {
            session.close().await.map_err(ThreadKernelError::Session)?;
            return Err(ThreadKernelError::NewThreadWithoutModel);
        }
        let handle = session.thread().clone();
        let incarnation = Arc::new(());
        self.0.state().entries.insert(
            thread_id.clone(),
            Entry {
                incarnation,
                input_driver,
                ready: false,
                session: session.clone(),
            },
        );

        let restored = session.restored();
        let has_model = model.is_some();
        let setup = async {
            handle.set_capacity(capacity).await?;
            if let Some(model) = model {
                let mut bundle = RuntimeBundle::model_only(&handle, &handle.snapshot(), model);
                bundle.tools = Some(tools);
                handle
                    .install_runtime_bundle(bundle)
                    .await?
                    .installed()
                    .await
                    .map_err(ThreadError::RuntimeInstallation)?;
            }
            if !restored {
                if !initial_extensions.is_empty() {
                    handle
                        .mutate_extensions(
                            initial_extensions
                                .into_iter()
                                .map(|(id, payload)| ExtensionMutation::Put {
                                    id,
                                    expected_revision: None,
                                    payload,
                                })
                                .collect(),
                        )
                        .await?;
                }
                if !initial_context.is_empty() {
                    ContextSnapshot {
                        revision: 0,
                        records: initial_context.clone().into(),
                    }
                    .validate_complete()
                    .map_err(ThreadError::from)?;
                    handle
                        .replace_context(ReplaceContext {
                            expected_revision: handle.snapshot().context.revision,
                            reason: ContextReplacementReason::Rebuild,
                            records: initial_context,
                        })
                        .await?;
                }
            }
            // 与项目配置 CAS 使用同一短锁。未公开的 owner 在此之前没有驱动输入。
            let _project = match &reference_publication_lock {
                Some(lock) => Some(lock.lock().await),
                None => None,
            };
            if admission.is_retired() {
                return Err(ThreadError::Closed.into());
            }
            if admission.pending_revision().is_some() {
                let hold = admission.hold_thread(&handle).await?;
                if restored && matches!(cold_inputs, ColdInputPolicy::Resume) {
                    handle.wake_execution_held(&hold, input_driver).await?;
                }
            } else if restored && has_model && matches!(cold_inputs, ColdInputPolicy::Resume) {
                handle.drive_pending(input_driver).await?;
            }
            let mut state = self.0.state();
            if state.closing {
                return Err(ThreadError::Closed.into());
            }
            state
                .entries
                .get_mut(&thread_id)
                .ok_or(ThreadError::Closed)?
                .ready = true;
            Ok::<(), ThreadKernelError>(())
        }
        .await;

        if let Err(setup) = setup {
            if let Err(cleanup) = session.close().await {
                return Err(ThreadKernelError::Cleanup {
                    id: thread_id,
                    setup: Box::new(setup),
                    cleanup,
                });
            }
            let removed = self.0.state().entries.remove(&thread_id);
            drop(removed);
            return Err(setup);
        }
        Ok(ResidentThread {
            handle,
            session,
            input_driver,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn concurrent_restore_waits_for_the_existing_assembly_slot() {
        let kernel = ThreadKernel::default();
        let first = kernel.reserve("agent-thread").unwrap();
        let waiting_kernel = kernel.clone();
        let mut waiting =
            tokio::spawn(async move { waiting_kernel.reserve_or_lookup("agent-thread").await });
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut waiting)
                .await
                .is_err()
        );

        drop(first);
        let result = tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("concurrent restore must wake after the first assembly exits")
            .expect("restore task must complete")
            .expect("identity must become reservable after failed assembly");
        assert!(matches!(result, AssemblySlot::Reserved(_)));
    }
}
