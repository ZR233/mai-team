//! 冷会话的仅控制 owner：没有常驻 owner 时仍按 SDK 控制事实取消。
//!
//! 取消必须能作用于已存在但没有常驻 owner 的会话，又不能为了取消去装配模型、工具、
//! 资源或 frozen 项目视图，也不能把临时 owner 放进常驻缓存。持久边界仍由 `mai-sessions`
//! 独占：本模块只按既有租约打开**已存在**会话、恢复暂停 owner、接回写端，表达一次精确
//! 取消，确认回执后关闭 owner 并释放租约。队列、模型与执行都不在这里启动。

use any_agent::{Agent, AgentHost};
use mai_sessions::SessionLease;

use super::*;

impl AgentRuntime {
    /// 在没有常驻 owner 时按真实身份取消 `target`（`InputId` 或 `TurnId`）。
    ///
    /// 运行轮到 Turn 中断，尚未消费的受理输入到 input 丢弃，经
    /// [`crate::runtime_input_cancel::cancel`] 的同一身份感知流程表达，因此与常驻
    /// owner 的取消语义完全一致。目标已完成或不存在时幂等结束，不取消其他轮次。
    pub(crate) async fn cancel_without_resident(
        &self,
        agent_id: AgentId,
        target: &str,
    ) -> Result<()> {
        let admission = self.references.admissions.agent(agent_id);
        // 与常规装配共用同一把生命周期锁：装配与冷取消不会同时建立第二个 owner，
        // 两次冷取消也只有一个真正打开会话，后到者观察到已落盘的取消事实。
        let _lifecycle = admission.lifecycle.lock().await;
        // 装配在等锁期间已发布常驻 owner 时直接复用它，不建立第二个控制 owner。
        if let Some(resident) = self.resident_thread(agent_id) {
            return crate::runtime_input_cancel::cancel(&resident.handle, target).await;
        }
        let Some(lease) = self.session_history.open_existing(agent_id).await? else {
            return Err(RuntimeError::ThreadNotFound(agent_id.to_string()));
        };
        let handle = match restored_control_owner(agent_id, &lease).await {
            Ok(handle) => handle,
            Err(error) => {
                // 恢复失败同样要释放独占写端，不把租约留给请求之外的 Drop。
                if let Err(close) = lease.close().await {
                    tracing::warn!(%agent_id, error = %close, "冷取消恢复失败后的会话关闭未完成，租约保留重试");
                }
                return Err(error);
            }
        };
        let control = crate::runtime_input_cancel::cancel(&handle, target).await;
        // 取消事实先取得 Current 回执，再关闭写端：关闭会停止 owner、保存最终状态、
        // 排空已受理的 History 并释放独占租约。
        let receipt = lease.save_current().await;
        let closing = lease.close().await;
        match control {
            Ok(()) => {
                receipt?;
                closing?;
                Ok(())
            }
            Err(error) => {
                if let Err(receipt) = receipt {
                    tracing::warn!(%agent_id, %receipt, "取消失败后的 Current 回执未确认");
                }
                if let Err(closing) = closing {
                    tracing::warn!(%agent_id, %closing, "取消失败后的会话关闭未完成，租约保留重试");
                }
                Err(error)
            }
        }
    }
}

/// 从已存在会话恢复只承载控制面的暂停 owner，并接回持久写端。
///
/// 返回的句柄只用于表达 SDK 取消/丢弃；模型会话、工具注册、资源安装与项目视图都不装配。
/// 调用方负责在取消后通过会话租约关闭它。
async fn restored_control_owner(
    agent_id: AgentId,
    lease: &SessionLease,
) -> Result<AgentHost> {
    let Some(state) = lease.load_state().await? else {
        // 目录存在但没有 Current：没有可取消的会话事实，也不新建空会话。
        return Err(RuntimeError::ThreadNotFound(agent_id.to_string()));
    };
    let agent = Agent::restore_without_model(state).map_err(|error| {
        RuntimeError::InvalidInput(format!(
            "取消时无法为 Agent {agent_id} 恢复暂停控制 owner：{error}"
        ))
    })?;
    let handle = agent.host().clone();
    // 写端在表达取消前接回，取消结果才能作为 SDK 事实保存。
    lease.attach(&handle).await?;
    Ok(handle)
}
