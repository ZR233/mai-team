//! 应用状态机所需的产品回调；生命周期、资源和领域状态各有唯一所有者。

use crate::Result;
use mai_docker::ContainerHandle;
use mai_protocol::{AgentId, ReferenceApplyPolicy};
use mai_store::PersistedReferenceBinding;
use pl_core::thread::ThreadHandle;
use std::future::Future;

/// Runtime 只装配产品资源；实现保留 canonical Thread、排队输入和历史，
/// 在关闭的准入边界排空当前 Turn、替换工具，不能借换代关闭并取消下一次输入。
/// 资源回调在该 Agent 生命周期锁内执行。驻留查询还用于项目短锁内配置提交，
/// 只能读现有 owner，不得启动恢复或请求生命周期锁。
pub trait ReferenceEnvironmentHost: Send + Sync {
    /// 没有 Thread 的离线环境维护工具可使用默认实现。
    fn resident_thread_handle(&self, _agent_id: AgentId) -> Option<ThreadHandle> {
        None
    }

    fn quiesce(
        &self,
        agent_id: AgentId,
        policy: ReferenceApplyPolicy,
    ) -> impl Future<Output = Result<()>> + Send;
    fn rebind(
        &self,
        binding: PersistedReferenceBinding,
        container: ContainerHandle,
    ) -> impl Future<Output = Result<()>> + Send;
    fn activate(
        &self,
        binding: PersistedReferenceBinding,
    ) -> impl Future<Output = Result<()>> + Send;
}
