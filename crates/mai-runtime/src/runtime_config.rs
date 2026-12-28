use super::*;

impl AgentRuntime {
    pub fn subscribe(&self) -> broadcast::Receiver<MaiProductEventEnvelope> {
        self.events.subscribe()
    }

    pub async fn list_skills(&self) -> Result<SkillsListResponse> {
        let config = self.deps.store.load_skills_config().await?;
        let policy = self.mai_config.read().await.skills.clone();
        self.deps.skills.list(&config, &policy).await
    }

    pub async fn list_agent_profiles(&self) -> Result<AgentProfilesResponse> {
        Ok(self.deps.agent_profiles.list())
    }

    pub async fn update_skills_config(
        &self,
        request: SkillsConfigRequest,
    ) -> Result<SkillsListResponse> {
        let normalized = crate::skills::normalize_config(&request)?;
        self.deps.store.save_skills_config(&normalized).await?;
        let policy = self.mai_config.read().await.skills.clone();
        self.refresh_resident_tools().await?;
        self.deps.skills.list(&normalized, &policy).await
    }

    pub async fn list_project_skills(&self, project_id: ProjectId) -> Result<SkillsListResponse> {
        if !self.project_skill_cache_dir(project_id).exists() {
            return self.detect_project_skills(project_id).await;
        }
        self.project_skills_from_cache(project_id).await
    }

    pub async fn detect_project_skills(&self, project_id: ProjectId) -> Result<SkillsListResponse> {
        let project = self.project(project_id).await?;
        let summary = project.summary.read().await.clone();
        if summary.status != ProjectStatus::Ready
            || summary.clone_status != ProjectCloneStatus::Ready
        {
            return Err(RuntimeError::InvalidInput(
                "project repository workspace is not ready".to_string(),
            ));
        }

        self.sync_project_repository(
            project_id,
            projects::workspace::ProjectRepositorySyncTarget::DefaultBranch,
        )
        .await?;
        self.refresh_project_skill_cache_from_project_repository(project_id)
            .await?;
        self.project_skills_from_cache(project_id).await
    }

    pub(crate) async fn resolve_role_provider_selection(
        &self,
        role: AgentRole,
        requested_provider: Option<&str>,
        requested_model: Option<&str>,
    ) -> Result<pl_model::config::ResolvedModelRoute> {
        let config = self.mai_config.read().await;
        let route = config::resolve_role(&config.models, role)?;
        if requested_provider
            .filter(|value| !value.trim().is_empty())
            .is_some_and(|provider| provider != route.account_id.as_str())
            || requested_model
                .filter(|value| !value.trim().is_empty())
                .is_some_and(|model| model != route.model.spec.metadata.model_id)
        {
            return Err(RuntimeError::InvalidInput(format!(
                "agent model is configured by the `{role}` role route"
            )));
        }
        Ok(route)
    }
}
