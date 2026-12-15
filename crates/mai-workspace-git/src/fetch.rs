//! 工作区工具 `git_fetch` 的参数与执行逻辑。

use crate::{
    GitCredentialOperation, GitCredentialProvider, GitError, GitExecutor, GitNetwork, GitOutput,
    non_empty,
};
use pl_agent_tool::{
    Tool, ToolDefinition,
    typed::{decode_json, input_schema_for},
};
use schemars::JsonSchema;
use serde::Deserialize;

pub const NAME: &str = "git_fetch";

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct GitRemoteInput {
    /// 远端名称，默认为 origin。
    remote: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GitFetchWire {
    /// 远端名称，默认为 origin。
    remote: Option<String>,
    /// 可选的远端引用规则。
    refspec: Option<String>,
    /// 是否清除过期的远端跟踪引用。
    #[serde(default = "default_true")]
    prune: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(from = "GitFetchWire")]
pub struct GitFetchInput {
    remote: GitRemoteInput,
    pub refspec: Option<String>,
    pub prune: bool,
}

impl From<GitFetchWire> for GitFetchInput {
    fn from(wire: GitFetchWire) -> Self {
        Self {
            remote: GitRemoteInput {
                remote: wire.remote,
            },
            refspec: wire.refspec,
            prune: wire.prune,
        }
    }
}

impl GitFetchInput {
    pub fn remote(&self) -> Option<String> {
        self.remote.remote.clone()
    }
}

fn default_true() -> bool {
    true
}

pub fn definition() -> ToolDefinition {
    ToolDefinition::json(
        NAME,
        const {
            pl_agent_tool::checked_tool_description(
                "Fetch from the repository remote using host-injected credentials.",
            )
        },
        input_schema_for::<GitFetchInput>(),
    )
    .expect("valid Git tool definition")
    .with_output_schema(crate::command_output_schema())
    .expect("valid Git command schema")
}

#[derive(Debug)]
pub struct GitFetch<E, P> {
    definition: ToolDefinition,
    network: GitNetwork<E, P>,
}

impl<E, P> GitFetch<E, P> {
    pub fn new(network: GitNetwork<E, P>, definition: ToolDefinition) -> Self {
        Self {
            definition,
            network,
        }
    }
}

impl<E: GitExecutor + 'static, P: GitCredentialProvider + 'static> Tool for GitFetch<E, P> {
    type Input = String;
    type Context = ();
    type Output = GitOutput;
    type Error = GitError;

    fn definition(&self) -> &ToolDefinition {
        &self.definition
    }

    async fn execute(&self, input: String, _context: ()) -> Result<GitOutput, GitError> {
        let input: GitFetchInput = decode_json(&input)?;
        let remote = non_empty(input.remote()).unwrap_or_else(|| "origin".to_string());
        let policy = &self.network.runner.config.policy;
        policy.validate_remote(&remote)?;
        let refspec = non_empty(input.refspec);
        policy.validate_fetch_refspec(refspec.as_deref())?;
        let mut args = vec!["fetch"];
        if input.prune {
            args.push("--prune");
        }
        args.push(&remote);
        if let Some(refspec) = refspec.as_deref() {
            args.push(refspec);
        }
        self.network
            .run(NAME, args, GitCredentialOperation::Fetch, remote.clone())
            .await
    }
}
