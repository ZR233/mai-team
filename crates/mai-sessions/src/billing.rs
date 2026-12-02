//! 独立计费账本。SDK 的推理身份、账号和结算原样持久化。

use std::path::Path;

use any_agent::model::InferenceBillingRecord;
use rusqlite::{OptionalExtension, params};
use uuid::Uuid as AgentId;

use crate::{
    Result, SessionStoreError,
    layout::{Paths, SqliteFormat, directory_exists, read_cursor, sqlite_cursor},
};

const FORMAT: SqliteFormat = SqliteFormat {
    application_id: 0x4D41_4942,
    schema: "CREATE TABLE ledger (
        cursor INTEGER PRIMARY KEY,
        inference_id TEXT NOT NULL UNIQUE,
        agent_id TEXT NOT NULL,
        turn_id TEXT,
        record BLOB NOT NULL
    );
    CREATE INDEX ledger_agent_cursor ON ledger(agent_id, cursor);",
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

/// 一个业务 Agent 的倒序账本窗口。`before` 为排他上界。
#[derive(Debug, Clone, Copy)]
pub struct BillingBefore {
    pub agent_id: AgentId,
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

pub(super) fn record(
    paths: &Paths,
    records: &[(Option<&str>, InferenceBillingRecord)],
) -> Result<()> {
    if records.is_empty() {
        return Ok(());
    }
    let mut db = FORMAT.create(&paths.ledger())?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let identity = paths.id.to_string();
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
            if previous != *record || agent != identity || original_turn.as_deref() != *turn_id {
                return Err(SessionStoreError::Invalid(format!(
                    "计费身份 {} 对应了不同的原始记录",
                    record.inference_id
                )));
            }
        } else {
            tx.execute(
                "INSERT INTO ledger(inference_id, agent_id, turn_id, record) VALUES (?1, ?2, ?3, ?4)",
                params![record.inference_id, identity, turn_id, serde_json::to_vec(record)?],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn page(layout: &Path, query: BillingQuery) -> Result<Vec<BillingEntry>> {
    if !directory_exists(layout)? || query.after >= i64::MAX as u64 {
        return Ok(Vec::new());
    }
    let Some(db) = FORMAT.read(&layout.join("billing-v1.sqlite3"))? else {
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

pub(super) fn before(layout: &Path, query: BillingBefore) -> Result<Vec<BillingEntry>> {
    if !directory_exists(layout)? {
        return Ok(Vec::new());
    }
    let Some(db) = FORMAT.read(&layout.join("billing-v1.sqlite3"))? else {
        return Ok(Vec::new());
    };
    let mut statement = db.prepare(
        "SELECT cursor, agent_id, inference_id, turn_id, record FROM ledger
         WHERE agent_id=?1 AND (?2 IS NULL OR cursor<?2) ORDER BY cursor DESC LIMIT ?3",
    )?;
    let mut rows = statement.query(params![
        query.agent_id.to_string(),
        query.before.map(sqlite_cursor).transpose()?,
        query.limit.clamp(1, 1000) as i64,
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
