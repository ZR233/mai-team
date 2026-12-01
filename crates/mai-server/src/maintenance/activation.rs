//! 在同一维护锁内发布或复原已验证的旁路会话。

use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use mai_server::maintenance::DataDirectoryLease;
use pl_core_legacy::persistence::SESSION_SCHEMA_VERSION;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    SessionMigrationEntry, SessionMigrationReport,
    native_import::{self, ImportedSession},
    session_database,
    session_files::{
        DirectoryIdentity, LegacyFiles, NativeFiles, create_private_dir, directory_identity,
        exchange, sha256,
    },
};

const ACTIVATION_DIR: &str = ".mai-activation";
const ACTIVATION_REPORT: &str = "activation.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ActivationStatus {
    Ready,
    Activated,
    Restored,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActivationEntry {
    pub database: PathBuf,
    pub status: ActivationStatus,
    /// 目录相对于 Mai 数据根。切换后包含保留的整个源目录。
    pub retained_source: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActivationReport {
    pub source_report_sha256: String,
    pub sessions: Vec<ActivationEntry>,
}

#[derive(Debug, Clone, Copy)]
enum Operation {
    Activate,
    Restore,
}

/// 切换已验证的候选，保留旁路输出、原始 SQLite 备份和完整源目录。
pub async fn activate_pl_sessions(
    data_root: &Path,
    backup_root: &Path,
) -> Result<ActivationReport> {
    process(data_root, backup_root, Operation::Activate).await
}

/// 复原仍与发布时一致的会话。发现新旧任一侧有变更时拒绝交换。
pub async fn restore_pl_sessions(data_root: &Path, backup_root: &Path) -> Result<ActivationReport> {
    process(data_root, backup_root, Operation::Restore).await
}

async fn process(
    data_root: &Path,
    backup_root: &Path,
    operation: Operation,
) -> Result<ActivationReport> {
    ensure!(
        cfg!(all(target_os = "linux", target_env = "gnu")),
        "离线切换需要支持原子目录交换的 Linux GNU 环境"
    );
    let _lease = DataDirectoryLease::acquire(data_root)?;
    let data_root = fs::canonicalize(data_root)?;
    ensure!(backup_root.is_absolute(), "备份目录必须为绝对路径");
    let backup_root = fs::canonicalize(backup_root)?;
    ensure!(
        !backup_root.starts_with(&data_root),
        "备份必须位于数据目录之外"
    );
    let report_path = backup_root.join("report.json");
    ensure!(
        report_path.symlink_metadata()?.is_file(),
        "需要常规迁移报告"
    );
    let bytes = fs::read(&report_path)?;
    let source_report_sha256 = format!("{:x}", Sha256::digest(&bytes));
    let source: SessionMigrationReport = serde_json::from_slice(&bytes)?;
    ensure!(
        source.data_root.as_deref() == Some(data_root.as_path())
            && source.target_schema == SESSION_SCHEMA_VERSION,
        "迁移报告与当前数据目录或旧 PL schema 不一致"
    );
    let mut discovered = session_database::discover(&data_root)?
        .into_iter()
        .map(|path| Ok(path.strip_prefix(&data_root)?.to_owned()))
        .collect::<Result<Vec<_>>>()?;
    let mut reported: Vec<_> = source
        .sessions
        .iter()
        .map(|entry| entry.database.clone())
        .collect();
    discovered.sort();
    reported.sort();
    ensure!(
        !reported.windows(2).any(|pair| pair[0] == pair[1])
            && discovered
                .iter()
                .all(|path| reported.binary_search(path).is_ok()),
        "迁移报告与产品会话清单不一致"
    );

    let batch_root = data_root
        .join("sessions")
        .join(ACTIVATION_DIR)
        .join(&source_report_sha256);
    let mut plans = Vec::with_capacity(source.sessions.len());
    let mut result = ActivationReport {
        source_report_sha256,
        sessions: Vec::with_capacity(source.sessions.len()),
    };
    // 先检查整批收据和两侧身份。预检失败时尚未交换任何产品目录。
    for entry in &source.sessions {
        let plan = SessionPlan::new(&data_root, &backup_root, &batch_root, entry)?;
        let position = plan
            .verify()
            .await
            .with_context(|| format!("验证切换会话失败：{}", entry.database.display()))?;
        result.sessions.push(ActivationEntry {
            database: entry.database.clone(),
            status: match position {
                Position::Ready => ActivationStatus::Ready,
                Position::Activated => ActivationStatus::Activated,
            },
            retained_source: (position == Position::Activated).then(|| {
                plan.held
                    .strip_prefix(&data_root)
                    .expect("维护路径在数据目录下")
                    .to_owned()
            }),
        });
        plans.push((plan, position));
    }
    save_status(&backup_root, &result)?;
    for (index, (plan, position)) in plans.into_iter().enumerate() {
        let status = match (operation, position) {
            (Operation::Activate, Position::Activated) => {
                plan.sync_exchange()?;
                continue;
            }
            (Operation::Restore, Position::Ready) => continue,
            (Operation::Activate, Position::Ready) => ActivationStatus::Activated,
            (Operation::Restore, Position::Activated) => ActivationStatus::Restored,
        };
        let entry = &mut result.sessions[index];
        plan.switch(position).with_context(|| {
            format!(
                "交换会话 {} 失败，读取 {} 并在停服状态下重试",
                entry.database.display(),
                backup_root.join(ACTIVATION_REPORT).display()
            )
        })?;
        entry.retained_source = (status == ActivationStatus::Activated).then(|| {
            plan.held
                .strip_prefix(&data_root)
                .expect("维护路径在数据目录下")
                .to_owned()
        });
        entry.status = status;
        // 每次交换前已有可独立恢复的目录身份标记，状态报告写入中断可从标记恢复。
        save_status(&backup_root, &result)?;
    }
    Ok(result)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Position {
    Ready,
    Activated,
}

struct SessionPlan<'a> {
    data_root: &'a Path,
    entry: &'a SessionMigrationEntry,
    native: Option<&'a ImportedSession>,
    product: PathBuf,
    candidate: PathBuf,
    held: PathBuf,
}

impl<'a> SessionPlan<'a> {
    fn new(
        data_root: &'a Path,
        backup_root: &Path,
        batch_root: &Path,
        entry: &'a SessionMigrationEntry,
    ) -> Result<Self> {
        let database = data_root.join(&entry.database);
        let id = session_database::owner(&database)?;
        let relative = Path::new("sessions").join(id);
        ensure!(
            entry.database == relative.join("history.sqlite"),
            "非法的会话报告路径"
        );
        let candidate = Path::new("native").join(&relative);
        let after = entry.after.as_ref().context("迁移报告包含未处理会话")?;
        ensure!(
            entry.error.is_none() && entry.source_files.is_some(),
            "迁移收据未完成"
        );
        if entry.before.schema == 0 {
            ensure!(
                after == &entry.before
                    && entry.native.is_none()
                    && entry.canonical.is_none()
                    && entry.backup.is_none()
                    && entry.working_copy.is_none(),
                "空数据库收据不一致"
            );
        } else {
            ensure!(
                matches!(entry.before.schema, 11 | SESSION_SCHEMA_VERSION)
                    && after.schema == SESSION_SCHEMA_VERSION
                    && after.original_tables == entry.before.original_tables
                    && entry.backup.as_ref() == Some(&entry.database)
                    && entry.working_copy.as_ref()
                        == Some(&Path::new("working-copy").join(&entry.database)),
                "旧会话的备份或转换收据不一致"
            );
            let canonical = entry.canonical.as_ref().context("缺少旧会话验证收据")?;
            ensure!(canonical.thread_id == id, "旧会话收据的 Thread 身份不一致");
            let backup = backup_root.join(&entry.database);
            ensure!(
                fs::canonicalize(backup.parent().context("备份缺少目录")?)?
                    == backup.parent().context("备份缺少目录")?,
                "禁止使用符号链接下的备份路径"
            );
            if let Some(native) = &entry.native {
                ensure!(
                    native.directory == candidate
                        && native.files.is_some()
                        && native.receipt.history_head > 0
                        && native.receipt.effect_count > 0,
                    "缺少已验证的旁路输出，请用当前版本重新生成迁移报告"
                );
                native_import::verify_receipt(&native.receipt, canonical, &sha256(&backup)?)?;
            } else {
                ensure!(
                    canonical.effect_count == 0
                        && canonical.pending_input_count == 0
                        && canonical.state_revision.is_none()
                        && canonical.history_fence.is_none()
                        && entry
                            .before
                            .original_tables
                            .iter()
                            .all(|table| table.rows == 0)
                        && after.indexed_tasks == Some(0)
                        && after.indexed_resources == Some(0),
                    "会话只有准备收据，请先运行 migrate 生成旁路输出"
                );
                ensure!(
                    backup.symlink_metadata()?.is_file()
                        && session_database::inspect(&backup)? == entry.before,
                    "空会话的原始备份不一致"
                );
            }
        }
        Ok(Self {
            data_root,
            entry,
            native: entry.native.as_ref(),
            product: data_root.join(&relative),
            candidate: backup_root.join(candidate),
            held: batch_root.join(id).join("held"),
        })
    }

    async fn verify(&self) -> Result<Position> {
        if let Some(native) = self.native {
            ensure!(
                fs::canonicalize(&self.candidate)? == self.candidate,
                "禁止使用符号链接下的旁路路径"
            );
            native_import::verify_candidate(self.data_root, &self.candidate, native).await?;
        }
        let position = self.position()?;
        match position {
            Position::Ready => {
                self.verify_legacy(&self.product)?;
                if self.mark()?.is_some() {
                    self.verify_native_files(&self.held)?;
                }
            }
            Position::Activated => {
                self.verify_legacy(&self.held)?;
                if let Some(native) = self.native {
                    native_import::verify_candidate(self.data_root, &self.product, native).await?;
                } else {
                    self.verify_native_files(&self.product)?;
                }
            }
        }
        Ok(position)
    }

    fn verify_legacy(&self, directory: &Path) -> Result<()> {
        let path = directory.join("history.sqlite");
        let _lease = session_database::try_source_lease(&path)?;
        self.verify_source_files(&path)?;
        ensure!(
            session_database::inspect_for_owner(
                &path,
                session_database::owner(&self.product.join("history.sqlite"))?
            )? == self.entry.before,
            "源数据库摘要已变化：{}",
            path.display()
        );
        Ok(())
    }

    fn verify_source_files(&self, path: &Path) -> Result<()> {
        ensure!(
            self.entry.source_files.as_ref() == Some(&LegacyFiles::read(path)?),
            "源数据库文件身份或摘要已变化：{}",
            path.display()
        );
        Ok(())
    }

    fn verify_native_files(&self, directory: &Path) -> Result<()> {
        if let Some(native) = self.native {
            ensure!(
                native.files.as_ref() == Some(&NativeFiles::read(directory)?),
                "新会话文件身份或摘要已变化：{}",
                directory.display()
            );
        } else {
            directory_identity(directory)?;
            ensure!(
                fs::read_dir(directory)?.next().transpose()?.is_none(),
                "空会话目录已经产生新数据：{}",
                directory.display()
            );
        }
        Ok(())
    }

    fn stage_dir(&self) -> &Path {
        self.held.parent().expect("held 路径有维护父目录")
    }

    fn mark(&self) -> Result<Option<ExchangeMark>> {
        let path = self.stage_dir().join("exchange.json");
        match self.stage_dir().symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
            Ok(metadata) => ensure!(metadata.is_dir(), "会话维护目录不是实际目录"),
        }
        ensure!(
            fs::canonicalize(self.stage_dir())? == self.stage_dir()
                && path.symlink_metadata()?.is_file(),
            "会话维护目录或交换标记身份无效"
        );
        Ok(Some(serde_json::from_slice(&fs::read(path)?)?))
    }

    fn position(&self) -> Result<Position> {
        let Some(mark) = self.mark()? else {
            return Ok(Position::Ready);
        };
        let paths = (
            directory_identity(&self.product)?,
            directory_identity(&self.held)?,
        );
        if paths == (mark.old, mark.new) {
            Ok(Position::Ready)
        } else if paths == (mark.new, mark.old) {
            Ok(Position::Activated)
        } else {
            anyhow::bail!(
                "目录与交换标记不匹配，人工核对 {} 和 {}",
                self.product.display(),
                self.held.display()
            )
        }
    }

    fn switch(&self, position: Position) -> Result<()> {
        ensure!(self.position()? == position, "交换前目录身份发生变化");
        let (old, new) = match position {
            Position::Ready => (&self.product, &self.held),
            Position::Activated => (&self.held, &self.product),
        };
        let legacy_db = old.join("history.sqlite");
        let _lease = session_database::try_source_lease(&legacy_db)?;
        self.verify_source_files(&legacy_db)?;
        if self.mark()?.is_none() {
            self.stage()?;
        }
        self.verify_native_files(new)?;
        File::open(old)?.sync_all()?;
        exchange(&self.product, &self.held)?;
        // 同步两个父目录。任一步中断后，以标记中两侧 inode 的实际位置判断是否交换。
        self.sync_exchange()
    }

    fn sync_exchange(&self) -> Result<()> {
        File::open(self.stage_dir())?.sync_all()?;
        File::open(self.product.parent().context("会话缺少父目录")?)?.sync_all()?;
        Ok(())
    }

    fn stage(&self) -> Result<()> {
        let batch = self.stage_dir().parent().context("维护目录缺少批次目录")?;
        let maintenance = batch.parent().context("缺少维护目录")?;
        for directory in [maintenance, batch] {
            match create_private_dir(directory) {
                Ok(()) => {
                    File::open(directory.parent().context("维护目录缺少父目录")?)?.sync_all()?
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
            directory_identity(directory)?;
        }
        let old = directory_identity(&self.product)?;
        ensure!(
            old.device == directory_identity(batch)?.device,
            "会话目录与维护目录必须位于同一设备"
        );
        let pending = batch.join(format!(".{}.pending", Uuid::new_v4()));
        create_private_dir(&pending)?;
        let held = pending.join("held");
        create_private_dir(&held)?;
        if self.native.is_some() {
            for name in ["current.json", "history.sqlite"] {
                let path = held.join(name);
                fs::copy(self.candidate.join(name), &path)?;
                File::open(path)?.sync_all()?;
            }
        }
        self.verify_native_files(&held)?;
        File::open(&held)?.sync_all()?;
        write_json(
            &pending.join("exchange.json"),
            &ExchangeMark {
                old,
                new: directory_identity(&held)?,
            },
        )?;
        File::open(&pending)?.sync_all()?;
        fs::rename(pending, self.stage_dir())?;
        File::open(batch)?.sync_all()?;
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ExchangeMark {
    old: DirectoryIdentity,
    new: DirectoryIdentity,
}

fn save_status(root: &Path, report: &ActivationReport) -> Result<()> {
    let destination = root.join(ACTIVATION_REPORT);
    let bytes = serde_json::to_vec_pretty(report)?;
    match destination.symlink_metadata() {
        Ok(metadata) => {
            ensure!(metadata.is_file(), "需要常规切换收据");
            if fs::read(&destination)? == bytes {
                return Ok(());
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let pending = root.join(format!(".activation.{}.pending", Uuid::new_v4()));
    write_json(&pending, report)?;
    fs::rename(pending, destination)?;
    File::open(root)?.sync_all()?;
    Ok(())
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let file = OpenOptions::new().write(true).create_new(true).open(path)?;
    serde_json::to_writer_pretty(&file, value)?;
    file.sync_all()?;
    Ok(())
}
