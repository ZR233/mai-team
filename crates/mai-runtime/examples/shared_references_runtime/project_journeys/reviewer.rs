//! 真实 Reviewer 的发现与容错探针。
//!
//! 自动审查的 Reviewer 由审查生命周期在**短窗口**内创建：准备上下文 → 装配容器 → 跑一轮
//! 初始 turn → 收尾后 `delete_agent` 回收。因此探针不能像 `probe::run` 那样"先等终态再收集"，
//! 必须在 Agent 存活期间持续读当前或持久轮次，并在 Agent 回收时保留最后一次真实观察。
//!
//! 判定只来自真实事实：`Runtime::thread_turns`（canonical durable effects 投影）与
//! `Runtime::list_agents`（内存投影）。任何缺失都写进 `disappeared`，绝不补一个假成功。

use std::time::Duration;

use mai_protocol::{
    AgentId, AgentResourceState, AgentRole, AgentSummary, InputId, ProjectId, ThreadTurnHistory,
    ThreadTurnPage,
};
use tokio::time::sleep;

use crate::error::Result;
use crate::host::RuntimeHost;
use crate::probe::{self, Probe, ProbeCallFacts, ProbeOutcome};

/// 轮询间隔。
const POLL: Duration = Duration::from_millis(250);

/// 连续读取失败的容忍次数：超过即认定 Reviewer 已被审查生命周期回收。
const MISSING_TOLERANCE: u32 = 4;

/// 一次 Reviewer 探针的结论。
#[derive(Debug)]
pub struct ReviewerProbe {
    pub outcome: ProbeOutcome,
    /// Reviewer 在收集期间被回收时的真实错误原文。
    pub disappeared: Option<String>,
}

/// 等待真实 Reviewer 完成创建；容器身份先于 Ready 发布，不能据此提前提交输入。
pub async fn wait_for_reviewer(
    host: &RuntimeHost,
    project_id: ProjectId,
    limit: Duration,
) -> Result<Option<AgentSummary>> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if let Some(summary) = current_reviewer(host, project_id).await?
            && summary.resource.state == AgentResourceState::Ready
            && host.container_id(summary.id).await?.is_some()
            && host
                .runtime
                .thread_snapshot(summary.id.to_string())
                .await
                .is_ok()
        {
            return Ok(Some(summary));
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(None);
        }
        sleep(POLL).await;
    }
}

/// 当前项目的 Reviewer Agent：优先已经发布容器的那个，其次取最新创建的一个。
async fn current_reviewer(
    host: &RuntimeHost,
    project_id: ProjectId,
) -> Result<Option<AgentSummary>> {
    let mut reviewers = host
        .runtime
        .list_agents()
        .await
        .into_iter()
        .filter(|summary| {
            summary.project_id == Some(project_id) && summary.role == Some(AgentRole::Reviewer)
        })
        .collect::<Vec<_>>();
    reviewers.sort_by_key(|summary| summary.created_at);
    if let Some(summary) = reviewers
        .iter()
        .rfind(|summary| summary.container_id.is_some())
    {
        return Ok(Some(summary.clone()));
    }
    Ok(reviewers.pop())
}

/// 发送 probe 消息（真实产品入口）；失败时返回驱动错误。
pub async fn send(host: &RuntimeHost, reviewer: AgentId, probe: &Probe) -> Result<InputId> {
    probe::send(host, reviewer, probe).await
}

/// 收集一次已发送 probe 的真实工具结论，容忍 Reviewer 中途被回收。
pub async fn collect(
    host: &RuntimeHost,
    reviewer: AgentId,
    probe: &Probe,
    input_id: &str,
    limit: Duration,
) -> Result<ReviewerProbe> {
    let deadline = tokio::time::Instant::now() + limit;
    let mut calls: Vec<ProbeCallFacts> = Vec::new();
    let mut state = "not_observed".to_string();
    let mut turn_id = None;
    let mut disappeared: Option<String>;
    let mut missing = 0_u32;
    loop {
        let history: mai_runtime::Result<Option<ThreadTurnHistory>> = async {
            let page: ThreadTurnPage = host
                .runtime
                .thread_turns(reviewer.to_string(), None, 50)
                .await?;
            let by_input =
                |entry: &ThreadTurnHistory| entry.turn.input_id.as_deref() == Some(input_id);
            if let Some(entry) = page.turns.into_iter().find(by_input) {
                return Ok(Some(entry));
            }
            Ok(host
                .runtime
                .active_thread_turn_history(reviewer)
                .await?
                .history
                .filter(by_input))
        }
        .await;
        match history {
            Ok(entry) => {
                missing = 0;
                disappeared = None;
                if let Some(entry) = entry {
                    turn_id = Some(entry.turn.id);
                    state = probe::turn_state_label(&entry.turn.state).to_string();
                    calls = probe::collect_tool_calls(probe, &entry.items);
                    if calls
                        .iter()
                        .all(|call| call.observed && call.success.is_some())
                    {
                        break;
                    }
                }
            }
            Err(cause) => {
                missing += 1;
                state = "history_unreadable".to_string();
                disappeared = Some(cause.to_string());
                if missing >= MISSING_TOLERANCE {
                    break;
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            state = format!("{state}+timeout");
            break;
        }
        sleep(POLL).await;
    }
    let terminal = probe.tool_count() > 0
        && calls.len() == probe.tool_count()
        && calls
            .iter()
            .all(|call| call.observed && call.success.is_some());
    Ok(ReviewerProbe {
        outcome: ProbeOutcome {
            probe_id: probe.probe_id().to_string(),
            input_id: input_id.to_string(),
            turn_id,
            turn_state: state,
            terminal,
            thread_status: String::new(),
            calls,
            unexpected_traces: Vec::new(),
        },
        disappeared,
    })
}
