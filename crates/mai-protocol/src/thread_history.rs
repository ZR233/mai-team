//! Mai 的只读时间线容器；事件持久化与顺序由 PL History 拥有。

use crate::{ThreadContextDisposition, Turn};
use pl_studio_runtime::{
    ThreadAgentItem, ThreadContextCompactionItem, ThreadFileItem, ThreadInferenceItem,
    ThreadRawItem, ThreadSkillItem, ThreadTextItem, ThreadThinkingItem, ThreadToolItem,
    ThreadTurnItem,
};
use serde::{Deserialize, Serialize};

/// 一个完成轮次的可展示历史，与 PL 原始上下文隔离。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTurnHistory {
    pub turn: Turn,
    pub items: Vec<ThreadItem>,
    pub context_disposition: ThreadContextDisposition,
}

/// 游标直接承接 PL History 的不透明分页身份。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTurnPage {
    pub turns: Vec<ThreadTurnHistory>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// 仅用于展示的条目；ordinal 来自本次 History 读取的顺序。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadItem {
    pub id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub ordinal: u64,
    pub revision: u64,
    pub created_at: i64,
    pub updated_at: i64,
    state: ThreadItemState,
}

impl ThreadItem {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        thread_id: String,
        turn_id: String,
        ordinal: u64,
        revision: u64,
        created_at: i64,
        updated_at: i64,
        state: ThreadItemState,
    ) -> Self {
        Self {
            id,
            thread_id,
            turn_id,
            ordinal,
            revision,
            created_at,
            updated_at,
            state,
        }
    }

    pub fn state(&self) -> &ThreadItemState {
        &self.state
    }
    pub fn text(&self) -> Option<&ThreadTextItem> {
        if let ThreadItemState::Text(value) = &self.state {
            Some(value)
        } else {
            None
        }
    }
    pub fn thinking(&self) -> Option<&ThreadThinkingItem> {
        if let ThreadItemState::Thinking(value) = &self.state {
            Some(value)
        } else {
            None
        }
    }
    pub fn tool(&self) -> Option<&ThreadToolItem> {
        if let ThreadItemState::Tool(value) = &self.state {
            Some(value)
        } else {
            None
        }
    }
    pub fn kind(&self) -> ThreadItemKind {
        self.state.kind()
    }
}

/// 展示内容复用 PL 的领域事实，不提供历史写入、补丁或执行入口。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum ThreadItemState {
    Raw(ThreadRawItem),
    Text(ThreadTextItem),
    Thinking(ThreadThinkingItem),
    Tool(ThreadToolItem),
    Agent(ThreadAgentItem),
    Turn(ThreadTurnItem),
    Inference(ThreadInferenceItem),
    Skill(ThreadSkillItem),
    File(ThreadFileItem),
    ContextCompaction(ThreadContextCompactionItem),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ThreadItemKind {
    Raw,
    Text,
    Thinking,
    Tool,
    Agent,
    Turn,
    Inference,
    Skill,
    File,
    ContextCompaction,
}

impl ThreadItemState {
    pub fn kind(&self) -> ThreadItemKind {
        match self {
            Self::Raw(_) => ThreadItemKind::Raw,
            Self::Text(_) => ThreadItemKind::Text,
            Self::Thinking(_) => ThreadItemKind::Thinking,
            Self::Tool(_) => ThreadItemKind::Tool,
            Self::Agent(_) => ThreadItemKind::Agent,
            Self::Turn(_) => ThreadItemKind::Turn,
            Self::Inference(_) => ThreadItemKind::Inference,
            Self::Skill(_) => ThreadItemKind::Skill,
            Self::File(_) => ThreadItemKind::File,
            Self::ContextCompaction(_) => ThreadItemKind::ContextCompaction,
        }
    }
}
