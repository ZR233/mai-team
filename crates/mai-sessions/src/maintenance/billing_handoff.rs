//! 停服后接续同代 SDK 写出的共享账本；不复制或改写数据库。
use std::{
    fmt::Write as _,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use any_agent::model::InferenceBillingRecord;
use rusqlite::{Connection, OpenFlags};
use rustix::fs::{CWD, Mode, OFlags, RenameFlags, open, renameat_with};
use serde::Serialize;

use super::{billing::schema, ensure, invalid};
use crate::{
    Result, SESSION_API_VERSION,
    billing::FORMAT,
    layout::{BILLING_FILE, LAYOUT, LEGACY_BILLING_FILE},
};

/// 运行主线前接续；恢复仅用于反向接续之前已经移动的同一个账本。
pub enum BillingHandoffDirection {
    Forward,
    Restore,
}

/// 仅记录改名路径；即使目录同步失败，也返回已经移动的文件。
#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BillingHandoff {
    NoChange,
    Renamed {
        from: PathBuf,
        to: PathBuf,
        directory_synced: bool,
    },
}

/// 持有现有的服务锁，预检唯一的共享账本后无覆盖改名。
/// 不创建数据目录、锁文件、账本、备份或 SQLite 伴随文件。
pub fn handoff_billing(root: &Path, direction: BillingHandoffDirection) -> Result<BillingHandoff> {
    ensure(root.is_absolute(), "数据目录必须是绝对路径")?;
    let root = root.canonicalize()?;
    ensure(root.to_str().is_some(), "路径必须可写入 UTF-8 接续回执")?;
    // 与服务使用同一 flock；NOFOLLOW 且不创建锁文件。
    let lock = open(
        root.join(".mai-server.lock"),
        OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let lock = File::from(lock);
    ensure(lock.metadata()?.is_file(), "服务锁必须是普通文件")?;
    lock.try_lock()
        .map_err(|_| invalid("无法独占服务锁；请确认服务已停止且没有其他维护进程"))?;

    let sessions = root.join("sessions");
    let layout = sessions.join(LAYOUT);
    for path in [&sessions, &layout] {
        match fs::symlink_metadata(path) {
            Ok(meta) => ensure(meta.is_dir(), "会话路径不是普通目录")?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return match direction {
                    BillingHandoffDirection::Forward => Ok(BillingHandoff::NoChange),
                    BillingHandoffDirection::Restore => Err(invalid("找不到待恢复账本的目录")),
                };
            }
            Err(error) => return Err(error.into()),
        }
    }
    let v1 = layout.join(LEGACY_BILLING_FILE);
    let v2 = layout.join(BILLING_FILE);
    let (old, new) = check_paths(&layout)?;
    let (from, to) = match (direction, old, new) {
        (_, true, true) => return Err(invalid("两种名称的账本并存；不允许合并或覆盖")),
        (BillingHandoffDirection::Forward, true, false) => (v1, v2),
        (BillingHandoffDirection::Forward, false, _) => {
            return Ok(BillingHandoff::NoChange);
        }
        (BillingHandoffDirection::Restore, false, true) => (v2, v1),
        (BillingHandoffDirection::Restore, true, false)
        | (BillingHandoffDirection::Restore, false, false) => {
            return Err(invalid("反向接续只接受唯一存在的 v2 账本"));
        }
    };
    validate_source(&from)?;
    let dir = File::open(&layout)?;
    ensure(
        check_paths(&layout)? == (old, new),
        "账本路径在预检期间变动",
    )?;
    renameat_with(CWD, &from, CWD, &to, RenameFlags::NOREPLACE).map_err(io::Error::from)?;
    Ok(BillingHandoff::Renamed {
        from,
        to,
        directory_synced: dir.sync_all().is_ok(),
    })
}

fn check_paths(layout: &Path) -> Result<(bool, bool)> {
    for name in [LEGACY_BILLING_FILE, BILLING_FILE] {
        for suffix in ["-wal", "-shm", "-journal"] {
            match fs::symlink_metadata(layout.join(format!("{name}{suffix}"))) {
                Ok(_) => {
                    return Err(invalid(format!(
                        "存在 SQLite 伴随文件 {name}{suffix}；未接续"
                    )));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    let regular = |name| match fs::symlink_metadata(layout.join(name)) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(invalid("账本不是普通文件")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    };
    Ok((regular(LEGACY_BILLING_FILE)?, regular(BILLING_FILE)?))
}

fn validate_source(path: &Path) -> Result<()> {
    // 已独占停服布局且确认没有日志。immutable 禁止 SQLite 创建 WAL/SHM；
    // 编码整条路径，确保目录名不能改变 URI 参数。
    let mut uri = String::from("file:");
    for byte in path.as_os_str().as_encoded_bytes() {
        write!(uri, "%{byte:02X}").expect("写入 String 不会失败");
    }
    uri.push_str("?mode=ro&immutable=1");
    let source = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    let application: u32 = source.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version: u32 = source.pragma_query_value(None, "user_version", |row| row.get(0))?;
    ensure(
        (application, version) == (FORMAT.application_id, SESSION_API_VERSION),
        "账本应用标识或格式版本不匹配",
    )?;
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(FORMAT.schema)?;
    ensure(schema(&source)? == schema(&expected)?, "账本表或索引不匹配")?;
    let mut query = source.prepare("SELECT inference_id, record FROM ledger")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        // 一次只解码一条；不要暴露 serde 错误中的原始字段或结算值。
        let id: String = row.get(0)?;
        let bytes: Vec<u8> = row.get(1)?;
        let record: InferenceBillingRecord =
            serde_json::from_slice(&bytes).map_err(|_| invalid("账本含不兼容的 SDK 结算载荷"))?;
        ensure(
            !id.is_empty() && id == record.inference_id,
            "账本与载荷身份不一致",
        )?;
    }
    Ok(())
}
