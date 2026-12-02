# Mai 与 any-agent 的职责边界

[Mai #50](https://github.com/ZR233/mai-team/issues/50) 以 Anywork 的 `any-agent` SDK 作为唯一执行实现。SDK 提供空白 Agent、类型化工具注册、输入、模型循环、上下文压缩、运行时更新及恢复。Mai 的依赖固定到包含 SDK 的 Anywork Git 提交。选用的独立工具家族使用同一提交。

## 产品身份与运行时

Mai 保存项目、任务、业务 Agent ID、工作区和 Docker 资源，以及 GitHub Review Job、Run、提交意图和回执。一个薄注册表协调同一业务 ID 的装配、恢复与关闭。并发准入共享一个装配槽和同一个 SDK Agent。准备失败释放预留，资源关闭失败保留可重试的所有者。关停先停止准入，再等待装配和关闭。

Agent 接收配置解析后的模型路由以及 Mai 的角色与业务指令。初始指令在新建时固定，恢复沿用已经保存的状态。工作区、只读参考、MCP 或 Skill 等动态事实按当前授权更新。模型、工具与绑定资源使用 SDK 的原子运行时更新，队列中的输入在新租约及工具成功发布后才能继续执行。模型切换、压缩和冷恢复须保持同一工作区事实及权限语义。

Mai 服务端根据任务状态创建并运行规划、执行和审查阶段，按任务关联这些会话及工作区。普通对话、维护、任务和自动 Review 均使用相同的 SDK 装配路径。子智能体分派、父子消息和报告从模型工具目录、产品提示及在线执行路径撤除。

## 工具注册与物理执行

| 能力 | 通用实现 | Mai 提供的资源和策略 |
| --- | --- | --- |
| 命令和 stdin | `pl-tool-command` | 同一个受管容器进程、授权 cwd、受限输出和产物归档。取消后等待原操作退出并排空 |
| 文件 | `pl-tool-filesystem` 与已有产品读工具 | 冻结路径根、读写权限、符号链接策略、`read_file`/`list_files` 分页与文件摘要 |
| Git | `pl-tool-git` | 容器执行、项目凭据与允许的 Git 操作 |
| MCP | `pl-tool-mcp` | 允许的配置与开关、sidecar 或 HTTP 路由、运行时租约、媒体保留 |
| Skill 与搜索 | `pl-tool-skill`、`pl-tool-search` 和 SDK hosted tool | 来源、禁用策略、Review 固定版本、服务选择和授权 |
| 业务工具 | SDK 的 typed 注册 | 任务计划和审查、产物读写、GitHub API 以及 Review 队列的业务授权 |
| 控制工具 | SDK 显式注册 | 按角色安装实际需要的交互、后台任务和结束轮次等工具 |

声明、发现、执行和恢复使用同一授权工具目录。工具刷新失败保留上一份可用目录，等待其在途调用收尾后释放原租约。MCP HTTP 与容器 stdio 保留各自的执行域。配置查询仅返回脱敏字段和状态。

文件和命令从同一 Docker 工作区租约获取能力。Mai 在容器内按 POSIX 路径实施限制。共享只读参考和 reviewer 的 `/project/repo` 由已核验的挂载提供，Review 可在其一次性工作区写入，参考源保持只读。

## Review 与项目仓库

项目 Docker volume 保存项目的仓库。bare mirror 用于 fetch 与派生隔离工作区，默认分支 working tree 提供项目上下文。项目创建、启动修复、默认分支 push 和 Review preparation 在项目级同步锁下更新，并保护维护者 workspace 的改动。

自动 Review 由 Mai 的持久队列发起。一个被冻结的 `ProjectReviewContext` 同时携带 Review 身份、精确 PR head、项目只读视图和 Skill 来源。新建时随 reviewer 身份原子发布。恢复时先取得完整上下文，再准备容器、MCP 与 SDK 工具。Review 场景注册 findings 笔记、授权 GitHub 工具和必要的本地工具，产品指令与其清单对应。

发布前再次核对 GitHub 的当前 PR head。保存提交意图及真实回执，将 Review 与对应的输入、轮次、推理结算和工具结果关联。重复请求凭已有持久业务事实对账。Job 的 `reviewer_agent_id` 是执行归属，项目的当前 reviewer 字段是其投影。

## 观察、历史与计费

Mai 的协议与存储分别由 `mai-protocol` 和 `mai-store` 定义。API 和 Web 读取 Mai 的业务资源与运行时投影。SDK 的 `AgentSnapshot` 及同源游标提供实时基线，`AgentCommittedEvent` 提供有序提交。断线或 `EventGap` 由持久历史补齐。项目、任务、账务和设置等产品事件使用独立事件流。

用 SDK 的类型化账本记录推理结算。按原始结算身份去重，归档保存未知用量和计费覆盖状态。Review Job/Run 拥有自己的业务关联与回执。会话的持久化与保留期删除见[会话存储租约](session-store-lifecycle.md)，旧会话备份与设置升级见[配置迁移与 runner 验收](any-agent-upgrade.md)。
