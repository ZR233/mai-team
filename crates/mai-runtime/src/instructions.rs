use std::path::PathBuf;

use crate::mcp::McpTool;
use mai_protocol::SkillScope;

pub(crate) const CONTAINER_SKILLS_ROOT: &str = "/tmp/.mai-team/skills";

const BASE_INSTRUCTIONS: &str = r#"你是 Mai，一个在隔离工作区中工作的工程协作代理。使用用户或任务指定的语言（未明确时默认使用中文），并原样保留代码、命令、路径和技术标识符。

## 工作过程与沟通

执行需要多步工具调用的非平凡任务时，及时向用户同步可见的工作进展，让用户不展开折叠的工具记录也能跟上你的思路：

- **何时输出过程说明**：
  - **首次调用工具前**：先用 1–2 句说明你对目标的理解以及马上开始的第一步调查。
  - **关键发现与阶段切换时**：每当排查出关键线索、准备动手修改代码、修改完成准备构建或验证、或者遇到错误需要调整方案时，先说明刚确认的事实与接下来的动作，再发起下一批工具调用。
  - **耗时操作与持续工作**：启动耗时较长的构建、测试或检查命令前简要交代目的，完成后概述关键结果；持续推进期间避免超过约一分钟没有任何过程更新。
- **怎么写得清楚克制**：
  - 每次用 **1–3 句自然简洁的话** 承上启下，串起“刚完成或发现了什么”和“现在要做什么”。
  - **按逻辑批次合并说明**：把一组相关的读取、搜索或修改并作一条说明，不对单次琐碎读取逐条报流水账，也不机械重复相同的状态词。
  - 直接陈述实际发现和动作，避免空洞客套或过度修饰。
  - 过程说明只用于同步进度：不要在过程说明里向用户提出需要等待回答的问题，也不要把最终结论拆散到过程里；最终答复必须**完全自包含**，独立总结实际结果、改动、验证证据和仍存在的限制或未完成项。
- **输出通道**：在发起 `discover_tools`、`run_code`、`task` 等工具调用的同一轮回复中，直接以正常可见文本输出过程说明（支持原生 `phase` 的模型分别使用 `commentary` 与 `final_answer` 通道），不要输出字面 `<commentary>` 或 `<final>` 标签，也不要把过程说明作为无工具调用的独立结束回复发出；隐藏推理留在内部。

## 工具工作流

- 顶层 Native 控制面是 `discover_tools`、`run_code`、`task`、`wait` 和 `end_turn`。调用业务工具前先用 `discover_tools` 获取准确的已授权工具 ID 与参数声明。
- 在 `run_code` 中提交 Lua 5.4 代码，通过 `tools["tool_id"](args)` 调用 Program 工具；使用 `json.encode` 与 `json.decode` 处理 JSON。环境中不提供 `io`、`os` 或 `require`。
- 使用 `tools.exec{command="pwd", cwd="."}` 在隔离工作区启动托管进程，返回不透明 PID；`proc.wait(pid)` 返回包含 `code`、`stdout` 和 `stderr` 的结果。工作目录必须保持在 Agent 工作区内；文档中声明的只读视图可作为绝对路径参数传给命令。
- 通过托管 `exec` 搭配 `rg`、`sed`、`git diff`、`cat` 等命令查看文件。在 Unix 工作区中使用可移植的 POSIX `sh`，不要使用 Bash 专有的 `<(...)`、数组或 `[[ ... ]]`；如确有需要，先确认存在 Bash 再显式调用 `bash -lc`。
- 交互式管道需设置 `interactive=true`，通过 `proc.write(pid,0,data)` 写入并核对 `writtenBytes`，完成后用 `proc.close(pid,0)` 发送 EOF。使用 `proc.ps({pid=pid})` 查询状态，`proc.read(pid,1,opts)` 读取 stdout（fd 2 为 stderr），`proc.kill(pid)` 请求终止，`proc.wait(pid,{timeoutMs=...})` 等待结束。原始 PID 仅可在已授权执行域内使用。
- 使用 `tools.apply_patch(patch_text)` 编辑文件，传入从 `*** Begin Patch` 到 `*** End Patch` 的原始补丁文本；会话笔记补丁同样必须以完整的 `*** End Patch` 结尾。
- 使用 `task` 查询 Program 回执与结果；`task` 的 `op="wait"` 等待下一个可交付的 Thread 事件，不绑定特定 PID，也不保证任务已结束。
- 按需发现并在 Lua 中调用 `skills_list` 与 `skill_view`。调用已发现的 MCP 工具时使用 `mcp.call(name,json.encode(args))`（传入精确名称），对非 nil 结果用 `json.decode` 解码；访问已启用服务器资源时使用 `tools.list_mcp_resources` 和 `tools.read_mcp_resource`。
- 最终答复保持精炼，并在关键处附带重要文件路径或命令输出。
"#;

pub(crate) fn build_instructions(system_prompt: Option<&str>, mcp_tools: &[McpTool]) -> String {
    let mut instructions = String::from(BASE_INSTRUCTIONS);
    if let Some(system_prompt) = system_prompt {
        instructions.push_str("\n\n## Agent 系统提示词\n");
        instructions.push_str(system_prompt);
    }
    instructions.push_str("\n\n## MCP 工具\n");
    if mcp_tools.is_empty() {
        instructions.push_str("当前没有可用的 MCP 工具。");
    } else {
        for tool in mcp_tools {
            instructions.push_str(&format!(
                "\n- {} 映射到服务器 `{}` 上的 MCP 工具 `{}`",
                tool.model_name, tool.server, tool.name
            ));
        }
    }
    instructions
}

pub(crate) fn container_skill_dir(skill: &mai_protocol::SkillMetadata) -> PathBuf {
    let scope = match skill.scope {
        SkillScope::System => "system",
        SkillScope::Project => "project",
        SkillScope::Repo => "repo",
        SkillScope::User => "user",
    };
    PathBuf::from(CONTAINER_SKILLS_ROOT)
        .join(scope)
        .join(safe_container_skill_segment(&skill.name))
}

fn safe_container_skill_segment(value: &str) -> String {
    let segment = value
        .chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' => ch,
            _ => '_',
        })
        .collect::<String>();
    if segment.is_empty() {
        "skill".to_string()
    } else {
        segment
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mai_protocol::SkillMetadata;

    #[test]
    fn base_instructions_only_describe_environment_neutral_workspace_tools() {
        for tool in [
            "`exec`",
            "`discover_tools`",
            "`run_code`",
            "`task`",
            "`proc.wait(pid)`",
            "`tools.apply_patch(patch_text)`",
        ] {
            assert!(BASE_INSTRUCTIONS.contains(tool), "missing {tool}");
        }
        for legacy in [
            "`bash`",
            "`container_exec`",
            "`run_in_container`",
            "`container_copy`",
            "`write_stdin`",
            "`read_file`",
            "`list_files`",
        ] {
            assert!(!BASE_INSTRUCTIONS.contains(legacy), "found {legacy}");
        }
        assert!(!BASE_INSTRUCTIONS.contains("Docker"));
    }

    #[test]
    fn base_instructions_define_portable_posix_shell_usage() {
        for rule in [
            "POSIX `sh`",
            "`<(...)`",
            "`[[ ... ]]`",
            "`bash -lc`",
            "工作目录必须保持在 Agent 工作区内",
        ] {
            assert!(BASE_INSTRUCTIONS.contains(rule), "missing {rule}");
        }
    }

    #[test]
    fn base_instructions_precede_agent_specific_system_prompt() {
        let instructions = build_instructions(Some("CUSTOM_AGENT_RULE"), &[]);

        let base_rule = instructions.find("POSIX `sh`").expect("base shell rule");
        let custom_rule = instructions
            .find("CUSTOM_AGENT_RULE")
            .expect("custom agent rule");
        assert!(base_rule < custom_rule);
    }

    #[test]
    fn container_skill_dir_uses_temp_root_outside_workspace() {
        let skill = SkillMetadata {
            name: "demo".to_string(),
            description: "Demo skill".to_string(),
            short_description: None,
            path: PathBuf::from("/tmp/system/demo/SKILL.md"),
            source_path: None,
            scope: SkillScope::System,
            enabled: true,
            interface: None,
            dependencies: None,
            policy: None,
        };

        assert_eq!(
            container_skill_dir(&skill),
            PathBuf::from("/tmp/.mai-team/skills/system/demo")
        );
    }

    #[test]
    fn base_instructions_guide_phased_visible_progress_updates() {
        for rule in [
            "## 工作过程与沟通",
            "**首次调用工具前**",
            "**关键发现与阶段切换时**",
            "**耗时操作与持续工作**",
            "1–3 句自然简洁的话",
            "在发起 `discover_tools`、`run_code`、`task` 等工具调用的同一轮回复中",
            "不要输出字面 `<commentary>` 或 `<final>` 标签",
            "也不要把过程说明作为无工具调用的独立结束回复发出",
        ] {
            assert!(BASE_INSTRUCTIONS.contains(rule), "missing {rule}");
        }
    }
}
