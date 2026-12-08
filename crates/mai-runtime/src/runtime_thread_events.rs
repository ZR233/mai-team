//! 产品 Thread 快照、订阅帧与 Turn 历史的运行时门面。

use std::sync::Arc;

use any_agent::thread::TurnState;
use mai_protocol::{
    AgentId, AgentResourceState, AgentSummary, ThreadActiveTurnObservation,
    ThreadContextDisposition, ThreadSnapshot, ThreadTurnHistory, ThreadTurnPage, Turn,
};
use mai_sessions::HistoryEffect;

use crate::session_history::{EffectWindow, effects_before, flush_resident_history};
use crate::thread_projection::{
    project_active_turn_items_from_effects, project_turn_history_from_effects,
    turn_terminal_sequence,
};
use crate::{AgentRuntime, Result, RuntimeError};

/// Turn history 单页上限，与 pl-core Thread effect 查询的页大小上限一致。
pub(crate) const EFFECT_PAGE_LIMIT: usize = 256;

impl AgentRuntime {
    /// 读取一个产品 Thread 的权威快照；来源由统一观察视图决定。
    ///
    /// 这条纯读链不启动执行 owner，也不要求容器/MCP 已装配：冷态读 archive 切面或 Current
    /// 投影，无事实时只陈述产品实体元数据。
    pub async fn thread_snapshot(self: &Arc<Self>, thread_id: String) -> Result<ThreadSnapshot> {
        let product_agent_id = parse_thread_agent_id(&thread_id)?;
        Ok(self.observe_thread_read(product_agent_id).await?.snapshot)
    }

    /// 将 SDK 的当前 Turn 与已经落盘的历史组成运行中聊天。
    ///
    /// 只有 live 来源才提供完整载荷；非 live 来源返回 `history: None`，不把“当前不可观察”
    /// 当成“实时确认无活动轮”。
    pub async fn active_thread_turn_history(
        self: &Arc<Self>,
        agent_id: AgentId,
    ) -> Result<ThreadActiveTurnObservation> {
        self.active_turn_read(agent_id).await
    }

    pub(crate) async fn read_active_turn_history(
        &self,
        agent_id: AgentId,
        turn: Turn,
    ) -> Result<ThreadTurnHistory> {
        let reader = self.session_history.read(agent_id).await?;
        let effects = turn_effects(&reader, &turn.id).await?;
        Ok(ThreadTurnHistory {
            items: project_active_turn_items_from_effects(&turn.thread_id, &effects, &turn.id),
            turn,
            context_disposition: ThreadContextDisposition::Active,
        })
    }

    /// 用 canonical Thread effect 分页读取一个 Thread 的 Turn history。
    ///
    /// 一轮 Turn 的 typed 事实分散在多条 effect 里，因此本方法按页读取 canonical effect，直到归并出
    /// `limit` 个完整 Turn（同时含起始与终态 effect），再把最旧一个 Turn 的终态提交序号作为
    /// `next_cursor`；该游标是本页的排他上界，必须原样传回。宿主只使用 pl-core 的 typed 解码与
    /// 所有权校验，不查询会话 SQLite 的表或键，也不从驻留快照猜旧历史。
    pub async fn thread_turns(
        &self,
        thread_id: String,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<ThreadTurnPage> {
        let product_agent_id = parse_thread_agent_id(&thread_id)?;
        let agent = self.agent(product_agent_id).await?;
        let summary = agent.summary.read().await.clone();
        ensure_readable_product_thread(&summary)?;
        // 历史查询只依赖 pl-core 的 durable effects；冷 Thread 无需为读历史而启动容器和 MCP。
        if let Some(resident) = self.resident_thread(product_agent_id) {
            flush_resident_history(&resident).await?;
        }
        let before_sequence = cursor.map(parse_turn_cursor).transpose()?;
        let limit = limit.clamp(1, EFFECT_PAGE_LIMIT);
        let reader = self.session_history.read(product_agent_id).await?;
        let mut effects = Vec::new();
        let mut before = before_sequence;
        let exhausted;
        let mut turns = Vec::new();
        loop {
            let page = effects_before(
                &reader,
                EffectWindow {
                    before_sequence: before,
                    limit: EFFECT_PAGE_LIMIT,
                },
            )
            .await?;
            if page.effects.is_empty() {
                exhausted = true;
                break;
            }
            let next_before_sequence = page.next_before_sequence;
            effects.extend(page.effects);
            turns = project_turn_history_from_effects(&thread_id, &effects)
                .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
            if turns.len() >= limit {
                exhausted = next_before_sequence.is_none();
                break;
            }
            match next_before_sequence {
                Some(sequence) => before = Some(sequence),
                None => {
                    exhausted = true;
                    break;
                }
            }
        }
        let has_more_loaded = turns.len() > limit;
        turns.truncate(limit);
        let next_cursor = if exhausted && !has_more_loaded {
            None
        } else {
            turns
                .last()
                .and_then(|turn| turn_terminal_sequence(&effects, &turn.turn.id))
                .map(|sequence| sequence.to_string())
        };
        Ok(ThreadTurnPage { turns, next_cursor })
    }

    /// 最近一轮或指定身份的 SDK 已完成轮次。包括只有终态收据的启动失败。
    pub(crate) async fn completed_thread_turn(
        &self,
        agent_id: AgentId,
        turn_id: Option<&str>,
    ) -> Result<Option<ThreadTurnHistory>> {
        let agent = self.agent(agent_id).await?;
        ensure_readable_product_thread(&*agent.summary.read().await)?;
        if let Some(resident) = self.resident_thread(agent_id) {
            flush_resident_history(&resident).await?;
        }
        let reader = self.session_history.read(agent_id).await?;
        let record = match turn_id {
            Some(id) => reader.completed_turn(id).await?,
            None => reader.latest_completed_turn().await?,
        };
        let Some(record) = record else {
            return Ok(None);
        };
        let thread_id = agent_id.to_string();
        let effects = turn_effects(&reader, &record.turn_id).await?;
        crate::thread_projection::project_completed_turn(&thread_id, &effects, &record.turn_id)
            .map_err(|error| RuntimeError::InvalidInput(error.to_string()))
    }
    /// 按真实身份读取已完成轮次：续跑轮复用既有 turn 读取，普通轮按受理输入。
    pub(crate) async fn completed_thread_turn_by_identity(
        &self,
        agent_id: AgentId,
        identity: &crate::projects::review::ReviewTurnIdentity,
    ) -> Result<Option<ThreadTurnHistory>> {
        match identity {
            crate::projects::review::ReviewTurnIdentity::Turn(turn_id) => {
                self.completed_thread_turn(agent_id, Some(turn_id.as_str()))
                    .await
            }
            crate::projects::review::ReviewTurnIdentity::Input(input_id) => {
                let agent = self.agent(agent_id).await?;
                ensure_readable_product_thread(&*agent.summary.read().await)?;
                if let Some(resident) = self.resident_thread(agent_id) {
                    flush_resident_history(&resident).await?;
                }
                let reader = self.session_history.read(agent_id).await?;
                let Some(record) = reader.completed_turn_for_input(input_id).await? else {
                    return Ok(None);
                };
                let effects = turn_effects(&reader, &record.turn_id).await?;
                crate::thread_projection::project_completed_turn(
                    &agent_id.to_string(),
                    &effects,
                    &record.turn_id,
                )
                .map_err(|error| RuntimeError::InvalidInput(error.to_string()))
            }
        }
    }
}

/// 查询指定轮次。读租约跨页固定会话，冷态保持不唤醒。
async fn turn_effects(
    reader: &mai_sessions::SessionReadLease,
    turn_id: &str,
) -> Result<Vec<HistoryEffect>> {
    let mut effects = Vec::new();
    let mut before = None;
    loop {
        let page = effects_before(
            reader,
            EffectWindow {
                before_sequence: before,
                limit: EFFECT_PAGE_LIMIT,
            },
        )
        .await?;
        let started = page.effects.iter().any(|event| {
            event
                .effect
                .turn
                .as_ref()
                .is_some_and(|turn| turn.turn_id == turn_id && turn.state == TurnState::Running)
        });
        effects.extend(page.effects);
        match page.next_before_sequence {
            Some(next) if !started => before = Some(next),
            _ => return Ok(effects),
        }
    }
}

pub(crate) fn cursor(base: u64, sequence: u64) -> Result<u64> {
    base.checked_add(sequence)
        .ok_or_else(|| RuntimeError::InvalidInput("持久会话游标溢出".into()))
}

pub(crate) fn translate_snapshot(
    mut snapshot: ThreadSnapshot,
    base: u64,
) -> Result<ThreadSnapshot> {
    snapshot.revision = cursor(base, snapshot.revision)?;
    if let Some(turn) = &mut snapshot.active_turn {
        turn.revision = cursor(base, turn.revision)?;
    }
    if let Some(storage) = &mut snapshot.storage {
        storage.accepted_sequence = storage
            .accepted_sequence
            .map(|sequence| cursor(base, sequence))
            .transpose()?;
        storage.durable_sequence = storage
            .durable_sequence
            .map(|sequence| cursor(base, sequence))
            .transpose()?;
    }
    Ok(snapshot)
}

fn parse_turn_cursor(cursor: &str) -> Result<u64> {
    cursor.parse::<u64>().map_err(|error| {
        RuntimeError::InvalidInput(format!("invalid Thread turn cursor `{cursor}`: {error}"))
    })
}

pub(crate) fn ensure_readable_product_thread(summary: &AgentSummary) -> Result<()> {
    match summary.resource.state {
        AgentResourceState::Provisioning
        | AgentResourceState::Ready
        | AgentResourceState::Failed => Ok(()),
        AgentResourceState::Deleting | AgentResourceState::Deleted => {
            Err(RuntimeError::ThreadNotFound(summary.id.to_string()))
        }
    }
}

pub(crate) fn parse_thread_agent_id(thread_id: &str) -> Result<AgentId> {
    AgentId::parse_str(thread_id).map_err(|error| {
        RuntimeError::InvalidInput(format!("invalid product Thread id `{thread_id}`: {error}"))
    })
}

#[cfg(test)]
mod late_archive_tests;

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use mai_protocol::{
        AgentResourceSnapshot, AgentSummary, RuntimeUsageSnapshot, ThreadNotification,
        ThreadNotificationEnvelope, Turn,
    };
    use pretty_assertions::assert_eq;
    use uuid::Uuid;

    use crate::thread_projection::{ThreadUpdateValidator, project_notifications};

    use super::*;

    #[test]
    fn thread_readability_follows_product_resource_state() {
        let id = Uuid::new_v4();
        let mut summary = summary(id);

        assert!(ensure_readable_product_thread(&summary).is_ok());

        summary.resource.state = AgentResourceState::Ready;
        assert!(ensure_readable_product_thread(&summary).is_ok());
        summary.resource.state = AgentResourceState::Failed;
        assert!(ensure_readable_product_thread(&summary).is_ok());
        summary.resource.state = AgentResourceState::Deleting;
        assert!(ensure_readable_product_thread(&summary).is_err());
        summary.resource.state = AgentResourceState::Deleted;
        assert!(ensure_readable_product_thread(&summary).is_err());
    }

    #[test]
    fn subscription_validator_enforces_ownership_and_sequence() {
        let mut validator = ThreadUpdateValidator::default();
        validator
            .validate_snapshot("thread-a", &ThreadSnapshot::empty("thread-a"))
            .expect("authoritative snapshot");
        // 来源/epoch 变化时服务端会再发完整快照；校验器把它当作新的基线并重置水位。
        validator
            .validate_snapshot("thread-a", &ThreadSnapshot::empty("thread-a"))
            .expect("rebase snapshot");

        let first = notification(
            "thread-a",
            1,
            vec![ThreadNotification::TurnStarted {
                turn: turn("thread-a"),
            }],
        );
        validator
            .validate_notification("thread-a", &first)
            .expect("first notification continues the snapshot");

        let crossed_thread = notification(
            "thread-b",
            2,
            vec![ThreadNotification::TurnStarted {
                turn: turn("thread-b"),
            }],
        );
        assert!(
            validator
                .validate_notification("thread-a", &crossed_thread)
                .is_err()
        );
        let crossed_turn = notification(
            "thread-a",
            2,
            vec![ThreadNotification::TurnStarted {
                turn: turn("thread-b"),
            }],
        );
        assert!(
            validator
                .validate_notification("thread-a", &crossed_turn)
                .is_err()
        );
        let gap = notification(
            "thread-a",
            3,
            vec![ThreadNotification::TurnUpdated {
                turn: turn("thread-a"),
            }],
        );
        assert!(validator.validate_notification("thread-a", &gap).is_err());

        let next = notification(
            "thread-a",
            2,
            vec![ThreadNotification::TurnUpdated {
                turn: turn("thread-a"),
            }],
        );
        validator
            .validate_notification("thread-a", &next)
            .expect("continuous notification");
        // 真实提交没有产品可见变化时仍是合法批次，并继续推进切点。
        let empty = notification("thread-a", 3, Vec::new());
        validator
            .validate_notification("thread-a", &empty)
            .expect("empty commit batch");
    }

    #[test]
    fn notification_projection_reports_only_state_facts() {
        let mut previous = ThreadSnapshot::empty("thread-a");
        let mut next = ThreadSnapshot::empty("thread-a");
        next.revision = 1;
        next.active_turn = Some(turn("thread-a"));
        assert_eq!(
            project_notifications(&previous, &next),
            vec![ThreadNotification::TurnStarted {
                turn: turn("thread-a"),
            }]
        );

        previous = next.clone();
        next.revision = 2;
        next.active_turn = None;
        // 完成只由该笔 SDK 提交的 effect.turn 补入批次，投影本身不凭空活动轮伪造。
        assert!(project_notifications(&previous, &next).is_empty());
    }

    fn notification(
        thread_id: &str,
        revision: u64,
        changes: Vec<ThreadNotification>,
    ) -> ThreadNotificationEnvelope {
        ThreadNotificationEnvelope::new(
            thread_id,
            "epoch-test",
            revision.saturating_sub(1),
            revision,
            i64::try_from(revision).expect("revision timestamp"),
            changes,
        )
    }

    fn turn(thread_id: &str) -> Turn {
        Turn::queued("turn-a", thread_id, 0)
    }

    pub(super) fn summary(id: AgentId) -> AgentSummary {
        let now = Utc::now();
        AgentSummary {
            id,
            parent_id: None,
            task_id: None,
            project_id: None,
            role: None,
            profile_id: None,
            workspace: None,
            review_run_id: None,
            name: "thread".to_string(),
            resource: AgentResourceSnapshot::default(),
            runtime: None,
            last_turn: None,
            container_id: None,
            docker_image: String::new(),
            provider_id: "test".to_string(),
            provider_name: "test".to_string(),
            model: "test".to_string(),
            reasoning_effort: None,
            created_at: now,
            updated_at: now,
            usage: RuntimeUsageSnapshot::default(),
        }
    }
}
