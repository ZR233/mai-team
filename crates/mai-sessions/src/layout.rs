//! 新布局和磁盘格式边界。只有本布局下的固定路径可用于在线访问。

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    time::Duration,
};

use rusqlite::{Connection, OpenFlags};
use uuid::Uuid as AgentId;

use crate::{Result, SESSION_API_VERSION, SessionStoreError};

pub(super) const LAYOUT: &str = "any-agent-v1";

#[derive(Debug, Clone)]
pub(super) struct Paths {
    pub id: AgentId,
    pub layout: PathBuf,
    pub billing_writer: std::sync::Arc<crate::billing::LedgerWriter>,
}

impl Paths {
    pub fn agent(&self) -> PathBuf {
        self.layout.join("agents").join(self.id.to_string())
    }

    pub fn current(&self) -> PathBuf {
        self.agent().join("current-v4.json")
    }

    pub fn archive(&self) -> PathBuf {
        self.agent().join("archive-v2.sqlite3")
    }

    /// 旧格式只能由显式离线维护处理，不能被当作新建会话。
    pub fn reject_legacy(&self) -> Result<()> {
        reject_legacy_ledger(&self.layout)?;
        for name in [
            "current-v1.json",
            "current-v2.json",
            "current-v3.json",
            "archive-v1.sqlite3",
        ] {
            let path = self.agent().join(name);
            match fs::symlink_metadata(&path) {
                Ok(_) => {
                    return Err(SessionStoreError::Invalid(format!(
                        "{} 需要显式 v3→v4 离线维护；原始记录未修改",
                        path.display()
                    )));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    pub fn ledger(&self) -> PathBuf {
        self.layout.join(BILLING_FILE)
    }

    pub fn check_agent_dir(&self) -> Result<bool> {
        Ok(directory_exists(&self.layout)?
            && directory_exists(&self.layout.join("agents"))?
            && directory_exists(&self.agent())?)
    }

    pub fn writer(&self) -> Result<File> {
        self.reject_legacy()?;
        fs::create_dir_all(
            self.layout
                .parent()
                .expect("layout is below configured root"),
        )?;
        ensure_directory(&self.layout)?;
        let lock = self.exclusive_lock("writer")?;
        ensure_directory(&self.layout.join("agents"))?;
        ensure_directory(&self.agent())?;
        Ok(lock)
    }

    pub fn reader(&self) -> Result<Option<File>> {
        self.reject_legacy()?;
        if !self.check_agent_dir()? {
            return Ok(None);
        }
        let lock = self.shared_lock_file("access")?;
        match lock.try_lock_shared() {
            Ok(()) => Ok(Some(lock)),
            Err(TryLockError::WouldBlock) => Err(SessionStoreError::Busy(self.id)),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    pub fn delete(&self, scope: crate::SessionRemoval) -> Result<bool> {
        let exists = self.check_agent_dir()?;
        if !exists
            && (scope == crate::SessionRemoval::ArchivedExecution
                || !regular_file_exists(&self.ledger())?)
        {
            return Ok(false);
        }
        let _writer = self.exclusive_lock("writer")?;
        let _readers = self.exclusive_lock("access")?;
        if scope == crate::SessionRemoval::ExpiredSession {
            crate::billing::expire(self)?;
        }
        if !exists {
            return Ok(false);
        }
        match fs::remove_dir_all(self.agent()) {
            Ok(()) => {
                sync_directory(&self.layout.join("agents"))?;
                Ok(true)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    fn exclusive_lock(&self, purpose: &str) -> Result<File> {
        let lock = self.shared_lock_file(purpose)?;
        match lock.try_lock() {
            Ok(()) => Ok(lock),
            Err(TryLockError::WouldBlock) => Err(SessionStoreError::Busy(self.id)),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    fn shared_lock_file(&self, purpose: &str) -> Result<File> {
        let locks = self.layout.join("locks");
        ensure_directory(&locks)?;
        // 锁文件不随 Agent 目录删除，所有进程始终争用相同的 inode。
        let path = locks.join(format!("{}.{purpose}.lock", self.id));
        regular_file_exists(&path)?;
        Ok(OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?)
    }
}

pub(super) const BILLING_FILE: &str = "billing-v2.sqlite3";
pub(super) const LEGACY_BILLING_FILE: &str = "billing-v1.sqlite3";

pub(super) fn reject_legacy_ledger(layout: &Path) -> Result<()> {
    match fs::symlink_metadata(layout.join(LEGACY_BILLING_FILE)) {
        Ok(_) => Err(SessionStoreError::Invalid(
            "旧计费库需要显式 v3→v4 离线维护".into(),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn regular_file_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(SessionStoreError::Invalid(format!(
            "{} 不是普通文件",
            path.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn directory_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(SessionStoreError::Invalid(format!(
            "{} 不是普通目录",
            path.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn ensure_directory(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => sync_directory(path.parent().expect("子目录有父目录")),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            directory_exists(path)?;
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

pub(super) fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(super) fn sqlite_cursor(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| SessionStoreError::Invalid("游标超出 SQLite 整数范围".into()))
}

pub(super) fn read_cursor(value: i64) -> Result<u64> {
    u64::try_from(value).map_err(|_| SessionStoreError::Invalid("归档游标为负数".into()))
}

#[derive(Clone, Copy)]
pub(super) struct SqliteFormat {
    pub application_id: u32,
    pub schema: &'static str,
}

impl SqliteFormat {
    pub fn read(self, path: &Path) -> Result<Option<Connection>> {
        if !regular_file_exists(path)? {
            return Ok(None);
        }
        let db = self.connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        self.validate(&db, path)?;
        Ok(Some(db))
    }

    pub fn write(self, path: &Path) -> Result<Connection> {
        let db = self.connect(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        self.validate(&db, path)?;
        db.pragma_update(None, "synchronous", "FULL")?;
        Ok(db)
    }

    pub fn create(self, path: &Path) -> Result<Connection> {
        if regular_file_exists(path)? {
            return self.write(path);
        }
        // 在同目录初始化后原子发布，避免冷读或崩溃看到尚未初始化的空库。
        let parent = path.parent().expect("数据库位于布局内");
        let temp = tempfile::Builder::new()
            .prefix(".sqlite-")
            .tempfile_in(parent)?;
        {
            let mut db = self.connect(temp.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            db.pragma_update(None, "journal_mode", "WAL")?;
            db.pragma_update(None, "synchronous", "FULL")?;
            let tx = db.transaction()?;
            tx.execute_batch(self.schema)?;
            tx.pragma_update(None, "application_id", self.application_id)?;
            tx.pragma_update(None, "user_version", SESSION_API_VERSION)?;
            tx.commit()?;
        }
        temp.as_file().sync_all()?;
        match temp.persist_noclobber(path) {
            Ok(_) => sync_directory(parent)?,
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.error.into()),
        }
        self.write(path)
    }

    fn connect(self, path: &Path, mode: OpenFlags) -> Result<Connection> {
        let db = Connection::open_with_flags(path, mode | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        db.busy_timeout(Duration::from_millis(250))?;
        Ok(db)
    }

    fn validate(self, db: &Connection, path: &Path) -> Result<()> {
        let id: u32 = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: u32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if (id, version) != (self.application_id, SESSION_API_VERSION) {
            return Err(SessionStoreError::Invalid(format!(
                "{} 的应用或格式版本不匹配",
                path.display()
            )));
        }
        Ok(())
    }
}
