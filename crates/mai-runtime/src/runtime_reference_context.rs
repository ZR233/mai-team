//! 将已核验环境的模型清单作为运行包事实发布。

use any_agent::{context::ContextContent, thread::RuntimeFact};

pub(super) const REFERENCE_FACT_SOURCE: &str = "mai.references";

/// 无参考时发送同一来源的空内容，让 SDK 在恢复、压缩与回退后仍保留失效事实。
pub(super) fn reference_runtime_fact(rendered_manifest: Option<String>) -> RuntimeFact {
    RuntimeFact {
        source_id: REFERENCE_FACT_SOURCE.into(),
        content: rendered_manifest
            .into_iter()
            .map(|text| ContextContent::Text { text: text.into() })
            .collect(),
    }
}
