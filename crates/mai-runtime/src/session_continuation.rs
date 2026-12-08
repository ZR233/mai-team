//! 启动后的会话接续：把保存态恢复点翻译成一次幂等的 SDK 续跑或待执行输入驱动。
//!
//! 装配、租约与写端安装由 [`crate::runtime_sdk`] 负责；本模块只决定“这个会话该不该继续”，
//! 并保证重复启动不产生第二个逻辑恢复操作。任何失败都保持持久暂停，等下次启动或用户处理。

use super::*;
use any_agent::thread::{ContinuationRead, ContinuationReason, ResumeRequest};
use mai_sessions::SavedRecovery;

/// 只有 SDK 明确记录的停服中断才自动续跑；用户停止、步数上限与失败保持原状。
fn resumable(recovery: &SavedRecovery) -> bool {
    matches!(
        recovery.reason,
        ContinuationReason::HostShutdown | ContinuationReason::ProcessInterrupted
    )
}

/// 操作身份由业务 Agent 身份与 SDK 恢复点稳定派生，重复启动得到同一请求。
fn resume_request(agent_id: AgentId, recovery: &SavedRecovery) -> ResumeRequest {
    ResumeRequest {
        operation_id: format!("mai-resume:{agent_id}:{}", recovery.token),
        expected_continuation_token: recovery.token.clone(),
        request_digest: Some(format!("{agent_id}|{}|{}", recovery.token, recovery.saved_epoch)),
    }
}

impl AgentRuntime {
    /// 接回持久写端并发布 owner 之后调用：继续被停服打断的 execution 或驱动待执行输入。
    ///
    /// 恢复态里 Current 的恢复点会被 SDK 刷新为新身份，因此这里只用保存态 token 与保存代走
    /// `resume_from_checkpoint`，由 SDK 判断是否属于同一次恢复并回放已有回执。
    pub(crate) async fn continue_saved_session(&self, agent_id: AgentId, resident: &agent_registry::ResidentAgent, recovery: Option<SavedRecovery>) {
        let Some(recovery) = recovery else {
            return;
        };
        if !resumable(&recovery) {
            tracing::debug!(%agent_id, reason = ?recovery.reason, "保存态不满足自动续跑政策，保持暂停");
            return;
        }
        let driver = resident.input_driver.clone();
        if !recovery.interrupted_execution {
            // 只有已准入、尚未处理的输入：驱动既有输入，不制造新的续跑操作。
            match resident.handle.drive_pending(driver).await {
                Ok(()) => tracing::info!(%agent_id, "已驱动停服前准入的待执行输入"),
                Err(error) => {
                    tracing::warn!(%agent_id, %error, "待执行输入未被驱动，保持可恢复暂停")
                }
            }
            return;
        }
        let request = resume_request(agent_id, &recovery);
        match resident.handle.read_resume(request.clone()).await {
            Ok(ContinuationRead::Known(operation)) => {
                tracing::info!(%agent_id, turn_id = %operation.turn_id, "续跑已受理，复用原回执");
                return;
            }
            Ok(ContinuationRead::NotAccepted) => {}
            // 恢复态的旧 token 对当前 owner 必然是过去式；SDK 自身也把同一次恢复按未受理处理。
            Err(any_agent::ThreadError::StaleContinuation) => {}
            Err(error) => {
                tracing::warn!(%agent_id, %error, "续跑回执查询失败，保持可恢复暂停");
                return;
            }
        }
        match resident
            .handle
            .resume_from_checkpoint(request, driver, recovery.saved_epoch)
            .await
        {
            Ok(operation) => tracing::info!(
                %agent_id,
                turn_id = %operation.turn_id,
                disposition = ?operation.disposition,
                "已从恢复点继续被停服打断的 execution"
            ),
            Err(error) => tracing::warn!(%agent_id, %error, "续跑未被接受，保持可恢复暂停"),
        }
    }
}
