//! 权威 Thread 快照、typed 存储状态、pending interaction 与累计 usage 的只读投影。
//!
//! 所有输入都是 PL core 的 typed 事实；产品元数据（Mode、工作区、标题、角色）来自 mai。任何
//! core 事实都无法投影时返回 [`ProjectionError`]，不填占位值，也不从错误文本推断类别。

use any_agent::context::ContextSource;
use any_agent::thread::{
    ThreadLifecycle, ThreadSnapshot as CoreThreadSnapshot, TurnState as CoreTurnState,
    UsageSummary,
    cold::{PersistenceState, StorageExecutionPhase, StorageFaultKind},
    input::{InputExecution, InputState},
    interactions::{InteractionRecord, InteractionState},
    permissions::PermissionState,
};
use mai_protocol::HistoryFault;
use mai_protocol::{
    AgentSummary, Thread, ThreadObservation, ThreadRuntimeSnapshot, ThreadRuntimeUsage,
    ThreadSnapshot, ThreadStatus,
};
use mai_protocol::{
    CacheUsageSummary, InteractionRequest, InteractionScope, RuntimeCostAmount,
    RuntimeUsageSnapshot, ThreadModeId, ThreadStorageExecution, ThreadStorageState,
    ThreadWorkspaceMode, UserQuestion,
};

use super::{ProjectionError, turns::project_active_turn};

/// PL 内建 `request_user_input` 工具写入 user-input interaction 的 payload 格式。
///
/// 内容是一份 `Vec<UserQuestion>` JSON。mai 只解码这一种 PL 拥有的编码，不定义也不猜测其它
/// 格式。
const USER_INPUT_FORMAT: &str = "pl.tool.user-input";

/// mai 拥有的 Thread 元数据；不来自 PL core，也不由 PL 管理。
pub(crate) struct ThreadProjectionMetadata<'a> {
    /// 产品 Thread 的 canonical Mode（如 `mode.simple` / `mode.task` / `mode.review`）。
    pub mode: ThreadModeId,
    /// 会话工作区模式；mai 的 canonical 产品事实。
    pub workspace_mode: ThreadWorkspaceMode,
    /// 会话工作区地址；mai 的 canonical 产品事实。
    pub workspace_path: &'a str,
    /// Thread 装配时冻结的 MCP generation 所含服务；非 live 来源没有这条实时事实。
    pub active_mcp_servers: Option<&'a [String]>,
}

/// 投影一个 Thread 的权威首帧。
///
/// `observation` 是本次读取的真实来源：`live` 使用完整发布 owner 的实时字段；非 live 来源
/// 只投影持久事实，不提供当前 active turn、transient activity 或当前 storage 诊断，也不把
/// 保存态里的 `Closed` 生命周期当成产品归档。`revision` 取 core 的 `commit_sequence`，调用方
/// 再用该代真实基线平移成宿主游标。
///
/// # Errors
/// 当存在 mai 无法投影的 interaction/permission 事实时返回 [`ProjectionError`]。
pub(crate) fn project_snapshot(
    summary: &AgentSummary,
    state: &CoreThreadSnapshot,
    observation: &ThreadObservation,
    metadata: &ThreadProjectionMetadata<'_>,
) -> Result<ThreadSnapshot, ProjectionError> {
    let thread_id = summary.id.to_string();
    let live = observation.is_live();
    let thread = if live {
        project_thread_metadata(summary, state, metadata)
    } else {
        project_unobserved_thread_metadata(summary, metadata)
    };
    let updated_at = thread.updated_at;
    let (active_turn, activity, storage) = if live {
        let active_turn = project_active_turn(&thread_id, state, updated_at)?;
        let activity = active_turn
            .as_ref()
            .map(|turn| super::activity::project(state, turn));
        (
            active_turn,
            activity,
            Some(storage_state(&state.persistence)),
        )
    } else {
        (None, None, None)
    };
    Ok(ThreadSnapshot {
        schema_version: mai_protocol::THREAD_SCHEMA_VERSION,
        revision: state.commit_sequence,
        thread,
        observation: observation.clone(),
        active_turn,
        interactions: project_interactions(&thread_id, state)?,
        runtime: Some(project_runtime(
            &thread_id,
            state,
            updated_at,
            metadata.active_mcp_servers,
        )?),
        activity,
        storage,
    })
}

/// 只有产品实体元数据、尚无任何 SDK 观察事实时的快照。
///
/// 没有实时 owner、没有 archive 切面、也没有 Current 时，产品只能陈述自己已知的实体与
/// “尚未观察”。这里不构造 SDK 空快照，也不推断“从未执行”、伪造 usage 或 interaction。
pub(crate) fn project_uninitialized_snapshot(
    summary: &AgentSummary,
    metadata: &ThreadProjectionMetadata<'_>,
) -> ThreadSnapshot {
    ThreadSnapshot {
        schema_version: mai_protocol::THREAD_SCHEMA_VERSION,
        revision: 0,
        observation: ThreadObservation::Uninitialized,
        thread: project_unobserved_thread_metadata(summary, metadata),
        active_turn: None,
        interactions: Vec::new(),
        runtime: None,
        activity: None,
        storage: None,
    }
}

/// 用 mai 的产品元数据和一个 canonical core 快照绑定出产品 [`Thread`]。
///
/// `status` 来自 core 事实，`archived` 只由 `Closed` 生命周期决定；其余身份、角色、标题与 Mode
/// 都来自产品侧，绝不回读 PL 的旧 Agent 快照。
pub(crate) fn project_thread_metadata(
    summary: &AgentSummary,
    state: &CoreThreadSnapshot,
    metadata: &ThreadProjectionMetadata<'_>,
) -> Thread {
    thread_metadata(
        summary,
        status(state),
        state.lifecycle == ThreadLifecycle::Closed,
        metadata,
    )
}

/// 非 live 来源的产品元数据：当前没有实时 SDK owner，状态是 `Unobserved`。
///
/// 保存态里的 `Closed` 只说明上一物理 owner 如何结束，不说明产品实体已归档；删除或归档
/// 仍由产品自身约束决定，因此这里不因生命周期历史把 `archived` 置真。
pub(crate) fn project_unobserved_thread_metadata(
    summary: &AgentSummary,
    metadata: &ThreadProjectionMetadata<'_>,
) -> Thread {
    thread_metadata(summary, ThreadStatus::Unobserved, false, metadata)
}

/// 用产品元数据与显式来源事实绑定出产品 [`Thread`]。
fn thread_metadata(
    summary: &AgentSummary,
    status: ThreadStatus,
    archived: bool,
    metadata: &ThreadProjectionMetadata<'_>,
) -> Thread {
    let id = summary.id.to_string();
    let parent = summary.parent_id.map(|parent| parent.to_string());
    Thread {
        id: id.clone(),
        project_id: summary
            .project_id
            .map(|project| project.to_string())
            .or_else(|| summary.task_id.map(|task| task.to_string()))
            .unwrap_or_default(),
        title: summary.name.clone(),
        mode: metadata.mode.clone(),
        workspace_mode: metadata.workspace_mode,
        workspace_path: metadata.workspace_path.to_owned(),
        root_thread_id: parent.clone().unwrap_or_else(|| id.clone()),
        parent_thread_id: parent,
        role: summary
            .role
            .map(|role| role.to_string())
            .unwrap_or_default(),
        agent_path: summary.name.clone(),
        status,
        created_at: summary.created_at.timestamp(),
        updated_at: summary.updated_at.timestamp(),
        last_user_message_at: None,
        archived,
    }
}

/// Thread 的产品状态，按 core 事实的唯一顺序判定。
///
/// 顺序是 canonical 的：生命周期 > 取消/故障 > 未决 interaction/permission > 运行中的 Turn >
/// 待执行 input > 空闲。它不返回 `WaitingTool`：工具执行由运行中 Turn 的 phase 表达，产品状态
/// 层不额外区分。
pub(crate) fn status(state: &CoreThreadSnapshot) -> ThreadStatus {
    match state.lifecycle {
        ThreadLifecycle::Closing => ThreadStatus::Closing,
        ThreadLifecycle::Closed => ThreadStatus::Closed,
        ThreadLifecycle::Open => {
            if matches!(state.input_execution, InputExecution::Interrupting { .. }) {
                return ThreadStatus::Cancelling;
            }
            if matches!(state.input_execution, InputExecution::Failed { .. }) {
                return ThreadStatus::Faulted;
            }
            if state
                .interactions
                .values()
                .any(|record| record.state == InteractionState::Pending)
                || state
                    .permissions
                    .values()
                    .any(|record| record.state == PermissionState::Pending)
            {
                ThreadStatus::WaitingInteraction
            } else if state
                .turns
                .iter()
                .any(|turn| turn.state == CoreTurnState::Running)
            {
                ThreadStatus::Running
            } else if state
                .inputs
                .iter()
                .any(|input| input.state == InputState::Pending)
            {
                ThreadStatus::Queued
            } else {
                ThreadStatus::Idle
            }
        }
    }
}

/// core 的 typed 持久化状态 → 产品存储状态。
///
/// 故障类别与水位全部来自 core 的 typed 值；`last_error` 只是诊断文本，绝不参与类别推断。未挂
/// 载存储时水位保持 `None`（未知），不写成 0。
pub(crate) fn storage_state(persistence: &PersistenceState) -> ThreadStorageState {
    ThreadStorageState {
        fault: persistence.fault.map(storage_fault),
        fault_generation: persistence.fault_generation,
        accepted_sequence: persistence
            .attached
            .then_some(persistence.admitted_sequence),
        durable_sequence: persistence.attached.then_some(persistence.durable_sequence),
        execution: match persistence.execution_phase {
            StorageExecutionPhase::Running => ThreadStorageExecution::Running,
            StorageExecutionPhase::PausingForStorage => ThreadStorageExecution::Pausing,
            StorageExecutionPhase::PausedForStorage => ThreadStorageExecution::Paused,
        },
        pressure_paused: persistence.pressure_paused,
        // 显式继续闩是 core 的安全点事实，不是从故障类别猜出来的。
        resume_required: persistence.resume_required,
        can_resume: persistence.resume_ready,
        last_error: persistence.error.clone(),
    }
}

/// 从 core 的累计 [`UsageSummary`] 投影产品 runtime 用量。
///
/// 总量来自 Thread 的累计摘要，而不是仍驻留的 attempts：已完成的 attempt 会被提交丢弃，若从
/// attempts 重新聚合，热读、重连与冷读会互相不一致。产品模型路由（provider/model）属于 mai 配
/// 置，见 [`AgentSummary`]，这里不复制成 PL route 快照、也不伪造 route revision，因此
/// `model_route` 保持 `None`。
pub(crate) fn project_runtime(
    thread_id: &str,
    state: &CoreThreadSnapshot,
    updated_at: i64,
    active_mcp_servers: Option<&[String]>,
) -> Result<ThreadRuntimeSnapshot, ProjectionError> {
    let summary: &UsageSummary = &state.usage_summary;
    let mut active_skills = state
        .extensions
        .values()
        .filter(|record| record.payload.format() == "pl.tool.skill-view")
        .map(|record| {
            crate::skills::saved_skill_name(&record.payload)
                .map_err(|error| ProjectionError::Skill(error.to_string()))
        })
        .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
    // 新的读取使用 SDK 持久化的工具结果，旧扩展仍用于恢复已有会话的状态。
    active_skills.extend(state.context.records.iter().filter_map(|record| {
        if matches!(&record.source, ContextSource::ToolResult { tool_id, .. } if tool_id == "skill_view") {
            record.tool_data.as_value().and_then(crate::skills::viewed_skill_name).map(str::to_owned)
        } else {
            None
        }
    }));
    // Lua `run_code` 内嵌调用的 `skill_view` 记录在已完成的 `state.tasks` 中，一并汇总。
    active_skills.extend(state.tasks.values().filter_map(|task| {
        if task.tool_id != "skill_view" || task.status != any_agent::thread::task::TaskStatus::Succeeded {
            return None;
        }
        let args = task.invocation.as_ref()?.arguments.content();
        let decoded = serde_json::from_str::<serde_json::Value>(args).ok()?;
        decoded
            .get("name")
            .or_else(|| decoded.get("skill"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    }));
    let usage = project_usage_snapshot(summary, updated_at);
    Ok(ThreadRuntimeSnapshot {
        live_usage: None,
        thread_id: thread_id.to_owned(),
        model_route: None,
        usage: ThreadRuntimeUsage {
            has_incomplete_usage: usage.has_incomplete_usage,
            model: usage.model,
            context_window: usage.context_window,
            latest_context_tokens: usage.latest_context_tokens,
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            cached_prompt_tokens: usage.cached_prompt_tokens,
            cache_write_tokens: usage.cache_write_tokens,
            reasoning_tokens: usage.reasoning_tokens,
            inference_count: usage.inference_count,
            total_tokens: usage.total_tokens,
            cache_usage: CacheUsageSummary {
                input_tokens: summary.cache.input_tokens,
                cache_read_tokens: summary.cache.read_tokens,
                hit_rate: (summary.cache.input_tokens > 0)
                    .then(|| summary.cache.read_tokens as f64 / summary.cache.input_tokens as f64),
                has_incomplete_usage: summary.cache.incomplete,
            },
            estimated_costs: usage.estimated_costs,
            estimated_cache_savings: usage.estimated_cache_savings,
            has_unpriced_usage: usage.has_unpriced_usage,
            prompt_generation: None,
            prompt_cache_policy: None,
            prefix_changed_reason: None,
            updated_at,
        },
        turn_completion_tokens: summary.throughput.completion_tokens,
        turn_decode_millis: summary.throughput.response_millis,
        todo: None,
        active_skills: active_skills.into_iter().collect(),
        active_mcp_servers: active_mcp_servers.map(<[String]>::to_vec),
        active_lsp_servers: Vec::new(),
        progress: None,
        mcp_health: None,
        workflow: None,
        updated_at,
    })
}

/// 投影 Thread 当前仍未决、需要产品回答的 interaction。
///
/// core 的常驻 `interactions` 只保留未决记录，因此这里不丢弃任何待回答事实；由于 mai 没有工具
/// 审批 payload 契约，任何未决 Permission 都无法投影，必须显式报错而不是让快照看起来已空闲。
///
/// # Errors
/// 存在 Permission、interaction identity 不一致、记录非 pending，或 payload 不是已知格式时报错。
pub(crate) fn project_interactions(
    thread_id: &str,
    state: &CoreThreadSnapshot,
) -> Result<Vec<InteractionRequest>, ProjectionError> {
    if let Some((permission_id, _)) = state.permissions.iter().next() {
        return Err(ProjectionError::UnsupportedPermission {
            thread_id: thread_id.to_owned(),
            permission_id: permission_id.clone(),
        });
    }
    state
        .interactions
        .iter()
        .map(|(id, record)| project_user_input(thread_id, id, record))
        .collect()
}

/// 投影一条 user-input interaction，保留 canonical 身份、revision 与时间。
fn project_user_input(
    thread_id: &str,
    interaction_id: &str,
    record: &InteractionRecord,
) -> Result<InteractionRequest, ProjectionError> {
    if record.request.id != interaction_id {
        return Err(ProjectionError::InteractionIdentity(
            interaction_id.to_owned(),
        ));
    }
    if record.state != InteractionState::Pending {
        return Err(ProjectionError::InteractionNotPending(
            interaction_id.to_owned(),
        ));
    }
    let payload = &record.request.payload;
    if payload.format() != USER_INPUT_FORMAT || payload.version() != 1 {
        return Err(ProjectionError::UnsupportedInteraction {
            format: payload.format().to_owned(),
            version: payload.version(),
        });
    }
    let questions: Vec<UserQuestion> = serde_json::from_str(payload.content())?;
    let mut projected = InteractionRequest::user_input(
        interaction_id.to_owned(),
        InteractionScope {
            thread_id: thread_id.to_owned(),
            turn_id: record.request.turn_id.clone(),
            item_id: None,
            tool_id: None,
            agent_path: Some(thread_id.to_owned()),
            purpose: Default::default(),
        },
        questions,
        record.created_at,
    );
    projected.revision = record.revision;
    projected.updated_at = record.updated_at;
    Ok(projected)
}

/// core 的 typed 存储故障 → 产品故障类别。
fn storage_fault(fault: StorageFaultKind) -> HistoryFault {
    match fault {
        StorageFaultKind::QueueFull => HistoryFault::QueueFull,
        StorageFaultKind::WriteFailed => HistoryFault::WriteFailed,
        StorageFaultKind::WriterUnavailable => HistoryFault::WriterUnavailable,
        StorageFaultKind::NoProgress => HistoryFault::NoProgress,
        StorageFaultKind::CheckpointFailed => HistoryFault::CheckpointFailed,
        StorageFaultKind::BlobFailed => HistoryFault::BlobFailed,
    }
}

/// Review 与 Agent 详情共享 SDK 累计摘要的字段定义。
pub(crate) fn project_usage_snapshot(
    summary: &UsageSummary,
    updated_at: i64,
) -> RuntimeUsageSnapshot {
    let totals = &summary.totals;
    let legacy: LegacyPricingProjection = summary
        .pricing
        .legacy_unclassified
        .as_deref()
        .map(|raw| {
            serde_json::from_str(raw).unwrap_or_else(|_| LegacyPricingProjection {
                incomplete: true,
                ..LegacyPricingProjection::default()
            })
        })
        .unwrap_or_default();
    RuntimeUsageSnapshot {
        has_incomplete_usage: summary.has_incomplete_usage(),
        model: summary
            .binding
            .as_ref()
            .map(|binding| binding.model.clone())
            .unwrap_or_default(),
        context_window: summary
            .binding
            .as_ref()
            .and_then(|binding| binding.context_window),
        latest_context_tokens: summary.context.tokens,
        prompt_tokens: totals.prompt_tokens,
        completion_tokens: totals.completion_tokens,
        cached_prompt_tokens: totals.cached_prompt_tokens,
        cache_write_tokens: totals.cache_write_tokens,
        cache_miss_tokens: summary
            .cache
            .input_tokens
            .saturating_sub(summary.cache.read_tokens),
        reasoning_tokens: totals.reasoning_tokens,
        inference_count: totals.inference_count,
        total_tokens: totals.total_tokens,
        estimated_costs: legacy.estimated_costs,
        estimated_cache_savings: legacy.estimated_cache_savings,
        has_unpriced_usage: legacy.incomplete
            // SDK 将有金额的旧汇总标记为不能解释成新维度；纯旧仍沿用原完整性语义。
            || (summary.pricing.legacy_unclassified.is_none() && summary.pricing.standard.incomplete)
            || summary.pricing.standard.known_calls != 0
            || summary.pricing.standard.unknown_calls != 0,
        updated_at,
    }
}

/// 旧 API 只显示有证据属于旧口径的金额，不冒充标准价或实际费用。
#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyPricingProjection {
    estimated_costs: Vec<RuntimeCostAmount>,
    estimated_cache_savings: Vec<RuntimeCostAmount>,
    incomplete: bool,
}

#[cfg(test)]
mod tests {
    use any_agent::context::OpaquePayload;
    use any_agent::thread::extensions::ExtensionRecord;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn pricing_wire_marks_new_and_mixed_usage_without_exporting_new_dimensions() {
        let old = json!({
            "estimatedCosts": [{"currency": "USD", "amount": 1.25}],
            "estimatedCacheSavings": [{"currency": "USD", "amount": 0.25}],
            "incomplete": false,
        });
        let new = json!({
            "standard": {
                "incomplete": false, "knownCalls": 1, "unknownCalls": 0, "zeroCalls": 0,
                "estimatedCosts": [{"currency":"USD","amount":"3"}], "confirmedCosts": [], "cacheSavings": []
            },
            "actual": {
                "incomplete": false, "knownCalls": 1, "unknownCalls": 0, "zeroCalls": 0,
                "estimatedCosts": [], "confirmedCosts": [{"currency":"USD","amount":"2"}], "cacheSavings": []
            }
        });
        let mut mixed = new.clone();
        mixed["legacyUnclassified"] = json!(old.to_string());
        for (name, pricing, expected) in [
            ("仅新", new, (None, None, json!(true))),
            (
                "混合",
                mixed,
                (
                    Some(old["estimatedCosts"].clone()),
                    Some(old["estimatedCacheSavings"].clone()),
                    json!(true),
                ),
            ),
            (
                "纯旧",
                old.clone(),
                (
                    Some(old["estimatedCosts"].clone()),
                    Some(old["estimatedCacheSavings"].clone()),
                    json!(false),
                ),
            ),
        ] {
            let summary = UsageSummary {
                pricing: serde_json::from_value(pricing).unwrap(),
                ..UsageSummary::default()
            };
            let wire = serde_json::to_value(project_usage_snapshot(&summary, 0)).unwrap();
            assert_eq!(
                (
                    wire.get("estimatedCosts").cloned(),
                    wire.get("estimatedCacheSavings").cloned(),
                    wire["hasUnpricedUsage"].clone()
                ),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn runtime_projects_active_skills_and_frozen_mcp_servers() {
        let payload = OpaquePayload::new(
            "pl.tool.skill-view",
            1,
            json!({
                "success": true,
                "skill": {
                    "name": "rust-code-quality",
                    "description": "Rust review rules",
                    "category": null,
                    "platforms": [],
                    "source": "project",
                    "providerId": "mai-filesystem-skills",
                    "invocation": {
                        "modelInvocable": true,
                        "userInvocable": true
                    },
                    "resourceBase": {
                        "kind": "directory",
                        "path": "/project/repo/.agents/skills/rust-code-quality"
                    }
                },
                "filePath": "SKILL.md",
                "resourceBase": {
                    "kind": "directory",
                    "path": "/project/repo/.agents/skills/rust-code-quality"
                },
                "resourceHint": "Use filePath to read support resources on demand.",
                "content": "Review Rust code."
            })
            .to_string(),
        )
        .expect("valid typed Skill receipt");
        let mut state = CoreThreadSnapshot::default();
        state.extensions.insert(
            "pl.tool.skill-view:rust-code-quality".to_owned(),
            ExtensionRecord {
                revision: 7,
                payload,
            },
        );
        state.context.records = vec![any_agent::context::ContextRecord {
            id: "skill-call-result".into(),
            turn_id: Some("turn-a".into()),
            source: ContextSource::ToolResult {
                call_id: "skill-call".into(),
                tool_id: "skill_view".into(),
            },
            content: Vec::new(),
            tool_data: any_agent::tool::ToolOutput::json(
                json!({"success":true,"skill":{"name":"project-review"}}),
            )
            .result()
            .tool_data()
            .clone(),
            tool_calls: Vec::new(),
        }]
        .into();

        let runtime = project_runtime(
            "thread-a",
            &state,
            1_700_000_000,
            Some(&["zhipu_search".to_string()]),
        )
        .expect("project runtime with current and saved Skill receipts");

        assert_eq!(
            runtime.active_skills,
            vec!["project-review", "rust-code-quality"]
        );
        assert_eq!(
            runtime.active_mcp_servers,
            Some(vec!["zhipu_search".into()])
        );
    }
}
