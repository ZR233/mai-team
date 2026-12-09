//! 启动后的会话接续：把 SDK 保存态恢复点翻译成一次幂等的续跑或待执行输入驱动。
//!
//! 装配、租约与写端安装由 [`crate::runtime_sdk`] 负责；本模块只回答“这个会话该不该继续”，
//! 幂等与 token 语义交给 SDK 的 resume 控制面。失败一律保持持久暂停。

use super::*;
use any_agent::thread::{ContinuationOperation, ContinuationReason, ResumeRequest};
use mai_sessions::SavedRecovery;

/// 只有 SDK 明确记录的停服中断且确有被中断的执行，才走 checkpoint 续跑。
pub(crate) fn resumable(recovery: &SavedRecovery) -> bool {
    recovery.interrupted_execution
        && matches!(
            recovery.point.reason,
            Some(ContinuationReason::HostShutdown | ContinuationReason::ProcessInterrupted)
        )
}

/// SDK 记录的真实 input→turn 关系：终态输入以 `Consumed { turn_id }` 记住其执行轮。
///
/// 归属判定用它把恢复点的 `source_turn_id` 还原成真实 input，而不是解析 turn 字符串。
pub(crate) fn input_for_turn(state: &any_agent::AgentState, turn_id: &str) -> Option<String> {
    let current = state.clone().into_current();
    current.state.terminal_inputs.iter().find_map(|identity| match &identity.state {
        any_agent::thread::input::InputState::Consumed { turn_id: consumed, .. }
            if consumed == turn_id =>
        {
            Some(identity.id.clone())
        }
        _ => None,
    })
}

/// 没有被打断的执行、只有 SDK 已准入输入时驱动队列；用户主动停止过的队列不复活。
fn drivable_pending(recovery: &SavedRecovery) -> bool {
    !recovery.interrupted_execution && recovery.point.reason != Some(ContinuationReason::UserStop)
}

/// 操作身份由业务 Agent 身份与 SDK 恢复点稳定派生，重复启动得到同一请求。
fn resume_request(agent_id: AgentId, recovery: &SavedRecovery) -> ResumeRequest {
    ResumeRequest {
        operation_id: format!("mai-resume:{agent_id}:{}", recovery.point.id),
        expected_continuation_token: recovery.point.id.clone(),
        request_digest: Some(format!(
            "{agent_id}|{}|{}",
            recovery.point.id, recovery.saved_epoch
        )),
    }
}

impl AgentRuntime {
    /// 接回持久写端并发布 owner 之后调用。
    pub(crate) async fn continue_saved_session(
        &self,
        agent_id: AgentId,
        resident: &agent_registry::ResidentAgent,
        recovery: Option<SavedRecovery>,
    ) {
        let Some(recovery) = recovery else {
            return;
        };
        // 审查会话的恢复必须由持 Job 租约的 worker 接管，通用入口只装配不驱动。
        if let Ok(agent) = self.agent(agent_id).await
            && agent.review_context.read().await.is_some()
        {
            tracing::info!(%agent_id, "审查会话交由持租约 worker 接管，通用入口暂不驱动");
            return;
        }
        if resumable(&recovery) {
            if let Err(error) = self.resume_saved_execution(agent_id, resident, &recovery).await {
                tracing::warn!(%agent_id, %error, "续跑受理失败，保持可恢复暂停");
            }
            return;
        }
        if !drivable_pending(&recovery) {
            tracing::debug!(%agent_id, reason = ?recovery.point.reason, "保存态不满足自动续跑政策，保持暂停");
            return;
        }
        match resident
            .handle
            .drive_pending(resident.input_driver.clone())
            .await
        {
            Ok(()) => tracing::info!(%agent_id, "已驱动停服前准入的待执行输入"),
            Err(error) => tracing::warn!(%agent_id, %error, "待执行输入未被驱动，保持可恢复暂停"),
        }
    }

    /// 用保存态 token 与保存代接管一次被停服打断的执行。
    ///
    /// SDK 的 `resume` 控制面自身先查 `read_resume` 回放已知回执，并在恢复态按保存代接受旧 token，
    /// 因此这里不复制幂等判定：重复调用只会拿回同一个 `ContinuationOperation`。
    pub(crate) async fn resume_saved_execution(
        &self,
        agent_id: AgentId,
        resident: &agent_registry::ResidentAgent,
        recovery: &SavedRecovery,
    ) -> Result<Option<ContinuationOperation>> {
        let request = resume_request(agent_id, recovery);
        match resident
            .handle
            .resume_from_checkpoint(
                request,
                resident.input_driver.clone(),
                recovery.saved_epoch,
            )
            .await
        {
            Ok(operation) => {
                tracing::info!(
                    %agent_id,
                    turn_id = %operation.turn_id,
                    disposition = ?operation.disposition,
                    "已从恢复点继续被停服打断的 execution"
                );
                Ok(Some(operation))
            }
            Err(error) => {
                tracing::warn!(%agent_id, %error, "续跑未被接受，保持可恢复暂停");
                Ok(None)
            }
        }
    }
}
