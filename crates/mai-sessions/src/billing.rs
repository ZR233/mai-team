//! 独立计费账本。SDK 的推理身份、账号和结算原样持久化。

use std::path::Path;

use pl_model_wire::completion::InferenceBillingRecord;
use rusqlite::{OptionalExtension, params};
use uuid::Uuid as AgentId;

use crate::{
    Result, SessionStoreError,
    layout::{
        BILLING_FILE, Paths, SqliteFormat, directory_exists, read_cursor, reject_legacy_ledger,
        sqlite_cursor,
    },
};

pub(super) const FORMAT: SqliteFormat = SqliteFormat {
    application_id: 0x4D41_4942,
    schema: "CREATE TABLE ledger (
        cursor INTEGER PRIMARY KEY,
        inference_id TEXT NOT NULL UNIQUE,
        agent_id TEXT NOT NULL,
        turn_id TEXT,
        record BLOB NOT NULL
    );
    CREATE INDEX ledger_agent_cursor ON ledger(agent_id, cursor);
    CREATE TABLE turn_inputs (
        agent_id TEXT NOT NULL,
        turn_id TEXT NOT NULL,
        input_id TEXT NOT NULL,
        PRIMARY KEY (agent_id, turn_id)
    ) WITHOUT ROWID;
    CREATE INDEX ledger_agent_turn_cursor ON ledger(agent_id, turn_id, cursor);
    CREATE INDEX turn_inputs_by_input ON turn_inputs(agent_id, input_id, turn_id);",
};

#[derive(Debug, Clone, PartialEq)]
pub struct BillingEntry {
    pub cursor: u64,
    pub agent_id: AgentId,
    /// SDK 证明的原轮次归属。独立调用可以没有轮次。
    pub turn_id: Option<String>,
    pub record: InferenceBillingRecord,
}

/// 按账本写入顺序分页。`after` 为排他下界，可选择过滤一个业务 Agent。
#[derive(Debug, Clone, Copy)]
pub struct BillingQuery {
    pub agent_id: Option<AgentId>,
    pub after: u64,
    pub limit: usize,
}

/// 一个业务 Agent 在指定受理输入下的倒序账本窗口。`before` 为排他上界。
#[derive(Debug, Clone)]
pub struct BillingBefore {
    pub agent_id: AgentId,
    /// 原始 `ThreadInput.id`；不是账本记录中的 SDK `TurnRecord.turn_id`。
    pub input_id: String,
    pub before: Option<u64>,
    pub limit: usize,
}

/// 以 SDK 轮次定位账本分页；续跑轮没有受理输入时使用。
pub struct BillingBeforeTurn {
    pub agent_id: AgentId,
    /// SDK `TurnRecord.turn_id`，不是受理输入。
    pub turn_id: String,
    pub before: Option<u64>,
    pub limit: usize,
}

impl Default for BillingQuery {
    fn default() -> Self {
        Self {
            agent_id: None,
            after: 0,
            limit: 100,
        }
    }
}

/// 同一会话目录下，结算、输入索引和过期清理共用一个写入端。只在阻塞线程内取锁。
#[derive(Debug, Default)]
pub(super) struct LedgerWriter(std::sync::Mutex<Option<rusqlite::Connection>>);

impl LedgerWriter {
    fn commit(
        &self,
        path: &Path,
        write: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<()>,
    ) -> Result<()> {
        let mut writer = self.0.lock().expect("计费写入端");
        let mut db = match writer.take() {
            Some(db) => db,
            None => FORMAT.create(path)?,
        };
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        write(&tx)?;
        tx.commit()?;
        *writer = Some(db);
        Ok(())
    }

    pub(super) fn close(&self) {
        self.0.lock().expect("计费写入端").take();
    }
}

pub(super) fn record(
    paths: &Paths,
    turn_input: Option<(&str, &str)>,
    records: &[(Option<&str>, InferenceBillingRecord)],
) -> Result<()> {
    if records.is_empty() && turn_input.is_none() {
        return Ok(());
    }
    paths.billing_writer.commit(&paths.ledger(), |tx| {
        let identity = paths.id.to_string();
        if let Some((turn_id, input_id)) = turn_input {
            let changed = tx.execute(
                "INSERT INTO turn_inputs VALUES (?1, ?2, ?3)
             ON CONFLICT(agent_id, turn_id) DO UPDATE SET input_id=excluded.input_id
             WHERE turn_inputs.input_id=excluded.input_id",
                params![identity, turn_id, input_id],
            )?;
            if changed == 0 {
                return Err(SessionStoreError::Invalid(format!(
                    "SDK 轮次 {turn_id} 的输入归属发生变化"
                )));
            }
        }
        if !records.is_empty() {
            tx.execute_batch(CURSOR_TABLE)?;
        }
        for (turn_id, record) in records {
            let original = tx
                .query_row(
                    "SELECT agent_id, turn_id, record FROM ledger WHERE inference_id=?1",
                    [&record.inference_id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Vec<u8>>(2)?,
                        ))
                    },
                )
                .optional()?;
            if let Some((agent, original_turn, bytes)) = original {
                let previous: InferenceBillingRecord = serde_json::from_slice(&bytes)?;
                if previous != *record || agent != identity || original_turn.as_deref() != *turn_id
                {
                    return Err(SessionStoreError::Invalid(format!(
                        "计费身份 {} 对应了不同的原始记录",
                        record.inference_id
                    )));
                }
            } else {
                tx.execute(
                    "INSERT INTO ledger(cursor, inference_id, agent_id, turn_id, record)
                 VALUES (MAX(COALESCE((SELECT MAX(cursor) FROM ledger),0),
                             COALESCE((SELECT high FROM retired_cursor WHERE singleton=1),0))+1,
                         ?1, ?2, ?3, ?4)",
                    params![
                        record.inference_id,
                        identity,
                        turn_id,
                        serde_json::to_vec(record)?
                    ],
                )?;
            }
        }
        Ok(())
    })
}

// 保留单个全局游标水位，清除最新记录后也不能重用已发布的分页游标。
const CURSOR_TABLE: &str = "CREATE TABLE IF NOT EXISTS retired_cursor (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), high INTEGER NOT NULL
)";

pub(super) fn expire(paths: &Paths) -> Result<()> {
    if !crate::layout::regular_file_exists(&paths.ledger())? {
        return Ok(());
    }
    paths.billing_writer.commit(&paths.ledger(), |tx| {
        tx.execute_batch(CURSOR_TABLE)?;
        tx.execute(
            "INSERT INTO retired_cursor VALUES (1, COALESCE((SELECT MAX(cursor) FROM ledger),0))
                ON CONFLICT(singleton) DO UPDATE SET high=MAX(high,excluded.high)",
            [],
        )?;
        let id = paths.id.to_string();
        tx.execute("DELETE FROM turn_inputs WHERE agent_id=?1", [&id])?;
        tx.execute("DELETE FROM ledger WHERE agent_id=?1", [&id])?;
        Ok(())
    })
}

pub(super) fn page(layout: &Path, query: BillingQuery) -> Result<Vec<BillingEntry>> {
    if !directory_exists(layout)? || query.after >= i64::MAX as u64 {
        return Ok(Vec::new());
    }
    reject_legacy_ledger(layout)?;
    let Some(db) = FORMAT.read(&layout.join(BILLING_FILE))? else {
        return Ok(Vec::new());
    };
    let statement = match query.agent_id {
        Some(_) => {
            "SELECT cursor, agent_id, inference_id, turn_id, record FROM ledger WHERE cursor>?1 AND agent_id=?3 ORDER BY cursor LIMIT ?2"
        }
        None => {
            "SELECT cursor, agent_id, inference_id, turn_id, record FROM ledger WHERE cursor>?1 ORDER BY cursor LIMIT ?2"
        }
    };
    let mut statement = db.prepare(statement)?;
    let limit = query.limit.clamp(1, 1000) as i64;
    let after = sqlite_cursor(query.after)?;
    let mut rows = match query.agent_id {
        Some(id) => statement.query(params![after, limit, id.to_string()])?,
        None => statement.query(params![after, limit])?,
    };
    decode_entries(&mut rows)
}

/// 按 SDK 轮次精确分页：账本以 `agent_id + turn_id` 建索引，不经过输入映射。
pub(super) fn before_turn(layout: &Path, query: BillingBeforeTurn) -> Result<Vec<BillingEntry>> {
    if !directory_exists(layout)? {
        return Ok(Vec::new());
    }
    reject_legacy_ledger(layout)?;
    let Some(db) = FORMAT.read(&layout.join(BILLING_FILE))? else {
        return Ok(Vec::new());
    };
    let mut statement = db.prepare(
        "SELECT l.cursor, l.agent_id, l.inference_id, l.turn_id, l.record FROM ledger l
         WHERE l.agent_id=?1 AND l.turn_id=CASE
           WHEN EXISTS(SELECT 1 FROM ledger WHERE agent_id=?1 AND turn_id=?2) THEN ?2
           ELSE (SELECT turn_id FROM turn_inputs WHERE agent_id=?1 AND input_id=?2
                 GROUP BY agent_id,input_id HAVING COUNT(*)=1)
         END AND (?3 IS NULL OR l.cursor<?3)
         ORDER BY l.cursor DESC LIMIT ?4",
    )?;
    let mut rows = statement.query(params![
        query.agent_id.to_string(),
        query.turn_id,
        query.before.map(sqlite_cursor).transpose()?,
        query.limit.clamp(1, 1001) as i64,
    ])?;
    decode_entries(&mut rows)
}

pub(super) fn before(layout: &Path, query: BillingBefore) -> Result<Vec<BillingEntry>> {
    if !directory_exists(layout)? {
        return Ok(Vec::new());
    }
    reject_legacy_ledger(layout)?;
    let Some(db) = FORMAT.read(&layout.join(BILLING_FILE))? else {
        return Ok(Vec::new());
    };
    let mut statement = db.prepare(
        "SELECT l.cursor, l.agent_id, l.inference_id, l.turn_id, l.record FROM ledger l
         JOIN turn_inputs t ON t.agent_id=l.agent_id AND t.turn_id=l.turn_id
         WHERE l.agent_id=?1 AND t.input_id=?2 AND (?3 IS NULL OR l.cursor<?3)
         ORDER BY l.cursor DESC LIMIT ?4",
    )?;
    let mut rows = statement.query(params![
        query.agent_id.to_string(),
        query.input_id,
        query.before.map(sqlite_cursor).transpose()?,
        query.limit.clamp(1, 1001) as i64,
    ])?;
    decode_entries(&mut rows)
}

fn decode_entries(rows: &mut rusqlite::Rows<'_>) -> Result<Vec<BillingEntry>> {
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(1)?;
        let agent_id = id
            .parse()
            .map_err(|_| SessionStoreError::Invalid("无效的账本 Agent ID".into()))?;
        let inference_id: String = row.get(2)?;
        let bytes: Vec<u8> = row.get(4)?;
        let record: InferenceBillingRecord = serde_json::from_slice(&bytes)?;
        if record.inference_id != inference_id {
            return Err(SessionStoreError::Invalid(
                "账本索引与原始推理身份不一致".into(),
            ));
        }
        entries.push(BillingEntry {
            cursor: read_cursor(row.get(0)?)?,
            agent_id,
            turn_id: row.get(3)?,
            record,
        });
    }
    Ok(entries)
}

pub(super) fn turn_for_input(paths: &Paths, input_id: &str) -> Result<Option<String>> {
    let Some(db) = FORMAT.read(&paths.ledger())? else {
        return Ok(None);
    };
    let mut stmt = db
        .prepare("SELECT turn_id FROM turn_inputs WHERE agent_id = ?1 AND input_id = ?2 LIMIT 2")?;
    let mut rows = stmt.query(params![paths.id.to_string(), input_id])?;
    let turn = rows
        .next()?
        .map(|row| row.get::<_, String>(0))
        .transpose()?;
    if rows.next()?.is_some() {
        return Err(SessionStoreError::Invalid("同一输入关联了多个轮次".into()));
    }
    Ok(turn)
}
