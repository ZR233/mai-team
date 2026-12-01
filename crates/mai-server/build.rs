#[path = "build/embedded.rs"]
mod embedded;
#[path = "build/frontend.rs"]
mod frontend;

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const ANTHROPIC_SKILLS_REPO: &str = "https://github.com/anthropics/skills.git";
const ANTHROPIC_SKILLS_BRANCH: &str = "main";
const ANTHROPIC_SKILLS_SOURCE_DIR: &str = "skills";
const ANTHROPIC_SYSTEM_SKILLS_DIR: &str = "anthropic";
const REFRESH_ANTHROPIC_SKILLS_ENV: &str = "MAI_REFRESH_ANTHROPIC_SKILLS";

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let web_dir = manifest_dir.join("web");
    let system_skills_dir = manifest_dir.join("system-skills");
    let system_agents_dir = manifest_dir.join("system-agents");
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let static_dir = out_dir.join("static");
    let frontend_build_dir = out_dir.join("web");
    let embedded_system_skills_dir = out_dir.join("system-skills");
    let embedded_system_agents_dir = out_dir.join("system-agents");
    let anthropic_skills_repo_dir = out_dir.join("anthropic-skills");
    let npm_cache_dir = out_dir.join("npm-cache");

    println!("cargo:rerun-if-env-changed={REFRESH_ANTHROPIC_SKILLS_ENV}");
    watch_dir(&system_skills_dir);
    prepare_system_skills_dir(
        &system_skills_dir,
        &embedded_system_skills_dir,
        &anthropic_skills_repo_dir,
    );
    watch_dir(&system_agents_dir);
    prepare_system_agents_dir(&system_agents_dir, &embedded_system_agents_dir);

    frontend::build(&web_dir, &frontend_build_dir, &static_dir, &npm_cache_dir);
    for directory in ["static", "system-skills", "system-agents"] {
        embedded::write_manifest(&out_dir, directory)
            .unwrap_or_else(|error| panic!("生成 {directory} 的嵌入清单失败：{error}"));
    }
}

fn prepare_system_skills_dir(source_dir: &Path, target_dir: &Path, anthropic_repo_dir: &Path) {
    if target_dir.exists() {
        fs::remove_dir_all(target_dir).unwrap_or_else(|err| {
            panic!(
                "failed to remove old system skills dir {}: {err}",
                target_dir.display()
            )
        });
    }
    if source_dir.exists() {
        copy_dir(source_dir, target_dir, should_skip_system_skill_entry);
    } else {
        fs::create_dir_all(target_dir).unwrap_or_else(|err| {
            panic!(
                "failed to create empty system skills dir {}: {err}",
                target_dir.display()
            )
        });
    }
    prepare_anthropic_skills(anthropic_repo_dir, target_dir);
}

fn prepare_system_agents_dir(source_dir: &Path, target_dir: &Path) {
    if target_dir.exists() {
        fs::remove_dir_all(target_dir).unwrap_or_else(|err| {
            panic!(
                "failed to remove old system agents dir {}: {err}",
                target_dir.display()
            )
        });
    }
    if source_dir.exists() {
        copy_dir(source_dir, target_dir, should_skip_system_agent_entry);
    } else {
        fs::create_dir_all(target_dir).unwrap_or_else(|err| {
            panic!(
                "failed to create empty system agents dir {}: {err}",
                target_dir.display()
            )
        });
    }
}

fn prepare_anthropic_skills(repo_dir: &Path, target_dir: &Path) {
    let refresh_requested = env_flag_enabled(REFRESH_ANTHROPIC_SKILLS_ENV);
    let source_dir = repo_dir.join(ANTHROPIC_SKILLS_SOURCE_DIR);

    if refresh_requested && let Err(err) = update_anthropic_skills_repo(repo_dir) {
        println!(
            "cargo:warning=failed to refresh Anthropic system skills from {ANTHROPIC_SKILLS_REPO}; using cached copy if available: {err}"
        );
    }

    if source_dir.is_dir() {
        copy_anthropic_skills(repo_dir, target_dir);
    }
}

fn update_anthropic_skills_repo(repo_dir: &Path) -> Result<(), String> {
    if repo_dir.join(".git").is_dir() {
        run_git(
            repo_dir,
            [
                "fetch",
                "--depth",
                "1",
                "--filter=blob:none",
                "origin",
                ANTHROPIC_SKILLS_BRANCH,
            ],
        )?;
        run_git(
            repo_dir,
            [
                "checkout",
                "--force",
                &format!("origin/{ANTHROPIC_SKILLS_BRANCH}"),
            ],
        )?;
        run_git(
            repo_dir,
            ["sparse-checkout", "set", ANTHROPIC_SKILLS_SOURCE_DIR],
        )?;
        return Ok(());
    }

    let backup_dir = repo_dir.with_file_name(format!(
        "{}.backup",
        repo_dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("anthropic-skills")
    ));
    if repo_dir.exists() {
        if backup_dir.exists() {
            fs::remove_dir_all(&backup_dir).map_err(|err| {
                format!(
                    "failed to remove old anthropic skills backup {}: {err}",
                    backup_dir.display()
                )
            })?;
        }
        fs::rename(repo_dir, &backup_dir).map_err(|err| {
            format!(
                "failed to move existing anthropic skills cache {} to {}: {err}",
                repo_dir.display(),
                backup_dir.display()
            )
        })?;
    }
    let parent = repo_dir.parent().unwrap_or_else(|| {
        panic!(
            "anthropic skills repo dir {} has no parent",
            repo_dir.display()
        )
    });
    fs::create_dir_all(parent).unwrap_or_else(|err| {
        panic!(
            "failed to create anthropic skills repo parent {}: {err}",
            parent.display()
        )
    });
    let clone_result = run_git(
        parent,
        [
            "clone",
            "--depth",
            "1",
            "--filter=blob:none",
            "--sparse",
            "--branch",
            ANTHROPIC_SKILLS_BRANCH,
            ANTHROPIC_SKILLS_REPO,
            repo_dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_else(|| {
                    panic!(
                        "anthropic skills repo dir {} does not end in valid utf-8",
                        repo_dir.display()
                    )
                }),
        ],
    )
    .and_then(|_| {
        run_git(
            repo_dir,
            ["sparse-checkout", "set", ANTHROPIC_SKILLS_SOURCE_DIR],
        )
    });

    if let Err(err) = clone_result {
        if repo_dir.exists() {
            let _ = fs::remove_dir_all(repo_dir);
        }
        if backup_dir.exists() {
            let _ = fs::rename(&backup_dir, repo_dir);
        }
        return Err(err);
    }
    if backup_dir.exists() {
        fs::remove_dir_all(&backup_dir).map_err(|err| {
            format!(
                "failed to remove old anthropic skills backup {}: {err}",
                backup_dir.display()
            )
        })?;
    }
    Ok(())
}

fn run_git<const N: usize>(working_dir: &Path, args: [&str; N]) -> Result<(), String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(working_dir)
        .output()
        .map_err(|err| {
            format!(
                "failed to execute git in {}; install git first: {err}",
                working_dir.display()
            )
        })?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "git {} failed in {} with status {}: {}",
        args.join(" "),
        working_dir.display(),
        output.status,
        stderr_or_stdout(&output)
    ))
}

fn copy_anthropic_skills(repo_dir: &Path, target_dir: &Path) {
    let source_dir = repo_dir.join(ANTHROPIC_SKILLS_SOURCE_DIR);
    if !source_dir.is_dir() {
        panic!(
            "anthropic skills clone did not contain {}",
            source_dir.display()
        );
    }
    copy_dir(
        &source_dir,
        &target_dir.join(ANTHROPIC_SYSTEM_SKILLS_DIR),
        should_skip_anthropic_skill_entry,
    );
}

fn watch_dir(path: &Path) {
    if !path.exists() {
        return;
    }
    for entry in fs::read_dir(path).unwrap_or_else(|err| {
        panic!(
            "failed to read frontend directory {}: {err}",
            path.display()
        )
    }) {
        let entry = entry.unwrap_or_else(|err| panic!("failed to read frontend entry: {err}"));
        let path = entry.path();
        if path.is_dir() {
            watch_dir(&path);
        } else {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

fn copy_dir(from: &Path, to: &Path, should_skip: fn(&OsStr) -> bool) {
    fs::create_dir_all(to)
        .unwrap_or_else(|err| panic!("failed to create directory {}: {err}", to.display()));
    for entry in fs::read_dir(from)
        .unwrap_or_else(|err| panic!("failed to read directory {}: {err}", from.display()))
    {
        let entry = entry.unwrap_or_else(|err| panic!("failed to read directory entry: {err}"));
        let source = entry.path();
        let file_name = entry.file_name();
        if should_skip(file_name.as_os_str()) {
            continue;
        }
        let target = to.join(entry.file_name());
        if source.is_dir() {
            copy_dir(&source, &target, should_skip);
        } else {
            fs::copy(&source, &target).unwrap_or_else(|err| {
                panic!(
                    "failed to copy {} to {}: {err}",
                    source.display(),
                    target.display()
                )
            });
        }
    }
}

fn should_skip_system_skill_entry(file_name: &OsStr) -> bool {
    matches!(file_name.to_str(), Some(".DS_Store"))
}

fn should_skip_system_agent_entry(file_name: &OsStr) -> bool {
    matches!(file_name.to_str(), Some(".DS_Store"))
}

fn should_skip_anthropic_skill_entry(file_name: &OsStr) -> bool {
    let Some(name) = file_name.to_str() else {
        return false;
    };
    name == ".DS_Store" || name.starts_with('.')
}

fn env_flag_enabled(name: &str) -> bool {
    env::var(name).ok().is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn stderr_or_stdout(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    } else {
        stderr
    }
}
