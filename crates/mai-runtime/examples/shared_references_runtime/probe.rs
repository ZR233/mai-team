//! Turn 驱动：用 fixture provider 发真实 turn，按持久工具历史判定真实工具执行结果。
//!
//! fixture provider 只在每个 `probe_id` 的第一次请求里发一批工具调用，因此一个 probe
//! 就是**一轮**工具调用；工具调用的 call id 由 fixture 固定为 `call_<probe_id>_<序号>`，
//! 与请求里的工具顺序一一对应，判定因而可以按序号精确对齐，不靠名字猜测。

use std::path::Path;
use std::time::Duration;

use mai_protocol::{
    AgentDetail, AgentId, InputId, ThreadItem, ThreadToolItem, ThreadToolState, ThreadTurnPage,
    Turn, TurnState,
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::time::{sleep, timeout as with_timeout};

use crate::error::{Result, error};
use crate::host::RuntimeHost;

/// fixture provider 识别的用户文本标记。
pub const PROBE_MARKER: &str = "MAI_REFERENCE_PROBE";

/// fixture provider 收尾文本前缀。
pub const PROBE_DONE_MARKER: &str = "MAI_REFERENCE_PROBE_DONE";

/// 默认轮询间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// 本次运行的唯一短标签：probe_id 必须每次都不同，否则 fixture 不会重复发工具调用。
pub fn run_tag() -> String {
    let uuid = uuid::Uuid::new_v4().to_string();
    format!(
        "{}-{}",
        chrono::Utc::now().format("%Y%m%dT%H%M%S"),
        &uuid[..8]
    )
}

/// 一次工具调用请求。
#[derive(Debug, Clone, Serialize)]
pub struct ProbeCall {
    pub name: String,
    pub arguments: Value,
}

impl ProbeCall {
    /// 构造一次工具调用。
    pub fn new(name: impl Into<String>, arguments: Value) -> Self {
        Self {
            name: name.into(),
            arguments,
        }
    }
}

/// 一个 probe：probe_id + 一轮工具调用 + 可选的 provider 侧延迟。
#[derive(Debug, Clone, Serialize)]
pub struct Probe {
    probe_id: String,
    tools: Vec<ProbeCall>,
    delay_seconds: u64,
}

impl Probe {
    /// 构造 probe；`probe_id` 必须本次运行内唯一（fixture 只在第一次请求发工具调用）。
    pub fn new(probe_id: impl Into<String>, tools: Vec<ProbeCall>) -> Self {
        Self {
            probe_id: probe_id.into(),
            tools,
            delay_seconds: 0,
        }
    }

    /// 让 fixture 在发出工具调用前先延迟若干秒（用于制造真实的“活动 turn”窗口）。
    pub fn with_provider_delay(mut self, seconds: u64) -> Self {
        self.delay_seconds = seconds;
        self
    }

    /// probe 身份。
    pub fn probe_id(&self) -> &str {
        &self.probe_id
    }

    /// 工具调用条数。
    pub fn tool_count(&self) -> usize {
        self.tools.len()
    }

    /// 发给 Runtime 的用户文本；fixture 只解析标记之后紧邻的 JSON。
    pub fn message(&self) -> Result<String> {
        let body = json!({
            "probe_id": &self.probe_id,
            "tools": &self.tools,
            "delay_seconds": self.delay_seconds,
        });
        let encoded = serde_json::to_string(&body).map_err(|cause| {
            error(
                "probe_encode_failed",
                format!("无法编码 probe {}：{cause}", self.probe_id),
            )
        })?;
        Ok(format!("{PROBE_MARKER} {encoded}"))
    }
}

/// 一条期望工具调用的真实执行事实。
#[derive(Debug, Clone, Serialize)]
pub struct ProbeCallFacts {
    pub index: usize,
    pub name: String,
    pub expected_call_id: String,
    /// 真实工具历史 是否存在（不存在说明 fixture 没发、被拒或 turn 提前结束）。
    pub observed: bool,
    /// 已完成的工具结果。取消或未完成的调用没有成败结论。
    pub success: Option<bool>,
    pub output_preview: String,
    pub output: String,
}

/// 一次 probe 的完整结论。
#[derive(Debug, Clone, Serialize)]
pub struct ProbeOutcome {
    pub probe_id: String,
    pub input_id: String,
    pub turn_id: Option<String>,
    pub turn_state: String,
    pub terminal: bool,
    pub thread_status: String,
    pub calls: Vec<ProbeCallFacts>,
    /// 同 turn 里出现的、不属于本 probe 期望调用的 trace（供人核对）。
    pub unexpected_traces: Vec<String>,
}

impl ProbeOutcome {
    /// 第 `index` 条调用的结论。
    pub fn call(&self, index: usize) -> Option<&ProbeCallFacts> {
        self.calls.get(index)
    }

    /// 是否全部期望调用都被观察到。
    pub fn all_observed(&self) -> bool {
        self.calls.iter().all(|call| call.observed)
    }
}

/// 观察目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watch {
    /// 该输入对应的 Turn 正在执行。
    Active,
    /// 该输入对应的 Turn 已进入终态。
    Terminal,
}

/// 一次 turn 状态观察。
#[derive(Debug, Clone)]
pub struct TurnWatch {
    pub turn: Option<Turn>,
    pub state: String,
    pub thread_status: String,
}

impl TurnWatch {
    /// 是否已进入终态。
    pub fn terminal(&self) -> bool {
        self.turn.as_ref().is_some_and(|turn| match &turn.state {
            TurnState::Queued(_) | TurnState::Running(_) => false,
            TurnState::Completed(_)
            | TurnState::Cancelled(_)
            | TurnState::Failed(_)
            | TurnState::BudgetLimited(_) => true,
        })
    }

    /// 终态是否为取消。
    pub fn cancelled(&self) -> bool {
        matches!(
            self.turn.as_ref().map(|turn| &turn.state),
            Some(TurnState::Cancelled(_))
        )
    }

    /// 是否是成功完成。
    pub fn completed(&self) -> bool {
        matches!(
            self.turn.as_ref().map(|turn| &turn.state),
            Some(TurnState::Completed(_))
        )
    }
}

/// 发送 probe；返回受理的输入身份。
pub async fn send(host: &RuntimeHost, agent_id: AgentId, probe: &Probe) -> Result<InputId> {
    host.runtime
        .send_message(agent_id, probe.message()?, Vec::new())
        .await
        .map_err(|cause| {
            error(
                "turn_not_accepted",
                format!(
                    "Agent {agent_id} 拒绝了 probe {}：{cause}",
                    probe.probe_id()
                ),
            )
        })
}

/// 等待某个输入进入指定状态；超时返回最后一次观察，不静默成功。
pub async fn watch(
    host: &RuntimeHost,
    agent_id: AgentId,
    input_id: &str,
    want: Watch,
    limit: Duration,
) -> Result<TurnWatch> {
    let observe = async {
        loop {
            let snapshot = snapshot(host, agent_id, input_id).await?;
            let matched = match want {
                Watch::Active => matches!(
                    snapshot.turn.as_ref().map(|turn| &turn.state),
                    Some(TurnState::Running(_))
                ),
                Watch::Terminal => snapshot.terminal(),
            };
            if matched {
                return Ok(snapshot);
            }
            sleep(POLL_INTERVAL).await;
        }
    };
    match with_timeout(limit, observe).await {
        Ok(result) => result,
        Err(_) => {
            let last = snapshot(host, agent_id, input_id).await?;
            Err(error(
                "turn_watch_timeout",
                format!(
                    "等待输入 {input_id}（{want:?}）超时 {:?}；最后状态 {}（thread {}）",
                    limit, last.state, last.thread_status
                ),
            ))
        }
    }
}

/// 发送一个 probe 并等待它进入终态，然后按序号收集真实工具历史。
pub async fn run(
    host: &RuntimeHost,
    agent_id: AgentId,
    probe: &Probe,
    limit: Duration,
) -> Result<ProbeOutcome> {
    let input_id = send(host, agent_id, probe).await?;
    let watched = watch(host, agent_id, &input_id, Watch::Terminal, limit).await?;
    collect(host, agent_id, probe, &input_id, watched).await
}

/// 收集已受理 turn 的工具历史（不重新发送）。
pub async fn collect(
    host: &RuntimeHost,
    agent_id: AgentId,
    probe: &Probe,
    input_id: &str,
    watched: TurnWatch,
) -> Result<ProbeOutcome> {
    let turn_id = watched
        .turn
        .as_ref()
        .ok_or_else(|| {
            error(
                "turn_not_observed",
                format!("未观察到输入 {input_id} 的轮次"),
            )
        })?
        .id
        .clone();
    // 按已观察到的轮次和受理输入读取产品持久历史。
    let history: ThreadTurnPage = host
        .runtime
        .thread_turns(agent_id.to_string(), None, 50)
        .await
        .map_err(|cause| error("tool_history_unreadable", cause.to_string()))?;
    let entry = history
        .turns
        .iter()
        .find(|entry| entry.turn.id == turn_id && entry.turn.input_id.as_deref() == Some(input_id))
        .ok_or_else(|| {
            error(
                "turn_history_missing",
                format!("持久历史没有输入 {input_id} 的轮次 {turn_id}"),
            )
        })?;
    let calls = collect_tool_calls(probe, &entry.items);
    let unexpected_traces = entry
        .items
        .iter()
        .filter_map(ThreadItem::tool)
        .filter(|tool| {
            !calls.iter().any(|call| {
                call.expected_call_id == provider_call_id(tool)
                    && call.name == tool.invocation().name()
            })
        })
        .map(|tool| {
            format!(
                "{}:{}",
                tool.invocation().tool_call_id(),
                tool.invocation().name()
            )
        })
        .collect();
    Ok(ProbeOutcome {
        probe_id: probe.probe_id().to_string(),
        input_id: input_id.to_string(),
        turn_id: Some(turn_id),
        turn_state: watched.state.clone(),
        terminal: watched.terminal(),
        thread_status: watched.thread_status,
        calls,
        unexpected_traces,
    })
}

/// 读取 Mai 时间线内有对应 fixture 身份及工具名的调用。
pub fn collect_tool_calls(probe: &Probe, items: &[ThreadItem]) -> Vec<ProbeCallFacts> {
    probe
        .tools
        .iter()
        .enumerate()
        .map(|(index, call)| {
            let expected_call_id = format!("call_{}_{index}", probe.probe_id());
            let observed = items.iter().filter_map(ThreadItem::tool).find(|tool| {
                provider_call_id(tool) == expected_call_id && tool.invocation().name() == call.name
            });
            let output = observed
                .and_then(|tool| {
                    tool.terminal_output()
                        .map(|output| output.result())
                        .or_else(|| match tool.state() {
                            ThreadToolState::Denied(state) => Some(state.reason.as_str()),
                            ThreadToolState::Cancelled(state) => Some(state.reason.as_str()),
                            ThreadToolState::Queued(_)
                            | ThreadToolState::Started(_)
                            | ThreadToolState::Streaming(_)
                            | ThreadToolState::AwaitingApproval(_)
                            | ThreadToolState::Approved(_)
                            | ThreadToolState::Running(_)
                            | ThreadToolState::Cancelling(_)
                            | ThreadToolState::Succeeded(_)
                            | ThreadToolState::Failed(_)
                            | ThreadToolState::Interrupted(_) => tool.state().failure(),
                        })
                })
                .unwrap_or_default()
                .to_owned();
            let success = observed.and_then(|tool| match tool.state() {
                ThreadToolState::Succeeded(_) => Some(true),
                ThreadToolState::Failed(_) | ThreadToolState::Denied(_) => Some(false),
                ThreadToolState::Queued(_)
                | ThreadToolState::Started(_)
                | ThreadToolState::Streaming(_)
                | ThreadToolState::AwaitingApproval(_)
                | ThreadToolState::Approved(_)
                | ThreadToolState::Running(_)
                | ThreadToolState::Cancelling(_)
                | ThreadToolState::Cancelled(_)
                | ThreadToolState::Interrupted(_) => None,
            });
            ProbeCallFacts {
                index,
                name: call.name.clone(),
                expected_call_id,
                observed: observed.is_some(),
                success,
                output_preview: output.chars().take(2048).collect(),
                output,
            }
        })
        .collect()
}

fn provider_call_id(tool: &ThreadToolItem) -> &str {
    let invocation = tool.invocation();
    invocation
        .call_id
        .as_deref()
        .unwrap_or(invocation.tool_call_id())
}

/// 读取某个输入当前的 turn 状态快照。
pub async fn snapshot(host: &RuntimeHost, agent_id: AgentId, input_id: &str) -> Result<TurnWatch> {
    let detail: AgentDetail = host.agent_detail(agent_id).await?;
    let active = detail
        .summary
        .runtime
        .as_ref()
        .and_then(|snapshot| snapshot.active_turn.clone())
        .filter(|turn| turn.input_id.as_deref() == Some(input_id));
    let last = detail
        .summary
        .last_turn
        .clone()
        .filter(|turn| turn.input_id.as_deref() == Some(input_id));
    let mut turn = active.or(last);
    if turn.is_none() && detail.summary.last_turn.is_some() {
        let history: ThreadTurnPage = host
            .runtime
            .thread_turns(agent_id.to_string(), None, 50)
            .await?;
        turn = history
            .turns
            .into_iter()
            .map(|entry| entry.turn)
            .find(|turn| turn.input_id.as_deref() == Some(input_id));
    }
    let thread_status = detail
        .summary
        .runtime
        .as_ref()
        .map(|snapshot| format!("{:?}", snapshot.thread.status))
        .unwrap_or_else(|| format!("{:?}", detail.thread.status));
    Ok(TurnWatch {
        state: turn
            .as_ref()
            .map(|turn| turn_state_label(&turn.state).to_string())
            .unwrap_or_else(|| "not_started".to_string()),
        turn,
        thread_status,
    })
}

/// Turn 状态的稳定标签。
pub fn turn_state_label(state: &TurnState) -> &'static str {
    match state {
        TurnState::Queued(_) => "queued",
        TurnState::Running(_) => "running",
        TurnState::Completed(_) => "completed",
        TurnState::Cancelled(_) => "cancelled",
        TurnState::Failed(_) => "failed",
        TurnState::BudgetLimited(_) => "budget_limited",
    }
}

/// fixture provider 记录的请求集合（按文件名排序，缺目录时返回空表）。
pub fn provider_requests(dir: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files = entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("request-"))
        .collect::<Vec<_>>();
    files.sort_by_key(|entry| entry.file_name());
    files
        .into_iter()
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .filter_map(|text| serde_json::from_str::<Value>(&text).ok())
        .collect()
}

/// 请求里包含某段文本的条数（用于核对模型实际收到的参考清单/工具回填）。
pub fn requests_containing(requests: &[Value], needle: &str) -> usize {
    requests
        .iter()
        .filter(|request| request.to_string().contains(needle))
        .count()
}

/// 请求里出现 `function_call_output` 的条数：真实工具输出被回填给模型的证据。
pub fn requests_with_tool_output(requests: &[Value]) -> usize {
    requests_containing(requests, "function_call_output")
}
