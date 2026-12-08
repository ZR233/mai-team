//! 根据本页实际消费的扫描边界裁决刷新，不依赖可见行。

use super::{cursor::Anchor, wire::TimelineConsistency};

pub(super) fn classify(
    after: Option<u64>,
    cut: u64,
    oldest: Option<Anchor>,
    context_changed: bool,
) -> TimelineConsistency {
    let incomplete = after.is_some_and(|frontier| {
        if cut <= frontier {
            return cut < frontier;
        }
        !oldest.is_some_and(|edge| {
            // 边界可落在前沿本身；若仅相邻，必须已消费该序号的全部片段。
            edge.sequence <= frontier || (edge.sequence == frontier + 1 && edge.position <= 1)
        })
    });
    if incomplete || context_changed {
        TimelineConsistency::ReloadRequired
    } else {
        TimelineConsistency::Mergeable
    }
}
