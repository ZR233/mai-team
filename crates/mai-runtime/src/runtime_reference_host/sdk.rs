//! 共享参考换代在 any-agent 上的执行观察与运行包发布。
//!
//! SDK 准入原因覆盖装配、安装和产品发布，队列驱动由原有策略控制。

use any_agent::{
    AgentHost, ThreadError,
    thread::{RuntimeBundle, RuntimeBundleBase, RuntimeModel, RuntimeTools, ThreadLifecycle},
};
use std::sync::Arc;

use crate::runtime_reference_context::{REFERENCE_FACT_SOURCE, reference_runtime_fact};

/// 等待 SDK 拥有的执行结束，包含尚未分配 Turn 的准备阶段。
/// 调用者在此期间须阻止新的执行准入和输入搭载。
pub(crate) async fn wait_for_reference_idle(host: &AgentHost) -> Result<(), ThreadError> {
    let mut snapshots = host.subscribe();
    while let Some(snapshot) = snapshots.next().await {
        match snapshot.lifecycle {
            ThreadLifecycle::Closed => return Ok(()),
            ThreadLifecycle::Open if snapshot.execution.is_none() => return Ok(()),
            ThreadLifecycle::Open | ThreadLifecycle::Closing => {}
        }
    }
    Err(ThreadError::Closed)
}

/// 同一候选代次的完整工具目录、绑定与已核验参考清单。
pub(crate) struct ReferenceRuntimeCandidate {
    /// 候选装配前取得的 SDK 基线。
    pub base: RuntimeBundleBase,
    /// 区分物理代次和参考修订的发布身份。
    pub identity: Arc<str>,
    pub tools: RuntimeTools,
    /// 托管声明变化时，模型与工具包使用同一次安装。
    pub model: Option<RuntimeModel>,
    /// 使用候选租约的快照渲染。空清单显式撤销上一代事实。
    pub rendered_manifest: Option<String>,
    /// SDK 在安装时执行的非阻塞产品发布校验。
    pub is_current: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// 等待 SDK 原子安装已经核验的工具、租约绑定与共享参考事实。
///
/// 调用方先持有输入准入暂停并等待执行结束，再装配候选。安装成功且持久绑定发布后，
/// 调用方才能释放自己持有的暂停原因。
pub(crate) async fn install_reference_runtime(
    host: &AgentHost,
    candidate: ReferenceRuntimeCandidate,
) -> Result<(), Arc<ThreadError>> {
    let mut tools = candidate.tools;
    tools
        .facts
        .retain(|fact| fact.source_id != REFERENCE_FACT_SOURCE);
    tools
        .facts
        .push(reference_runtime_fact(candidate.rendered_manifest));
    let receipt = host
        .apply_runtime_update(RuntimeBundle {
            base: candidate.base,
            desired: candidate.identity,
            model: candidate.model,
            // SDK 的严格 idle 还要求已受理队列为空。产品暂停保护调用方已等待的执行边界，
            // 让运行包安装时可以保留待处理输入及其身份。
            require_idle: false,
            wait_for_model_before_input: false,
            model_context_revision: None,
            tools: Some(tools),
            application: None,
            is_current: candidate.is_current,
        })
        .await
        .map_err(Arc::new)?;
    receipt.installed().await.map(|_| ())
}

#[cfg(test)]
#[path = "sdk_tests.rs"]
mod tests;
