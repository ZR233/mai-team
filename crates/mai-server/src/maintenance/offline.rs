//! 离线工具编排停服所有权、备份和报告，旧会话 schema 由 PL 原生迁移拥有。

#[path = "activation.rs"]
mod activation;
#[path = "legacy_session.rs"]
mod legacy_session;
#[path = "native_import.rs"]
mod native_import;
#[path = "session_database.rs"]
mod session_database;
#[path = "session_files.rs"]
mod session_files;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;

use anyhow::{Context, Result, ensure};
use mai_server::maintenance::DataDirectoryLease;
use pl_core_legacy::persistence::{SESSION_SCHEMA_VERSION, SqliteSessionOptions, migration};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

use legacy_session::LegacySessionReceipt;
use session_database::SessionInspection;
use session_files::LegacyFiles;

pub use activation::{activate_pl_sessions, restore_pl_sessions};

/// 单库的离线准备收据，路径均相对于报告所在目录或原数据目录。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionMigrationEntry {
    pub database: PathBuf,
    pub before: SessionInspection,
    pub after: Option<SessionInspection>,
    pub backup: Option<PathBuf>,
    pub working_copy: Option<PathBuf>,
    pub source_files: Option<LegacyFiles>,
    pub canonical: Option<LegacySessionReceipt>,
    pub native: Option<native_import::ImportedSession>,
    pub error: Option<String>,
}

/// 确定顺序的完整会话清单，目标版本为旧 PL 的输入 schema。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionMigrationReport {
    pub target_schema: i64,
    pub data_root: Option<PathBuf>,
    pub sessions: Vec<SessionMigrationEntry>,
}

/// 在数据目录独占所有权下检查当前会话；不迁移、不重建旧库。
pub fn check_pl_sessions(data_root: &Path) -> Result<SessionMigrationReport> {
    let _lease = DataDirectoryLease::acquire(data_root)?;
    inspect_sessions(data_root)
}

fn inspect_sessions(data_root: &Path) -> Result<SessionMigrationReport> {
    let mut sessions = Vec::new();
    for path in session_database::discover(data_root)? {
        let before = session_database::inspect(&path)
            .with_context(|| format!("检查会话失败：{}", path.display()))?;
        sessions.push(SessionMigrationEntry {
            database: path.strip_prefix(data_root)?.to_owned(),
            before,
            after: None,
            backup: None,
            working_copy: None,
            source_files: None,
            canonical: None,
            native: None,
            error: None,
        });
    }
    Ok(SessionMigrationReport {
        target_schema: SESSION_SCHEMA_VERSION,
        data_root: Some(fs::canonicalize(data_root)?),
        sessions,
    })
}

/// 为每个源库创建一致备份，用独立副本准备并验证旧 PL 的 checkpoint 与 effects。
///
/// 调用前须停服，backup_root 必须不存在且位于数据目录之外。逐库持久化报告，
/// 首个错误即停止，保留已有副本和未处理清单。
pub async fn prepare_pl_sessions(
    data_root: &Path,
    backup_root: &Path,
) -> Result<SessionMigrationReport> {
    process_sessions(data_root, backup_root, OfflineMode::Prepare).await
}

/// 准备旧库副本，然后调用 Anywork 在独立目录生成并回读 Current 与 History。
pub async fn migrate_pl_sessions(
    data_root: &Path,
    backup_root: &Path,
) -> Result<SessionMigrationReport> {
    process_sessions(data_root, backup_root, OfflineMode::Import).await
}

#[derive(Clone, Copy)]
enum OfflineMode {
    Prepare,
    Import,
}

async fn process_sessions(
    data_root: &Path,
    backup_root: &Path,
    mode: OfflineMode,
) -> Result<SessionMigrationReport> {
    let _lease = DataDirectoryLease::acquire(data_root)?;
    let data_root = fs::canonicalize(data_root)?;
    ensure!(backup_root.is_absolute(), "备份目录必须为绝对路径");
    let backup_parent = fs::canonicalize(backup_root.parent().context("备份目录缺少父目录")?)?;
    ensure!(
        !backup_parent.starts_with(&data_root),
        "备份必须位于数据目录之外"
    );
    let backup_root = backup_parent.join(backup_root.file_name().context("备份目录缺少名称")?);
    let mut report = inspect_sessions(&data_root)?;
    let mut directory = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory
        .create(&backup_root)
        .context("备份目录必须不存在且父目录可用")?;
    fs::File::open(&backup_parent)?.sync_all()?;
    save_report(&backup_root, &report)?;
    for index in 0..report.sessions.len() {
        let outcome = async {
            prepare_backup(&data_root, &backup_root, &mut report.sessions[index], mode)?;
            // 先持久化备份和工作副本的身份，再允许旧 PL 打开副本。
            save_report(&backup_root, &report)?;
            let entry = &mut report.sessions[index];
            let Some(relative_copy) = &entry.working_copy else {
                entry.after = Some(entry.before.clone());
                return Ok::<(), anyhow::Error>(());
            };
            let copy = backup_root.join(relative_copy);
            if entry.before.schema == 11 {
                migration::migrate_to_current(SqliteSessionOptions { path: copy.clone() }, |_| {
                    Ok(())
                })
                .await?;
            }
            let after = session_database::inspect(&copy)?;
            ensure!(
                after.schema == SESSION_SCHEMA_VERSION
                    && after.original_tables == entry.before.original_tables,
                "工作副本的 schema 或原始数据摘要不一致"
            );
            let canonical = legacy_session::read_working_copy(&copy, &after).await?;
            entry.canonical = Some(canonical.receipt());
            entry.after = Some(after);
            if matches!(mode, OfflineMode::Import) && canonical.checkpoint.is_some() {
                entry.native =
                    Some(native_import::import(&data_root, &backup_root, entry, canonical).await?);
            }
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if let Err(error) = outcome {
            report.sessions[index].error = Some(format!("{error:#}"));
            save_report(&backup_root, &report)?;
            return Err(error).with_context(|| {
                format!(
                    "会话离线维护停止，收据位于 {}",
                    backup_root.join("report.json").display()
                )
            });
        }
        save_report(&backup_root, &report)?;
    }
    Ok(report)
}

fn prepare_backup(
    data_root: &Path,
    backup_root: &Path,
    entry: &mut SessionMigrationEntry,
    mode: OfflineMode,
) -> Result<()> {
    let path = data_root.join(&entry.database);
    let _source_lease = session_database::try_source_lease(&path)?;
    ensure!(
        session_database::inspect(&path)? == entry.before,
        "检查后会话内容发生变化：{}",
        path.display()
    );
    if matches!(mode, OfflineMode::Import) && cfg!(all(target_os = "linux", target_env = "gnu")) {
        entry.source_files = Some(LegacyFiles::read(&path)?);
    }
    if entry.before.schema == 0 {
        return Ok(());
    }
    let backup = backup_root.join(&entry.database);
    copy_session(&path, &backup, backup_root, &entry.before)?;
    entry.backup = Some(entry.database.clone());
    let working_copy = Path::new("working-copy").join(&entry.database);
    copy_session(
        &backup,
        &backup_root.join(&working_copy),
        backup_root,
        &entry.before,
    )?;
    entry.working_copy = Some(working_copy);
    Ok(())
}

fn copy_session(
    source: &Path,
    destination: &Path,
    backup_root: &Path,
    before: &SessionInspection,
) -> Result<()> {
    let parent = destination.parent().context("备份文件缺少父目录")?;
    fs::create_dir_all(parent)?;
    session_database::backup(source, destination)?;
    ensure!(
        session_database::inspect(destination)? == *before,
        "SQLite 副本与检查时的会话不一致：{}",
        destination.display()
    );
    for directory in parent.ancestors() {
        fs::File::open(directory)?.sync_all()?;
        if directory == backup_root {
            break;
        }
    }
    Ok(())
}

fn save_report(root: &Path, report: &SessionMigrationReport) -> Result<()> {
    let pending = root.join("report.json.pending");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&pending)?;
    serde_json::to_writer_pretty(&mut file, report)?;
    file.sync_all()?;
    drop(file);
    fs::rename(pending, root.join("report.json"))?;
    fs::File::open(root)?.sync_all()?;
    Ok(())
}
