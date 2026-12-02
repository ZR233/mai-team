//! 产品环境生命周期和 SDK 持有的轮次准入原因。

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use any_agent::{
    AgentHost, ThreadError,
    thread::{ThreadLifecycle, TurnAdmissionHold},
};
use mai_protocol::{AgentId, ReferenceErrorCode};

use crate::{ReferenceError, Result};

#[derive(Debug, Default)]
pub struct ReferenceAdmissions(Mutex<HashMap<AgentId, Arc<AgentAdmission>>>);

#[derive(Debug, Default)]
pub struct AgentAdmission {
    pub lifecycle: tokio::sync::Mutex<()>,
    // 执行 owner 的交接与配置事务共用这把锁，锁内不获取生命周期或项目锁。
    transition: tokio::sync::Mutex<()>,
    state: Mutex<AdmissionState>,
    retired: AtomicUsize,
}

#[derive(Debug, Default)]
struct AdmissionState {
    pending: Option<u64>,
    host: Option<AgentHost>,
    hold: Option<TurnAdmissionHold>,
}

/// 删除意图不参与异步锁，避免删除和当前轮次互相等待。
#[derive(Debug)]
pub struct AgentRetirement {
    admission: Arc<AgentAdmission>,
}

impl Drop for AgentRetirement {
    fn drop(&mut self) {
        self.admission.retired.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 配置事务自己的准入原因。失败或取消时独立释放。
pub(crate) struct AdmissionChange<'a> {
    admission: &'a AgentAdmission,
    _transition: tokio::sync::MutexGuard<'a, ()>,
    hold: Option<TurnAdmissionHold>,
}

impl AdmissionChange<'_> {
    pub(crate) fn commit(mut self, revision: u64) {
        let mut state = self.admission.state();
        state.pending = Some(
            state
                .pending
                .map_or(revision, |target| target.max(revision)),
        );
        if state.hold.is_none() {
            state.hold = self.hold.take();
        }
    }
}

impl ReferenceAdmissions {
    pub fn agent(&self, id: AgentId) -> Arc<AgentAdmission> {
        Arc::clone(
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(id)
                .or_default(),
        )
    }
}

impl AgentAdmission {
    fn state(&self) -> MutexGuard<'_, AdmissionState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn retire(self: &Arc<Self>) -> AgentRetirement {
        self.retired.fetch_add(1, Ordering::AcqRel);
        AgentRetirement {
            admission: Arc::clone(self),
        }
    }

    pub fn is_retired(&self) -> bool {
        self.retired.load(Ordering::Acquire) > 0
    }

    /// 在 owner 可被注册表读取或驱动队列之前接入。冷恢复的未完成意图立即交给新 owner。
    pub async fn attach_sdk(&self, host: &AgentHost) -> Result<()> {
        let _transition = self.transition.lock().await;
        let hold = host.hold_turn_admission().await.map_err(admission_error)?;
        let mut state = self.state();
        if self.is_retired() {
            return Err(ReferenceError::new(
                ReferenceErrorCode::EnvironmentSuperseded,
                "退役中的 Agent 不能接入 SDK owner",
            ));
        }
        if state.host.as_ref().is_some_and(|current| {
            !current.same_instance(host) && current.snapshot().lifecycle != ThreadLifecycle::Closed
        }) {
            return Err(ReferenceError::new(
                ReferenceErrorCode::EnvironmentBusy,
                "上一 SDK owner 尚未关闭",
            ));
        }
        state.host = Some(host.clone());
        state.hold = state.pending.map(|_| hold);
        Ok(())
    }

    /// 关闭完成后释放本地 owner 引用。迟到的关闭回执不能摘掉已换入的 owner。
    pub async fn detach_sdk(&self, host: &AgentHost) {
        let _transition = self.transition.lock().await;
        let mut state = self.state();
        if state
            .host
            .as_ref()
            .is_some_and(|current| current.same_instance(host))
        {
            state.host = None;
            state.hold = None;
        }
    }

    /// 紧邻产品事实读出当前接入的 SDK owner，允许在注册表发布前观察同一实例。
    pub fn sdk_host(&self) -> Option<AgentHost> {
        let host = self.state().host.clone()?;
        (host.snapshot().lifecycle != ThreadLifecycle::Closed).then_some(host)
    }

    /// 在参考原因仍生效时拍下执行身份，迟到的取消不会指向下一轮。
    pub async fn stop_held_execution(&self) -> Result<()> {
        let target = {
            let state = self.state();
            state
                .hold
                .as_ref()
                .and(state.host.as_ref())
                .and_then(|host| {
                    host.snapshot()
                        .execution
                        .map(|execution| (host.clone(), execution.id))
                })
        };
        if let Some((host, execution_id)) = target {
            match host.cancel_execution(execution_id).await {
                Ok(_) | Err(ThreadError::InvalidIdentity | ThreadError::Closed) => {}
                Err(error) => {
                    return Err(ReferenceError::new(
                        ReferenceErrorCode::EnvironmentApplyFailed,
                        "无法停止参考环境拥有的执行",
                    )
                    .with_cause(error));
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn begin_change(&self) -> Result<AdmissionChange<'_>> {
        let transition = self.transition.lock().await;
        let hold = self.hold_current_owner().await?;
        Ok(AdmissionChange {
            admission: self,
            _transition: transition,
            hold,
        })
    }

    /// 删除等产品流程可持有独立的 SDK 暂停原因，冷 Agent 无需暂停。
    pub async fn hold_sdk(&self) -> Result<Option<TurnAdmissionHold>> {
        let _transition = self.transition.lock().await;
        self.hold_current_owner().await
    }

    async fn hold_current_owner(&self) -> Result<Option<TurnAdmissionHold>> {
        let Some(host) = self.sdk_host() else {
            return Ok(None);
        };
        match host.hold_turn_admission().await {
            Ok(hold) => Ok(Some(hold)),
            Err(ThreadError::Closed) => Ok(None),
            Err(error) => Err(admission_error(error)),
        }
    }

    /// 在线故障留下的待应用意图需要 SDK 先确认暂停。
    pub async fn block_online(&self, revision: u64) -> Result<()> {
        self.begin_change().await?.commit(revision);
        Ok(())
    }

    /// 记录启动恢复或冷环境预备失败留下的意图。在线变更使用 `begin_change`。
    pub fn block(&self, revision: u64) {
        let mut state = self.state();
        state.pending = Some(
            state
                .pending
                .map_or(revision, |target| target.max(revision)),
        );
    }

    /// 仅释放当前或更早修订的参考原因。驱动状态和其他 SDK 原因由 SDK 保留。
    pub fn published(&self, revision: u64) {
        let mut state = self.state();
        if state.pending.is_some_and(|target| target <= revision) {
            state.pending = None;
            state.hold = None;
        }
    }

    pub fn pending_revision(&self) -> Option<u64> {
        self.state().pending
    }
}

fn admission_error(error: ThreadError) -> ReferenceError {
    ReferenceError::new(
        ReferenceErrorCode::EnvironmentNotReady,
        "无法暂停 Agent 轮次准入",
    )
    .with_cause(error)
}

#[cfg(test)]
mod tests;
