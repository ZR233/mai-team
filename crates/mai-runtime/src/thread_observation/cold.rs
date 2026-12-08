//! 冷态观察来源：archive 同事务切面、Current 纯暂停投影与无事实实体。
//!
//! 三者是互斥的真实来源，不是异常兜底：有持久切面就绝不返回 Current 投影或空快照；水位
//! 大于零却读不到切面、格式或归属损坏仍向上报错。这里不启动执行 owner，也不初始化会话
//! 目录或 archive。

use any_agent::thread::current::ThreadCurrent;
use mai_protocol::{AgentSummary, ThreadObservation};
use mai_sessions::LatestExport;
use std::sync::Arc;

use crate::runtime_agent_api::{project_thread_snapshot, project_uninitialized_thread_snapshot};
use crate::runtime_thread_events::translate_snapshot;
use crate::state::AgentRecord;
use crate::{AgentId, AgentRuntime, Result, RuntimeError};

/// 冷态的真实来源；分类只看事实，不看异常。
enum ColdSource {
    /// archive 已提交切面：持久事实，不是当前实时状态。
    Durable(LatestExport),
    /// 水位为 0 且确有 Current：SDK 公开的纯暂停投影。
    Checkpoint(Box<ThreadCurrent>),
    /// 无实时源、无切面、无 Current：只有产品实体元数据。
    Uninitialized,
}

/// 建立一个冷态只读视图。
pub(super) async fn read_view(
    runtime: &AgentRuntime,
    agent: &Arc<AgentRecord>,
    summary: AgentSummary,
) -> Result<super::ThreadReadView> {
    let agent_id = summary.id;
    let reader = runtime.session_history.read(agent_id).await?;
    let source = loop {
        if let Some(latest) = reader.latest_export().await? {
            break ColdSource::Durable(latest);
        }
        // C=0 分支的切点建立前复核发布代：读取期间出现完整发布 owner 时切换到 live 切点，
        // 而不是把 Current/无事实和实时来源混在一起。
        if let Some(published) = runtime.agent_registry.observe_published(agent_id) {
            let summary = agent.summary.read().await.clone();
            return super::live::read_view(runtime, agent, summary, published).await;
        }
        let Some(saved) = reader.load_state().await? else {
            break ColdSource::Uninitialized;
        };
        // 只有水位为 0 才能用 Current 投影；读后复核水位，一旦出现提交就重新建立切点，
        // 不把两代或两种来源的数据混在一起。
        if reader.durable_through().await? != 0 {
            continue;
        }
        break ColdSource::Checkpoint(Box::new(saved.into_current()));
    };
    match source {
        ColdSource::Durable(latest) => durable_view(runtime, agent_id, summary, latest).await,
        ColdSource::Checkpoint(current) => {
            checkpoint_view(runtime, agent_id, summary, current.as_ref()).await
        }
        ColdSource::Uninitialized => uninitialized_view(summary),
    }
}

/// archive 同事务切面：`cursor` 与 `export.state` 来自同一条末行查询。
async fn durable_view(
    runtime: &AgentRuntime,
    agent_id: AgentId,
    summary: AgentSummary,
    latest: LatestExport,
) -> Result<super::ThreadReadView> {
    let base = latest
        .cursor
        .checked_sub(latest.export.effect.sequence)
        .ok_or_else(|| {
            RuntimeError::InvalidInput("持久游标小于 SDK 序号，归档切面不成立".into())
        })?;
    let observation = ThreadObservation::Durable {
        epoch: latest.runtime_epoch.to_string(),
        durable_through: latest.durable_through,
    };
    let state = &latest.export.state;
    let summary = super::apply_summary_facts(runtime, agent_id, summary, state).await?;
    let snapshot = project_thread_snapshot(&summary, state, &observation, None)?;
    let snapshot = translate_snapshot(snapshot, base)?;
    Ok(super::read_view(summary, snapshot))
}

/// Current 的纯暂停投影。
///
/// `to_paused_snapshot()` 会把物理 lifecycle 设为 Open、清除实时 execution 并从零编号；
/// 调用者保留来源 lifecycle/execution 事实，只把 epoch 与零水位写进观察来源，不把该结果
/// 说成原保存态仍 Open 或存在当前执行。
async fn checkpoint_view(
    runtime: &AgentRuntime,
    agent_id: AgentId,
    summary: AgentSummary,
    current: &ThreadCurrent,
) -> Result<super::ThreadReadView> {
    let observation = ThreadObservation::Checkpoint {
        epoch: current.saved_runtime_epoch.to_string(),
        durable_through: 0,
    };
    let state = current.state.to_paused_snapshot();
    let summary = super::apply_summary_facts(runtime, agent_id, summary, &state).await?;
    let snapshot = project_thread_snapshot(&summary, &state, &observation, None)?;
    Ok(super::read_view(summary, snapshot))
}

/// 只有产品实体元数据：不构造 SDK 空快照，也不覆盖产品已有累计事实。
fn uninitialized_view(summary: AgentSummary) -> Result<super::ThreadReadView> {
    let snapshot = project_uninitialized_thread_snapshot(&summary)?;
    Ok(super::read_view(summary, snapshot))
}
