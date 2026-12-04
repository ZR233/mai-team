//! 命令 raw 捕获、CAS 移交与可重启回收。回执只由宿主写入，不能由 PID 或模型提供。

use std::{io, path::Path};

use any_agent::{
    context::{ResourceReader, ResourceReference},
    thread::cold::{ColdStoreError, OutputStorageFault, StorageFaultKind},
    tool::opaque::ToolError,
};
use mai_references::AgentEnvironmentLease;
use pl_tool::command::{
    CommandCapturePage, CommandCaptureStream, CommandOutputSnapshot, CommandOutputTarget,
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    sync::RwLock,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{AgentRuntime, Result, thread_resources::MaiResourceStore};

// 只锁住读取和切换回执的临界区；多个活跃 read 和归档复制可并行。
// 读持锁到分页结束，写必须排空读租约才移除 raw 路径。
static HANDOFF: RwLock<()> = RwLock::const_new(());

pub(super) async fn prepare(
    runtime: &AgentRuntime,
    lease: &AgentEnvironmentLease,
) -> Result<CommandOutputTarget> {
    let agents = runtime
        .artifact_files_root
        .join("command-capture")
        .join(lease.agent_id().to_string());
    tokio::fs::create_dir_all(&agents).await?;
    let dir = agents.join(Uuid::new_v4().to_string());
    // 叶目录由已受理的物理启动创建；未进入 spawn 或启动失败时不会积累空目录。
    Ok(CommandOutputTarget::new(
        dir.join("stdout"),
        "",
        dir.join("stderr"),
        "",
    ))
}

#[derive(Default, Serialize, Deserialize)]
struct CaptureReceipt {
    stdout: Option<ResourceReference>,
    stderr: Option<ResourceReference>,
}

impl CaptureReceipt {
    fn get(&self, stream: CommandCaptureStream) -> &Option<ResourceReference> {
        match stream {
            CommandCaptureStream::Stdout => &self.stdout,
            CommandCaptureStream::Stderr => &self.stderr,
        }
    }

    fn insert(&mut self, stream: CommandCaptureStream, reference: ResourceReference) {
        match stream {
            CommandCaptureStream::Stdout => self.stdout = Some(reference),
            CommandCaptureStream::Stderr => self.stderr = Some(reference),
        }
    }

    fn complete(&self) -> bool {
        self.stdout.is_some() && self.stderr.is_some()
    }
}

fn capture_directory(source: &Path) -> io::Result<&Path> {
    let dir = source
        .parent()
        .ok_or_else(|| io::Error::other("捕获路径没有父目录"))?;
    if !dir
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| Uuid::parse_str(name).is_ok())
    {
        return Err(io::Error::other("捕获目录没有宿主分配的身份"));
    }
    Ok(dir)
}

async fn receipt(dir: &Path) -> io::Result<CaptureReceipt> {
    match tokio::fs::read(dir.with_extension("json")).await {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(CaptureReceipt::default()),
        Err(error) => Err(error),
    }
}

async fn publish_receipt(dir: &Path, receipt: CaptureReceipt) -> io::Result<()> {
    let path = dir.with_extension("json");
    let parent = dir
        .parent()
        .ok_or_else(|| io::Error::other("捕获收据缺少目录"))?
        .to_owned();
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut temp = tempfile::NamedTempFile::new_in(&parent)?;
        temp.write_all(&serde_json::to_vec(&receipt)?)?;
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|error| error.error)?;
        #[cfg(unix)]
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    })
    .await?
}

async fn remove_raw(dir: &Path) -> io::Result<()> {
    for file in ["stdout", "stderr"] {
        match tokio::fs::remove_file(dir.join(file)).await {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    match tokio::fs::remove_dir(dir).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// 启动只回收已经核对两份 CAS 的残留。失败或未知归档的 raw 保留用于诊断，
/// 不因重启把它当作成功。目录层级和身份由宿主校验。
pub(crate) async fn sweep_archived_raw(root: &Path) -> io::Result<()> {
    let mut agents = match tokio::fs::read_dir(root.join("command-capture")).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let store = MaiResourceStore::new(crate::thread_resources::thread_resources_root(root));
    while let Some(agent) = agents.next_entry().await? {
        if !agent.file_type().await?.is_dir()
            || Uuid::parse_str(&agent.file_name().to_string_lossy()).is_err()
        {
            continue;
        }
        let mut captures = tokio::fs::read_dir(agent.path()).await?;
        while let Some(entry) = captures.next_entry().await? {
            if !entry.file_type().await?.is_dir()
                || Uuid::parse_str(&entry.file_name().to_string_lossy()).is_err()
            {
                continue;
            }
            let _exclusive = HANDOFF.write().await;
            let dir = entry.path();
            let Ok(saved) = receipt(&dir).await else {
                continue;
            };
            if let (Some(stdout), Some(stderr)) = (saved.stdout, saved.stderr) {
                if store.read(stdout, CancellationToken::new()).await.is_ok()
                    && store.read(stderr, CancellationToken::new()).await.is_ok()
                {
                    remove_raw(&dir).await?;
                }
            } else {
                // 兼容旧版仅创建目录但未启动的残留；非空目录一律保留。
                let _ = tokio::fs::remove_dir(&dir).await;
            }
        }
    }
    Ok(())
}

pub(super) async fn read_page(
    store: &MaiResourceStore,
    source: &Path,
    stream: CommandCaptureStream,
    cursor: u64,
    limit: usize,
) -> io::Result<CommandCapturePage> {
    let _reader = HANDOFF.read().await;
    let mut file = match tokio::fs::File::open(source).await {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let saved = receipt(capture_directory(source)?).await?;
            let reference = saved.get(stream).clone().ok_or(error)?;
            // SDK 尚未发布终态时，已归档的流也继续支持 proc.read。
            let bytes = store
                .read(reference, CancellationToken::new())
                .await
                .map_err(io::Error::other)?;
            let start = (cursor.min(bytes.len() as u64)) as usize;
            let end = start.saturating_add(limit).min(bytes.len());
            return Ok(CommandCapturePage {
                bytes: bytes[start..end].to_vec(),
                available_bytes: bytes.len() as u64,
            });
        }
        Err(error) => return Err(error),
    };
    let available_bytes = file.metadata().await?.len();
    let cursor = cursor.min(available_bytes);
    file.seek(io::SeekFrom::Start(cursor)).await?;
    let mut bytes = Vec::new();
    file.take((limit as u64).min(available_bytes - cursor))
        .read_to_end(&mut bytes)
        .await?;
    Ok(CommandCapturePage {
        bytes,
        available_bytes,
    })
}

async fn retain_stream(
    store: &MaiResourceStore,
    source: &Path,
    stream: CommandCaptureStream,
    confirmed_bytes: u64,
) -> std::result::Result<ResourceReference, ToolError> {
    let dir = capture_directory(source).map_err(storage_fault)?;
    let reader = HANDOFF.read().await;
    if let Some(reference) = receipt(dir)
        .await
        .map_err(storage_fault)?
        .get(stream)
        .clone()
    {
        if reference.byte_len() != confirmed_bytes {
            return Err(ToolError::new(io::Error::other("捕获回执与确认长度不一致")));
        }
        // 已写过回执的重试可以脱离 raw 文件；校验 CAS 才重新交付。
        store
            .read(reference.clone(), CancellationToken::new())
            .await
            .map_err(storage_fault)?;
        return Ok(reference);
    }
    let length = tokio::fs::metadata(source)
        .await
        .map_err(storage_fault)?
        .len();
    if length != confirmed_bytes {
        return Err(ToolError::new(io::Error::new(
            io::ErrorKind::InvalidData,
            "捕获文件长度与确认前缀不一致，拒绝归档未确认字节",
        )));
    }
    let reference = store
        .retain_command_capture(source)
        .await
        .map_err(|error| error.tool_error())?;
    drop(reader);
    let _reclaimer = HANDOFF.write().await;
    let mut saved = receipt(dir).await.map_err(storage_fault)?;
    saved.insert(stream, reference.clone());
    let complete = saved.complete();
    publish_receipt(dir, saved).await.map_err(storage_fault)?;
    if complete && let Err(error) = remove_raw(dir).await {
        // 有耐久 CAS 和回执，扫尾失败不会使归档回执失效，下次启动可重试回收。
        tracing::warn!(?dir, %error, "已归档命令的 raw 捕获等待扫尾");
    }
    Ok(reference)
}

fn storage_fault(error: impl std::error::Error + Send + Sync + 'static) -> ToolError {
    ToolError::new(OutputStorageFault::new(
        StorageFaultKind::BlobFailed,
        std::sync::Arc::new(ColdStoreError {
            source: Box::new(error),
        }),
    ))
}

impl pl_tool::exec::CommandOutputArchive for MaiResourceStore {
    async fn retain(
        &self,
        _: &str,
        snapshot: &CommandOutputSnapshot,
        stream: CommandCaptureStream,
    ) -> std::result::Result<ResourceReference, ToolError> {
        let source = match stream {
            CommandCaptureStream::Stdout => &snapshot.capture_file,
            CommandCaptureStream::Stderr => &snapshot.stderr_capture_file,
        };
        let bytes = snapshot
            .confirmed_bytes(stream)
            .ok_or_else(|| ToolError::new(io::Error::other("捕获流没有确认长度")))?;
        retain_stream(self, source, stream, bytes).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[tokio::test]
    async fn raw_capture_is_removed_only_after_both_streams_are_archived() {
        let root = tempfile::tempdir().unwrap();
        let base = root
            .path()
            .join("command-capture")
            .join(Uuid::new_v4().to_string());
        let dir = base.join(Uuid::new_v4().to_string());
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let stdout = dir.join("stdout");
        let stderr = dir.join("stderr");
        tokio::fs::write(&stdout, b"stdout").await.unwrap();
        tokio::fs::write(&stderr, b"err").await.unwrap();
        let store =
            MaiResourceStore::new(crate::thread_resources::thread_resources_root(root.path()));
        let out = retain_stream(&store, &stdout, CommandCaptureStream::Stdout, 6)
            .await
            .unwrap();
        assert!(dir.exists());
        assert!(
            retain_stream(&store, &stderr, CommandCaptureStream::Stderr, 2)
                .await
                .is_err()
        );
        assert!(dir.exists());
        retain_stream(&store, &stderr, CommandCaptureStream::Stderr, 3)
            .await
            .unwrap();
        assert!(!dir.exists());

        let page = read_page(&store, &stdout, CommandCaptureStream::Stdout, 1, 3)
            .await
            .unwrap();
        assert_eq!((page.available_bytes, page.bytes), (6, b"tdo".to_vec()));
        assert_eq!(
            retain_stream(&store, &stdout, CommandCaptureStream::Stdout, 6)
                .await
                .unwrap(),
            out
        );

        // 模拟两份回执已落盘、尚未来得及删 raw 就重启。
        tokio::fs::create_dir(&dir).await.unwrap();
        tokio::fs::write(&stdout, b"stdout").await.unwrap();
        let unknown = base.join(Uuid::new_v4().to_string());
        tokio::fs::create_dir(&unknown).await.unwrap();
        tokio::fs::write(unknown.join("stdout"), b"uncommitted")
            .await
            .unwrap();
        sweep_archived_raw(root.path()).await.unwrap();
        assert!(!dir.exists());
        assert!(unknown.join("stdout").is_file());
    }
}
