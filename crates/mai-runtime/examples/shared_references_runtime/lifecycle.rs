//! 用项目 A 的普通 Maintainer 验证只读参考和 Runtime 重启后的物理容器复用。

use std::path::PathBuf;
use std::sync::Arc;

use mai_protocol::{AgentId, InputId, ThreadTurnPage, TurnId, TurnState};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::error::{Result, error};
use crate::evidence::Evidence;
use crate::fixtures::{self, ProjectKind};
use crate::host::{self, RuntimeHost};
use crate::probe::{self, Probe, ProbeCall, ProbeOutcome};
use crate::runtime_config::{DriverConfig, LifecyclePhase};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ReadyBinding {
    agent_id: AgentId,
    container_id: String,
    generation: Uuid,
    applied_revision: u64,
}

#[derive(Serialize, Deserialize)]
struct RestartEvidence {
    binding: ReadyBinding,
    input_id: InputId,
    turn_id: TurnId,
}

pub async fn run(config: &DriverConfig, evidence: &mut Evidence) -> Result<()> {
    let store = host::open_store(config).await?;
    let project = fixtures::project_configuration(&store, ProjectKind::A).await?;
    fixtures::ensure_project_a_contract(&project)?;
    let before = match config.lifecycle_phase {
        LifecyclePhase::Resume => {
            let path = checkpoint(config);
            let data = std::fs::read(&path).map_err(|cause| {
                error(
                    "restart_evidence_unreadable",
                    format!("{}：{cause}", path.display()),
                )
            })?;
            serde_json::from_slice(&data).map_err(|cause| {
                error(
                    "restart_evidence_invalid",
                    format!("{}：{cause}", path.display()),
                )
            })?
        }
        LifecyclePhase::Prepare | LifecyclePhase::Full => {
            let host = host::start(config, Arc::clone(&store)).await?;
            let before = prepare(&host, evidence).await;
            // 必须确认旧 Runtime 真正关闭，才能发布重启前的证据。
            let closed = host.runtime.shutdown().await;
            let before = before?;
            closed?;
            before
        }
    };
    if config.lifecycle_phase == LifecyclePhase::Prepare {
        let path = checkpoint(config);
        let data = serde_json::to_vec_pretty(&before)
            .map_err(|cause| error("restart_evidence_invalid", cause.to_string()))?;
        std::fs::write(&path, data).map_err(|cause| {
            error(
                "restart_evidence_unwritable",
                format!("{}：{cause}", path.display()),
            )
        })?;
        evidence.fact("lifecycle.restart_evidence", json!(path));
        return Ok(());
    }
    prove_restart(config, store, &before, evidence).await
}

fn checkpoint(config: &DriverConfig) -> PathBuf {
    config
        .evidence_dir
        .join("runtime-lifecycle-before-restart.json")
}

async fn prepare(host: &RuntimeHost, evidence: &mut Evidence) -> Result<RestartEvidence> {
    evidence.fact("provider", host.configure_models().await?);
    let agent = fixtures::agent_id(fixtures::AGENT_MAINTAINER);
    let read = read_reference(host, agent, evidence, "before").await?;
    let binding = ready_binding(host, agent).await?;
    let cleaned = host.runtime.cleanup_orphaned_containers().await?;
    if cleaned.contains(&binding.container_id) {
        return Err(error(
            "restart_container_cleaned",
            "孤儿清理回收了 Maintainer 的当前容器",
        ));
    }
    evidence.fact("lifecycle.orphan_cleanup", json!(cleaned));
    evidence.fact("lifecycle.before", json!(&binding));
    Ok(RestartEvidence {
        binding,
        input_id: read.input_id,
        turn_id: read
            .turn_id
            .ok_or_else(|| error("restart_turn_missing", "重启前读参考的轮次身份缺失"))?,
    })
}

async fn prove_restart(
    config: &DriverConfig,
    store: Arc<mai_store::MaiStore>,
    before: &RestartEvidence,
    evidence: &mut Evidence,
) -> Result<()> {
    let agent = fixtures::agent_id(fixtures::AGENT_MAINTAINER);
    if before.binding.agent_id != agent {
        return Err(error(
            "restart_evidence_invalid",
            "重启前的绑定不属于 project A Maintainer",
        ));
    }
    evidence.fact("lifecycle.before", json!(&before.binding));
    let host = host::start(config, store).await?;
    let verified: Result<()> = async {
        evidence.fact("provider", host.configure_models().await?);
        let history: ThreadTurnPage = host
            .runtime
            .thread_turns(agent.to_string(), None, 50)
            .await?;
        let prior_read = history.turns.iter().any(|entry| {
            entry.turn.id == before.turn_id
                && entry.turn.input_id.as_deref() == Some(before.input_id.as_str())
                && matches!(&entry.turn.state, TurnState::Completed(_))
        });
        evidence.check(
            "lifecycle.original_read_in_history",
            prior_read,
            "重启后持久历史保留原读取轮次与输入身份",
            format!("重启后持久历史缺少已完成的读取轮次 {}", before.turn_id),
        );
        let read = read_reference(&host, agent, evidence, "after").await?;
        evidence.check(
            "lifecycle.new_read_after_restart",
            read.turn_id
                .as_ref()
                .is_some_and(|turn| turn != &before.turn_id),
            "新 Runtime 实际执行了另一轮读取",
            "重启后没有观察到新的读取轮次",
        );
        let after = ready_binding(&host, agent).await?;
        evidence.fact("lifecycle.after", json!(&after));
        evidence.check(
            "lifecycle.container_reused_after_restart",
            before.binding == after,
            "容器身份、generation 和已应用修订均保持一致",
            format!("重启后物理绑定变化：{:?} -> {after:?}", before.binding),
        );
        Ok(())
    }
    .await;
    let closed = host.runtime.shutdown().await;
    verified?;
    closed?;
    Ok(())
}

async fn ready_binding(host: &RuntimeHost, agent: AgentId) -> Result<ReadyBinding> {
    let summary = host.agent(agent).await?;
    if summary.project_id != Some(ProjectKind::A.id()) {
        return Err(error(
            "restart_project_mismatch",
            format!("Agent {agent} 不属于 project A"),
        ));
    }
    let binding = host.store.reference_binding(agent).await?.ok_or_else(|| {
        error(
            "restart_binding_missing",
            format!("Agent {agent} 缺少参考绑定"),
        )
    })?;
    let facts = host.container_facts(&binding.container_id).await?;
    let target = fixtures::container_path(fixtures::ALIAS_PRIVATE);
    if facts.generation != Some(binding.generation)
        || !facts
            .mounts
            .iter()
            .any(|mount| mount.target == target && mount.read_only)
    {
        return Err(error(
            "restart_container_invalid",
            format!(
                "容器 {} 的 generation 或只读挂载 {target} 与绑定不符",
                binding.container_id
            ),
        ));
    }
    Ok(ReadyBinding {
        agent_id: agent,
        container_id: binding.container_id,
        generation: binding.generation,
        applied_revision: binding.applied_revision,
    })
}

async fn read_reference(
    host: &RuntimeHost,
    agent: AgentId,
    evidence: &mut Evidence,
    phase: &str,
) -> Result<ProbeOutcome> {
    let target = fixtures::container_path(fixtures::ALIAS_PRIVATE);
    let probe = Probe::new(
        format!("lifecycle-{phase}-read-{}", probe::run_tag()),
        vec![ProbeCall::new(
            "read_file",
            json!({ "path": format!("{target}/README.md") }),
        )],
    );
    let outcome = probe::run(host, agent, &probe, host.config.turn_timeout).await?;
    evidence.fact(format!("lifecycle.{phase}_read"), json!(&outcome));
    if outcome.turn_state != "completed"
        || !outcome
            .call(0)
            .is_some_and(|call| call.success == Some(true))
    {
        return Err(error(
            "restart_reference_unreadable",
            format!("{phase}：普通 Agent 的 read_file 未成功"),
        ));
    }
    evidence.pass(
        format!("lifecycle.{phase}_reads_reference"),
        format!("普通 Agent 成功读取 {target}/README.md"),
    );
    Ok(outcome)
}
