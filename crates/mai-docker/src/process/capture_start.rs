//! 物理启动前只回收本次实际创建的文件；不触及既有捕获。

use std::{io, path::PathBuf};

use pl_tool::command::{CommandCaptureStream, CommandOutputTarget};
use tokio::fs::{File, OpenOptions};

pub(super) struct CaptureStartup {
    paths: Vec<PathBuf>,
    directory: Option<PathBuf>,
    armed: bool,
}

impl CaptureStartup {
    pub(super) fn new() -> Self {
        Self {
            paths: Vec::with_capacity(2),
            directory: None,
            armed: true,
        }
    }

    pub(super) async fn open(&mut self, target: &CommandOutputTarget) -> io::Result<(File, File)> {
        let stdout = target.stream_capture_file(CommandCaptureStream::Stdout);
        let stderr = target.stream_capture_file(CommandCaptureStream::Stderr);
        if let Some(directory) = stdout
            .parent()
            .filter(|directory| !directory.as_os_str().is_empty())
            && stderr.parent() == Some(directory)
        {
            match tokio::fs::create_dir(directory).await {
                Ok(()) => self.directory = Some(directory.to_owned()),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        let mut open = OpenOptions::new();
        open.create_new(true).write(true);
        let out = open.open(stdout).await?;
        self.paths.push(stdout.to_owned());
        let err = open.open(stderr).await?;
        self.paths.push(stderr.to_owned());
        Ok((out, err))
    }

    pub(super) fn spawned(mut self) {
        self.armed = false;
    }
}

impl Drop for CaptureStartup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        for file in &self.paths {
            if let Err(error) = std::fs::remove_file(file)
                && error.kind() != io::ErrorKind::NotFound
            {
                tracing::warn!(?file, %error, "清理未启动的命令捕获失败");
            }
        }
        if let Some(directory) = &self.directory
            && let Err(error) = std::fs::remove_dir(directory)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(?directory, %error, "清理未启动的命令捕获目录失败");
        }
    }
}
