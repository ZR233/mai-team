//! 仅在暂存区打开 SQLite：原件逐字节保留，backup 合并已提交 WAL。

use super::archive_files::{self, ArchiveFile};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

/// 原件对应的一致 SQLite 快照及版本；所有路径相对于迁移目标。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArchivedSqlite {
    pub original: PathBuf,
    pub backup: PathBuf,
    pub user_version: i64,
    pub integrity: String,
    pub sha256: String,
}

pub(super) fn backup_databases(stage: &Path, files: &[ArchiveFile]) -> Result<Vec<ArchivedSqlite>> {
    let originals = stage.join("archive/original");
    let backups = stage.join("archive/sqlite");
    archive_files::private_directory(&backups)?;
    let mut reports = Vec::new();
    for entry in files.iter().filter(|entry| !entry.directory) {
        let path = originals.join(&entry.path);
        let mut header = [0_u8; 16];
        let count = fs::File::open(&path)?.read(&mut header)?;
        if count != 16 || &header != b"SQLite format 3\0" {
            // 不能让损坏的已知库以普通文件身份绕过完整性检查。
            ensure!(
                entry.path != Path::new("mai-team.sqlite3")
                    && entry
                        .path
                        .file_name()
                        .is_none_or(|name| name != "history.sqlite"),
                "已知 SQLite 文件头损坏：{}",
                entry.path.display()
            );
            continue;
        }
        let scratch = stage.join("sqlite-input");
        archive_files::private_directory(&scratch)?;
        let input = scratch.join("database.sqlite");
        archive_files::copy_file(&path, &input)?;
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = PathBuf::from(format!("{}{suffix}", path.display()));
            if sidecar.exists() {
                archive_files::copy_file(
                    &sidecar,
                    &PathBuf::from(format!("{}{suffix}", input.display())),
                )?;
            }
        }
        let connection = Connection::open_with_flags(&input, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let integrity: String =
            connection.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        ensure!(
            integrity == "ok",
            "SQLite 原件完整性失败：{}",
            entry.path.display()
        );
        let version = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let relative = PathBuf::from(format!("archive/sqlite/{}.sqlite3", reports.len()));
        let output = stage.join(&relative);
        archive_files::private_file(&output)?;
        connection.backup("main", &output, None)?;
        let backup = Connection::open_with_flags(&output, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let result: String = backup.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        let backup_version: i64 = backup.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        ensure!(
            result == "ok" && version == backup_version,
            "SQLite 备份校验失败"
        );
        drop(backup);
        drop(connection);
        fs::File::open(&output)?.sync_all()?;
        reports.push(ArchivedSqlite {
            original: entry.path.clone(),
            backup: relative,
            user_version: version,
            integrity: result,
            sha256: archive_files::digest(&output)?,
        });
        fs::remove_dir_all(scratch)?;
    }
    ensure!(
        reports
            .iter()
            .any(|report| report.original == Path::new("mai-team.sqlite3")),
        "源目录缺少产品 SQLite"
    );
    Ok(reports)
}
