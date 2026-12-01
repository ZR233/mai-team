use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags};
use std::{fs, io::ErrorKind, path::Path};

/// 识别尚未切换的旧 PL 会话，使服务在启动调度器前明确失败。
/// 持有数据目录独占锁后才能检查。旧格式正文始终由离线工具读取。
pub fn require_native_sessions(data_root: &Path) -> Result<()> {
    let directory = data_root.join("sessions");
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("读取会话目录 {}", directory.display()));
        }
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if !entry.file_type()?.is_dir()
            || name
                .to_str()
                .and_then(|id| uuid::Uuid::parse_str(id).ok())
                .is_none()
        {
            continue;
        }
        let session = entry.path();
        let database = session.join("history.sqlite");
        if !database.try_exists()? {
            continue;
        }
        let db = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("检查会话库 {}", database.display()))?;
        let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if matches!(version, 11 | 12) {
            bail!(
                "会话 {} 仍使用旧 PL schema {version}，请停服运行 mai-migrate-pl-sessions 完成导入与切换",
                session.display()
            );
        }
    }
    Ok(())
}
