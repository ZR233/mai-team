//! 在宿主保留 PL 捕获的文件句柄，并以 Mai 资源身份发布已确认的输出。

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pl_core::{
    context::ResourceReference,
    thread::cold::{ColdStoreError, OutputStorageFault, StorageFaultKind},
    tool::opaque::ToolError,
};
use pl_remote_helper::CaptureFiles;
use pl_tool::command::{CommandCaptureStream, CommandOutputSnapshot, CommandOutputTarget};
use pl_tool::exec::CommandOutputArchive;
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use crate::thread_resources::MaiResourceStore;
use crate::{Result, RuntimeError};

/// 两路共享同一预算，限制读取归档时的峰值内存和单次捕获的总写入。
pub(super) const CAPTURE_LIMIT_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Default)]
pub(super) struct CommandCaptures {
    sources: Mutex<HashMap<PathBuf, Arc<AsyncMutex<CaptureSource>>>>,
}

#[derive(Debug)]
enum CaptureSource {
    File(File),
    Retained(ResourceReference),
}

impl CommandCaptures {
    pub(super) fn target() -> CommandOutputTarget {
        // 这些键只用于在 PL 收据和宿主句柄表间定位本次调用。产物由 ResourceReference 发布。
        let key = PathBuf::from(format!("mai-command-{}", Uuid::new_v4()));
        CommandOutputTarget::new(key.join("stdout"), "", key.join("stderr"), "")
    }

    pub(super) fn open(&self, target: &CommandOutputTarget) -> Result<CaptureFiles> {
        // tempfile 原子创建独占文件，从不打开已有路径。容器只接触自己的 stdio。
        let stdout = tempfile::tempfile()?;
        let stderr = tempfile::tempfile()?;
        let writers = CaptureFiles {
            stdout: tokio::fs::File::from_std(stdout.try_clone()?),
            stderr: tokio::fs::File::from_std(stderr.try_clone()?),
        };
        let mut sources = self
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let out = target.capture_file();
        let err = target.stream_capture_file(CommandCaptureStream::Stderr);
        if out == err || sources.contains_key(out) || sources.contains_key(err) {
            return Err(RuntimeError::InvalidInput("命令捕获身份已使用".into()));
        }
        sources.insert(
            out.to_owned(),
            Arc::new(AsyncMutex::new(CaptureSource::File(stdout))),
        );
        sources.insert(
            err.to_owned(),
            Arc::new(AsyncMutex::new(CaptureSource::File(stderr))),
        );
        Ok(writers)
    }

    pub(super) fn discard_unpublished(&self, target: &CommandOutputTarget) {
        let mut sources = self
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sources.remove(target.capture_file());
        sources.remove(target.stream_capture_file(CommandCaptureStream::Stderr));
    }

    fn source(&self, key: &Path) -> Result<Arc<AsyncMutex<CaptureSource>>> {
        self.sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .cloned()
            .ok_or_else(|| RuntimeError::InvalidInput("找不到命令捕获句柄".into()))
    }
}

/// 归档器与 PL 命令后端共享本次绑定的捕获句柄。成功后释放临时文件，保留幂等引用。
#[derive(Debug)]
pub(crate) struct MaiCommandArchive {
    captures: Arc<CommandCaptures>,
    store: MaiResourceStore,
}

impl MaiCommandArchive {
    pub(super) fn new(captures: Arc<CommandCaptures>, store: MaiResourceStore) -> Self {
        Self { captures, store }
    }
}

impl CommandOutputArchive for MaiCommandArchive {
    async fn retain(
        &self,
        _thread_id: &str,
        snapshot: &CommandOutputSnapshot,
        stream: CommandCaptureStream,
    ) -> std::result::Result<ResourceReference, ToolError> {
        let key = match stream {
            CommandCaptureStream::Stdout => &snapshot.capture_file,
            CommandCaptureStream::Stderr => &snapshot.stderr_capture_file,
        };
        let expected = snapshot
            .confirmed_bytes(stream)
            .filter(|bytes| *bytes <= CAPTURE_LIMIT_BYTES)
            .ok_or_else(|| {
                ToolError::new(RuntimeError::InvalidInput(
                    "命令输出没有合法的确认字节数".into(),
                ))
            })?;
        let source = self.captures.source(key).map_err(ToolError::new)?;
        let source = source.lock_owned().await;
        let mut file = match &*source {
            CaptureSource::File(file) => file.try_clone().map_err(storage_error)?,
            CaptureSource::Retained(reference) if reference.byte_len() == expected => {
                return Ok(reference.clone());
            }
            CaptureSource::Retained(_) => {
                return Err(ToolError::new(RuntimeError::InvalidInput(
                    "命令输出收据与已归档字节数不符".into(),
                )));
            }
        };
        // 即使归档 future 被取消，阻塞读结束前也继续持锁，保护同一 inode 的共享文件位置。
        let (mut source, bytes) = tokio::task::spawn_blocking(move || {
            let bytes = read_capture(&mut file, expected);
            (source, bytes)
        })
        .await
        .map_err(ToolError::new)?;
        let reference = self
            .store
            .retain_bytes(bytes.map_err(storage_error)?, "application/octet-stream")
            .await
            .map_err(|error| error.tool_error())?;
        *source = CaptureSource::Retained(reference.clone());
        Ok(reference)
    }
}

fn read_capture(file: &mut File, expected: u64) -> std::io::Result<Arc<[u8]>> {
    // 归档与写入持有同一 inode。位置复位后只读取 PL 已确认的长度，再读一字节核对边界。
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::with_capacity(expected as usize);
    file.take(expected + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != expected {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "命令捕获与 PL 确认的长度不符",
        ));
    }
    Ok(Arc::from(bytes))
}

fn storage_error(source: std::io::Error) -> ToolError {
    ToolError::new(OutputStorageFault::new(
        StorageFaultKind::BlobFailed,
        Arc::new(ColdStoreError {
            source: Box::new(source),
        }),
    ))
}
