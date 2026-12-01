//! 实时预览只能使用公开输出，不能暴露原始 reasoning 或迟到的旧 Turn 输出。

use super::*;
use pl_core::model::{
    ActiveModelProgress, ModelProgress, ObservedItemKind, ObservedPart, ProviderPartIdentity,
};
use pl_core::thread::RequestAttempt;
use pl_studio_runtime::{RunningTurnState, TurnPhase};
use pretty_assertions::assert_eq;
use std::sync::Arc;

#[test]
fn previews_include_output_and_public_summary_but_exclude_raw_reasoning() {
    let attempt: RequestAttempt = serde_json::from_value(serde_json::json!({
        "turnId":"turn", "attemptId":"attempt", "retryOf":null,
        "inputRevision":0, "status":{"kind":"running"}
    }))
    .unwrap();
    let summary = ProviderPartIdentity {
        item_id: "reasoning".into(),
        output_index: None,
        item_kind: ObservedItemKind::Reasoning,
        part: ObservedPartKind::SummaryText,
        content_index: 0,
    };
    let raw = ProviderPartIdentity {
        part: ObservedPartKind::ReasoningText,
        ..summary.clone()
    };
    let state = CoreThreadSnapshot {
        attempts: Arc::from([attempt]),
        model_progress: Some(ActiveModelProgress {
            attempt_id: "attempt".into(),
            // 这里的 1 是 observation version；默认 generation 仍为 0。
            progress: ModelProgress::new(
                1,
                vec![
                    ObservedPart::new(ObservedPartIdentity::Provider(raw)).appended("SECRET"),
                    ObservedPart::new(ObservedPartIdentity::Provider(summary)).appended("公开摘要"),
                ],
            ),
        }),
        ..Default::default()
    };
    let mut product = ThreadSnapshot::empty("thread");
    let turn = mai_protocol::Turn {
        input_id: None,
        id: "turn".into(),
        thread_id: "thread".into(),
        revision: 0,
        state: mai_protocol::TurnState::Running(RunningTurnState::new(2, TurnPhase::Thinking)),
        updated_at: 2,
    };
    product.active_turn = Some(turn.clone());
    let expected = ThreadTurnHistory {
        turn,
        context_disposition: ThreadContextDisposition::Active,
        items: vec![ThreadItem::new(
            "preview:attempt:0:reasoning:0:SummaryText".into(),
            "thread".into(),
            "turn".into(),
            1,
            0,
            2,
            2,
            ThreadItemState::Thinking(ThreadThinkingItem::new(
                vec!["公开摘要".into()],
                Vec::new(),
                ThreadContentLifecycle::streaming(),
            )),
        )],
    };
    assert_eq!(project_live_turn(&state, &product), Some(expected));
    product.active_turn = None;
    assert_eq!(project_live_turn(&state, &product), None);
}
