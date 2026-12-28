//! 原归档的列内转换：只更新 JSON BLOB，不重建游标、运行代、序号和索引键。

use any_agent::{
    context::ContextContent,
    thread::{
        ThreadEffectBatch, ThreadSnapshot, ToolDelivery, TurnRecord, TurnState,
        current::RuntimeEpoch, task::TaskRecord,
    },
};
use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};
use uuid::Uuid;

use super::{Resources, checked_decode, ensure, invalid};
use crate::Result;

pub(super) fn convert(
    source: &Path,
    destination: &Path,
    id: Uuid,
    resources: &mut Resources<'_>,
) -> Result<usize> {
    let source = super::open_source(source)?;
    let application: u32 = source.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version: u32 = source.pragma_query_value(None, "user_version", |row| row.get(0))?;
    ensure(
        (application, version) == (0x4D414948, 1),
        "旧归档应用/版本不匹配",
    )?;
    let integrity: String = source.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    ensure(integrity == "ok", "旧 SQLite 完整性检查失败")?;
    let schema = source
        .prepare("SELECT type,name,sql FROM sqlite_master ORDER BY type,name")?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let expected: Value = serde_json::from_str(include_str!("legacy_archive_schema.json"))?;
    ensure(
        serde_json::to_value(&schema)? == expected,
        "未覆盖的旧 archive schema，拒绝推测迁移",
    )?;
    source.backup("main", destination, None)?;
    let mut db = Connection::open(destination)?;
    db.pragma_update(None, "journal_mode", "DELETE")?;
    let tx = db.transaction()?;
    let mut turns = BTreeMap::new();
    let mut tasks = BTreeMap::new();
    let mut deliveries = BTreeMap::<String, ToolDelivery>::new();
    let mut epochs = BTreeMap::<String, u64>::new();
    let mut count = 0;
    {
        let mut query = tx.prepare(
            "SELECT cursor,runtime_epoch,sequence,effect,view FROM events ORDER BY cursor",
        )?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let cursor: i64 = row.get(0)?;
            let epoch: String = row.get(1)?;
            let _: RuntimeEpoch = epoch.parse()?;
            let sequence =
                u64::try_from(row.get::<_, i64>(2)?).map_err(|_| invalid("负历史序号"))?;
            count += 1;
            ensure(
                cursor == count as i64
                    && Some(sequence) == epochs.get(&epoch).copied().unwrap_or(0).checked_add(1),
                "历史游标/运行代序号不连续",
            )?;
            epochs.insert(epoch, sequence);
            let mut effect: Value = super::json::parse(&row.get::<_, Vec<u8>>(3)?)?;
            let mut view: Value = super::json::parse(&row.get::<_, Vec<u8>>(4)?)?;
            resources.rewrite(&mut effect)?;
            resources.rewrite(&mut view)?;
            // 退役的抢占事件集合只有确定为空时才可省略；非空或畸形值仍由无损检查拒绝。
            if let Some(fields) = effect.as_object_mut()
                && fields
                    .get("stepPreemptions")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
            {
                fields.remove("stepPreemptions");
            }
            if let Some(turn) = effect.get_mut("turn") {
                normalize_turn(turn);
            }
            if let Some(turns) = view.get_mut("turns").and_then(Value::as_array_mut) {
                for turn in turns {
                    normalize_turn(turn);
                }
            }
            for record in [&mut effect, &mut view] {
                if let Some(deliveries) = record.get_mut("deliveries").and_then(Value::as_array_mut)
                {
                    for delivery in deliveries {
                        normalize_delivery(delivery);
                    }
                }
            }
            super::normalize_pricing(&mut view, "/usageSummary/pricing")?;
            let typed: ThreadEffectBatch = checked_decode(&effect)?;
            // 旧队列计数是提交当时的诊断快照，原值保存在归档中。仅从 SDK 类型校验副本移除。
            let mut current_view = view.clone();
            if let Some(storage) = current_view
                .get_mut("persistence")
                .and_then(Value::as_object_mut)
            {
                for key in ["pendingStoreBytes", "pendingThreadBytes"] {
                    ensure(
                        storage.remove(key).is_none_or(|v| v.is_u64()),
                        "旧队列计数无效",
                    )?;
                }
                for key in ["pressurePaused", "pressureWarning"] {
                    ensure(
                        storage.remove(key).is_none_or(|v| v.is_boolean()),
                        "旧压力标记无效",
                    )?;
                }
            }
            let state: ThreadSnapshot = checked_decode(&current_view)?;
            ensure(
                typed.thread_id == id.to_string()
                    && typed.sequence == sequence
                    && state.commit_sequence == sequence,
                "历史身份/序号和快照不符",
            )?;
            if let Some(turn) = typed.turn
                && turn.state != TurnState::Running
            {
                turns.insert(turn.turn_id.clone(), (cursor, serde_json::to_value(turn)?));
            }
            for task in typed.tasks.iter().filter(|task| task.status.is_terminal()) {
                tasks.insert(
                    task.id.clone(),
                    (task.call_id.clone(), serde_json::to_value(task)?),
                );
            }
            for delivery in typed.deliveries.iter() {
                deliveries.insert(delivery.call_id.clone(), delivery.clone());
            }
            for repair in typed.delivery_repairs.iter() {
                let delivery = deliveries
                    .get_mut(&repair.call_id)
                    .ok_or_else(|| invalid("历史资源修复缺少原交付"))?;
                let content = ContextContent::Resource {
                    reference: repair.reference.clone(),
                };
                if !delivery.delivered_context.contains(&content) {
                    delivery.delivered_context.push(content);
                }
            }
            tx.execute(
                "UPDATE events SET effect=?2,view=?3 WHERE cursor=?1",
                params![
                    cursor,
                    serde_json::to_vec(&effect)?,
                    serde_json::to_vec(&view)?
                ],
            )?;
        }
    }
    let delivery_values = deliveries
        .into_iter()
        .map(|(key, value)| Ok((key, serde_json::to_value(value)?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    validate_records::<TurnRecord>(
        &tx,
        "terminal_turns",
        "turn_id",
        resources,
        |key, value, row| {
            let Some((cursor, expected)) = turns.remove(key) else {
                return Err(invalid("终态轮次索引没有原始历史"));
            };
            ensure(
                row.get::<_, i64>("cursor")? == cursor && value == &expected,
                "终态轮次索引与历史不符",
            )
        },
    )?;
    validate_records::<TaskRecord>(
        &tx,
        "terminal_tasks",
        "task_id",
        resources,
        |key, value, row| {
            let Some((call, expected)) = tasks.remove(key) else {
                return Err(invalid("终态任务索引没有原始历史"));
            };
            ensure(
                row.get::<_, String>("call_id")? == call && value == &expected,
                "终态任务索引与历史不符",
            )
        },
    )?;
    let mut delivery_values = delivery_values;
    validate_records::<ToolDelivery>(
        &tx,
        "tool_deliveries",
        "call_id",
        resources,
        |key, value, _| {
            ensure(
                delivery_values.remove(key).as_ref() == Some(value),
                "交付索引与原历史不符",
            )
        },
    )?;
    ensure(
        turns.is_empty() && tasks.is_empty() && delivery_values.is_empty(),
        "归档缺失终态索引",
    )?;
    tx.commit()?;
    Ok(count)
}

fn validate_records<T: serde::de::DeserializeOwned + Serialize>(
    db: &Connection,
    table: &str,
    key: &str,
    resources: &mut Resources<'_>,
    mut validate: impl FnMut(&str, &Value, &rusqlite::Row<'_>) -> Result<()>,
) -> Result<()> {
    // table/key 仅来自上方固定调用，不接受外部 SQL 名称。
    let mut query = db.prepare(&format!("SELECT * FROM {table} ORDER BY {key}"))?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let identity: String = row.get(key)?;
        let mut value: Value = super::json::parse(&row.get::<_, Vec<u8>>("record")?)?;
        resources.rewrite(&mut value)?;
        if table == "terminal_turns" {
            normalize_turn(&mut value);
        }
        if table == "tool_deliveries" {
            normalize_delivery(&mut value);
        }
        let typed: T = checked_decode(&value)?;
        validate(&identity, &serde_json::to_value(typed)?, row)?;
        db.execute(
            &format!("UPDATE {table} SET record=?2 WHERE {key}=?1"),
            params![identity, serde_json::to_vec(&value)?],
        )?;
    }
    Ok(())
}

/// 新 TurnRecord 将缺失耗时规范为省略字段，已知旧 null 与 None 语义相同。
fn normalize_turn(turn: &mut Value) {
    if let Some(fields) = turn.as_object_mut() {
        for key in ["elapsedMs", "inputId"] {
            if fields.get(key).is_some_and(Value::is_null) {
                fields.remove(key);
            }
        }
    }
}

// SDK 已移除工具发现列表。只有明确为空时才可省略，非空和畸形值仍交给无损检查拒绝。
fn normalize_delivery(delivery: &mut Value) {
    if let Some(output) = delivery.get_mut("output").and_then(Value::as_object_mut)
        && output
            .get("revealedTools")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
    {
        output.remove("revealedTools");
    }
}
