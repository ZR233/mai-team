//! 一次迁移整个共享账本，只替换已校验的记录载荷，不改变行身份或关联键。

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use any_agent::context::content_hash;
use pl_model_wire::completion::InferenceBillingRecord;
use pl_model_wire::completion::legacy_billing::LegacyInferenceBillingRecordV1;
use rusqlite::{Connection, params};
use serde_json::value::{RawValue, to_raw_value};
use uuid::Uuid;

use super::{ensure, invalid, json, open_source};
use crate::{
    Result,
    billing::FORMAT,
    layout::{BILLING_FILE, LEGACY_BILLING_FILE},
};

pub(super) struct SourceLedger {
    path: PathBuf,
    digest: Option<String>,
}

impl SourceLedger {
    pub(super) fn inspect(layout: &Path) -> Result<Self> {
        let path = layout.join(LEGACY_BILLING_FILE);
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = layout.join(format!("{LEGACY_BILLING_FILE}{suffix}"));
            if let Some(meta) = regular_metadata(&sidecar)? {
                ensure(suffix == "-shm" || meta.len() == 0, "源账本存在待处理日志")?;
            }
        }
        let digest = regular_metadata(&path)?
            .map(|_| fs::read(&path).map(|bytes| content_hash(&bytes)))
            .transpose()?;
        Ok(Self { path, digest })
    }

    pub(super) fn hash(&self) -> Option<String> {
        self.digest.clone()
    }

    pub(super) fn ensure_unchanged(&self, layout: &Path) -> Result<()> {
        ensure(
            Self::inspect(layout)?.digest == self.digest,
            "转换期间共享账本发生变化",
        )
    }

    pub(super) fn convert(&self, destination: &Path) -> Result<usize> {
        if self.digest.is_none() {
            return Ok(0);
        }
        let source = open_source(&self.path)?;
        let application: u32 =
            source.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: u32 = source.pragma_query_value(None, "user_version", |row| row.get(0))?;
        ensure(
            (application, version) == (FORMAT.application_id, 1),
            "旧账本应用/版本不匹配",
        )?;
        ensure(
            source.query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0))? == "ok",
            "旧账本 SQLite 完整性检查失败",
        )?;
        let expected = Connection::open_in_memory()?;
        expected.execute_batch(FORMAT.schema)?;
        ensure(
            schema(&source)? == schema(&expected)?,
            "旧账本表或索引与已知格式不符",
        )?;
        let destination = destination.join(BILLING_FILE);
        source.backup("main", &destination, None)?;
        let mut db = Connection::open(&destination)?;
        db.pragma_update(None, "journal_mode", "DELETE")?;
        let tx = db.transaction()?;
        {
            let mut query = tx.prepare("SELECT agent_id, turn_id, input_id FROM turn_inputs")?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                validate_agent(&row.get::<_, String>(0)?)?;
                ensure(
                    !row.get::<_, String>(1)?.is_empty() && !row.get::<_, String>(2)?.is_empty(),
                    "旧账本存在空的输入/轮次关联",
                )?;
            }
        }
        let mut count = 0;
        {
            let mut query = source.prepare(
                "SELECT cursor, inference_id, agent_id, turn_id, record FROM ledger ORDER BY cursor",
            )?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                let cursor: i64 = row.get(0)?;
                let id: String = row.get(1)?;
                validate_agent(&row.get::<_, String>(2)?)?;
                ensure(
                    cursor > 0
                        && row
                            .get::<_, Option<String>>(3)?
                            .is_none_or(|turn| !turn.is_empty()),
                    "旧账本存在无效游标或轮次",
                )?;
                let record = convert_record(&row.get::<_, Vec<u8>>(4)?, &id)
                    .map_err(|error| invalid(format!("账本游标 {cursor} 不能无损转换：{error}")))?;
                ensure(
                    tx.execute(
                        "UPDATE ledger SET record=?2 WHERE cursor=?1",
                        params![cursor, record],
                    )? == 1,
                    "候选账本缺少原游标",
                )?;
                count += 1;
            }
        }
        tx.commit()?;
        db.close().map_err(|(_, error)| error)?;
        fs::File::open(destination)?.sync_all()?;
        Ok(count)
    }
}

fn regular_metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => Ok(Some(meta)),
        Ok(_) => Err(invalid("源账本或伴随文件不是普通文件")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

type Schema = Vec<(String, String, Option<String>)>;

pub(super) fn schema(db: &Connection) -> Result<Schema> {
    let mut query = db.prepare("SELECT type,name,sql FROM sqlite_master ORDER BY type,name")?;
    Ok(query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<std::result::Result<_, _>>()?)
}

fn validate_agent(identity: &str) -> Result<()> {
    ensure(
        Uuid::parse_str(identity).is_ok_and(|id| id.to_string() == identity),
        "旧账本存在无效 Agent 标识",
    )
}

fn convert_record(bytes: &[u8], identity: &str) -> Result<Vec<u8>> {
    // Value 只做重复键及字段覆盖检查；旧金额的数字 token 通过 SDK 的 RawValue 保留。
    let source = json::parse(bytes)?;
    let old: LegacyInferenceBillingRecordV1 = serde_json::from_slice(bytes)?;
    ensure(
        !identity.is_empty() && old.inference_id == identity,
        "旧结算 ID 不匹配",
    )?;
    let mut fields: BTreeMap<String, Box<RawValue>> = old.metadata;
    ensure(
        !fields.contains_key("legacyAccounting") && !fields.contains_key("billingContext"),
        "旧结算混有新版本字段",
    )?;
    let unknown = serde_json::json!({"value": {"kind": "unknown", "reason": "legacyUnknown"}});
    let accounting = serde_json::json!({
        "usage": old.accounting.usage,
        "requestStartedAt": old.accounting.request_started_at,
        "costs": {"standard": unknown, "actual": unknown}
    });
    fields.insert("inferenceId".into(), to_raw_value(identity)?);
    fields.insert("accounting".into(), to_raw_value(&accounting)?);
    fields.insert("legacyAccounting".into(), to_raw_value(&old.accounting)?);
    let encoded = serde_json::to_vec(&fields)?;
    let decoded: InferenceBillingRecord = serde_json::from_slice(&encoded)?;
    ensure(
        decoded.legacy_accounting.as_ref() == Some(&old.accounting),
        "SDK 改变了旧结算事实",
    )?;
    let roundtrip = json::parse(&serde_json::to_vec(&decoded)?)?;
    let original = source
        .as_object()
        .ok_or_else(|| invalid("旧结算不是对象"))?;
    let normalized = roundtrip
        .as_object()
        .ok_or_else(|| invalid("新结算不是对象"))?;
    if let Some(path) = super::lost_field(&source["accounting"], &roundtrip["legacyAccounting"], "")
    {
        return Err(invalid(format!("旧计费载荷 {path} 无法无损保留")));
    }
    for (key, value) in original {
        if key == "accounting" {
            continue;
        }
        ensure(
            normalized.get(key) == Some(value),
            "SDK 无法等价表示旧结算来源字段",
        )?;
    }
    Ok(encoded)
}
