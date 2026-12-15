//! 从标准输入检查单个 Current。只报告恢复能力，不打印会话内容或续跑凭据。
use std::io::Read;

use any_agent::AgentState;
use mai_sessions::SavedRecovery;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let id: uuid::Uuid = std::env::args().nth(1).ok_or("缺少会话 ID")?.parse()?;
    let mut bytes = Vec::new();
    std::io::stdin().read_to_end(&mut bytes)?;
    let current = AgentState::from_json(&bytes, &id.to_string())
        .map_err(|_| "SDK 无法读取该会话快照")?
        .into_current();
    let recovery = SavedRecovery::from_current(&current);
    println!(
        "phase={:?} recovery={} interrupted={}",
        current.state.execution.as_ref().map(|exec| &exec.phase),
        recovery.is_some(),
        recovery.is_some_and(|point| point.interrupted_execution),
    );
    Ok(())
}
