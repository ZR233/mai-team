//! 时间线只读寻址。长度查询与原件选择在同一 SQLite 切面内；不读历史 view。

use super::{FORMAT, HistoryEffect, Paths, Result, ThreadEffectBatch, invalid, watermark};
use crate::layout::{read_cursor, sqlite_cursor};
use rusqlite::{Connection, OptionalExtension, params};
use std::sync::Arc;

const MAX_METADATA_ROWS: usize = 512;
const MAX_SELECTED_BYTES: usize = 4 * 1024 * 1024;
const MAX_RANGE_ROWS: usize = 512;
const MAX_RANGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_DETAIL_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy)]
pub enum TimelineWindow {
    Latest,
    AtCut { cut: u64, upper_inclusive: u64 },
}

#[derive(Default)]
pub struct TimelineEffects {
    pub durable_through: u64,
    pub metadata_rows: usize,
    pub selected_bytes: usize,
    pub events: Vec<TimelineEffect>,
}

pub enum TimelineEffect {
    Selected(HistoryEffect),
    Deferred { cursor: u64 },
}

#[derive(Default)]
pub enum TimelineDetailEffect {
    #[default]
    Missing,
    TooLarge,
    Selected(HistoryEffect),
}

pub(crate) fn timeline_window(paths: &Paths, window: TimelineWindow) -> Result<TimelineEffects> {
    let Some(mut db) = FORMAT.read(&paths.archive())? else {
        return match window {
            TimelineWindow::Latest => Ok(TimelineEffects::default()),
            TimelineWindow::AtCut { .. } => Err(invalid("时间线切面不再可读")),
        };
    };
    let tx = db.transaction()?;
    let head = watermark(&tx)?;
    let (cut, upper) = match window {
        TimelineWindow::Latest => (head, head),
        TimelineWindow::AtCut {
            cut,
            upper_inclusive,
        } => {
            if cut == 0 || cut > head || upper_inclusive > cut {
                return Err(invalid("时间线切面或上界不再可读"));
            }
            (cut, upper_inclusive)
        }
    };
    let mut page = TimelineEffects {
        durable_through: cut,
        ..Default::default()
    };
    let mut metadata = tx.prepare(
        "SELECT cursor, length(effect) FROM events
         WHERE cursor <= ?1 ORDER BY cursor DESC LIMIT ?2",
    )?;
    let mut payload = prepare_effect(&tx)?;
    let mut rows = metadata.query(params![sqlite_cursor(upper)?, MAX_METADATA_ROWS as i64])?;
    let mut expected = upper;
    while let Some(row) = rows.next()? {
        page.metadata_rows += 1;
        let cursor = read_cursor(row.get(0)?)?;
        let len =
            usize::try_from(row.get::<_, i64>(1)?).map_err(|_| invalid("无效的 effect 字节数"))?;
        if cursor != expected {
            return Err(invalid("时间线归档游标不连续"));
        }
        expected -= 1;
        if len > MAX_SELECTED_BYTES {
            page.events.push(TimelineEffect::Deferred { cursor });
        } else if len <= MAX_SELECTED_BYTES - page.selected_bytes {
            page.events.push(TimelineEffect::Selected(read_effect(
                &mut payload,
                paths,
                cursor,
            )?));
            page.selected_bytes += len;
        } else {
            // 不消耗这条可正常读取的记录，下一页从它继续。
            break;
        }
    }
    if page.metadata_rows < MAX_METADATA_ROWS
        && page.events.len() == page.metadata_rows
        && expected != 0
    {
        return Err(invalid("时间线归档未覆盖请求切面"));
    }
    Ok(page)
}

pub(crate) fn timeline_range(
    paths: &Paths,
    cut: u64,
    from_inclusive: u64,
    to_inclusive: u64,
) -> Result<TimelineEffects> {
    if cut == 0 || from_inclusive == 0 || from_inclusive > to_inclusive || to_inclusive > cut {
        return Err(invalid("时间线区间超出切面或非法"));
    }
    let Some(mut db) = FORMAT.read(&paths.archive())? else {
        return Err(invalid("时间线切面不再可读"));
    };
    let tx = db.transaction()?;
    let head = watermark(&tx)?;
    if cut > head {
        return Err(invalid("时间线切面不再可读"));
    }
    let mut page = TimelineEffects {
        durable_through: cut,
        ..Default::default()
    };
    let mut metadata = tx.prepare(
        "SELECT cursor, length(effect) FROM events
         WHERE cursor BETWEEN ?1 AND ?2 ORDER BY cursor ASC LIMIT ?3",
    )?;
    let mut payload = prepare_effect(&tx)?;
    let mut rows = metadata.query(params![
        sqlite_cursor(from_inclusive)?,
        sqlite_cursor(to_inclusive)?,
        MAX_RANGE_ROWS as i64
    ])?;
    let mut expected = from_inclusive;
    while let Some(row) = rows.next()? {
        page.metadata_rows += 1;
        let cursor = read_cursor(row.get(0)?)?;
        let len =
            usize::try_from(row.get::<_, i64>(1)?).map_err(|_| invalid("无效的 effect 字节数"))?;
        if cursor != expected {
            return Err(invalid("时间线归档游标不连续"));
        }
        expected += 1;
        if len > MAX_RANGE_BYTES {
            page.events.push(TimelineEffect::Deferred { cursor });
        } else if len <= MAX_RANGE_BYTES - page.selected_bytes {
            page.events.push(TimelineEffect::Selected(read_effect(
                &mut payload,
                paths,
                cursor,
            )?));
            page.selected_bytes += len;
        } else {
            break;
        }
    }
    Ok(page)
}

pub(crate) fn timeline_detail(paths: &Paths, cursor: u64) -> Result<TimelineDetailEffect> {
    let Some(mut db) = FORMAT.read(&paths.archive())? else {
        return Ok(TimelineDetailEffect::Missing);
    };
    let tx = db.transaction()?;
    let len: Option<i64> = tx
        .query_row(
            "SELECT length(effect) FROM events WHERE cursor=?1",
            [sqlite_cursor(cursor)?],
            |row| row.get(0),
        )
        .optional()?;
    Ok(match len {
        None => TimelineDetailEffect::Missing,
        Some(len) if len > MAX_DETAIL_BYTES as i64 => TimelineDetailEffect::TooLarge,
        Some(_) => {
            let mut stmt = prepare_effect(&tx)?;
            TimelineDetailEffect::Selected(read_effect(&mut stmt, paths, cursor)?)
        }
    })
}

fn prepare_effect(db: &Connection) -> Result<rusqlite::Statement<'_>> {
    Ok(db.prepare("SELECT runtime_epoch, sequence, effect FROM events WHERE cursor=?1")?)
}

fn read_effect(
    stmt: &mut rusqlite::Statement<'_>,
    paths: &Paths,
    cursor: u64,
) -> Result<HistoryEffect> {
    let mut rows = stmt.query([sqlite_cursor(cursor)?])?;
    let row = rows
        .next()?
        .ok_or_else(|| invalid("时间线缺少已定位的 effect"))?;
    let epoch: String = row.get(0)?;
    let sequence = read_cursor(row.get(1)?)?;
    let effect: ThreadEffectBatch =
        serde_json::from_slice(row.get_ref(2)?.as_blob().map_err(rusqlite::Error::from)?)?;
    if effect.thread_id != paths.id.to_string() || effect.sequence != sequence {
        return Err(invalid("时间线 effect 顺序或归属不符"));
    }
    Ok(HistoryEffect {
        cursor,
        runtime_epoch: epoch.parse()?,
        effect: Arc::new(effect),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use any_agent::{
        context::ContextContent,
        thread::{current::RuntimeEpoch, journal::ContextChange},
    };
    use pretty_assertions::assert_eq;
    use uuid::Uuid;

    #[test]
    fn timeline_sql_seeks_bounds_and_skips_oversize_before_decoding() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths {
            id: Uuid::new_v4(),
            layout: root.path().to_owned(),
            billing_writer: Default::default(),
        };
        std::fs::create_dir_all(paths.agent()).unwrap();
        let mut db = FORMAT.create(&paths.archive()).unwrap();
        let tx = db.transaction().unwrap();
        let epoch = RuntimeEpoch::new().to_string();
        let mut medium_len = 0;
        for sequence in 1_i64..=560 {
            // 这条故意不是 JSON；若首包整条 decode，就会报错而不是生成占位。
            if sequence == 560 {
                tx.execute(
                    "INSERT INTO events VALUES (?1, ?2, ?1, zeroblob(4194305), X'00')",
                    params![sequence, epoch],
                )
                .unwrap();
                continue;
            }
            let context = (557..=559)
                .contains(&sequence)
                .then(|| ContextChange::Append {
                    revision: sequence as u64,
                    records: vec![any_agent::context::ContextRecord {
                        id: format!("text-{sequence}"),
                        turn_id: Some("single-long-turn".to_owned()),
                        source: any_agent::context::ContextSource::Assistant,
                        content: vec![ContextContent::Text {
                            text: Arc::from("x".repeat(1500 * 1024)),
                        }],
                        tool_calls: Vec::new(),
                        tool_data: Default::default(),
                    }]
                    .into(),
                });
            let effect = ThreadEffectBatch {
                thread_id: paths.id.to_string(),
                sequence: sequence as u64,
                context,
                ..Default::default()
            };
            let payload = serde_json::to_vec(&effect).unwrap();
            if sequence == 559 {
                medium_len = payload.len();
            }
            tx.execute(
                "INSERT INTO events VALUES (?1, ?2, ?1, ?3, X'00')",
                params![sequence, epoch, payload],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let tail = timeline_window(&paths, TimelineWindow::Latest).unwrap();
        assert_eq!(
            (tail.durable_through, tail.metadata_rows, tail.events.len()),
            (560, 4, 3)
        );
        assert!(matches!(
            tail.events[0],
            TimelineEffect::Deferred { cursor: 560 }
        ));
        assert_eq!(tail.selected_bytes, 2 * medium_len);
        assert!(tail.selected_bytes <= MAX_SELECTED_BYTES);
        let next = timeline_window(
            &paths,
            TimelineWindow::AtCut {
                cut: 560,
                upper_inclusive: 557,
            },
        )
        .unwrap();
        assert_eq!(
            next.events
                .iter()
                .map(|event| match event {
                    TimelineEffect::Selected(effect) => effect.cursor,
                    TimelineEffect::Deferred { cursor } => panic!("unexpected deferred {cursor}"),
                })
                .collect::<Vec<_>>(),
            (46..=557).rev().collect::<Vec<_>>(),
        );
        assert_eq!(
            (next.durable_through, next.metadata_rows),
            (560, MAX_METADATA_ROWS)
        );
        let range = timeline_range(&paths, 560, 10, 14).unwrap();
        assert_eq!(
            range
                .events
                .iter()
                .map(|event| match event {
                    TimelineEffect::Selected(effect) => effect.cursor,
                    TimelineEffect::Deferred { cursor } => panic!("unexpected deferred {cursor}"),
                })
                .collect::<Vec<_>>(),
            vec![10, 11, 12, 13, 14],
        );
        assert!(matches!(timeline_detail(&paths, 557).unwrap(),
            TimelineDetailEffect::Selected(effect) if effect.cursor == 557));
        assert!(
            timeline_window(
                &paths,
                TimelineWindow::AtCut {
                    cut: 561,
                    upper_inclusive: 560
                }
            )
            .is_err()
        );
    }
}
