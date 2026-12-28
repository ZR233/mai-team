//! 按 SDK 提供的原始身份读取已退出内存窗口的消息和进程流补充凭据。
//! Inbox 只按当前运行代查询。进程补充凭据随原调用跨运行代保留。

use any_agent::thread::{
    ThreadEffectBatch,
    cold::{ProcessCaptureRepair, ProcessCaptureStream},
    current::RuntimeEpoch,
    inbox::InboxRecord,
};
use rusqlite::{Connection, OptionalExtension, params};

use super::{FORMAT, decode, invalid};
use crate::{
    Result,
    layout::{Paths, sqlite_cursor},
};

pub(super) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS inbox_originals (
        runtime_epoch TEXT NOT NULL, sequence INTEGER NOT NULL, record BLOB NOT NULL,
        PRIMARY KEY(runtime_epoch,sequence)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS process_capture_repairs (
        call_id TEXT NOT NULL, fd INTEGER NOT NULL, record BLOB NOT NULL,
        PRIMARY KEY(call_id,fd)
    ) WITHOUT ROWID;",
    )?;
    Ok(())
}

pub(super) fn index(
    db: &Connection,
    epoch: RuntimeEpoch,
    effect: &ThreadEffectBatch,
) -> Result<()> {
    for message in effect.inbox.iter() {
        db.execute(
            "INSERT INTO inbox_originals VALUES (?1,?2,?3)",
            params![
                epoch.to_string(),
                sqlite_cursor(message.sequence)?,
                serde_json::to_vec(message)?
            ],
        )?;
    }
    for repair in effect.process_capture_repairs.iter() {
        db.execute(
            "INSERT INTO process_capture_repairs VALUES (?1,?2,?3)
            ON CONFLICT(call_id,fd) DO UPDATE SET record=excluded.record",
            params![
                repair.call_id,
                repair.stream.fd(),
                serde_json::to_vec(repair)?
            ],
        )?;
    }
    Ok(())
}

pub(crate) fn inbox(
    paths: &Paths,
    epoch: RuntimeEpoch,
    sequence: u64,
) -> Result<Option<InboxRecord>> {
    let Some(db) = FORMAT.read(&paths.archive())? else {
        return Ok(None);
    };
    let item = decode::<InboxRecord>(
        db.query_row(
            "SELECT record FROM inbox_originals WHERE runtime_epoch=?1 AND sequence=?2",
            params![epoch.to_string(), sqlite_cursor(sequence)?],
            |row| row.get(0),
        )
        .optional()?,
    )?;
    if item.as_ref().is_some_and(|item| item.sequence != sequence) {
        return Err(invalid("归档中的收件箱序号不匹配"));
    }
    Ok(item)
}

pub(crate) fn capture(
    paths: &Paths,
    call: &str,
    stream: ProcessCaptureStream,
) -> Result<Option<ProcessCaptureRepair>> {
    let Some(db) = FORMAT.read(&paths.archive())? else {
        return Ok(None);
    };
    let item = decode::<ProcessCaptureRepair>(
        db.query_row(
            "SELECT record FROM process_capture_repairs WHERE call_id=?1 AND fd=?2",
            params![call, stream.fd()],
            |row| row.get(0),
        )
        .optional()?,
    )?;
    if item
        .as_ref()
        .is_some_and(|item| item.call_id != call || item.stream != stream)
    {
        return Err(invalid("归档中的进程流身份不匹配"));
    }
    Ok(item)
}
