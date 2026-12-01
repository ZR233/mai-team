//! 离线切换所用的文件摘要和目录身份。

use std::{
    fs::{self, File},
    io,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LegacyFiles {
    directory: DirectoryIdentity,
    sqlite_sha256: String,
    wal_sha256: Option<String>,
}

impl LegacyFiles {
    pub(super) fn read(database: &Path) -> Result<Self> {
        let directory = directory_identity(database.parent().context("旧库缺少目录")?)?;
        Ok(Self {
            directory,
            sqlite_sha256: sha256(database)?,
            wal_sha256: wal_hash(database)?,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeFiles {
    current_sha256: String,
    history_sha256: String,
}

impl NativeFiles {
    pub(super) fn read(directory: &Path) -> Result<Self> {
        ensure!(
            directory.symlink_metadata()?.is_dir(),
            "需要真实的新会话目录：{}",
            directory.display()
        );
        let history = directory.join("history.sqlite");
        ensure!(
            wal_hash(&history)?.is_none(),
            "新会话 History 仍有未合入的 WAL：{}",
            history.display()
        );
        for member in fs::read_dir(directory)? {
            let member = member?;
            let name = member.file_name();
            ensure!(
                member.file_type()?.is_file()
                    && matches!(
                        name.to_str(),
                        Some(
                            "current.json"
                                | "history.sqlite"
                                | "history.sqlite-wal"
                                | "history.sqlite-shm"
                                | "history.sqlite.writer.lock"
                        )
                    ),
                "新会话目录有未验证的文件：{}",
                member.path().display()
            );
        }
        Ok(Self {
            current_sha256: sha256(&directory.join("current.json"))?,
            history_sha256: sha256(&history)?,
        })
    }
}

pub(super) fn sha256(path: &Path) -> Result<String> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "需要常规文件：{}",
        path.display()
    );
    let mut digest = Sha256::new();
    io::copy(&mut File::open(path)?, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

fn wal_hash(database: &Path) -> Result<Option<String>> {
    let wal = database.with_extension("sqlite-wal");
    match wal.symlink_metadata() {
        Ok(metadata) => {
            ensure!(metadata.is_file(), "WAL 必须是常规文件：{}", wal.display());
            if metadata.len() == 0 {
                Ok(None)
            } else {
                Ok(Some(sha256(&wal)?))
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct DirectoryIdentity {
    pub(super) device: u64,
    pub(super) inode: u64,
}

pub(super) fn directory_identity(path: &Path) -> Result<DirectoryIdentity> {
    let metadata = path
        .symlink_metadata()
        .with_context(|| format!("读取目录身份：{}", path.display()))?;
    ensure!(metadata.is_dir(), "需要真实目录：{}", path.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(DirectoryIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
    #[cfg(not(unix))]
    anyhow::bail!("当前平台不支持离线目录身份验证")
}

pub(super) fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(super) fn exchange(left: &Path, right: &Path) -> io::Result<()> {
    use std::{
        ffi::{CString, c_char, c_int, c_uint},
        os::unix::ffi::OsStrExt,
    };
    unsafe extern "C" {
        fn renameat2(
            old_dir: c_int,
            old: *const c_char,
            new_dir: c_int,
            new: *const c_char,
            flags: c_uint,
        ) -> c_int;
    }
    const AT_FDCWD: c_int = -100;
    const RENAME_EXCHANGE: c_uint = 2;
    let left = CString::new(left.as_os_str().as_bytes())?;
    let right = CString::new(right.as_os_str().as_bytes())?;
    // 两个绝对路径指针在同步调用期间有效。失败时内核保留两个目录原位。
    if unsafe {
        renameat2(
            AT_FDCWD,
            left.as_ptr(),
            AT_FDCWD,
            right.as_ptr(),
            RENAME_EXCHANGE,
        )
    } == 0
    {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(super) fn exchange(_left: &Path, _right: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "当前平台不支持原子目录交换",
    ))
}
