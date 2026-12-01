//! 只投影 PL 已发布的可见事件，正文统一经 PL 的内联/分块读取器加载。

use mai_protocol::{ThreadItem, ThreadItemState};
use pl_studio_runtime::{
    ChatAtomKind, ThreadAgentIdentity, ThreadAgentItem, ThreadAgentState, ThreadAttachment,
    ThreadContentLifecycle, ThreadInferenceItem, ThreadInferenceState, ThreadTextChannel,
    ThreadTextItem, ThreadThinkingItem,
    history::{
        EventPayloadEnvelope, HistoryBodyRole, HistoryEventMeta, HistoryEventRecord, HistoryReader,
        decode_event_envelope, read_event_body_bytes,
    },
};
use serde::Deserialize;

use super::{ProjectionError, history_tool::read_tool};

/// 一次原生解码同时提供展示内容和原始时间事实，供时间线与诊断共用。
pub(super) struct HistoryContent {
    pub item: ThreadItem,
    pub meta: HistoryEventMeta,
}

/// 只接纳当前发布的 anywork.event/1；未知事件与缺失正文不进行原始上下文回退。
pub(super) async fn read_content(
    reader: &HistoryReader,
    thread_id: &str,
    turn_id: &str,
    event: &HistoryEventRecord,
) -> Result<Option<HistoryContent>, ProjectionError> {
    let envelope = decode_event_envelope(event)?;
    if event
        .entity_id
        .as_deref()
        .is_some_and(|id| id != envelope.meta.entity_id)
    {
        return Err(ProjectionError::HistoryFact(
            "可见事件的实体身份不一致".into(),
        ));
    }
    if envelope
        .turn_id
        .as_deref()
        .is_some_and(|owner| owner != turn_id)
    {
        return Err(ProjectionError::HistoryFact(
            "可见事件跨越 Turn 所有权".into(),
        ));
    }
    let state = match envelope.meta.entity_kind {
        ChatAtomKind::Input | ChatAtomKind::Text => {
            let data: TextData = serde_json::from_value(envelope.data.clone())?;
            ThreadItemState::Text(ThreadTextItem::new(
                data.channel,
                read_text(reader, event, &envelope, HistoryBodyRole::Body).await?,
                data.attachments,
                data.outcome,
            ))
        }
        ChatAtomKind::Reasoning => {
            let data: ContentData = serde_json::from_value(envelope.data.clone())?;
            let summary =
                read_text(reader, event, &envelope, HistoryBodyRole::ReasoningSummary).await?;
            // 产品只展示公开 reasoning summary，原始 reasoning body 不进入 Web。
            ThreadItemState::Thinking(ThreadThinkingItem::new(
                if summary.is_empty() {
                    Vec::new()
                } else {
                    vec![summary]
                },
                Vec::new(),
                data.outcome,
            ))
        }
        ChatAtomKind::ToolCall => ThreadItemState::Tool(read_tool(reader, event, &envelope).await?),
        ChatAtomKind::Skill => {
            ThreadItemState::Skill(serde_json::from_value(envelope.data.clone())?)
        }
        ChatAtomKind::FileChange => {
            ThreadItemState::File(serde_json::from_value(envelope.data.clone())?)
        }
        ChatAtomKind::Compaction => {
            ThreadItemState::ContextCompaction(serde_json::from_value(envelope.data.clone())?)
        }
        ChatAtomKind::Agent => {
            let data: AgentData = serde_json::from_value(envelope.data.clone())?;
            ThreadItemState::Agent(ThreadAgentItem::new(data.identity, data.outcome))
        }
        ChatAtomKind::Inference => {
            let data: InferenceData = serde_json::from_value(envelope.data.clone())?;
            ThreadItemState::Inference(ThreadInferenceItem::new(
                data.inference_id,
                data.model,
                data.outcome,
            ))
        }
        // 控制回执由 Turn/interaction 的独立 typed 投影展示，不透传 raw payload。
        ChatAtomKind::Interaction
        | ChatAtomKind::Plan
        | ChatAtomKind::TurnReceipt
        | ChatAtomKind::Receipt
        | ChatAtomKind::Raw => return Ok(None),
        ChatAtomKind::Unknown => {
            return Err(ProjectionError::HistoryFact("历史事件种类未知".into()));
        }
    };
    let at = event.occurred_at.unwrap_or(event.recorded_at) / 1000;
    let item = ThreadItem::new(
        envelope.meta.entity_id.clone(),
        thread_id.into(),
        turn_id.into(),
        event.seq,
        event.seq,
        envelope.meta.started_at.map_or(at, |time| time / 1000),
        at,
        state,
    );
    Ok(Some(HistoryContent {
        item,
        meta: envelope.meta,
    }))
}

/// 仅按已公开的正文角色读取；不把 canonical payload 或 metadata 当作用户正文。
pub(super) async fn read_text(
    reader: &HistoryReader,
    event: &HistoryEventRecord,
    envelope: &EventPayloadEnvelope,
    role: HistoryBodyRole,
) -> Result<String, ProjectionError> {
    let mut text = String::new();
    for body in &envelope.bodies {
        if body.role != role.as_str() {
            continue;
        }
        let bytes = read_event_body_bytes(reader, event, &body.key, None)
            .await?
            .ok_or_else(|| ProjectionError::HistoryFact(format!("历史正文 {} 缺失", body.key)))?;
        text.push_str(&String::from_utf8(bytes)?);
    }
    Ok(text)
}

// 当前事件契约的领域描述；正文在 body manifest 中，不解释私有存储键。
#[derive(Deserialize)]
struct TextData {
    channel: ThreadTextChannel,
    attachments: Vec<ThreadAttachment>,
    outcome: ThreadContentLifecycle,
}
#[derive(Deserialize)]
struct ContentData {
    outcome: ThreadContentLifecycle,
}
#[derive(Deserialize)]
struct AgentData {
    identity: ThreadAgentIdentity,
    outcome: ThreadAgentState,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InferenceData {
    inference_id: String,
    model: String,
    outcome: ThreadInferenceState,
}
