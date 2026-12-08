//! 短期冷读。SQLite 连接和租约都由实际 I/O 的任务持有。

use std::{fs::File, sync::Arc};

use any_agent::{
    AgentState,
    context::{ContextContent, ResourceReference},
    thread::{ToolDelivery, TurnRecord, cold::DurableToolTask},
};
use tokio::sync::OwnedRwLockReadGuard;

use crate::{
    HistoryEffect, HistoryPage, HistoryQuery, Result, TimelineDetailEffect, TimelineEffects,
    TimelineWindow, archive, current::CurrentWriter, layout::Paths,
};

#[derive(Debug)]
pub struct SessionReadLease {
    pub(super) paths: Paths,
    pub(super) guard: Arc<ReadGuard>,
}

#[derive(Debug)]
pub(super) struct ReadGuard {
    // 按声明顺序释放，先交还跨进程文件锁，再让等待同一 Agent 的清理准入。
    pub _file: Option<File>,
    pub _agent: OwnedRwLockReadGuard<()>,
    pub _service: OwnedRwLockReadGuard<()>,
}

impl SessionReadLease {
    /// 返回该读租约固定的产品 Agent 身份。
    pub fn agent_id(&self) -> uuid::Uuid {
        self.paths.id
    }

    /// 从独立的短期读租约读取已保存 Current。
    pub async fn load_state(&self) -> Result<Option<AgentState>> {
        self.run(CurrentWriter::load).await
    }

    /// 读取已提交范围的最后一个游标。
    pub async fn durable_through(&self) -> Result<u64> {
        self.run(archive::durable_through).await
    }

    /// 读取一个已提交的顺序范围。
    pub async fn history(&self, query: HistoryQuery) -> Result<HistoryPage> {
        self.run(move |paths| archive::history(paths, query)).await
    }

    /// 读取一个已提交的顺序范围，仅加载原始 effect 和持久定位信息。
    pub async fn history_effects(&self, query: HistoryQuery) -> Result<HistoryPage<HistoryEffect>> {
        self.run(move |paths| archive::history_effects(paths, query))
            .await
    }

    /// 读取固定宿主切面的尾段；只解码预算允许的行。
    pub async fn timeline_window(&self, window: TimelineWindow) -> Result<TimelineEffects> {
        self.run(move |paths| archive::timeline_window(paths, window))
            .await
    }

    /// 读取持久化的输入与轮次归属，包括尚未终结的轮次。
    pub async fn turn_for_input(&self, input_id: &str) -> Result<Option<String>> {
        let input_id = input_id.to_owned();
        self.run(move |paths| crate::billing::turn_for_input(paths, &input_id))
            .await
    }

    /// 按宿主序号定位单个原始 effect，使用独立详情预算。
    pub async fn timeline_detail(&self, cursor: u64) -> Result<TimelineDetailEffect> {
        self.run(move |paths| archive::timeline_detail(paths, cursor))
            .await
    }

    /// 通过原任务或工具调用身份获取已提交终态和输出。
    pub async fn tool_task(&self, id: &str) -> Result<Option<DurableToolTask>> {
        let id = id.to_owned();
        self.run(move |paths| archive::tool_task(paths, &id)).await
    }

    /// 通过原工具调用 ID 获取已提交的交付。SDK 前台调用可以直接提交交付。
    pub async fn tool_delivery(&self, call_id: &str) -> Result<Option<ToolDelivery>> {
        let call_id = call_id.to_owned();
        self.run(move |paths| archive::tool_delivery(paths, &call_id))
            .await
    }

    /// 从已提交的任务输出或补齐记录中查找资源引用。
    pub async fn tool_resource(
        &self,
        task_or_call: &str,
        resource_id: &str,
    ) -> Result<Option<ResourceReference>> {
        let delivery = match self.tool_task(task_or_call).await? {
            Some(task) => task.delivery,
            None => self.tool_delivery(task_or_call).await?,
        };
        let Some(delivery) = delivery else {
            return Ok(None);
        };
        Ok(delivery
            .output
            .content()
            .iter()
            .chain(&delivery.delivered_context)
            .find_map(|content| match content {
                ContextContent::Resource { reference } if reference.id() == resource_id => {
                    Some(reference.clone())
                }
                ContextContent::Text { .. }
                | ContextContent::Resource { .. }
                | ContextContent::Media { .. }
                | ContextContent::Opaque { .. } => None,
            }))
    }

    /// 读取最近一条已提交的非运行轮次。
    pub async fn latest_completed_turn(&self) -> Result<Option<TurnRecord>> {
        self.run(|paths| archive::completed_turn(paths, None)).await
    }

    /// 通过 SDK 原始轮次 ID 定位一个已提交终态。
    /// 查找原始输入的终态轮次；不将输入 ID 当成轮次 ID。
    pub async fn completed_turn_for_input(&self, input_id: &str) -> Result<Option<TurnRecord>> {
        let input_id = input_id.to_owned();
        self.run(move |paths| archive::completed_turn_for_input(paths, &input_id))
            .await
    }

    pub async fn completed_turn(&self, turn_id: &str) -> Result<Option<TurnRecord>> {
        let turn_id = turn_id.to_owned();
        self.run(move |paths| archive::completed_turn(paths, Some(&turn_id)))
            .await
    }

    /// 显式释放读租约。已经启动的 I/O 仍持有自己的释放责任。
    pub fn release(self) {}

    pub(super) async fn run<T: Default + Send + 'static>(
        &self,
        query: impl FnOnce(&Paths) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let paths = self.paths.clone();
        let guard = Arc::clone(&self.guard);
        tokio::task::spawn_blocking(move || {
            if guard._file.is_none() {
                return Ok(T::default());
            }
            paths.check_agent_dir()?;
            let result = query(&paths);
            drop(guard);
            result
        })
        .await?
    }
}
