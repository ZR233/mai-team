//! 旧 PL 会话的离线读取边界。存储信封和业务负载均由旧 PL 解码。

use super::session_database::{self, SessionInspection};
use anyhow::{Context, Result, ensure};
use pl_core_legacy::{
    persistence::{
        SESSION_SCHEMA_VERSION, SqliteSessionOptions, SqliteSessionStore, ThreadEffectQuery,
    },
    thread::{ThreadCheckpoint, ThreadEffectBatch, input::InputState},
};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// 已验证的旧 Thread 身份及导入水位。正文保留于 SQLite 副本。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LegacySessionReceipt {
    pub thread_id: String,
    pub state_revision: Option<u64>,
    pub history_fence: Option<u64>,
    pub effect_count: usize,
    pub pending_input_count: usize,
}

/// 一份旧 PL 的 typed checkpoint 与按提交序号正序排列的 effects。
pub(super) struct LegacySession {
    pub(super) thread_id: String,
    pub(super) checkpoint: Option<ThreadCheckpoint>,
    pub(super) effects: Vec<ThreadEffectBatch>,
}

impl LegacySession {
    pub(super) fn receipt(&self) -> LegacySessionReceipt {
        LegacySessionReceipt {
            thread_id: self.thread_id.clone(),
            state_revision: self
                .checkpoint
                .as_ref()
                .map(|checkpoint| checkpoint.state_revision),
            history_fence: self
                .checkpoint
                .as_ref()
                .map(|checkpoint| checkpoint.history_fence),
            effect_count: self.effects.len(),
            pending_input_count: self.checkpoint.as_ref().map_or(0, |checkpoint| {
                checkpoint
                    .state
                    .inputs
                    .iter()
                    .filter(|input| input.state == InputState::Pending)
                    .count()
            }),
        }
    }
}

/// 旧 PL 没有 SQLite 只读构造器。只在专用工作副本上打开 writer，调用 typed 查询后关闭它。
pub(super) async fn read_working_copy(
    path: &Path,
    inspection: &SessionInspection,
) -> Result<LegacySession> {
    ensure!(
        inspection.schema == SESSION_SCHEMA_VERSION,
        "只有旧 PL schema {SESSION_SCHEMA_VERSION} 可以提取"
    );
    let thread_id = session_database::owner(path)?;
    let entry_count = inspection
        .original_tables
        .iter()
        .find(|table| table.table == "session_entries")
        .context("缺少旧 PL 会话条目摘要")?
        .rows;
    let store = SqliteSessionStore::open(SqliteSessionOptions { path: path.into() }).await?;
    let result = read_session(&store, thread_id, entry_count).await;
    let shutdown = store.shutdown().await.context("关闭旧 PL 工作副本失败");
    match (result, shutdown) {
        (Ok(source), Ok(())) => Ok(source),
        (Err(error), Ok(())) | (Ok(_), Err(error)) => Err(error),
        (Err(error), Err(shutdown)) => Err(error.context(shutdown)),
    }
}

async fn read_session(
    store: &SqliteSessionStore,
    thread_id: &str,
    entry_count: u64,
) -> Result<LegacySession> {
    let checkpoint = store.read_thread_checkpoint(thread_id).await?;
    let mut effects = Vec::new();
    let mut before_sequence = None;
    loop {
        let page = store
            .query_thread_effects(
                thread_id,
                ThreadEffectQuery {
                    before_sequence,
                    limit: 256,
                },
            )
            .await?;
        effects.extend(page.effects);
        let Some(next) = page.next_before_sequence else {
            break;
        };
        before_sequence = Some(next);
    }
    effects.reverse();
    let effect_count = u64::try_from(effects.len())?;
    ensure!(
        effect_count == entry_count,
        "旧 PL 会话含有额外条目，无法用 checkpoint 和 effects 完整导入"
    );
    for (index, effect) in effects.iter().enumerate() {
        let sequence = u64::try_from(index)? + 1;
        ensure!(
            effect.sequence == sequence,
            "旧 PL effect 序号不连续，期望 {sequence}，实际 {}",
            effect.sequence
        );
    }
    ensure!(
        checkpoint
            .as_ref()
            .map(|checkpoint| checkpoint.history_fence)
            == effects.last().map(|effect| effect.sequence),
        "旧 PL checkpoint 缺失或 history fence 与最后一条 effect 不符"
    );
    Ok(LegacySession {
        thread_id: thread_id.to_owned(),
        checkpoint,
        effects,
    })
}
