//! 协作子代理终态到父 Thread inbox 的产品路由。
//!
//! 子代理的已提交 Turn 是待投递报告的权威来源；父 Thread 的已提交 inbox 是收据来源。
//! 两者都通过 PL typed 历史接口读取。驻留去重窗口会裁剪旧身份，因此重启补投必须查持久
//! inbox，不能只凭一次 `send_message_and_resume` 的返回值判断是否尚未受理。

use std::sync::{Arc, Weak};
use std::time::Duration;

use mai_protocol::ThreadTextChannel;
use mai_protocol::{AgentId, ThreadTurnHistory};
use pl_core::context::{ContextContent, OpaquePayload};
use pl_core::thread::{ThreadLifecycle, inbox::ThreadMessage};
use pl_studio_runtime::history::{HistoryDemand, HistoryReader};

use crate::thread_projection::read_turn_page;
use crate::{AgentRuntime, Result, RuntimeError};

const HISTORY_PAGE_LIMIT: usize = 64;
const REPORT_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// 启动时补冷历史，以后按 PL History 水位观察终态；循环不持有 Runtime 的强引用。
pub(crate) async fn run_child_report_loop(owner: Weak<AgentRuntime>) {
    let mut interval = tokio::time::interval(REPORT_POLL_INTERVAL);
    loop {
        interval.tick().await;
        let Some(runtime) = owner.upgrade() else {
            break;
        };
        for child in runtime.list_agents().await {
            // 自动 Review reviewer 有独立 Job/Run 归档和提交语义，不给 maintainer 注入第二份结果。
            if child.parent_id.is_none() || child.review_run_id.is_some() {
                continue;
            }
            if let Err(error) = runtime.reconcile_child_reports(child.id).await {
                tracing::warn!(child_id = %child.id, %error, "child report reconciliation failed");
            }
        }
    }
}

impl AgentRuntime {
    /// History head 仅作为扫描缓存，不与 Turn revision 或消息受理序号比较。
    /// 投递受阻或失败时不推进扫描水位，下一轮仍能读取同一终态。
    pub(crate) async fn reconcile_child_reports(&self, child_id: AgentId) -> Result<()> {
        let child = self.agent(child_id).await?;
        let summary = child.summary.read().await.clone();
        let Some(parent_id) = summary.parent_id else {
            return Ok(());
        };
        if summary.review_run_id.is_some() {
            return Ok(());
        }
        let reader = self.session_history.reader(child_id).await?;
        let newest_sequence = reader.head().await?;
        let mut progress = self.child_report_progress.lock().await;
        if progress.get(&child_id).copied().unwrap_or_default() >= newest_sequence {
            return Ok(());
        }
        let mut cursor = None;
        let mut turns = Vec::new();
        loop {
            let page = read_turn_page(
                &reader,
                &child_id.to_string(),
                cursor.as_deref(),
                HISTORY_PAGE_LIMIT,
            )
            .await
            .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
            turns.extend(page.turns);
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        turns.sort_by_key(|history| (history.turn.updated_at, history.turn.revision));
        for history in turns {
            self.deliver_child_report(child_id, parent_id, &history, &reader)
                .await?;
        }
        progress.insert(child_id, newest_sequence);
        Ok(())
    }

    /// 已有收据时只唤醒该消息。新的报告通过 PL 的输入驱动遵守执行保持。
    async fn deliver_child_report(
        &self,
        child_id: AgentId,
        parent_id: AgentId,
        history: &ThreadTurnHistory,
        child_history: &HistoryReader,
    ) -> Result<()> {
        let agent = self.agent(parent_id).await?;
        if agent.summary.read().await.resource.state != mai_protocol::AgentResourceState::Ready
            || self.references.admissions.agent(parent_id).is_retired()
        {
            return Err(RuntimeError::ThreadNotFound(parent_id.to_string()));
        }
        let parent = self.ensure_thread(parent_id).await?;
        if parent.handle.snapshot().lifecycle != ThreadLifecycle::Open {
            return Err(RuntimeError::ThreadNotFound(parent_id.to_string()));
        }
        parent
            .session
            .flush_history()
            .await
            .map_err(RuntimeError::SessionStore)?;
        let message = child_report_message(child_id, history)?;
        let reader = parent.session.history();
        let legacy = child_history
            .legacy_attempt_accounting_page(
                &history.turn.id,
                None,
                None,
                HistoryDemand {
                    max_rows: 1,
                    ..HistoryDemand::default()
                },
            )
            .await?;
        if let Some(sequence) = legacy
            .coverage
            .and_then(|coverage| coverage.terminal_effect_sequence)
        {
            let old_id = format!("mai.child.36:{child_id}:{sequence}");
            if let Some(receipt) = reader.inbox_receipt(&old_id).await? {
                // 旧报告正文按原样存在原 owner 的 inbox。迁移时验证了其序号和摘要，
                // 新的可见正文投影只用于从未投递的报告。
                if receipt.source_id != message.source_id {
                    return Err(RuntimeError::InvalidInput(format!(
                        "旧报告 {old_id} 的收据来自其他子会话"
                    )));
                }
                parent
                    .handle
                    .wake_accepted_message(&old_id, receipt.sequence, parent.input_driver)
                    .await?;
                return parent
                    .session
                    .flush_history()
                    .await
                    .map_err(RuntimeError::SessionStore);
            }
        }
        if let Some(receipt) = reader.inbox_receipt(&message.id).await? {
            receipt.verify_message(&message)?;
            parent
                .handle
                .wake_accepted_message(&message.id, receipt.sequence, parent.input_driver)
                .await?;
        } else {
            parent
                .handle
                .send_message_and_resume(message, parent.input_driver)
                .await?;
        }
        parent
            .session
            .flush_history()
            .await
            .map_err(RuntimeError::SessionStore)
    }
}

/// 报告身份来自子 Thread 与 canonical Turn，跨 owner 重建仍相同。
fn child_report_message(child_id: AgentId, history: &ThreadTurnHistory) -> Result<ThreadMessage> {
    let final_text = history
        .items
        .iter()
        .filter_map(|item| item.text())
        .filter(|text| text.channel() == ThreadTextChannel::Final)
        .map(|text| text.text())
        .collect::<Vec<_>>()
        .join("\n\n");
    let message = if final_text.is_empty() {
        let commentary = history
            .items
            .iter()
            .filter_map(|item| item.text())
            .filter(|text| text.channel() == ThreadTextChannel::Commentary)
            .map(|text| text.text())
            .collect::<Vec<_>>()
            .join("\n\n");
        format!("子代理本轮结束，未提交最终总结。已有输出：\n{commentary}")
    } else {
        final_text
    };
    let report = serde_json::json!({
        "childId": child_id,
        "turnId": history.turn.id,
        "terminalRevision": history.turn.revision,
        "state": history.turn.state,
        "message": message,
    });
    let body = serde_json::to_string(&report)
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
    Ok(ThreadMessage {
        id: format!(
            "mai.child.turn.{}:{child_id}:{}",
            child_id.to_string().len(),
            history.turn.id
        ),
        source_id: format!("agent:{child_id}"),
        kind: pl_core::context::AgentMessageKind::Report,
        payload: OpaquePayload::new("mai.child.turn-report", 1, body.clone())
            .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?,
        context: vec![ContextContent::Text {
            text: Arc::from(body),
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mai_protocol::{ThreadContextDisposition, ThreadItem, ThreadItemState, Turn};
    use pl_studio_runtime::{
        CompletedTurnState, ThreadContentLifecycle, ThreadTextItem, TurnCompletion, TurnState,
    };
    use pretty_assertions::assert_eq;

    #[test]
    fn report_identity_is_bound_to_the_terminal_turn() {
        let child = AgentId::new_v4();
        let history = ThreadTurnHistory {
            turn: Turn {
                id: "turn-1".to_string(),
                thread_id: child.to_string(),
                input_id: None,
                revision: 42,
                state: TurnState::Completed(CompletedTurnState::new(
                    Some(1),
                    2,
                    TurnCompletion::Normal,
                )),
                updated_at: 2,
            },
            items: vec![ThreadItem::new(
                "item-1".to_string(),
                child.to_string(),
                "turn-1".to_string(),
                1,
                1,
                2,
                2,
                ThreadItemState::Text(ThreadTextItem::new(
                    ThreadTextChannel::Final,
                    "完成".to_string(),
                    Vec::new(),
                    ThreadContentLifecycle::completed(2),
                )),
            )],
            context_disposition: ThreadContextDisposition::Active,
        };

        let report = child_report_message(child, &history).expect("report");
        assert_eq!(report.id, format!("mai.child.turn.36:{child}:turn-1"));
        assert_eq!(report.source_id, format!("agent:{child}"));
        assert!(report.payload.content().contains("完成"));
    }
}
