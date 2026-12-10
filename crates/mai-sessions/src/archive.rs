//! SDK 原始 History export 的持久顺序和按身份查找的索引。

use std::sync::Arc;

use any_agent::{
    AgentCommittedEvent,
    thread::{
        HistoryExport, ThreadEffectBatch, ThreadSnapshot, ToolDelivery, TurnRecord, TurnState,
        cold::DurableToolTask,
        current::RuntimeEpoch,
        task::{TaskRecord, TaskStatus},
    },
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::de::DeserializeOwned;

use crate::{
    Result, SessionStoreError, billing,
    layout::{Paths, SqliteFormat, read_cursor, sqlite_cursor},
};

mod timeline;
pub use timeline::{TimelineDetailEffect, TimelineEffect, TimelineEffects, TimelineWindow};
pub(super) use timeline::{timeline_detail, timeline_range, timeline_window};

const FORMAT: SqliteFormat = SqliteFormat {
    application_id: 0x4D41_4948,
    schema: "
        CREATE TABLE events (
            cursor INTEGER PRIMARY KEY,
            runtime_epoch TEXT NOT NULL,
            sequence INTEGER NOT NULL,
            effect BLOB NOT NULL,
            view BLOB NOT NULL,
            UNIQUE(runtime_epoch, sequence)
        );
        CREATE TABLE terminal_turns (
            turn_id TEXT PRIMARY KEY,
            cursor INTEGER NOT NULL,
            record BLOB NOT NULL
        );
        CREATE INDEX terminal_turns_cursor ON terminal_turns(cursor);
        CREATE TABLE terminal_tasks (
            task_id TEXT PRIMARY KEY,
            call_id TEXT NOT NULL UNIQUE,
            record BLOB NOT NULL
        );
        CREATE TABLE tool_deliveries (
            call_id TEXT PRIMARY KEY,
            record BLOB NOT NULL
        );",
};

/// 保留 SDK 本运行代中的序号及原始事实，并提供跨运行代递增的宿主游标。
#[derive(Debug, Clone)]
pub struct HistoryEvent {
    pub cursor: u64,
    pub runtime_epoch: RuntimeEpoch,
    pub export: Arc<HistoryExport>,
}

/// 已提交的 SDK 原始 effect、运行代和宿主持久游标。
#[derive(Debug, Clone)]
pub struct HistoryEffect {
    pub cursor: u64,
    pub runtime_epoch: RuntimeEpoch,
    pub effect: Arc<ThreadEffectBatch>,
}

/// 排他下界 `after`、可选包含上界 `through`，按原始提交顺序正向读取。
#[derive(Debug, Clone, Copy)]
pub struct HistoryQuery {
    pub after: u64,
    pub through: Option<u64>,
    pub limit: usize,
}

impl Default for HistoryQuery {
    fn default() -> Self {
        Self {
            after: 0,
            through: None,
            limit: 100,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HistoryPage<T = HistoryEvent> {
    pub events: Vec<T>,
    /// 与本页来自同一次 SQLite 读事务的持久水位。
    pub durable_through: u64,
    /// 本次查询范围还有记录时，下一页的排他下界。
    pub next_after: Option<u64>,
}

impl<T> Default for HistoryPage<T> {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            durable_through: 0,
            next_after: None,
        }
    }
}

/// 一次一致的最新提交切面。
///
/// `cursor` 与 `durable_through` 来自同一条末行查询：宿主持久游标按提交顺序连续分配，
/// 末行游标就是同一读事务的 durable 水位。`export.state` 是 SDK 自己导出的持久切面，
/// 不是当前实时状态，也不能代替 `Current`。
#[derive(Debug, Clone)]
pub struct LatestExport {
    pub cursor: u64,
    pub durable_through: u64,
    pub runtime_epoch: RuntimeEpoch,
    pub export: Arc<HistoryExport>,
}

pub(super) fn initialize(paths: &Paths) -> Result<u64> {
    let db = FORMAT.create(&paths.archive())?;
    watermark(&db)
}

pub(super) fn durable_through(paths: &Paths) -> Result<u64> {
    match FORMAT.read(&paths.archive())? {
        Some(db) => watermark(&db),
        None => Ok(0),
    }
}

pub(super) fn append(
    paths: &Paths,
    epoch: RuntimeEpoch,
    base: u64,
    export: &HistoryExport,
) -> Result<()> {
    let effect = &export.effect;
    let cursor = base
        .checked_add(effect.sequence)
        .ok_or_else(|| invalid("历史游标溢出"))?;
    if effect.thread_id != paths.id.to_string()
        || effect.sequence == 0
        || export.state.commit_sequence != effect.sequence
    {
        return Err(invalid("History export 的 Agent 或提交序号不匹配"));
    }
    let records = AgentCommittedEvent {
        effect: Arc::clone(effect),
    }
    .billing()
    .map_err(|error| invalid(format!("SDK 结算收据无效：{error}")))?;
    let records = records
        .into_iter()
        .map(|record| {
            let turn_id = record.attempt.as_ref().and_then(|attempt| {
                let auxiliary = effect.auxiliary_settlements.iter().find(|event| {
                    event.attempt_id == attempt.core_attempt_id
                        && event.generation == attempt.generation
                });
                match auxiliary {
                    Some(event) => event.turn_id.as_deref(),
                    None => effect
                        .attempt
                        .as_ref()
                        .filter(|main| main.attempt_id == attempt.core_attempt_id)
                        .map(|main| main.turn_id.as_str()),
                }
            });
            (turn_id, record)
        })
        .collect::<Vec<_>>();
    // 账本独立提交。历史 I/O 失败后重试同一 export 时，账本按原 inference_id 幂等核验。
    let turn_input = effect.turn.as_ref().and_then(|turn| {
        turn.input_id
            .as_deref()
            .map(|input| (turn.turn_id.as_str(), input))
    });
    billing::record(paths, turn_input, &records)?;
    let mut db = FORMAT.write(&paths.archive())?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let through = watermark(&tx)?;
    if through.checked_add(1) != Some(cursor) {
        return Err(invalid(format!(
            "预期在历史水位 {through} 后提交，收到游标 {cursor}"
        )));
    }
    let cursor = sqlite_cursor(cursor)?;
    tx.execute(
        "INSERT INTO events VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            cursor,
            epoch.to_string(),
            sqlite_cursor(effect.sequence)?,
            serde_json::to_vec(effect)?,
            serde_json::to_vec(&export.state)?
        ],
    )?;
    if let Some(turn) = &effect.turn
        && turn.state != TurnState::Running
    {
        tx.execute(
            "INSERT INTO terminal_turns VALUES (?1, ?2, ?3)
            ON CONFLICT(turn_id) DO UPDATE SET cursor=excluded.cursor, record=excluded.record",
            params![turn.turn_id, cursor, serde_json::to_vec(turn)?],
        )?;
    }
    for task in effect
        .tasks
        .iter()
        .filter(|task| task.status != TaskStatus::Running)
    {
        tx.execute("INSERT INTO terminal_tasks VALUES (?1, ?2, ?3)
            ON CONFLICT(task_id) DO UPDATE SET record=excluded.record WHERE call_id=excluded.call_id",
            params![task.id, task.call_id, serde_json::to_vec(task)?])?;
    }
    for delivery in effect.deliveries.iter() {
        tx.execute(
            "INSERT INTO tool_deliveries VALUES (?1, ?2)
            ON CONFLICT(call_id) DO UPDATE SET record=excluded.record",
            params![delivery.call_id, serde_json::to_vec(delivery)?],
        )?;
    }
    for repair in effect.delivery_repairs.iter() {
        if let Some(mut delivery) = delivery(&tx, &repair.call_id)? {
            let content = any_agent::context::ContextContent::Resource {
                reference: repair.reference.clone(),
            };
            if !delivery.delivered_context.contains(&content) {
                delivery.delivered_context.push(content);
            }
            tx.execute(
                "UPDATE tool_deliveries SET record=?2 WHERE call_id=?1",
                params![repair.call_id, serde_json::to_vec(&delivery)?],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn history(paths: &Paths, query: HistoryQuery) -> Result<HistoryPage> {
    read_history(paths, query, ", view", |row, event| {
        let state: ThreadSnapshot =
            serde_json::from_slice(row.get_ref(4)?.as_blob().map_err(rusqlite::Error::from)?)?;
        if state.commit_sequence != event.effect.sequence {
            return Err(invalid("归档中的 History 顺序或归属不符"));
        }
        Ok(HistoryEvent {
            cursor: event.cursor,
            runtime_epoch: event.runtime_epoch,
            export: Arc::new(HistoryExport {
                effect: event.effect,
                state,
                output_claim: None,
            }),
        })
    })
}

pub(super) fn history_effects(
    paths: &Paths,
    query: HistoryQuery,
) -> Result<HistoryPage<HistoryEffect>> {
    read_history(paths, query, "", |_, event| Ok(event))
}

/// 在单条末行查询中读取最新已提交切面。
///
/// 不需要先读水位再按范围取页：两条查询之间可能有新提交，导致 `freshness` 与切面不一致。
/// 末行游标由 `ORDER BY cursor DESC LIMIT 1` 与读事务同时固定，因此它就是这一刀的水位。
/// 没有会话文件或没有提交时返回 `None`；格式、归属或序号损坏向上报错，不降级成空切面。
pub(super) fn latest_export(paths: &Paths) -> Result<Option<LatestExport>> {
    let Some(mut db) = FORMAT.read(&paths.archive())? else {
        return Ok(None);
    };
    let tx = db.transaction()?;
    let mut statement = tx.prepare(
        "SELECT cursor, runtime_epoch, sequence, effect, view FROM events
        ORDER BY cursor DESC LIMIT 1",
    )?;
    let mut rows = statement.query([])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let cursor = read_cursor(row.get(0)?)?;
    let epoch: String = row.get(1)?;
    let sequence = read_cursor(row.get(2)?)?;
    let effect: ThreadEffectBatch =
        serde_json::from_slice(row.get_ref(3)?.as_blob().map_err(rusqlite::Error::from)?)?;
    let state: ThreadSnapshot =
        serde_json::from_slice(row.get_ref(4)?.as_blob().map_err(rusqlite::Error::from)?)?;
    if effect.thread_id != paths.id.to_string()
        || effect.sequence != sequence
        || state.commit_sequence != effect.sequence
    {
        return Err(invalid("归档中的 History 顺序或归属不符"));
    }
    Ok(Some(LatestExport {
        cursor,
        durable_through: cursor,
        runtime_epoch: epoch.parse()?,
        export: Arc::new(HistoryExport {
            effect: Arc::new(effect),
            state,
            output_claim: None,
        }),
    }))
}

fn read_history<T>(
    paths: &Paths,
    query: HistoryQuery,
    additional_columns: &str,
    project: impl Fn(&rusqlite::Row<'_>, HistoryEffect) -> Result<T>,
) -> Result<HistoryPage<T>> {
    let Some(mut db) = FORMAT.read(&paths.archive())? else {
        return Ok(HistoryPage::default());
    };
    let tx = db.transaction()?;
    let durable_through = watermark(&tx)?;
    let end = query
        .through
        .unwrap_or(durable_through)
        .min(durable_through);
    let limit = query.limit.clamp(1, 1000);
    let mut events = Vec::new();
    let mut last_cursor = None;
    if query.after < end {
        let mut statement = tx.prepare(&format!(
            "SELECT cursor, runtime_epoch, sequence, effect{additional_columns} FROM events
            WHERE cursor > ?1 AND cursor <= ?2 ORDER BY cursor LIMIT ?3",
        ))?;
        let mut rows = statement.query(params![
            sqlite_cursor(query.after)?,
            sqlite_cursor(end)?,
            limit as i64
        ])?;
        let identity = paths.id.to_string();
        while let Some(row) = rows.next()? {
            let cursor = read_cursor(row.get(0)?)?;
            let epoch: String = row.get(1)?;
            let sequence = read_cursor(row.get(2)?)?;
            let effect: ThreadEffectBatch =
                serde_json::from_slice(row.get_ref(3)?.as_blob().map_err(rusqlite::Error::from)?)?;
            if effect.thread_id != identity
                || effect.sequence != sequence
                || cursor != query.after + events.len() as u64 + 1
            {
                return Err(invalid("归档中的 History 顺序或归属不符"));
            }
            let event = HistoryEffect {
                cursor,
                runtime_epoch: epoch.parse()?,
                effect: Arc::new(effect),
            };
            events.push(project(row, event)?);
            last_cursor = Some(cursor);
        }
        if events.len() != limit && last_cursor != Some(end) {
            return Err(invalid("归档没有覆盖读事务的已提交范围"));
        }
    }
    Ok(HistoryPage {
        events,
        durable_through,
        next_after: last_cursor.filter(|cursor| *cursor < end),
    })
}

pub(super) fn tool_task(paths: &Paths, id: &str) -> Result<Option<DurableToolTask>> {
    let Some(mut db) = FORMAT.read(&paths.archive())? else {
        return Ok(None);
    };
    let tx = db.transaction()?;
    let row = tx
        .query_row(
            "SELECT record FROM terminal_tasks WHERE task_id=?1 OR call_id=?1
        ORDER BY task_id=?1 DESC LIMIT 1",
            [id],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?;
    let Some(task) = decode::<TaskRecord>(row)? else {
        return Ok(None);
    };
    if task.status == TaskStatus::Running || (task.id != id && task.call_id != id) {
        return Err(invalid("归档中的任务原始身份无效"));
    }
    let delivery = delivery(&tx, &task.call_id)?;
    if delivery
        .as_ref()
        .is_some_and(|delivery| delivery.tool_id != task.tool_id)
    {
        return Err(invalid("工具交付与原始任务归属不一致"));
    }
    Ok(Some(DurableToolTask { task, delivery }))
}

pub(super) fn completed_turn(paths: &Paths, turn_id: Option<&str>) -> Result<Option<TurnRecord>> {
    let Some(db) = FORMAT.read(&paths.archive())? else {
        return Ok(None);
    };
    let row = match turn_id {
        Some(id) => db.query_row(
            "SELECT record FROM terminal_turns WHERE turn_id=?1",
            [id],
            |row| row.get(0),
        ),
        None => db.query_row(
            "SELECT record FROM terminal_turns ORDER BY cursor DESC LIMIT 1",
            [],
            |row| row.get(0),
        ),
    }
    .optional()?;
    let turn = decode::<TurnRecord>(row)?;
    if turn.as_ref().is_some_and(|turn| {
        turn.state == TurnState::Running || turn_id.is_some_and(|id| id != turn.turn_id)
    }) {
        return Err(invalid("归档中的终态轮次身份无效"));
    }
    Ok(turn)
}

pub(super) fn completed_turn_for_input(
    paths: &Paths,
    input_id: &str,
) -> Result<Option<TurnRecord>> {
    let Some(db) = FORMAT.read(&paths.archive())? else {
        return Ok(None);
    };
    let row = db
        .query_row(
            "SELECT record FROM terminal_turns WHERE json_extract(record, '$.inputId') = ?1
         ORDER BY cursor DESC LIMIT 1",
            [input_id],
            |row| row.get(0),
        )
        .optional()?;
    let turn = decode::<TurnRecord>(row)?;
    if turn.as_ref().is_some_and(|turn| {
        turn.state == TurnState::Running || turn.input_id.as_deref() != Some(input_id)
    }) {
        return Err(invalid("归档中的输入与终态轮次身份不匹配"));
    }
    Ok(turn)
}

pub(super) fn tool_delivery(paths: &Paths, call_id: &str) -> Result<Option<ToolDelivery>> {
    let Some(db) = FORMAT.read(&paths.archive())? else {
        return Ok(None);
    };
    delivery(&db, call_id)
}

fn delivery(db: &Connection, call_id: &str) -> Result<Option<ToolDelivery>> {
    let row = db
        .query_row(
            "SELECT record FROM tool_deliveries WHERE call_id=?1",
            [call_id],
            |row| row.get(0),
        )
        .optional()?;
    let delivery = decode::<ToolDelivery>(row)?;
    if delivery
        .as_ref()
        .is_some_and(|delivery| delivery.call_id != call_id)
    {
        return Err(invalid("归档中的工具交付身份无效"));
    }
    Ok(delivery)
}

fn watermark(db: &Connection) -> Result<u64> {
    read_cursor(
        db.query_row("SELECT COALESCE(MAX(cursor), 0) FROM events", [], |row| {
            row.get(0)
        })?,
    )
}

fn decode<T: DeserializeOwned>(row: Option<Vec<u8>>) -> Result<Option<T>> {
    Ok(row.as_deref().map(serde_json::from_slice).transpose()?)
}

fn invalid(reason: impl Into<String>) -> SessionStoreError {
    SessionStoreError::Invalid(reason.into())
}
