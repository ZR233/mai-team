//! 工作区工具 `git_branch` 的参数与执行逻辑。

use crate::{GitError, GitExecutor, GitOutput, GitRunner, non_empty, required_text};
use pl_agent_tool::{
    Tool, ToolDefinition,
    typed::{decode_json, input_schema_for},
};
use schemars::JsonSchema;
use serde::Deserialize;

pub const NAME: &str = "git_branch";

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitBranchInput {
    /// 分支操作，默认为列举。
    pub action: Option<GitBranchAction>,
    /// 切换或创建的分支名称。
    pub name: Option<String>,
    /// 创建分支的可选起点。
    pub start_point: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum GitBranchAction {
    List,
    Switch,
    Create,
}

pub fn definition() -> ToolDefinition {
    ToolDefinition::json(
        NAME,
        const {
            pl_agent_tool::checked_tool_description(
                "List branches or create/switch the current branch.",
            )
        },
        input_schema_for::<GitBranchInput>(),
    )
    .expect("valid Git tool definition")
    .with_output_schema(crate::command_output_schema())
    .expect("valid Git command schema")
}

#[derive(Debug)]
pub struct GitBranch<E> {
    definition: ToolDefinition,
    runner: GitRunner<E>,
}

impl<E> GitBranch<E> {
    pub fn new(runner: GitRunner<E>, definition: ToolDefinition) -> Self {
        Self { definition, runner }
    }
}

impl<E: GitExecutor + 'static> Tool for GitBranch<E> {
    type Input = String;
    type Context = ();
    type Output = GitOutput;
    type Error = GitError;

    fn definition(&self) -> &ToolDefinition {
        &self.definition
    }

    async fn execute(&self, input: String, _context: ()) -> Result<GitOutput, GitError> {
        let input: GitBranchInput = decode_json(&input)?;
        match input.action.unwrap_or(GitBranchAction::List) {
            GitBranchAction::List => {
                self.runner
                    .run_plain(NAME, vec!["branch", "--list", "--all"])
                    .await
            }
            GitBranchAction::Switch => {
                let name = required_text(NAME, input.name, "name")?;
                self.runner.config.policy.validate_branch(&name)?;
                self.runner.run_plain(NAME, vec!["switch", &name]).await
            }
            GitBranchAction::Create => {
                let name = required_text(NAME, input.name, "name")?;
                self.runner.config.policy.validate_branch(&name)?;
                if let Some(start_point) = non_empty(input.start_point) {
                    self.runner.config.policy.validate_branch(&start_point)?;
                    self.runner
                        .run_plain(NAME, vec!["switch", "-c", &name, &start_point])
                        .await
                } else {
                    self.runner
                        .run_plain(NAME, vec!["switch", "-c", &name])
                        .await
                }
            }
        }
    }
}
