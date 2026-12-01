//! 精确按 canonical agent/call/turn 身份读取 PL History 的工具诊断。

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use mai_protocol::{AgentId, ToolOutputArtifactInfo, ToolTraceDetail, ToolTraceSummary};
use mai_store::ToolTraceFilter;
use pl_core::context::ResourceReference;
use pl_studio_runtime::{
    ThreadToolItem, ThreadToolOutput, ThreadToolState,
    history::{
        HistoryDemand, HistoryEventKind, HistoryEventRecord, HistoryEventsQuery, HistoryReader,
        HistoryTimelineRole,
    },
};

use super::{
    ProjectionError,
    history_content::{HistoryContent, read_content},
};

/// 当前 Mai 命令归档发布的资源身份；字节校验仍由资源所有者负责。
const MAI_RESOURCE_PREFIX: &str = "mai.thread.resource:";

/// 同一次原生解码得到的诊断与完整 typed 输出；artifact 读取复用输出中的已保存资源引用。
pub(crate) struct CanonicalToolTrace {
    pub detail: ToolTraceDetail,
    pub output: Option<ThreadToolOutput>,
}

enum TraceScope<'a> {
    All,
    Turn(&'a str),
    Call(&'a str),
}

/// reader 必须由宿主按精确 Agent 身份打开；不查询旧 Mai store 或猜测 provider call 别名。
pub(crate) async fn read_tool_trace(
    reader: &HistoryReader,
    agent_id: AgentId,
    call_id: &str,
) -> Result<Option<CanonicalToolTrace>, ProjectionError> {
    let mut calls = read_calls(reader, agent_id, TraceScope::Call(call_id)).await?;
    Ok(calls.remove(call_id))
}

/// 在同一 History cut 内按起始时间分页；thread/turn 过滤都使用完整身份。
pub(crate) async fn read_tool_traces(
    reader: &HistoryReader,
    agent_id: AgentId,
    filter: &ToolTraceFilter,
) -> Result<Vec<ToolTraceSummary>, ProjectionError> {
    let thread_id = agent_id.to_string();
    if filter
        .thread_id
        .as_deref()
        .is_some_and(|requested| requested != thread_id)
    {
        return Ok(Vec::new());
    }
    let scope = match filter.turn_id.as_deref() {
        Some(turn_id) => TraceScope::Turn(turn_id),
        None => TraceScope::All,
    };
    let calls = read_calls(reader, agent_id, scope).await?;
    let mut summaries = Vec::with_capacity(calls.len());
    for record in calls.into_values() {
        let detail = record.detail;
        let started_at = detail.started_at.ok_or_else(|| {
            ProjectionError::HistoryFact(format!(
                "工具调用 {} 缺少已保存的开始时间",
                detail.call_id
            ))
        })?;
        summaries.push(ToolTraceSummary {
            call_id: detail.call_id,
            agent_id: detail.agent_id,
            thread_id: detail.thread_id,
            turn_id: detail.turn_id,
            tool_name: detail.tool_name,
            success: detail.success,
            started_at,
            completed_at: detail.completed_at,
            duration_ms: detail.duration_ms,
            output_preview: detail.output_preview,
        });
    }
    summaries.sort_by(|left, right| {
        right
            .started_at
            .cmp(&left.started_at)
            .then_with(|| right.call_id.cmp(&left.call_id))
    });
    Ok(summaries
        .into_iter()
        .skip(filter.offset)
        .take(filter.limit.max(1))
        .collect())
}

async fn read_calls(
    reader: &HistoryReader,
    agent_id: AgentId,
    scope: TraceScope<'_>,
) -> Result<BTreeMap<String, CanonicalToolTrace>, ProjectionError> {
    let (query, requested_call, requested_turn) = match scope {
        TraceScope::All => (HistoryEventsQuery::AllEvents, None, None),
        TraceScope::Turn(turn_id) => (
            HistoryEventsQuery::Turn {
                turn_id: turn_id.into(),
            },
            None,
            Some(turn_id),
        ),
        TraceScope::Call(call_id) => (
            HistoryEventsQuery::Call {
                call_id: call_id.into(),
            },
            Some(call_id),
            None,
        ),
    };
    let thread_id = agent_id.to_string();
    let cut = reader.capture().await?;
    let mut cursor = None;
    let mut calls: BTreeMap<String, CanonicalToolTrace> = BTreeMap::new();
    loop {
        let page = reader
            .events_page(
                query.clone(),
                Some(cut.clone()),
                cursor,
                HistoryDemand {
                    max_rows: 128,
                    max_bytes: 1024 * 1024,
                },
            )
            .await?;
        // PL 页从新到旧；每个 call 只解码最新的可见工具事实，旧记录仅校验归属。
        for event in page.entries {
            match event.timeline_role {
                HistoryTimelineRole::Hidden => continue,
                HistoryTimelineRole::Boundary | HistoryTimelineRole::Work => {}
            }
            if !matches!(
                event.kind,
                HistoryEventKind::ToolCalled
                    | HistoryEventKind::ToolCompleted
                    | HistoryEventKind::ToolWaitingApproval
                    | HistoryEventKind::ToolBackgrounded
                    | HistoryEventKind::ToolCancelRequested
            ) {
                continue;
            }
            let call_id = event
                .call_id
                .as_deref()
                .ok_or_else(|| ProjectionError::HistoryFact("工具事件缺少 call 身份".into()))?;
            let turn_id = event
                .turn_id
                .as_deref()
                .ok_or_else(|| ProjectionError::HistoryFact("工具事件缺少 Turn 身份".into()))?;
            if requested_call.is_some_and(|requested| requested != call_id)
                || requested_turn.is_some_and(|requested| requested != turn_id)
            {
                return Err(ProjectionError::HistoryFact(
                    "工具事件跨越 call 或 Turn 所有权".into(),
                ));
            }
            if let Some(previous) = calls.get(call_id) {
                if previous.detail.turn_id.as_deref() != Some(turn_id) {
                    return Err(ProjectionError::HistoryFact(
                        "同一 call 对应多个 Turn".into(),
                    ));
                }
                continue;
            }
            let content = read_content(reader, &thread_id, turn_id, &event)
                .await?
                .ok_or_else(|| ProjectionError::HistoryFact("工具事件缺少可见内容".into()))?;
            let tool = content.item.tool().ok_or_else(|| {
                ProjectionError::HistoryFact("工具事件没有 typed 工具内容".into())
            })?;
            if tool.invocation().tool_call_id() != call_id
                || event
                    .tool_name
                    .as_deref()
                    .is_some_and(|name| name != tool.invocation().name())
            {
                return Err(ProjectionError::HistoryFact(
                    "工具事件与原生调用身份不一致".into(),
                ));
            }
            calls.insert(
                call_id.into(),
                project_trace(agent_id, &event, &content, tool)?,
            );
        }
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(calls)
}

fn project_trace(
    agent_id: AgentId,
    event: &HistoryEventRecord,
    content: &HistoryContent,
    tool: &ThreadToolItem,
) -> Result<CanonicalToolTrace, ProjectionError> {
    let output = tool.terminal_output().cloned();
    let text = match output.as_ref() {
        Some(output) => output.result().to_owned(),
        None => match tool.state() {
            ThreadToolState::Running(state) => state.streamed_output().into(),
            ThreadToolState::Cancelling(state) => state.streamed_output().into(),
            ThreadToolState::Failed(state) => state.failure().message().into(),
            ThreadToolState::Denied(state) => state.reason().into(),
            ThreadToolState::Cancelled(state) => state.reason().into(),
            ThreadToolState::Interrupted(state) => state.reason().into(),
            ThreadToolState::Queued(_)
            | ThreadToolState::Started(_)
            | ThreadToolState::Streaming(_)
            | ThreadToolState::AwaitingApproval(_)
            | ThreadToolState::Approved(_)
            | ThreadToolState::Succeeded(_) => String::new(),
        },
    };
    let started_at = content
        .meta
        .started_at
        .or(event.occurred_at)
        .map(timestamp)
        .transpose()?;
    let completed_at = content.meta.finished_at.map(timestamp).transpose()?;
    let duration_ms = started_at.zip(completed_at).and_then(|(start, end)| {
        end.signed_duration_since(start)
            .num_milliseconds()
            .try_into()
            .ok()
    });
    let output_artifacts = match output.as_ref() {
        Some(output) => project_artifacts(
            output,
            agent_id,
            tool.invocation().tool_call_id(),
            event.recorded_at,
        )?,
        None => Vec::new(),
    };
    let detail = ToolTraceDetail {
        agent_id,
        thread_id: Some(content.item.thread_id.clone()),
        turn_id: Some(content.item.turn_id.clone()),
        call_id: tool.invocation().tool_call_id().into(),
        tool_name: tool.invocation().name().into(),
        arguments: serde_json::from_str(tool.invocation().arguments())?,
        output_preview: text.chars().take(1024).collect(),
        output: text,
        success: matches!(tool.state(), ThreadToolState::Succeeded(_)),
        duration_ms,
        started_at,
        completed_at,
        output_artifacts,
    };
    Ok(CanonicalToolTrace { detail, output })
}

/// 仅公开能由已保存资源引用证明的产物；非资源注释与旧产物交由其原有解析边界处理。
fn project_artifacts(
    output: &ThreadToolOutput,
    agent_id: AgentId,
    call_id: &str,
    recorded_at: i64,
) -> Result<Vec<ToolOutputArtifactInfo>, ProjectionError> {
    let published_at = timestamp(recorded_at)?;
    let mut seen: BTreeMap<String, ResourceReference> = BTreeMap::new();
    let mut artifacts = Vec::new();
    for value in output.output_artifacts() {
        let claims_resource = value.get("contentDigest").is_some()
            || value
                .get("id")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|id| id.starts_with(MAI_RESOURCE_PREFIX));
        if !claims_resource {
            continue;
        }
        let reference: ResourceReference = serde_json::from_value(value.clone())?;
        reference
            .validate()
            .map_err(|error| ProjectionError::HistoryFact(error.to_string()))?;
        let hash = reference
            .id()
            .strip_prefix(MAI_RESOURCE_PREFIX)
            .ok_or_else(|| {
                ProjectionError::HistoryFact("产物引用不属于 Mai Thread 资源命名空间".into())
            })?;
        if hash.len() != 64
            || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            || reference.content_digest() != format!("sha256:{hash}")
        {
            return Err(ProjectionError::HistoryFact("产物身份与摘要不一致".into()));
        }
        if let Some(previous) = seen.get(reference.id()) {
            if previous.byte_len() != reference.byte_len()
                || previous.content_digest() != reference.content_digest()
            {
                return Err(ProjectionError::HistoryFact(
                    "同一产物身份包含冲突元数据".into(),
                ));
            }
            continue;
        }
        let artifact = ToolOutputArtifactInfo {
            id: reference.id().into(),
            agent_id,
            call_id: call_id.into(),
            // 资源未保存原始文件名或流名，提供产品下载名，不猜 stdout/stderr 或物理路径。
            name: format!("output-{hash}.bin"),
            stream: "resource".into(),
            size_bytes: reference.byte_len(),
            // 记录引用在该工具事实中的公开保存时间，不猜原始文件的创建时间。
            created_at: published_at,
        };
        seen.insert(artifact.id.clone(), reference);
        artifacts.push(artifact);
    }
    Ok(artifacts)
}

fn timestamp(milliseconds: i64) -> Result<DateTime<Utc>, ProjectionError> {
    DateTime::from_timestamp_millis(milliseconds)
        .ok_or_else(|| ProjectionError::HistoryFact("工具时间超出范围".into()))
}

#[cfg(test)]
mod tests;
