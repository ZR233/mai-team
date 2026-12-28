use super::*;

use crate::projects::review::context::{
    CheckCollectionSummary, CheckSummaryItem, PROJECT_REVIEW_CONTEXT_CACHE_DIR,
    PROJECT_REVIEW_SNAPSHOT_ROOT, ProjectRepositoryView, ProjectReviewContext,
    ReviewCollectionSummary, ReviewConstraintSource, ReviewGithubSummary, ReviewManifestSnapshot,
    ReviewSummaryItem,
};
use crate::projects::review::skill_policy;

const MAX_MANIFEST_CHANGED_FILES: usize = 80;
const MAX_MANIFEST_CHANGED_FILE_CHARS: usize = 240;

impl AgentRuntime {
    /// 新任务初始化：快照缺失时按 `base_sha` 创建。
    pub(super) async fn prepare_project_review_context(
        &self,
        project_id: ProjectId,
        run_id: Uuid,
        target: projects::review::target::ResolvedProjectReviewTarget,
        project_revision: projects::workspace::ProjectRepositoryRevision,
    ) -> Result<Arc<ProjectReviewContext>> {
        self.prepare_project_review_context_with(
            project_id,
            run_id,
            target,
            project_revision,
            ReviewSnapshotPolicy::CreateIfAbsent,
        )
        .await
    }

    /// 冻结快照策略贯穿到最终 prepare：恢复链整体 ExistingOnly，不留下可创建的第二跳。
    async fn prepare_project_review_context_with(
        &self,
        project_id: ProjectId,
        run_id: Uuid,
        target: projects::review::target::ResolvedProjectReviewTarget,
        mut project_revision: projects::workspace::ProjectRepositoryRevision,
        snapshot_policy: ReviewSnapshotPolicy,
    ) -> Result<Arc<ProjectReviewContext>> {
        let root = self
            .cache_root
            .join(PROJECT_REVIEW_CONTEXT_CACHE_DIR)
            .join(run_id.to_string());
        let stage_root = root.join("stage");
        let skills_cache_dir = root.join("skills");
        let mut repository_view = ProjectRepositoryView::for_job(
            project_cache_volume(&project_id.to_string()),
            run_id,
            project_revision.base_sha.clone(),
        );

        let project = self.project(project_id).await?;
        let repo_sync_guard = project.repo_sync_lock.lock().await;
        let preparation = self
            .create_project_review_repository_view(project_id, &repository_view, snapshot_policy)
            .await?;
        drop(repo_sync_guard);
        repository_view.base_sha = preparation.base_sha.clone();
        project_revision.base_sha = preparation.base_sha;

        let result = async {
            let workspace_root = repository_view.workspace_path();
            let skill_sources = self
                .project_skill_sources_from_workspace_volume(
                    project_id,
                    &repository_view.volume,
                    &workspace_root,
                    &stage_root.join("skills"),
                )
                .await?;
            projects::skills::refresh_cache_dir(&skills_cache_dir, &skill_sources)?;

            let instruction_stage = stage_root.join("instructions");
            let instruction_sources = self
                .project_instruction_sources_from_workspace_volume(
                    project_id,
                    &repository_view.volume,
                    &workspace_root,
                    &instruction_stage,
                )
                .await?;
            let manifest = self
                .prepare_review_manifest_snapshot(
                    project_id,
                    &repository_view,
                    &project_revision,
                    &target,
                    &skill_sources,
                    &instruction_sources,
                    &skills_cache_dir,
                )
                .await?;
            let workspace_instructions = if instruction_sources.is_empty() {
                String::new()
            } else {
                let instructions =
                    projects::instructions::load_workspace_instructions(&instruction_stage)?;
                project_review_workspace_instructions(&repository_view, &instructions)
            };
            let _ = std::fs::remove_dir_all(&stage_root);
            Ok(Arc::new(ProjectReviewContext::new(
                projects::review::context::ProjectReviewContextInit {
                    run_id,
                    target,
                    project_revision,
                    repository_view: repository_view.clone(),
                    manifest,
                    root: root.clone(),
                    skills_cache_dir,
                    workspace_instructions,
                },
            )))
        }
        .await;

        if let Err(error) = result {
            let _ = std::fs::remove_dir_all(&root);
            let _repo_sync_guard = project.repo_sync_lock.lock().await;
            if preparation.created
                && let Err(cleanup_error) = self
                    .remove_project_review_repository_view(project_id, &repository_view)
                    .await
            {
                return Err(RuntimeError::InvalidInput(format!(
                    "project review context preparation failed: {error}; snapshot cleanup failed: {cleanup_error}"
                )));
            }
            return Err(error);
        }
        result
    }

    pub(super) async fn cleanup_project_review_context(
        &self,
        project_id: ProjectId,
        context: &ProjectReviewContext,
    ) -> Result<()> {
        if !context.repository_is_released() {
            let project = self.project(project_id).await?;
            let _repo_sync_guard = project.repo_sync_lock.lock().await;
            self.remove_project_review_repository_view(project_id, &context.repository_view)
                .await?;
            context.mark_repository_released();
        }
        context.remove_host_cache()?;
        Ok(())
    }

    pub(super) async fn cleanup_project_review_context_by_job_id(
        &self,
        project_id: ProjectId,
        job_id: Uuid,
    ) -> Result<()> {
        let root = self
            .cache_root
            .join(PROJECT_REVIEW_CONTEXT_CACHE_DIR)
            .join(job_id.to_string());
        let view = ProjectRepositoryView::for_job(
            project_cache_volume(&project_id.to_string()),
            job_id,
            String::new(),
        );
        match self.project(project_id).await {
            Ok(project) => {
                let _repo_sync_guard = project.repo_sync_lock.lock().await;
                self.remove_project_review_repository_view(project_id, &view)
                    .await?;
            }
            Err(RuntimeError::ProjectNotFound(_)) => {}
            Err(error) => return Err(error),
        }
        match tokio::fs::remove_dir_all(root).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn cleanup_orphan_project_review_host_contexts(&self) {
        let root = self.cache_root.join(PROJECT_REVIEW_CONTEXT_CACHE_DIR);
        let live_job_ids = match self
            .deps
            .store
            .load_live_project_review_context_job_ids()
            .await
        {
            Ok(contexts) => contexts
                .into_iter()
                .map(|(_, job_id)| job_id)
                .collect::<HashSet<_>>(),
            Err(error) => {
                tracing::warn!(
                    "failed to load live project review contexts during startup cleanup: {error}"
                );
                return;
            }
        };
        let mut entries = match tokio::fs::read_dir(&root).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if let Err(error) = tokio::fs::create_dir_all(&root).await {
                    tracing::warn!(
                        path = %root.display(),
                        "failed to create project review host context root: {error}"
                    );
                }
                return;
            }
            Err(error) => {
                tracing::warn!(
                    path = %root.display(),
                    "failed to scan project review host contexts during startup: {error}"
                );
                return;
            }
        };
        loop {
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(
                        path = %root.display(),
                        "failed to continue project review host context scan: {error}"
                    );
                    break;
                }
            };
            let job_id = entry
                .file_name()
                .to_str()
                .and_then(|name| Uuid::parse_str(name).ok());
            if job_id.is_some_and(|job_id| live_job_ids.contains(&job_id)) {
                continue;
            }
            if let Err(error) = tokio::fs::remove_dir_all(entry.path()).await
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(
                    path = %entry.path().display(),
                    "failed to remove orphan project review host context: {error}"
                );
            }
        }
    }

    pub(super) async fn cleanup_orphan_project_review_repository_views(&self) {
        let live_contexts = match self
            .deps
            .store
            .load_live_project_review_context_job_ids()
            .await
        {
            Ok(contexts) => contexts,
            Err(error) => {
                tracing::warn!(
                    "failed to load live review contexts before repository cleanup: {error}"
                );
                return;
            }
        };
        for summary in self.list_projects().await {
            let volume = project_cache_volume(&summary.id.to_string());
            match self.deps.docker.volume_exists(&volume).await {
                Ok(false) => continue,
                Ok(true) => {}
                Err(error) => {
                    tracing::warn!(
                        project_id = %summary.id,
                        "failed to inspect project repository before review snapshot cleanup: {error}"
                    );
                    continue;
                }
            }
            let Ok(project) = self.project(summary.id).await else {
                continue;
            };
            let _repo_sync_guard = project.repo_sync_lock.lock().await;
            let live_job_ids = live_contexts
                .iter()
                .filter_map(|(project_id, job_id)| (*project_id == summary.id).then_some(*job_id))
                .collect::<Vec<_>>();
            if let Err(error) = self
                .run_project_repository_command(
                    summary.id,
                    &volume,
                    &orphan_review_snapshot_cleanup_command(&live_job_ids),
                    "orphan review snapshot cleanup",
                )
                .await
            {
                tracing::warn!(
                    project_id = %summary.id,
                    "failed to clean orphan project review snapshots during startup: {error}"
                );
            }
        }
    }

    /// 重启后按持久事实重建冻结上下文。
    ///
    /// 只读存活快照（`ExistingOnly`）：缺快照直接失败并保留现场，绝不创建、清理或重克隆。
    /// `base_sha` 以快照真实 detached HEAD 为真值，默认分支名只作标签。
    pub(super) async fn restore_project_review_context_from_snapshot(
        &self,
        job_id: Uuid,
        project_id: ProjectId,
        target: projects::review::target::ResolvedProjectReviewTarget,
        reviewer_id: AgentId,
    ) -> Result<Arc<ProjectReviewContext>> {
        let agent = self.agent(reviewer_id).await?;
        let summary = agent.summary.read().await.clone();
        if summary.review_run_id != Some(job_id) {
            return Err(RuntimeError::InvalidInput(format!(
                "reviewer `{reviewer_id}` is bound to run {:?}, not to job `{job_id}`",
                summary.review_run_id
            )));
        }
        let project = self.project(project_id).await?;
        let branch = project.summary.read().await.branch.clone();
        // 单次 ExistingOnly：base_sha 由 prepare 内部从存活快照的 detached HEAD 读回；
        // 缺快照即失败，全链不存在会 `worktree add` 的第二跳。
        let revision = projects::workspace::ProjectRepositoryRevision {
            branch,
            base_sha: String::new(),
        };
        self.prepare_project_review_context_with(
            project_id,
            job_id,
            target,
            revision,
            ReviewSnapshotPolicy::ExistingOnly,
        )
        .await
    }

    async fn create_project_review_repository_view(
        &self,
        project_id: ProjectId,
        view: &ProjectRepositoryView,
        policy: ReviewSnapshotPolicy,
    ) -> Result<ReviewSnapshotPreparation> {
        let output = self
            .capture_project_repository_command(
                project_id,
                &view.volume,
                &create_review_snapshot_command(view, policy),
                "review snapshot creation",
            )
            .await?;
        let (kind, sha) = output.trim().split_once(' ').ok_or_else(|| {
            RuntimeError::InvalidInput("Review 冻结工作区回执缺少提交身份".to_owned())
        })?;
        if !matches!(kind, "created" | "existing")
            || !matches!(sha.len(), 40 | 64)
            || !sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(RuntimeError::InvalidInput(
                "Review 冻结工作区回执无效".to_owned(),
            ));
        }
        Ok(ReviewSnapshotPreparation {
            base_sha: sha.to_owned(),
            created: kind == "created",
        })
    }

    async fn remove_project_review_repository_view(
        &self,
        project_id: ProjectId,
        view: &ProjectRepositoryView,
    ) -> Result<()> {
        if !self.deps.docker.volume_exists(&view.volume).await? {
            return Ok(());
        }
        self.run_project_repository_command(
            project_id,
            &view.volume,
            &remove_review_snapshot_command(view),
            "review snapshot cleanup",
        )
        .await
    }

    async fn run_project_repository_command(
        &self,
        project_id: ProjectId,
        volume: &str,
        command: &str,
        operation: &str,
    ) -> Result<()> {
        self.capture_project_repository_command(project_id, volume, command, operation)
            .await
            .map(|_| ())
    }

    async fn capture_project_repository_command(
        &self,
        project_id: ProjectId,
        volume: &str,
        command: &str,
        operation: &str,
    ) -> Result<String> {
        let sidecar_name = format!("mai-tool-review-context-{project_id}-{}", Uuid::new_v4());
        let output = self
            .deps
            .docker
            .run_sidecar_shell_env(&SidecarParams {
                name: &sidecar_name,
                image: &self.sidecar_image,
                command,
                args: &[],
                cwd: None,
                env: &[],
                workspace_volume: Some(volume),
                mounts: &[],
                timeout_secs: Some(120),
            })
            .await?;
        if output.status != 0 {
            let message = preview(format!("{}{}", output.stdout, output.stderr).trim(), 500);
            return Err(RuntimeError::InvalidInput(format!(
                "project {operation} failed: {message}"
            )));
        }
        Ok(output.stdout)
    }

    async fn prepare_review_manifest_snapshot(
        &self,
        project_id: ProjectId,
        repository_view: &ProjectRepositoryView,
        project_revision: &projects::workspace::ProjectRepositoryRevision,
        target: &projects::review::target::ResolvedProjectReviewTarget,
        skill_sources: &[projects::skills::ProjectSkillSourceDir],
        instruction_sources: &[projects::instructions::ProjectInstructionSourceFile],
        skills_cache_dir: &std::path::Path,
    ) -> Result<ReviewManifestSnapshot> {
        let required_skills = skill_policy::read_required_skills(skills_cache_dir)?;
        let changed_files_output = self
            .capture_project_repository_command(
                project_id,
                &repository_view.volume,
                &review_changed_files_command(&project_revision.base_sha, &target.head_sha),
                "review changed-file discovery",
            )
            .await?;
        let all_changed_files = changed_files_output
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>();
        let constraint_sources = instruction_sources
            .iter()
            .map(|source| {
                let host_path = source.host_path.as_ref().ok_or_else(|| {
                    RuntimeError::InvalidInput(format!(
                        "review constraint source `{}` was not staged",
                        source.file_name
                    ))
                })?;
                let content = std::fs::read(host_path)?;
                Ok(ReviewConstraintSource {
                    path: format!("{}/{}", repository_view.container_path, source.file_name),
                    content_hash: any_agent::context::content_hash(&content),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let workspace_root = repository_view.workspace_path();
        let skill_sources = skill_sources
            .iter()
            .map(|source| {
                review_visible_path(repository_view, &workspace_root, &source.container_path)
            })
            .collect::<Result<Vec<_>>>()?;
        let github = self
            .prepare_review_github_summary(project_id, target)
            .await?;
        Ok(ReviewManifestSnapshot {
            changed_files: all_changed_files
                .iter()
                .take(MAX_MANIFEST_CHANGED_FILES)
                .map(|file| file.chars().take(MAX_MANIFEST_CHANGED_FILE_CHARS).collect())
                .collect(),
            changed_files_total: all_changed_files.len(),
            changed_files_hash: any_agent::context::content_hash(changed_files_output.as_bytes()),
            constraint_sources,
            skill_sources,
            required_skills,
            github,
        })
    }

    async fn prepare_review_github_summary(
        &self,
        project_id: ProjectId,
        target: &projects::review::target::ResolvedProjectReviewTarget,
    ) -> Result<ReviewGithubSummary> {
        let project = self.project(project_id).await?;
        let summary = project.summary.read().await.clone();
        let owner = github::github_path_segment(&summary.owner);
        let repo = github::github_path_segment(&summary.repo);
        let token = self.project_git_token_details(project_id).await?;
        let reviews_path = format!(
            "/repos/{owner}/{repo}/pulls/{}/reviews?per_page=100",
            target.pr
        );
        let checks_path = format!(
            "/repos/{owner}/{repo}/commits/{}/check-runs?per_page=100",
            github::github_path_segment(&target.head_sha)
        );
        let (reviews, checks) = tokio::join!(
            self.project_github_api_get(token.as_ref(), &reviews_path),
            self.project_github_api_get(token.as_ref(), &checks_path)
        );
        Ok(ReviewGithubSummary {
            reviews: summarize_reviews(project_id, target.pr, reviews),
            checks: summarize_checks(project_id, target.pr, checks),
        })
    }
}

fn summarize_reviews(
    project_id: ProjectId,
    pr: u64,
    result: Result<serde_json::Value>,
) -> ReviewCollectionSummary {
    let value = match result {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(project_id = %project_id, pr, "review manifest could not refresh GitHub reviews: {error}");
            return ReviewCollectionSummary::default();
        }
    };
    let content_hash = any_agent::context::content_hash(value.to_string().as_bytes());
    let Some(items) = value.as_array() else {
        tracing::warn!(project_id = %project_id, pr, "review manifest received a non-array GitHub reviews response");
        return ReviewCollectionSummary::default();
    };
    let mut states = std::collections::BTreeMap::new();
    for item in items {
        increment_summary_count(
            &mut states,
            item.get("state").and_then(serde_json::Value::as_str),
        );
    }
    let recent = items
        .iter()
        .rev()
        .take(10)
        .map(|item| ReviewSummaryItem {
            author: item
                .pointer("/user/login")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            state: item
                .get("state")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            submitted_at: item
                .get("submitted_at")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            commit_id: item
                .get("commit_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
        })
        .collect();
    ReviewCollectionSummary {
        available: true,
        total: items.len(),
        states,
        recent,
        content_hash,
    }
}

fn summarize_checks(
    project_id: ProjectId,
    pr: u64,
    result: Result<serde_json::Value>,
) -> CheckCollectionSummary {
    let value = match result {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(project_id = %project_id, pr, "review manifest could not refresh GitHub checks: {error}");
            return CheckCollectionSummary::default();
        }
    };
    let content_hash = any_agent::context::content_hash(value.to_string().as_bytes());
    let Some(items) = value
        .get("check_runs")
        .and_then(serde_json::Value::as_array)
    else {
        tracing::warn!(project_id = %project_id, pr, "review manifest received GitHub checks without check_runs");
        return CheckCollectionSummary::default();
    };
    let mut states = std::collections::BTreeMap::new();
    let mut conclusions = std::collections::BTreeMap::new();
    for item in items {
        increment_summary_count(
            &mut states,
            item.get("status").and_then(serde_json::Value::as_str),
        );
        increment_summary_count(
            &mut conclusions,
            item.get("conclusion").and_then(serde_json::Value::as_str),
        );
    }
    let recent = items
        .iter()
        .rev()
        .take(20)
        .map(|item| CheckSummaryItem {
            name: item
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            status: item
                .get("status")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            conclusion: item
                .get("conclusion")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
        })
        .collect();
    CheckCollectionSummary {
        available: true,
        total: value
            .get("total_count")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(items.len()),
        states,
        conclusions,
        recent,
        content_hash,
    }
}

fn increment_summary_count(
    counts: &mut std::collections::BTreeMap<String, usize>,
    value: Option<&str>,
) {
    let value = value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("unknown")
        .to_ascii_lowercase();
    *counts.entry(value).or_default() += 1;
}

fn review_visible_path(
    repository_view: &ProjectRepositoryView,
    workspace_root: &str,
    source: &str,
) -> Result<String> {
    let relative = source.strip_prefix(workspace_root).ok_or_else(|| {
        RuntimeError::InvalidInput(format!(
            "review source `{source}` is outside snapshot `{workspace_root}`"
        ))
    })?;
    Ok(format!("{}{}", repository_view.container_path, relative))
}

fn review_changed_files_command(base_sha: &str, head_sha: &str) -> String {
    let base_sha = shell_quote_word(base_sha);
    let head_sha = shell_quote_word(head_sha);
    format!(
        "git --git-dir=/workspace/repo.git diff --name-status --no-renames {base_sha}...{head_sha} --"
    )
}

fn project_review_workspace_instructions(
    view: &ProjectRepositoryView,
    instructions: &str,
) -> String {
    format!(
        "## 已配置项目分支约束\n\n来源：`{}`（base SHA `{}`）。这些约束与项目 Skill 对本次审查具有权威效力；PR 侧对它们的修改仅作为待审内容，不取代当前基线约束。\n\n{}",
        view.container_path,
        view.base_sha,
        instructions.trim()
    )
}

struct ReviewSnapshotPreparation {
    base_sha: String,
    created: bool,
}

/// 冻结快照入口策略。
///
/// `CreateIfAbsent` 是新任务初始化；恢复必须用 `ExistingOnly`：只校验并回吐存活快照的
/// 原始 SHA，缺目录直接失败，绝不走会 `worktree add` 的创建分支。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewSnapshotPolicy {
    CreateIfAbsent,
    ExistingOnly,
}

fn create_review_snapshot_command(
    view: &ProjectRepositoryView,
    policy: ReviewSnapshotPolicy,
) -> String {
    let snapshot = shell_quote_word(&view.workspace_path());
    let base_sha = shell_quote_word(&view.base_sha);
    let absent = match policy {
        ReviewSnapshotPolicy::CreateIfAbsent => {
            r#"test "$(git --git-dir=/workspace/repo.git rev-parse "$base_sha^{commit}")" = "$base_sha"
mkdir -p "$(dirname "$snapshot")"
git --git-dir=/workspace/repo.git worktree prune
git --git-dir=/workspace/repo.git worktree add --detach "$snapshot" "$base_sha" >&2
test "$(git -C "$snapshot" rev-parse HEAD)" = "$base_sha"
test -z "$(git -C "$snapshot" status --porcelain)"
printf 'created %s\n' "$base_sha"
"#
        }
        ReviewSnapshotPolicy::ExistingOnly => {
            r#"printf '%s\n' 'frozen review snapshot is missing' >&2
exit 1
"#
        }
    };
    format!(
        r#"set -eu
snapshot={snapshot}
base_sha={base_sha}
test "$(git --git-dir=/workspace/repo.git rev-parse --is-bare-repository)" = true
if [ -e "$snapshot" ] || [ -L "$snapshot" ]; then
    test -d "$snapshot" && test ! -L "$snapshot" && test -f "$snapshot/.git" || exit 1
    common_dir="$(git -C "$snapshot" rev-parse --path-format=absolute --git-common-dir)"
    test "$common_dir" = /workspace/repo.git
    # 冻结快照只提供主仓库文件。未初始化的子模块目录可由维护任务移除。
    status="$(git -C "$snapshot" status --porcelain --ignore-submodules=all)"
    if [ -n "$status" ]; then
        printf '%s\n' 'frozen review snapshot contains uncommitted changes' >&2
        exit 1
    fi
    original_sha="$(git -C "$snapshot" rev-parse HEAD)"
    if git -C "$snapshot" symbolic-ref --quiet HEAD; then exit 1; fi
    printf 'existing %s\n' "$original_sha"
    exit 0
fi
{absent}"#,
        absent = absent
    )
}

fn remove_review_snapshot_command(view: &ProjectRepositoryView) -> String {
    let snapshot = shell_quote_word(&view.workspace_path());
    format!(
        r#"set -eu
snapshot={snapshot}
if [ -d /workspace/repo.git ]; then
  git --git-dir=/workspace/repo.git worktree remove --force "$snapshot" >/dev/null 2>&1 || true
fi
rm -rf "$snapshot"
if [ -d /workspace/repo.git ]; then
  git --git-dir=/workspace/repo.git worktree prune
fi
rmdir "$(dirname "$snapshot")" >/dev/null 2>&1 || true
"#
    )
}

fn orphan_review_snapshot_cleanup_command(live_job_ids: &[Uuid]) -> String {
    let live_job_ids = shell_quote_word(
        &live_job_ids
            .iter()
            .map(Uuid::to_string)
            .collect::<Vec<_>>()
            .join(" "),
    );
    format!(
        r#"set -eu
root=/workspace/{PROJECT_REVIEW_SNAPSHOT_ROOT}
live_job_ids={live_job_ids}
if [ -d "$root" ] && [ -d /workspace/repo.git ]; then
  for snapshot in "$root"/*/repo; do
    [ -e "$snapshot" ] || continue
    job_id="$(basename "$(dirname "$snapshot")")"
    keep=false
    for live_job_id in $live_job_ids; do
      if [ "$live_job_id" = "$job_id" ]; then
        keep=true
        break
      fi
    done
    [ "$keep" = true ] && continue
    git --git-dir=/workspace/repo.git worktree remove --force "$snapshot" >/dev/null 2>&1 || rm -rf "$snapshot"
  done
  git --git-dir=/workspace/repo.git worktree prune
fi
if [ -d "$root" ]; then
  find "$root" -depth -type d -empty -delete
fi
"#
    )
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use pretty_assertions::assert_eq;

    use super::*;

    fn view() -> ProjectRepositoryView {
        ProjectRepositoryView::for_job(
            "project-volume".to_string(),
            Uuid::nil(),
            "0123456789abcdef".to_string(),
        )
    }

    #[test]
    fn snapshot_command_creates_exact_detached_base_worktree() {
        let command = create_review_snapshot_command(&view(), ReviewSnapshotPolicy::CreateIfAbsent);

        assert!(command.contains("worktree add --detach"));
        assert!(command.contains("review-contexts/00000000-0000-0000-0000-000000000000/repo"));
        assert!(command.contains("0123456789abcdef"));
        assert!(command.contains("rev-parse HEAD"));
        assert!(!command.contains("clone"));
        assert!(!command.contains("fetch"));
    }

    #[test]
    fn injected_constraints_identify_base_snapshot_as_authoritative() {
        let instructions = project_review_workspace_instructions(&view(), "# AGENTS\nUse fmt.");

        assert!(instructions.contains("`/project/repo`"));
        assert!(instructions.contains("`0123456789abcdef`"));
        assert!(instructions.contains("权威效力"));
        assert!(instructions.contains("Use fmt."));
    }

    #[test]
    fn github_manifest_summary_is_bounded_and_counts_states() {
        let project_id = Uuid::nil();
        let reviews = summarize_reviews(
            project_id,
            42,
            Ok(serde_json::json!([
                {"state": "APPROVED", "user": {"login": "alice"}, "commit_id": "a"},
                {"state": "CHANGES_REQUESTED", "user": {"login": "bob"}, "commit_id": "b"}
            ])),
        );
        let checks = summarize_checks(
            project_id,
            42,
            Ok(serde_json::json!({
                "total_count": 2,
                "check_runs": [
                    {"name": "fmt", "status": "completed", "conclusion": "success"},
                    {"name": "test", "status": "completed", "conclusion": "failure"}
                ]
            })),
        );

        assert_eq!(reviews.total, 2);
        assert_eq!(reviews.states["approved"], 1);
        assert_eq!(reviews.states["changes_requested"], 1);
        assert_eq!(checks.total, 2);
        assert_eq!(checks.states["completed"], 2);
        assert_eq!(checks.conclusions["success"], 1);
        assert_eq!(checks.conclusions["failure"], 1);
        assert!(!reviews.content_hash.is_empty());
        assert!(!checks.content_hash.is_empty());
    }

    #[test]
    fn detached_snapshot_stays_on_base_when_default_branch_advances() {
        let temp = tempfile::tempdir().expect("tempdir");
        let volume_root = temp.path().join("volume");
        let source = temp.path().join("source");
        std::fs::create_dir_all(&volume_root).expect("volume root");
        run(Command::new("git").args(["init", "--bare", &path(&volume_root.join("repo.git"))]));
        run(Command::new("git").args(["init", "-b", "main", &path(&source)]));
        run(Command::new("git").args(["-C", &path(&source), "config", "user.name", "Mai Test"]));
        run(Command::new("git").args([
            "-C",
            &path(&source),
            "config",
            "user.email",
            "mai-test@example.invalid",
        ]));
        std::fs::write(source.join("AGENTS.md"), "base constraints\n").expect("base rules");
        run(Command::new("git").args(["-C", &path(&source), "add", "AGENTS.md"]));
        run(Command::new("git").args(["-C", &path(&source), "commit", "-m", "base"]));
        let linked_commit =
            output(Command::new("git").args(["-C", &path(&source), "rev-parse", "HEAD"]));
        run(Command::new("git").args([
            "-C",
            &path(&source),
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{linked_commit},assets"),
        ]));
        run(Command::new("git").args(["-C", &path(&source), "commit", "-m", "assets gitlink"]));
        run(Command::new("git").args([
            "-C",
            &path(&source),
            "remote",
            "add",
            "origin",
            &path(&volume_root.join("repo.git")),
        ]));
        run(Command::new("git").args(["-C", &path(&source), "push", "origin", "main"]));
        let base_sha =
            output(Command::new("git").args(["-C", &path(&source), "rev-parse", "HEAD"]));
        let view = ProjectRepositoryView::for_job(
            "project-volume".to_string(),
            Uuid::nil(),
            base_sha.clone(),
        );
        run_shell(&host_command(
            &create_review_snapshot_command(&view, ReviewSnapshotPolicy::CreateIfAbsent),
            &volume_root,
        ));

        std::fs::write(source.join("AGENTS.md"), "proposed constraints\n").expect("proposed rules");
        run(Command::new("git").args(["-C", &path(&source), "add", "AGENTS.md"]));
        run(Command::new("git").args(["-C", &path(&source), "commit", "-m", "advance default"]));
        run(Command::new("git").args(["-C", &path(&source), "push", "origin", "main"]));

        let snapshot = volume_root.join(&view.volume_subpath);
        // 打开的目录描述符模拟 Docker 固定到旧目录身份的子路径挂载。
        #[cfg(unix)]
        let held_directory = std::fs::File::open(&snapshot).expect("mounted directory");
        let advanced = ProjectRepositoryView {
            base_sha: output(Command::new("git").args(["-C", &path(&source), "rev-parse", "HEAD"])),
            ..view.clone()
        };
        std::fs::remove_dir(snapshot.join("assets")).expect("丢失未初始化的子模块目录");
        assert_eq!(
            output(Command::new("git").args(["-C", &path(&snapshot), "status", "--porcelain"])),
            "D assets"
        );
        assert_eq!(
            output(Command::new("/bin/sh").args([
                "-c",
                &host_command(
                    &create_review_snapshot_command(
                        &advanced,
                        ReviewSnapshotPolicy::CreateIfAbsent
                    ),
                    &volume_root
                ),
            ])),
            format!("existing {base_sha}")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                held_directory.metadata().expect("held directory").ino(),
                snapshot.metadata().expect("snapshot directory").ino()
            );
        }
        assert_eq!(
            output(Command::new("git").args(["-C", &path(&snapshot), "rev-parse", "HEAD",])),
            base_sha
        );
        assert_eq!(
            std::fs::read_to_string(snapshot.join("AGENTS.md")).expect("snapshot rules"),
            "base constraints\n"
        );
        assert_eq!(
            std::fs::read_to_string(source.join("AGENTS.md")).expect("proposed rules"),
            "proposed constraints\n"
        );
        std::fs::write(snapshot.join("AGENTS.md"), "changed rules\n").expect("修改冻结文件");
        let dirty_snapshot = Command::new("/bin/sh")
            .args([
                "-c",
                &host_command(
                    &create_review_snapshot_command(
                        &advanced,
                        ReviewSnapshotPolicy::CreateIfAbsent,
                    ),
                    &volume_root,
                ),
            ])
            .output()
            .expect("核对冻结文件");
        assert_eq!(
            (dirty_snapshot.status.code(), dirty_snapshot.stderr),
            (
                Some(1),
                b"frozen review snapshot contains uncommitted changes\n".to_vec(),
            )
        );

        run_shell(&host_command(
            &remove_review_snapshot_command(&view),
            &volume_root,
        ));
        assert!(!snapshot.exists());

        let second_view = ProjectRepositoryView::for_job(
            "project-volume".to_string(),
            Uuid::from_u128(1),
            base_sha,
        );
        run_shell(&host_command(
            &create_review_snapshot_command(&view, ReviewSnapshotPolicy::CreateIfAbsent),
            &volume_root,
        ));
        run_shell(&host_command(
            &create_review_snapshot_command(&second_view, ReviewSnapshotPolicy::CreateIfAbsent),
            &volume_root,
        ));
        run_shell(&host_command(
            &orphan_review_snapshot_cleanup_command(&[Uuid::from_u128(1)]),
            &volume_root,
        ));
        assert!(!snapshot.exists());
        assert!(
            volume_root
                .join(&second_view.volume_subpath)
                .try_exists()
                .expect("live review snapshot")
        );
        run_shell(&host_command(
            &orphan_review_snapshot_cleanup_command(&[]),
            &volume_root,
        ));
        assert!(!volume_root.join(PROJECT_REVIEW_SNAPSHOT_ROOT).exists());
        run_shell(&host_command(
            &remove_review_snapshot_command(&view),
            &volume_root,
        ));
        assert!(!snapshot.exists());
    }

    fn host_command(command: &str, volume_root: &std::path::Path) -> String {
        command.replace("/workspace", &path(volume_root))
    }

    fn run_shell(command: &str) {
        run(Command::new("/bin/sh").args(["-c", command]));
    }

    fn run(command: &mut Command) {
        let output = command.output().expect("run command");
        assert!(
            output.status.success(),
            "command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn output(command: &mut Command) -> String {
        let output = command.output().expect("run command");
        assert!(
            output.status.success(),
            "command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("utf8 output")
            .trim()
            .to_string()
    }

    fn path(path: &std::path::Path) -> String {
        path.to_string_lossy().into_owned()
    }
}
