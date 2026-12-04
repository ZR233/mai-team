use super::git_shell::{git_shell_credential_prelude, git_shell_retry_function};
use crate::shell_quote_word;

/// 项目默认分支 working tree 对应的精确版本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectRepositoryRevision {
    pub(crate) branch: String,
    pub(crate) base_sha: String,
}

/// 同步项目仓库时需要一并固定的 PR ref。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectRepositoryReviewTarget {
    pub(crate) pr: u64,
    pub(crate) head_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProjectRepositorySyncTarget {
    DefaultBranch,
    Review(ProjectRepositoryReviewTarget),
}

impl ProjectRepositorySyncTarget {
    pub(crate) fn review(&self) -> Option<&ProjectRepositoryReviewTarget> {
        match self {
            Self::DefaultBranch => None,
            Self::Review(target) => Some(target),
        }
    }
}

const BASE_SHA_MARKER: &str = "MAI_PROJECT_BASE_SHA=";
const HEAD_SHA_MARKER: &str = "MAI_PROJECT_HEAD_SHA=";

pub(crate) fn sync_result_markers() -> (&'static str, &'static str) {
    (BASE_SHA_MARKER, HEAD_SHA_MARKER)
}

pub(crate) fn parse_sync_result(
    branch: &str,
    stdout: &str,
    expected_head: Option<&str>,
) -> crate::Result<ProjectRepositoryRevision> {
    let base_sha = marker_value(stdout, BASE_SHA_MARKER).ok_or_else(|| {
        crate::RuntimeError::InvalidInput(
            "project repository sync did not report the default branch SHA".to_string(),
        )
    })?;
    if let Some(expected_head) = expected_head {
        let actual_head = marker_value(stdout, HEAD_SHA_MARKER).ok_or_else(|| {
            crate::RuntimeError::InvalidInput(
                "project repository sync did not report the pull request head SHA".to_string(),
            )
        })?;
        if actual_head != expected_head {
            return Err(crate::RuntimeError::InvalidInput(format!(
                "project repository pull request head mismatch: expected {expected_head}, fetched {actual_head}"
            )));
        }
    }
    Ok(ProjectRepositoryRevision {
        branch: branch.to_string(),
        base_sha: base_sha.to_string(),
    })
}

fn marker_value<'a>(stdout: &'a str, marker: &str) -> Option<&'a str> {
    stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix(marker))
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

pub(crate) fn reviewer_checkout_command(
    repo_url: &str,
    target: &ProjectRepositoryReviewTarget,
    revision: &ProjectRepositoryRevision,
) -> String {
    let remote_base_ref = format!("refs/remotes/origin/{}", revision.branch);
    let pull_ref = format!("refs/pull/{}/head", target.pr);
    let remote_pull_ref = format!("refs/remotes/origin/pr/{}", target.pr);
    // 冻结 worktree 保留 base 对象。默认分支可以推进，工作区的比较基准仍使用冻结提交。
    format!(
        r#"set -eu
{credential}{retry}rm -rf /workspace/repo
mkdir -p /workspace /workspace/.mai/install-log /workspace/.mai/tool-state /workspace/tmp
git_with_retry clone --no-checkout -- /project/repo.git /workspace/repo
cd /workspace/repo
git fetch /project/repo.git {pull_fetch}
expected_origin={repo_url}
git remote set-url origin "$expected_origin"
expected_head={expected_head}
actual_head=$(git rev-parse {remote_pull_commit})
if [ "$actual_head" != "$expected_head" ]; then
  echo "reviewer PR head mismatch: expected $expected_head, found $actual_head" >&2
  exit 1
fi
git update-ref {remote_base_ref} {expected_base}
git checkout --detach "$expected_head"
git reset --hard "$expected_head"
git clean -fdx
test "$(git rev-parse HEAD)" = "$expected_head"
test "$(git config --get remote.origin.url)" = "$expected_origin"
test -z "$(git status --porcelain)"
"#,
        credential = git_shell_credential_prelude(),
        retry = git_shell_retry_function(),
        pull_fetch = shell_quote_word(&format!("+{pull_ref}:{remote_pull_ref}")),
        repo_url = shell_quote_word(repo_url),
        remote_base_ref = shell_quote_word(&remote_base_ref),
        remote_pull_commit = shell_quote_word(&format!("{remote_pull_ref}^{{commit}}")),
        expected_base = shell_quote_word(&revision.base_sha),
        expected_head = shell_quote_word(&target.head_sha),
    )
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Output};

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn parses_exact_repository_revisions() {
        let revision = parse_sync_result(
            "main",
            "fetch output\nMAI_PROJECT_BASE_SHA=base123\nMAI_PROJECT_HEAD_SHA=head456\n",
            Some("head456"),
        )
        .expect("parse sync output");

        assert_eq!(
            revision,
            ProjectRepositoryRevision {
                branch: "main".to_string(),
                base_sha: "base123".to_string(),
            }
        );
    }

    #[test]
    fn rejects_fetched_head_that_differs_from_github() {
        let error = parse_sync_result(
            "main",
            "MAI_PROJECT_BASE_SHA=base123\nMAI_PROJECT_HEAD_SHA=stale\n",
            Some("current"),
        )
        .expect_err("reject stale ref");

        assert!(
            error
                .to_string()
                .contains("expected current, fetched stale")
        );
    }

    #[test]
    fn reviewer_checkout_keeps_frozen_base_when_default_branch_advances() {
        fn checked(output: Output) -> String {
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        }

        let temp = tempfile::tempdir().unwrap();
        let author = temp.path().join("author");
        let project = temp.path().join("project");
        let cache = project.join("repo.git");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&author).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let git = |cwd: &std::path::Path, args: &[&str]| {
            checked(
                Command::new("git")
                    .current_dir(cwd)
                    .args([
                        "-c",
                        "user.name=Reviewer Test",
                        "-c",
                        "user.email=test@example.com",
                    ])
                    .args(args)
                    .output()
                    .unwrap(),
            )
        };
        let cache_path = cache.to_str().unwrap();
        git(&project, &["init", "--bare", "-b", "main", cache_path]);
        git(&author, &["init", "-b", "main"]);
        git(&author, &["commit", "--allow-empty", "-m", "frozen base"]);
        let base = git(&author, &["rev-parse", "HEAD"]);
        git(&author, &["push", cache_path, "main"]);
        git(&author, &["switch", "-c", "review"]);
        git(&author, &["commit", "--allow-empty", "-m", "review head"]);
        let head = git(&author, &["rev-parse", "HEAD"]);
        git(&author, &["push", cache_path, "HEAD:refs/pull/42/head"]);
        git(
            &cache,
            &["worktree", "add", "--detach", "../snapshot", &base],
        );
        git(&author, &["switch", "main"]);
        git(&author, &["commit", "--allow-empty", "-m", "advance main"]);
        let advanced = git(&author, &["rev-parse", "HEAD"]);
        git(&author, &["push", cache_path, "main"]);
        let command = reviewer_checkout_command(
            "https://github.com/example/repository.git",
            &ProjectRepositoryReviewTarget {
                pr: 42,
                head_sha: head.clone(),
            },
            &ProjectRepositoryRevision {
                branch: "main".into(),
                base_sha: base.clone(),
            },
        )
        .replace("/project/repo.git", cache_path)
        .replace("/workspace", workspace.to_str().unwrap());
        let checkout = || {
            Command::new("/bin/sh")
                .args(["-c", &command])
                .output()
                .unwrap()
        };

        checked(checkout());
        assert_eq!(
            (
                git(
                    &workspace.join("repo"),
                    &["rev-parse", "HEAD", "origin/main"]
                ),
                git(&cache, &["rev-parse", "refs/heads/main"]),
            ),
            (format!("{head}\n{base}"), advanced.clone())
        );

        git(&cache, &["update-ref", "refs/pull/42/head", &advanced]);
        let stale_head = checkout();
        assert_eq!(stale_head.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&stale_head.stderr).contains(&format!(
                "reviewer PR head mismatch: expected {head}, found {advanced}"
            ))
        );
    }
}
