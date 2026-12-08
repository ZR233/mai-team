//! 审查轮次的真实身份。
//!
//! 普通轮由 SDK 受理的输入标识；SDK 续跑轮不产生新输入，只有真实的 turn 身份。
//! 两种身份不可互换：写入 Run 与消费结果时都必须沿用产生它的那一个。

use mai_protocol::{InputId, ProjectReviewRunSummary, TurnId};

/// 一轮审查 turn 的身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReviewTurnIdentity {
    /// 普通轮：SDK 已受理的输入。
    Input(InputId),
    /// 续跑轮：SDK 在续跑操作里新建的 turn。
    Turn(TurnId),
}

impl ReviewTurnIdentity {
    /// 已归档 Run 的真实身份：先取受理输入，续跑轮回落到真实 turn 列。
    pub(crate) fn from_run(summary: &ProjectReviewRunSummary) -> Option<Self> {
        match (&summary.input_id, &summary.turn_id) {
            (Some(input_id), _) => Some(Self::Input(input_id.clone())),
            (None, Some(turn_id)) => Some(Self::Turn(turn_id.clone())),
            (None, None) => None,
        }
    }

    /// 身份键值，仅用于日志与错误信息。
    pub(crate) fn key(&self) -> &str {
        match self {
            Self::Input(id) => id,
            Self::Turn(id) => id,
        }
    }
}

/// 归档轮次的匹配口径。
///
/// 续跑轮按真实 `turn_id` 匹配。旧格式曾把受理输入写进 turn 列，因此 turn 身份同时接受
/// 该列里保存的输入；这条兼容只用于读取已归档历史，不用于活跃轮次的等待与最终回复。
pub(crate) fn archived_turn_matches(
    identity: &ReviewTurnIdentity,
    turn_id: &str,
    input_id: Option<&str>,
) -> bool {
    match identity {
        ReviewTurnIdentity::Input(id) => input_id == Some(id.as_str()),
        ReviewTurnIdentity::Turn(id) => turn_id == id || input_id == Some(id.as_str()),
    }
}
