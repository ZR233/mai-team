//! 账本接续回执和流式文件身份；不保存账本内容。
use std::{
    fs::{File, Metadata},
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use rustix::fs::{Mode, OFlags, open};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Result, ensure};

pub(super) const RECEIPT_VERSION: u32 = 1;

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Direction {
    Forward,
    Restore,
}

/// 单次接续的可序列化回执；只包含路径、身份和摘要。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BillingHandoff {
    pub(super) version: u32,
    pub(super) direction: Direction,
    pub(super) data_dir: PathBuf,
    pub(super) outcome: Outcome,
}

impl BillingHandoff {
    /// 改名已发生但持久化未确认时，调用方仍应先保存回执再报错。
    pub fn directory_sync_failed(&self) -> bool {
        matches!(
            self.outcome,
            Outcome::Moved {
                directory_synced: false,
                ..
            }
        )
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Outcome {
    NoChange,
    Moved {
        from: PathBuf,
        to: PathBuf,
        identity: Identity,
        directory_synced: bool,
    },
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Identity {
    device: u64,
    inode: u64,
    length: u64,
    sha256: String,
}

pub(super) struct Snapshot {
    pub(super) identity: Identity,
    metadata: Metadata,
}

impl Snapshot {
    pub(super) fn read(path: &Path) -> Result<Self> {
        let fd = open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io::Error::from)?;
        let mut file = File::from(fd);
        let metadata = file.metadata()?;
        ensure(metadata.is_file(), "账本必须是普通文件")?;
        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut length = 0u64;
        loop {
            let size = file.read(&mut buffer)?;
            if size == 0 {
                break;
            }
            hasher.update(&buffer[..size]);
            length += size as u64;
        }
        let snapshot = Self {
            identity: Identity {
                device: metadata.dev(),
                inode: metadata.ino(),
                length,
                sha256: format!("{:x}", hasher.finalize()),
            },
            metadata,
        };
        snapshot.require_same_file(&file.metadata()?)?;
        Ok(snapshot)
    }

    pub(super) fn require_same_file(&self, now: &Metadata) -> Result<()> {
        let before = &self.metadata;
        ensure(
            now.is_file()
                && now.dev() == self.identity.device
                && now.ino() == self.identity.inode
                && now.len() == self.identity.length
                && before.len() == now.len()
                && (before.mtime(), before.mtime_nsec()) == (now.mtime(), now.mtime_nsec())
                && (before.ctime(), before.ctime_nsec()) == (now.ctime(), now.ctime_nsec()),
            "账本文件在预检期间发生变化",
        )
    }
}
