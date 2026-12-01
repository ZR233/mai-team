//! 每个 Agent 的目标修订、生命周期锁和 PL owner 的原生保持收据。

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::{ReferenceError, Result};
use mai_protocol::{AgentId, ReferenceErrorCode};
use pl_core::thread::{ExecutionHold, ThreadError, ThreadHandle, current::RuntimeEpoch};

#[derive(Debug, Default)]
pub struct ReferenceAdmissions(Mutex<HashMap<AgentId, Arc<AgentAdmission>>>);

#[derive(Debug, Default)]
pub struct AgentAdmission {
    pub lifecycle: tokio::sync::Mutex<()>,
    pending: Mutex<Option<u64>>,
    native_hold: tokio::sync::Mutex<Option<(RuntimeEpoch, ExecutionHold)>>,
    retired: AtomicUsize,
}

/// 删除流程持有的退役标记 guard：最后一个 guard 被丢弃时撤销标记。
///
/// 这是纯内存、非阻塞的 fence：`retire()` 只增加计数，任何路径都可以立刻用 `is_retired()`
/// 判断"是否有删除正在处理该 Agent"，既不会去抢 lifecycle 锁、也不会等待原生 owner，因此不会与
/// "apply 等当前 Turn、当前 Turn 又在 spawn"形成互等。计数式保证并发删除同一棵子树时标记
/// 不会被先结束的那一个提前撤销。
#[derive(Debug)]
pub struct AgentRetirement {
    admission: Arc<AgentAdmission>,
}

impl Drop for AgentRetirement {
    fn drop(&mut self) {
        self.admission.retired.fetch_sub(1, Ordering::AcqRel);
    }
}

impl ReferenceAdmissions {
    pub fn agent(&self, id: AgentId) -> Arc<AgentAdmission> {
        Arc::clone(
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(id)
                .or_default(),
        )
    }
}

impl AgentAdmission {
    /// 标记该 Agent 正在被删除，并返回在本次删除结束时撤销标记的 guard。
    ///
    /// 只做一次原子加一：调用方顺序不受锁影响，可以在动任何资源之前先把整棵子树的节点
    /// 标记完，从而让随后提交注册的 child 一定能观测到父节点的退役。
    pub fn retire(self: &Arc<Self>) -> AgentRetirement {
        self.retired.fetch_add(1, Ordering::AcqRel);
        AgentRetirement {
            admission: Arc::clone(self),
        }
    }

    /// 是否有删除正在处理该 Agent。只读取内存计数，不加锁、不等待。
    pub fn is_retired(&self) -> bool {
        self.retired.load(Ordering::Acquire) > 0
    }

    /// 提交前阻塞产品环境。配置提交失败时，项目锁内使用返回的旧修订回滚。
    pub fn block(&self, revision: u64) {
        let _ = self.stage_block(revision);
    }

    pub(crate) fn stage_block(&self, revision: u64) -> Option<u64> {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = *pending;
        *pending = Some(previous.map_or(revision, |target| target.max(revision)));
        previous
    }

    /// 只有对应目标或更新目标已发布，才能清除本模块拥有的原因。
    pub fn published(&self, revision: u64) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if pending.is_some_and(|target| target <= revision) {
            *pending = None;
        }
    }

    pub(crate) fn restore_block(&self, attempted: u64, previous: Option<u64>) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *pending == Some(attempted) {
            *pending = previous;
        }
    }

    pub fn pending_revision(&self) -> Option<u64> {
        *self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 为同一驻留 owner 复用保持收据。新 owner 一定取得自己的收据。
    /// 调用方在发布 owner 或配置时持有项目短锁，整个过程不等待 Turn 或资源结束。
    pub async fn hold_thread(&self, thread: &ThreadHandle) -> Result<ExecutionHold> {
        let mut held = self.native_hold.lock().await;
        let epoch = thread.runtime_epoch();
        if let Some((owner, hold)) = *held
            && owner == epoch
            && thread.snapshot().execution_hold.is_some()
        {
            return Ok(hold);
        }
        let hold = thread.hold_execution().await.map_err(hold_error)?;
        *held = Some((epoch, hold));
        Ok(hold)
    }

    /// 取消已进入的 Turn；PL 保留原驱动策略，等待受理的输入继续留在队列。
    pub async fn stop_thread(&self, thread: &ThreadHandle) -> Result<()> {
        self.hold_thread(thread).await?;
        if let Some(turn_id) = thread
            .snapshot()
            .execution
            .and_then(|execution| execution.turn_id)
        {
            thread
                .cancel_running_turn(turn_id)
                .await
                .map_err(hold_error)?;
        }
        Ok(())
    }

    /// 只解除当前 owner 的原始收据。调用方持项目短锁并已完成产品发布或确认事务失败。
    pub(crate) async fn release_thread(&self, thread: &ThreadHandle) -> Result<()> {
        let mut held = self.native_hold.lock().await;
        if self.is_retired() {
            return Ok(());
        }
        if let Some((owner, hold)) = *held
            && owner == thread.runtime_epoch()
        {
            match thread.release_execution_hold(&hold).await {
                Ok(()) | Err(ThreadError::Closed) => *held = None,
                Err(error) => return Err(hold_error(error)),
            }
        }
        Ok(())
    }
}

fn hold_error(error: ThreadError) -> ReferenceError {
    ReferenceError::new(
        ReferenceErrorCode::EnvironmentBusy,
        "Thread 原生执行保持未完成",
    )
    .with_cause(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pl_core::thread::TurnState;
    use pretty_assertions::assert_eq;

    #[tokio::test]
    async fn stale_publication_cannot_release_newer_target_or_another_hold() {
        let admission = AgentAdmission::default();
        let thread = ThreadHandle::start_current("reference-revision".into(), None).unwrap();
        admission.block(4);
        admission.hold_thread(&thread).await.unwrap();
        admission.block(5);
        admission.published(4);
        assert_eq!(admission.pending_revision(), Some(5));
        assert!(thread.snapshot().execution_hold.is_some());

        let independent = thread.hold_execution().await.unwrap();
        admission.published(5);
        assert_eq!(admission.pending_revision(), None);
        assert!(admission.release_thread(&thread).await.is_err());
        assert!(thread.snapshot().execution_hold.is_some());
        thread.release_execution_hold(&independent).await.unwrap();
        thread.close().await.unwrap();
    }

    #[tokio::test]
    async fn restored_owner_keeps_pending_input_until_its_own_hold_is_released() {
        use pl_core::{
            context::{ContextContent, OpaquePayload},
            model::{
                DynModelSession, ModelError, ModelRequest, ModelSession, ModelStepOutput,
                PreparedModelCall,
            },
            thread::{
                ExecutionHoldState, ModelStepLimit, RuntimeBinding, RuntimeBundle, RuntimeTools,
                input::{InputDriverOptions, InputPurpose, ThreadInput},
            },
        };
        use tokio::sync::mpsc;
        use tokio_util::sync::CancellationToken;

        struct Model(mpsc::UnboundedSender<Vec<String>>);
        impl ModelSession for Model {
            async fn prepare(
                &mut self,
                request: ModelRequest,
            ) -> std::result::Result<PreparedModelCall, ModelError> {
                let sent = self.0.clone();
                Ok(PreparedModelCall::new(async move {
                    sent.send(
                        request
                            .context
                            .records
                            .iter()
                            .filter(|record| record.id.starts_with("input:"))
                            .map(|record| record.id.clone())
                            .collect(),
                    )
                    .unwrap();
                    Ok(ModelStepOutput {
                        turn_action: Default::default(),
                        attempt_id: request.attempt_id,
                        base_context_revision: request.context.revision,
                        content: vec![ContextContent::Text {
                            text: "完成".into(),
                        }],
                        tool_calls: Vec::new(),
                        private_context: None,
                        usage: Default::default(),
                    })
                }))
            }

            async fn close(&mut self) -> std::result::Result<(), ModelError> {
                Ok(())
            }
        }

        let submit = |id: &str| ThreadInput {
            id: id.into(),
            purpose: InputPurpose::Message,
            payload: OpaquePayload::text(id),
            context: vec![ContextContent::Text { text: id.into() }],
        };
        let driver = InputDriverOptions {
            max_model_steps: ModelStepLimit::Unlimited,
        };
        let admission = AgentAdmission::default();
        admission.block(4);
        let old = ThreadHandle::start_current("restore-reference-hold".into(), None).unwrap();
        let old_hold = admission.hold_thread(&old).await.unwrap();
        let pending = old.submit_input(submit("persisted"), None).await.unwrap();
        let current = old.capture_current(CancellationToken::new()).await.unwrap();
        old.close().await.unwrap();

        let (sent, mut observed) = mpsc::unbounded_channel();
        let new = ThreadHandle::restore_current(current, Some(DynModelSession::new(Model(sent))))
            .unwrap();
        assert_ne!(new.runtime_epoch(), old.runtime_epoch());
        let new_hold = admission.hold_thread(&new).await.unwrap();
        assert!(matches!(
            new.release_execution_hold(&old_hold).await,
            Err(ThreadError::StaleExecutionHold)
        ));
        let received = new
            .submit_input(submit("during-hold"), Some(driver))
            .await
            .unwrap();
        assert!(matches!(
            new.drive_pending(driver).await,
            Err(ThreadError::ExecutionHeld)
        ));
        assert_eq!(
            new.snapshot().inputs.as_ref(),
            &[pending.clone(), received.clone()]
        );
        assert!(observed.try_recv().is_err());

        let bundle = RuntimeBundle {
            base: new.runtime_bundle_base(&new.snapshot()),
            desired: "revision-4".into(),
            model: None,
            require_idle: true,
            wait_for_model_before_input: false,
            model_context_revision: None,
            tools: Some(RuntimeTools {
                registrations: Vec::new(),
                binding: RuntimeBinding::new(4_u64),
                facts: Vec::new(),
            }),
            application: None,
            is_current: Arc::new(|| true),
        };
        let installed = new
            .install_runtime_bundle_held(&new_hold, bundle)
            .await
            .unwrap()
            .installed()
            .await
            .unwrap();
        assert_eq!(
            installed.execution_hold,
            Some(ExecutionHoldState::Quiescent)
        );
        assert_eq!(installed.inputs.as_ref(), &[pending, received]);
        assert!(observed.try_recv().is_err());
        assert_eq!(admission.pending_revision(), Some(4));

        admission.release_thread(&new).await.unwrap();
        admission.published(4);
        let executed = tokio::time::timeout(std::time::Duration::from_secs(5), observed.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(executed, vec!["input:persisted", "input:during-hold"]);
        assert_eq!(
            new.runtime_binding()
                .with_binding::<u64, _>(|value| value.copied()),
            Some(4)
        );
        let mut snapshots = new.subscribe();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while let Some(snapshot) = snapshots.next().await {
                if snapshot.execution.is_none() && snapshot.inputs.is_empty() {
                    return;
                }
            }
            panic!("恢复 owner 在执行完毕前已关闭");
        })
        .await
        .unwrap();
        let commits = new.effects().await.unwrap();
        let terminal = commits.iter().rev().find_map(|commit| commit.turn.as_ref());
        assert_eq!(
            terminal.map(|turn| &turn.state),
            Some(&TurnState::Finished(
                pl_core::thread::TurnOutcome::Completed
            ))
        );
        new.close().await.unwrap();
    }

    /// 缺陷敏感：退休标记必须非阻塞（不占 lifecycle 锁）且并发删除共享计数，
    /// 否则"标记还没撤销就被别的路径读成未退役"会重新打开 spawn/delete 的竞态窗口。
    #[tokio::test]
    async fn retirement_marker_is_non_blocking_and_reference_counted() {
        let thread = ThreadHandle::start_current("reference-retirement".into(), None).unwrap();
        let admission = Arc::new(AgentAdmission::default());
        assert!(!admission.is_retired());

        let first = admission.retire();
        assert!(admission.is_retired());
        assert!(
            admission.lifecycle.try_lock().is_ok(),
            "退休标记不能占用 lifecycle 锁"
        );

        assert!(thread.snapshot().execution_hold.is_none());
        let second = admission.retire();
        drop(first);
        assert!(admission.is_retired(), "还有删除在进行时不能提前撤销标记");
        drop(second);
        assert!(!admission.is_retired());
        thread.close().await.unwrap();
    }
}
