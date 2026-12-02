//! 共享参考换代在 any-agent 上的执行观察与运行包发布。
//!
//! 产品事务须先持有 SDK 的输入准入暂停原因。队列的 `pause_execution()` 可以被后续
//! 输入重新授权，不能单独承担这项前置条件。

use any_agent::{
    AgentHost, ThreadError,
    context::ContextContent,
    thread::{RuntimeBundle, RuntimeBundleBase, RuntimeFact, RuntimeTools, ThreadLifecycle},
};
use std::sync::Arc;

/// 等待 SDK 拥有的执行结束，包含尚未分配 Turn 的准备阶段。
/// 调用者在此期间须阻止新的执行准入和输入搭载。
pub(crate) async fn wait_for_reference_idle(host: &AgentHost) -> Result<(), ThreadError> {
    let mut snapshots = host.subscribe();
    while let Some(snapshot) = snapshots.next().await {
        if snapshot.lifecycle != ThreadLifecycle::Open {
            return Err(ThreadError::Closed);
        }
        if snapshot.execution.is_none() {
            return Ok(());
        }
    }
    Err(ThreadError::Closed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReferenceExecutionStop {
    AlreadyFinished,
    StopRequested,
    Preparing,
}

/// 停止已进入 Turn 的指定执行，保留队列原有的暂停状态。
///
/// Preparing 尚无可交给 `cancel_running_turn` 的 Turn 身份。调用者可等待该身份出现，
/// 或在 SDK 提供保留驱动状态的准备阶段停止接口后使用该接口。
pub(crate) async fn stop_reference_execution(
    host: &AgentHost,
    expected_execution_id: &str,
) -> Result<ReferenceExecutionStop, ThreadError> {
    let snapshot = host.snapshot();
    if snapshot.lifecycle != ThreadLifecycle::Open {
        return Err(ThreadError::Closed);
    }
    let Some(execution) = &snapshot.execution else {
        return Ok(ReferenceExecutionStop::AlreadyFinished);
    };
    if execution.id != expected_execution_id {
        return Ok(ReferenceExecutionStop::AlreadyFinished);
    }
    let Some(turn_id) = &execution.turn_id else {
        return Ok(ReferenceExecutionStop::Preparing);
    };
    Ok(if host.cancel_running_turn(turn_id.clone()).await? {
        ReferenceExecutionStop::StopRequested
    } else {
        ReferenceExecutionStop::AlreadyFinished
    })
}

const REFERENCE_FACT_SOURCE: &str = "mai.references";

fn reference_runtime_fact(rendered_manifest: Option<String>) -> RuntimeFact {
    RuntimeFact {
        source_id: REFERENCE_FACT_SOURCE.into(),
        content: rendered_manifest
            .into_iter()
            .map(|text| ContextContent::Text { text: text.into() })
            .collect(),
    }
}

/// 同一候选代次的完整工具目录、绑定与已核验参考清单。
pub(crate) struct ReferenceRuntimeCandidate {
    /// 候选装配前取得的 SDK 基线。
    pub base: RuntimeBundleBase,
    /// 区分物理代次和参考修订的发布身份。
    pub identity: Arc<str>,
    pub tools: RuntimeTools,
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
            model: None,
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
