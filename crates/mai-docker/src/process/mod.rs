//! Docker 物理命令执行；模型进程身份及调度由 Anywork 管理。
mod capture_start;
pub(crate) mod driver;
mod handshake;
mod internal;
mod managed;

pub use managed::DockerCommand;

// 并行测试可能 fork 后暂时继承另一个夹具写入中的脚本 fd。仅对系统明确拒绝启动
// 的 ETXTBSY 有界重试；生产直接调用 Tokio，不重试命令。
pub(crate) fn spawn(
    command: &mut tokio::process::Command,
) -> std::io::Result<tokio::process::Child> {
    #[cfg(test)]
    for _ in 0..5 {
        match command.spawn() {
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            result => return result,
        }
    }
    command.spawn()
}

pub(crate) async fn output(
    command: &mut tokio::process::Command,
) -> std::io::Result<std::process::Output> {
    #[cfg(test)]
    for _ in 0..5 {
        match command.output().await {
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            result => return result,
        }
    }
    command.output().await
}
