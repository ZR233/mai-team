//! 新环境成功后收敛旧失败或已取代操作拥有的资源，再解除其源引用占用。
use crate::{
    ReferenceApplications, ReferenceError, Result, catalog::storage_error,
    environment::docker_error,
};
use mai_docker::{ContainerEnvironmentFacts, ContainerRemovalPolicy, DockerError};
use mai_protocol::{AgentId, ReferenceApplyPhase, ReferenceErrorCode};
use mai_store::PersistedReferenceOperation;

impl ReferenceApplications {
    /// 收据必须指向本 Agent 的精确主容器 ID；只有不存在的容器可以跳过清理。
    pub(crate) async fn inspect_owned_container(
        &self,
        agent_id: AgentId,
        id: &str,
    ) -> Result<Option<ContainerEnvironmentFacts>> {
        match self.docker.inspect_container_environment(id).await {
            Ok(facts)
                if facts.id == id
                    && !facts.sidecar
                    && facts.agent_id.as_deref() == Some(agent_id.to_string().as_str()) =>
            {
                Ok(Some(facts))
            }
            Ok(_) => Err(ReferenceError::new(
                ReferenceErrorCode::EnvironmentSuperseded,
                format!("容器 {id} 与 Agent {agent_id} 的主容器收据不符"),
            )),
            Err(DockerError::UnknownContainer(_)) => Ok(None),
            Err(error) => Err(docker_error(error)),
        }
    }

    /// 停止属于本 Agent 的精确主容器，供应用失败后的恢复与清理使用。
    pub async fn stop_owned_container(&self, agent_id: AgentId, id: &str) -> Result<()> {
        if self.inspect_owned_container(agent_id, id).await?.is_some() {
            self.docker.stop_container(id).await.map_err(docker_error)?;
        }
        Ok(())
    }

    pub(crate) async fn retire_previous_operations(
        &self,
        completed: &PersistedReferenceOperation,
        current_container: &str,
    ) -> Result<()> {
        for mut receipt in self
            .store
            .reference_operations()
            .await
            .map_err(storage_error)?
        {
            if receipt.operation.agent_id != completed.operation.agent_id
                || receipt.operation.id == completed.operation.id
                || !matches!(
                    receipt.operation.phase,
                    ReferenceApplyPhase::Failed | ReferenceApplyPhase::Superseded
                )
                || receipt.operation.created_at > completed.operation.created_at
            {
                continue;
            }
            let mut ids = Vec::new();
            for id in [
                &receipt.operation.old_container_id,
                &receipt.operation.candidate_container_id,
            ]
            .into_iter()
            .flatten()
            // 元数据恢复会合法复用当前容器；失败收据不能删除已重新发布的身份。
            .filter(|id| id.as_str() != current_container)
            {
                if self
                    .inspect_owned_container(receipt.operation.agent_id, id)
                    .await?
                    .is_some()
                {
                    ids.push(id.clone());
                }
            }
            self.docker
                .remove_containers_exact(
                    &ids,
                    &[current_container.to_owned()],
                    ContainerRemovalPolicy::TolerateMissing,
                )
                .await
                .map_err(docker_error)?;
            receipt.operation.phase = ReferenceApplyPhase::Superseded;
            receipt.operation.updated_at = chrono::Utc::now();
            self.store
                .save_reference_operation(receipt)
                .await
                .map_err(storage_error)?;
        }
        Ok(())
    }
}
