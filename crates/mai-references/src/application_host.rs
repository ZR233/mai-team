//! 应用状态机所需的产品回调；生命周期、资源和领域状态各有唯一所有者。

use crate::{AgentEnvironmentLease, Result};
use mai_docker::ContainerHandle;
use mai_protocol::{AgentId, ReferenceApplyPolicy};
use mai_store::PersistedReferenceBinding;
use std::future::Future;
use std::sync::Arc;

/// 参考物理换代与同一代次的参考事实刷新。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceEnvironmentUpdate {
    Replacement,
    Metadata,
}

/// Runtime 只装配产品资源；实现保留 canonical Thread、排队输入和历史，
/// 在关闭的准入边界排空当前 Turn、替换工具，不能借换代关闭并取消下一次输入。
/// 所有回调都在该 Agent 生命周期锁内执行，不得递归获取同一把锁。
pub trait ReferenceEnvironmentHost: Send + Sync {
    /// 尚未发布的产品资源与待安装工具的所有权。
    type Prepared: Send;

    /// 等待实际执行收束，物理换代时同时停止旧环境的独立资源。
    fn quiesce(
        &self,
        agent_id: AgentId,
        policy: ReferenceApplyPolicy,
    ) -> impl Future<Output = Result<()>> + Send;
    /// 在不改变当前产品投影的情况下装配候选。
    fn prepare(
        &self,
        lease: Arc<AgentEnvironmentLease>,
        container: ContainerHandle,
        update: ReferenceEnvironmentUpdate,
    ) -> impl Future<Output = Result<Self::Prepared>> + Send;
    /// 持久绑定通过发布 fence 后安装运行包。
    fn install(
        &self,
        binding: &PersistedReferenceBinding,
        prepared: &mut Self::Prepared,
    ) -> impl Future<Output = Result<()>> + Send;
    /// 运行包和登记租约安装后发布产品投影。
    fn activate(
        &self,
        binding: &PersistedReferenceBinding,
        prepared: &mut Self::Prepared,
    ) -> impl Future<Output = Result<()>> + Send;
    /// 释放未完成发布的候选资源。
    fn discard(&self, prepared: Self::Prepared) -> impl Future<Output = ()> + Send;
}
