use std::time::Duration;

/// Review Job 单次 Running 尝试的产品级资源保护期限。
///
/// 主代理的 PL Turn 不设预算；这里只防止外部模型、工具或网络长期无终态。
pub(crate) const REVIEW_RUNNING_DEADLINE: Duration = Duration::from_secs(65 * 60);
