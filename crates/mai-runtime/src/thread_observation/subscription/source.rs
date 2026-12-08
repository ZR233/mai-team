//! 订阅来源：建立基线、顺序回填、跟随 feed 与在来源/epoch 变化时重建。

use std::num::NonZeroUsize;

use any_agent::thread::HistoryExport;
use mai_protocol::ThreadObservation;
use mai_sessions::{HistoryEvent, HistoryQuery};

use super::frames::terminal_turn;
use super::*;
use crate::agent_registry::PublishedObservation;
use crate::runtime_thread_events::{EFFECT_PAGE_LIMIT, cursor};
use crate::thread_projection::invalid_thread_update;

/// 连续重建基线却没有投影任何提交的容忍次数；超过即收敛，不进入热循环。
const MAX_RECOVERIES: u32 = 8;

impl MaiThreadEventSubscription {
    /// 没有 `after` 时直接建立当前来源与基线。
    pub(super) async fn start_fresh(&mut self) -> Result<()> {
        if let Some(published) = self.runtime.agent_registry.observe_published(self.agent_id) {
            self.install_live(published).await
        } else {
            self.install_cold(true).await
        }
    }

    /// 有 `after` 时先重放该持久切点，再按顺序回填到当前 durable 水位。
    pub(super) async fn start_after(&mut self, after: u64) -> Result<()> {
        if after == 0 {
            return invalid_thread_update("重连游标必须是已提交的持久游标");
        }
        let watermark = {
            let reader = self.runtime.session_history.read(self.agent_id).await?;
            reader.durable_through().await?
        };
        if after > watermark {
            return invalid_thread_update("重连游标超出当前 durable 水位");
        }
        let event = self.archived_event(after).await?;
        let base = after
            .checked_sub(event.export.effect.sequence)
            .ok_or_else(|| RuntimeError::InvalidInput("重连游标早于 SDK 序号".into()))?;
        let observation = ThreadObservation::Durable {
            epoch: event.runtime_epoch.to_string(),
            durable_through: after,
        };
        let snapshot = self
            .project_state(&event.export.state, &observation, base)
            .await?;
        self.accept_epoch(&observation);
        self.send_snapshot(snapshot)?;
        self.delivered = after;
        self.announced = after;
        // 回填完成后由 recv 选择 live 基线或继续跟随 cold。
        self.backfill = (watermark > after).then_some(watermark);
        Ok(())
    }

    async fn archived_event(&self, cursor: u64) -> Result<HistoryEvent> {
        let reader = self.runtime.session_history.read(self.agent_id).await?;
        let page = reader
            .history(HistoryQuery {
                after: cursor.saturating_sub(1),
                through: Some(cursor),
                limit: 1,
            })
            .await?;
        page.events
            .into_iter()
            .next()
            .ok_or_else(|| RuntimeError::InvalidInput("重连游标没有已持久化的提交".into()))
    }

    /// 回填结束后建立当前真实来源；历史切点已经投递，但仍按来源切换规则补完整基线。
    pub(super) async fn resume_source(&mut self) -> Result<()> {
        if let Some(published) = self.runtime.agent_registry.observe_published(self.agent_id) {
            self.install_live(published).await
        } else {
            self.install_cold(false).await
        }
    }

    /// 来源候选变化（发布代变化、SDK feed 结束、显式 lag）后重新选源。
    pub(super) async fn reselect(&mut self) -> Result<()> {
        self.recoveries = self.recoveries.saturating_add(1);
        if self.recoveries > MAX_RECOVERIES {
            return Err(RuntimeError::InvalidInput(
                "会话订阅连续重建观察基线且没有提交进展".into(),
            ));
        }
        // 旧代 feed 随 Source 替换退役；迟到帧不再被轮询，也不会拼进新代。
        self.source = None;
        self.latest_view = None;
        self.resume_source().await
    }

    /// 安装完整发布 owner 的原子基线与独立 feeds，并发送完整 Snapshot。
    async fn install_live(&mut self, published: PublishedObservation) -> Result<()> {
        let epoch = published.epoch.to_string();
        let base = published.history_base;
        let view = std::sync::Arc::clone(&published.snapshot.view);
        let observation = ThreadObservation::Live {
            epoch: epoch.clone(),
            durable_through: self.durable.current(),
        };
        let snapshot = self.project_state(&view, &observation, base).await?;
        let revision = snapshot.revision;
        self.accept_epoch(&observation);
        self.send_snapshot(snapshot)?;
        self.source = Some(Source::Live(LiveSource {
            epoch,
            history_base: base,
            events: published.events,
            subscription: published.subscription,
            cursor: revision,
        }));
        self.latest_view = None;
        self.delivered = self.delivered.max(observation.durable_through());
        self.announced = self.announced.max(self.delivered);
        Ok(())
    }

    /// 安装冷态基线。`send` 为假时表示 `after` 回填已把视图推进到该切面，无需重复快照。
    async fn install_cold(&mut self, send: bool) -> Result<()> {
        let summary = self.agent.summary.read().await.clone();
        let snapshot = super::super::cold::snapshot(&self.runtime, self.agent_id, summary).await?;
        // 冷读期间出现完整发布 owner：切换到 live 基线，避免把两代数据混在一起。
        if let Some(published) = self.runtime.agent_registry.observe_published(self.agent_id) {
            return self.install_live(published).await;
        }
        let durable_through = snapshot.observation.durable_through();
        let sent = send || self.previous.is_none();
        if sent {
            self.accept_epoch(&snapshot.observation);
            self.send_snapshot(snapshot)?;
            // 完整快照已经让客户端看到这个切面，投递游标可以随之前进。
            self.delivered = self.delivered.max(durable_through);
            self.announced = self.announced.max(self.delivered);
        } else if durable_through > self.delivered {
            // 没有发送快照：只能按顺序补齐到新切面，不能把游标直接跳过去。
            self.backfill = Some(durable_through);
        }
        self.source = Some(Source::Cold);
        self.latest_view = None;
        // 读切面与 durable 水位之间可能有新提交；交给回填按顺序补齐，不漏帧也不轮询。
        let watermark = self.durable.current();
        if watermark > self.delivered {
            self.backfill = Some(watermark);
        }
        Ok(())
    }

    /// durable 水位推进：cold 顺序回填，live 只宣布已投影到的持久部分。
    pub(super) async fn on_durable(&mut self) -> Result<()> {
        if matches!(&self.source, Some(Source::Live(_))) {
            let target = self.durable.current().min(self.projected_cursor());
            if target > self.delivered {
                self.delivered = target;
            }
            if target > self.announced {
                self.announced = target;
                self.push_history_advanced(target);
            }
            Ok(())
        } else if self.source.is_some() {
            let target = self.durable.current();
            if target > self.delivered {
                self.backfill = Some(target);
            }
            Ok(())
        } else {
            Ok(())
        }
    }

    /// 投影一条同一代的 SDK 提交；视图不可读时重新建立基线。
    pub(super) async fn on_live_commit(&mut self, event: AgentCommittedEvent) -> Result<()> {
        let (base, epoch) = match &self.source {
            Some(Source::Live(live)) => (live.history_base, live.epoch.clone()),
            _ => return Ok(()),
        };
        let sequence = event.effect.sequence;
        let Some(export) = self.commit_view(sequence, base, &epoch).await? else {
            return self.reselect().await;
        };
        let observation = ThreadObservation::Live {
            epoch: epoch.clone(),
            durable_through: self.durable.current(),
        };
        let snapshot = self
            .project_state(&export.state, &observation, base)
            .await?;
        let absolute = cursor(base, sequence)?;
        let terminal = terminal_turn(&self.thread_id, &export, absolute)?;
        self.apply_or_rebase(snapshot, terminal.as_ref())?;
        if let Some(Source::Live(live)) = &mut self.source {
            live.cursor = absolute;
        }
        self.recoveries = 0;
        self.advance_delivered();
        self.announce_projected();
        self.apply_latest_view(base, epoch).await?;
        Ok(())
    }

    /// 合并快照流：只处理已追平提交后的非提交变化（storage/activity 等）。
    pub(super) async fn on_live_view(&mut self, view: Arc<CoreThreadSnapshot>) -> Result<()> {
        let (base, epoch, projected) = match &self.source {
            Some(Source::Live(live)) => (live.history_base, live.epoch.clone(), live.cursor),
            _ => return Ok(()),
        };
        let revision = cursor(base, view.commit_sequence)?;
        if revision != projected {
            // 落后由提交 feed 按序补齐；超前说明还有未消费提交，同样交给 feed。
            if revision > projected {
                self.latest_view = Some(view);
            }
            return Ok(());
        }
        self.latest_view = None;
        let observation = ThreadObservation::Live {
            epoch,
            durable_through: self.durable.current(),
        };
        let snapshot = self.project_state(&view, &observation, base).await?;
        self.apply_or_rebase(snapshot, None)?;
        self.advance_delivered();
        self.announce_projected();
        Ok(())
    }

    /// 提交追平后，用最近一帧合并视图补齐 storage/activity 等非提交变化。
    async fn apply_latest_view(&mut self, base: u64, epoch: String) -> Result<()> {
        let Some(view) = self.latest_view.take() else {
            return Ok(());
        };
        let revision = cursor(base, view.commit_sequence)?;
        if revision != self.projected_cursor() {
            // 落后由提交 feed 补齐；旧于已投影游标的视图不能用来回滚状态。
            if revision > self.projected_cursor() {
                self.latest_view = Some(view);
            }
            return Ok(());
        }
        let observation = ThreadObservation::Live {
            epoch,
            durable_through: self.durable.current(),
        };
        let snapshot = self.project_state(&view, &observation, base).await?;
        self.apply_or_rebase(snapshot, None)?;
        self.advance_delivered();
        self.announce_projected();
        Ok(())
    }

    /// 读取一条当前代提交的视图。
    ///
    /// 已持久时优先同切面的 archive（与既有实现一致）；归档尚未落盘时读当前代的 SDK 保留
    /// 窗口。两者都不可用时返回 `None`，由调用方重建基线，而不是退回空快照或冷来源。
    async fn commit_view(
        &self,
        sequence: u64,
        base: u64,
        epoch: &str,
    ) -> Result<Option<std::sync::Arc<HistoryExport>>> {
        let absolute = cursor(base, sequence)?;
        let archived = {
            let reader = self.runtime.session_history.read(self.agent_id).await?;
            reader
                .history(HistoryQuery {
                    after: absolute.saturating_sub(1),
                    through: Some(absolute),
                    limit: 1,
                })
                .await?
                .events
                .into_iter()
                .next()
        };
        if let Some(event) = archived {
            // 该游标属于别的运行代时不能用它冒充当前代视图。
            return Ok((event.cursor == absolute
                && event.export.effect.sequence == sequence
                && event.runtime_epoch.to_string() == epoch)
                .then_some(event.export));
        }
        let Some(local) = sequence.checked_sub(1) else {
            return Ok(None);
        };
        let Some(page) =
            self.runtime
                .agent_registry
                .read_export_page(self.agent_id, local, NonZeroUsize::MIN)
        else {
            return Ok(None);
        };
        if page.epoch.to_string() != epoch {
            // 旧代 feed 的迟到帧不能拼进新代。
            return Ok(None);
        }
        match page.exports {
            Ok(exports) => Ok(exports
                .into_iter()
                .find(|export| export.effect.sequence == sequence)),
            Err(error) => {
                tracing::debug!(
                    thread_id = %self.thread_id,
                    sequence,
                    %error,
                    "SDK 历史窗口无法提供提交视图，重建观察基线"
                );
                Ok(None)
            }
        }
    }

    /// 按页回填 archive 中已提交的提交；返回是否已经到达目标水位。
    pub(super) async fn backfill_page(&mut self, target: u64) -> Result<bool> {
        let events = {
            let reader = self.runtime.session_history.read(self.agent_id).await?;
            reader
                .history(HistoryQuery {
                    after: self.delivered,
                    through: Some(target),
                    limit: EFFECT_PAGE_LIMIT,
                })
                .await?
                .events
        };
        let mut framed = false;
        for event in events {
            framed |= self.apply_durable_event(event).await?;
        }
        if self.delivered < target {
            return Ok(false);
        }
        if !framed && self.delivered > self.announced {
            self.announced = self.delivered;
            self.push_history_advanced(self.delivered);
        }
        Ok(true)
    }

    /// 投影一条已持久提交；epoch 变化时用完整 Snapshot 重建基线。
    async fn apply_durable_event(&mut self, event: HistoryEvent) -> Result<bool> {
        let base = event
            .cursor
            .checked_sub(event.export.effect.sequence)
            .ok_or_else(|| RuntimeError::InvalidInput("持久游标小于 SDK 序号".into()))?;
        let observation = ThreadObservation::Durable {
            epoch: event.runtime_epoch.to_string(),
            durable_through: event.cursor,
        };
        let snapshot = self
            .project_state(&event.export.state, &observation, base)
            .await?;
        let terminal = terminal_turn(&self.thread_id, &event.export, event.cursor)?;
        let framed = self.apply_or_rebase(snapshot, terminal.as_ref())?;
        self.delivered = self.delivered.max(event.cursor);
        self.recoveries = 0;
        Ok(framed)
    }
}
