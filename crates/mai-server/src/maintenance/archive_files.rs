//! 冻结源目录清单、私有复制与归档保护；不跟随链接或访问目录外资源。

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// 原始文件的内容和权限事实；目录也入册，保留空目录。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArchiveFile {
    pub path: PathBuf,
    pub directory: bool,
    pub bytes: u64,
    pub sha256: String,
    pub mode: u32,
}

pub(super) fn inventory(root: &Path) -> Result<Vec<ArchiveFile>> {
    fn visit(root: &Path, directory: &Path, entries: &mut Vec<ArchiveFile>) -> Result<()> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            ensure!(
                metadata.is_dir() || metadata.is_file(),
                "不支持链接或特殊文件，源保持原样：{}",
                path.display()
            );
            let directory = metadata.is_dir();
            entries.push(ArchiveFile {
                path: path.strip_prefix(root)?.to_owned(),
                directory,
                bytes: if directory { 0 } else { metadata.len() },
                sha256: if directory {
                    String::new()
                } else {
                    digest(&path)?
                },
                mode: mode(&metadata),
            });
            if directory {
                visit(root, &path, entries)?;
            }
        }
        Ok(())
    }
    let mut entries = Vec::new();
    visit(root, root, &mut entries)?;
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(entries)
}

pub(super) fn digest(path: &Path) -> Result<String> {
    let mut reader = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut bytes = [0_u8; 65536];
    loop {
        let count = reader.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        hash.update(&bytes[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub(super) fn copy_tree(source: &Path, destination: &Path, entries: &[ArchiveFile]) -> Result<()> {
    private_directory(destination)?;
    for entry in entries {
        let target = destination.join(&entry.path);
        if entry.directory {
            private_directory(&target)?;
        } else {
            copy_file(&source.join(&entry.path), &target)?;
            ensure!(digest(&target)? == entry.sha256, "复制时源发生变化");
        }
    }
    Ok(())
}

pub(super) fn copy_file(source: &Path, target: &Path) -> Result<()> {
    let mut output = private_file(target)?;
    std::io::copy(&mut fs::File::open(source)?, &mut output)?;
    output.sync_all()?;
    Ok(())
}

pub(super) fn private_directory(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    Ok(())
}

pub(super) fn private_file(path: &Path) -> Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}

pub(super) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut file = private_file(path)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}

pub(super) fn sync_tree(root: &Path) -> Result<()> {
    let entries = inventory(root)?;
    for entry in entries.iter().rev() {
        fs::File::open(root.join(&entry.path))?.sync_all()?;
    }
    fs::File::open(root)?.sync_all()?;
    Ok(())
}

pub(super) fn protect_archive(root: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for entry in inventory(root)?.iter().rev() {
            fs::set_permissions(
                root.join(&entry.path),
                fs::Permissions::from_mode(if entry.directory { 0o500 } else { 0o400 }),
            )?;
        }
        fs::set_permissions(root, fs::Permissions::from_mode(0o500))?;
    }
    Ok(())
}

#[cfg(unix)]
fn mode(metadata: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
fn mode(metadata: &fs::Metadata) -> u32 {
    u32::from(metadata.permissions().readonly())
}
