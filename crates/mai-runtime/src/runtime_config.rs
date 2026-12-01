use super::*;

impl AgentRuntime {
    pub fn subscribe(&self) -> broadcast::Receiver<MaiProductEventEnvelope> {
        self.events.subscribe()
    }

    pub async fn agent_config(&self) -> Result<AgentConfigResponse> {
        let config = self.mai_config.read().await;
        let models = &config.models;
        let routes = config::agent_config_from_models(models);
        let mut validation_errors = Vec::new();
        let mut effective = |role: AgentRole| {
            let resolved = (|| -> Result<ResolvedAgentModelPreference> {
                let role_id = pl_model::config::AgentRoleId::new(agent_role_label(role))?;
                let route = config::resolve_role(models, role_id)?;
                Ok(agents::resolved_agent_model(route).effective)
            })();
            match resolved {
                Ok(resolved) => Some(resolved),
                Err(error) => {
                    validation_errors.push(format!("{role}: {error}"));
                    None
                }
            }
        };
        let effective_planner = effective(AgentRole::Planner);
        let effective_explorer = effective(AgentRole::Explorer);
        let effective_executor = effective(AgentRole::Executor);
        let effective_reviewer = effective(AgentRole::Reviewer);
        let validation_error =
            (!validation_errors.is_empty()).then(|| validation_errors.join("; "));
        Ok(AgentConfigResponse {
            planner: routes.planner,
            explorer: routes.explorer,
            executor: routes.executor,
            reviewer: routes.reviewer,
            effective_planner,
            effective_explorer,
            effective_executor,
            effective_reviewer,
            validation_error,
        })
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

    pub async fn update_agent_config(
        &self,
        request: AgentConfigRequest,
    ) -> Result<AgentConfigResponse> {
        {
            let mut config = self.mai_config.write().await;
            let mut next = config.clone();
            config::replace_role_routes(&mut next.models, &request)?;
            crate::config::save(&self.deps.store, &next).await?;
            *config = next;
        }
        self.agent_config().await
    }

    /// 查询脱敏账号声明和 PL 模型目录。
    pub async fn accounts_response(&self) -> Result<AccountsResponse> {
        Ok(config::accounts_response(
            &self.mai_config.read().await.models,
        ))
    }

    /// 一次保存所有账号声明，保留产品角色路线。
    pub async fn update_accounts(
        &self,
        request: AccountsConfigRequest,
    ) -> Result<AccountsResponse> {
        {
            let mut config = self.mai_config.write().await;
            let mut next = config.clone();
            next.models = config::replace_accounts(&config.models, request)?;
            crate::config::save(&self.deps.store, &next).await?;
            *config = next;
        }
        self.reconcile_active_mcp_runtimes().await?;
        self.accounts_response().await
    }

    /// 用 PL 路由解析建立账号连通性测试的实际模型路线。
    pub async fn resolve_account_selection(
        &self,
        account_id: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<pl_model::config::ResolvedModelRoute> {
        config::resolve_account_model(
            &self.mai_config.read().await.models,
            account_id,
            model,
            effort,
        )
    }

    pub(crate) async fn resolve_role_account_selection(
        &self,
        role: AgentRole,
        requested_account: Option<&str>,
        requested_model: Option<&str>,
        requested_effort: Option<&str>,
    ) -> Result<pl_model::config::ResolvedModelRoute> {
        let config = self.mai_config.read().await;
        let models = &config.models;
        let role_id = pl_model::config::AgentRoleId::new(role.to_string())?;
        let mut route = models.routes.get(&role_id).cloned().ok_or_else(|| {
            RuntimeError::InvalidInput(format!("missing `{role_id}` model route"))
        })?;
        if requested_account
            .filter(|value| !value.trim().is_empty())
            .is_some_and(|account| account != route.account_id.as_str())
            || requested_model
                .filter(|value| !value.trim().is_empty())
                .is_some_and(|model| model != route.model_id)
        {
            return Err(RuntimeError::InvalidInput(format!(
                "agent model is configured by the `{role_id}` role route"
            )));
        }
        if let Some(effort) = requested_effort {
            route.effort = Some(pl_model::config::ReasoningEffort::new(effort));
        }
        config::resolve_selection(models, role_id, &route)
    }
}
