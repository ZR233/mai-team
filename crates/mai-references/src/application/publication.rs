//! 按当前配置校验候选发布并收束失败资源。

use super::*;

impl ReferenceApplications {
    pub(super) async fn wait_for_application_boundary(
        &self,
        receipt: &mut PersistedReferenceOperation,
        update: ReferenceEnvironmentUpdate,
    ) -> Result<bool> {
        let admission = self.admissions.agent(receipt.operation.agent_id);
        let shutdown = self.shutdown_token();
        while receipt.operation.phase == ReferenceApplyPhase::WaitingIdle {
            if admission.is_retired() {
                return Ok(false);
            }
            if shutdown.is_cancelled() {
                return Err(ReferenceError::new(
                    ReferenceErrorCode::EnvironmentBusy,
                    "服务关闭，应用收据保留至下次启动恢复",
                ));
            }
            if self
                .store
                .project_reference_configuration(receipt.operation.project_id)
                .await
                .map_err(storage_error)?
                .revision
                != receipt.operation.target_revision
            {
                self.phase(receipt, ReferenceApplyPhase::Superseded).await?;
                return Ok(false);
            }
            if admission.sdk_host().is_none_or(|host| {
                let snapshot = host.snapshot();
                snapshot.lifecycle == any_agent::thread::ThreadLifecycle::Open
                    && snapshot.execution.is_none()
            }) {
                break;
            }
            if update == ReferenceEnvironmentUpdate::Replacement {
                // StopAndApply 可升级同一操作，等待期间无需占用物理换代的并发额度。
                if let Some(latest) = self
                    .store
                    .reference_operations()
                    .await
                    .map_err(storage_error)?
                    .into_iter()
                    .find(|item| item.operation.id == receipt.operation.id)
                {
                    receipt.operation.policy = latest.operation.policy;
                }
                if receipt.operation.policy == ReferenceApplyPolicy::StopAndApply {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(true)
    }

    pub(super) async fn publish_environment<H: ReferenceEnvironmentHost>(
        &self,
        host: &H,
        receipt: &mut PersistedReferenceOperation,
        prepared: &mut Option<H::Prepared>,
        binding: &PersistedReferenceBinding,
        lease: Arc<AgentEnvironmentLease>,
    ) -> Result<bool> {
        let physical_change = receipt.operation.candidate_container_id.is_some();
        if physical_change {
            self.phase(receipt, ReferenceApplyPhase::Publishing).await?;
        }
        let project_id = receipt.operation.project_id;
        let project_lock = self.project_lock(project_id);
        let publication = project_lock.lock().await;
        let current = self
            .store
            .project_reference_configuration(project_id)
            .await
            .map_err(storage_error)?;
        let verified = self.catalog.snapshot(project_id, &current).await?;
        if verified.configuration_revision != binding.applied_revision
            || verified.fingerprint != binding.fingerprint
        {
            drop(publication);
            if let Some(candidate) = prepared.take() {
                host.discard(candidate).await;
            }
            if physical_change {
                self.supersede(host, receipt).await?;
            } else {
                self.phase(receipt, ReferenceApplyPhase::Superseded).await?;
            }
            return Ok(false);
        }
        self.store
            .publish_reference_binding(binding.clone())
            .await
            .map_err(storage_error)?;
        drop(publication);
        let candidate = prepared.as_mut().expect("参考候选已装配");
        host.install(binding, candidate).await?;
        self.leases.publish(lease).await?;
        host.activate(binding, candidate).await?;
        prepared.take();
        Ok(true)
    }

    pub(super) async fn finish_application(
        &self,
        receipt: &mut PersistedReferenceOperation,
        binding: &PersistedReferenceBinding,
    ) -> Result<()> {
        self.retire_previous_operations(receipt, &binding.container_id)
            .await?;
        let project = self.project_lock(receipt.operation.project_id);
        let _publication = project.lock().await;
        self.phase(receipt, ReferenceApplyPhase::Succeeded).await?;
        self.admissions
            .agent(binding.agent_id)
            .published(binding.applied_revision);
        Ok(())
    }

    pub(super) async fn close_failed_application(
        &self,
        host: &impl ReferenceEnvironmentHost,
        receipt: &PersistedReferenceOperation,
    ) {
        match timeout(
            Duration::from_secs(60),
            host.quiesce(
                receipt.operation.agent_id,
                ReferenceApplyPolicy::StopAndApply,
            ),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(close)) => {
                tracing::error!(%close, "应用失败后关闭候选资源失败，保持准入关闭")
            }
            Err(close) => tracing::error!(%close, "应用失败后关闭候选资源超时，保持准入关闭"),
        }
        if let Err(cleanup) = self.leases.remove(receipt.operation.agent_id).await {
            tracing::error!(%cleanup, "旧 generation 清理未完成，保持阻塞");
        }
        for id in [
            &receipt.operation.candidate_container_id,
            &receipt.operation.old_container_id,
        ]
        .into_iter()
        .flatten()
        {
            if let Err(stop) = self.docker.stop_container(id).await {
                tracing::error!(container_id = %id, %stop, "应用失败后停止容器失败，保持准入关闭");
            }
        }
    }
}
