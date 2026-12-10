# Timeline L1 / L2 / L3 分层查询与组件化展示

本文记录重构后的会话时间线共享契约。核心理念借鉴 Anywork 的 **L1 / L2 / L3 分层分页与天然封组**，并结合主流 Agent 会话界面实践：**正文优先、阶段叙事、过程折叠、按需分层、动静分离**。

## 分层查询契约（Thread 与 Review 共用）

SSE 继续提供实时状态与提交水位推进信号；HTTP 负责读取固定切面的持久化历史。

### L1 主阅读流分页：`GET .../timeline`
- 服务端在固定持久切面（`cut`）上逆向扫描归档事件，将相邻 `Boundary`（用户消息、`Commentary` 阶段性文本输出、`Final` 最终回复、系统变更通知）之间连续的工具调用按 `(turn_id, identity_scope, call_id)` 自动封组为单条 `work_group` 摘要条目。
- 单页按 L1 可见条目计数（默认 `limit=20`，允许 `1..=40`），确保即使中间存在数十上百次工具调用，首屏依然优先直出用户的对话主线与**阶段性文本输出**。
- 单条正文内联上限提升至 `16 KiB`，仅超长正文折入 L3 按需分片展开。
- 维持显式判别联合 `continuation: { kind: "earlier", before } | { kind: "end" }`、不透明 `refresh_cursor` 与服务端裁决 `consistency: "mergeable" | "reload_required"`；`before` 与 `after` 互斥。

### L2 工作组成员按需分页：`GET .../timeline/groups/{group_ref}`
- 工作组默认折叠、零预读请求；展开时通过绑定固定切面与闭区间 `[from_sequence, to_sequence]` 的 `group_ref` 按需拉取成员页（默认 `limit=32`，允许 `1..=64`）。
- 服务端按 `call_id` 合并起止记录、还原 `parent_call_id` 父子嵌套，并生成本地化动作标题、工具类别、单行可读目标摘要、退出码与真实耗时；支持 `failures_only=true` 仅看异常步骤筛选。

### L3 单成员结构化详情与窗口分页：`GET .../timeline/details/{detail_ref}`
- 工具详情同时结合起始调用参数与交付输出，按语义返回结构化分区（执行命令、Lua 源码、Unified Diff + `+N -M` 变更统计、分流 `stdout` / `stderr`、失败原因、执行上下文键值等）。
- 任意大内容分区超过 `32 KiB` 时按 UTF-8 字符安全边界分片，前端通过 `?section=<id>&offset=<byte>` 按需续读。

## 组件与动静分离

| 职责 | 所有者 | 说明 |
| --- | --- | --- |
| L1 窗口、固定切面翻旧页、刷新一致性与取消 | `features/timeline/hooks/use-timeline-window.ts` | 单飞、切线程取消、重复游标保护 |
| 视口满屏补载与向上意图观察 | `features/timeline/hooks/use-earlier-history.ts` | 视口未满或近顶自动补载，受有限页预算约束 |
| 虚拟滚动、零跳动前插锚定与阅读意图锁定 | `react-virtuoso` (`ConversationTimeline`) | 单一滚动权威，悬浮「回到底部 / 有新动态」胶囊 |
| 实时执行态（流式正文 / 思考 / 工具 / 审批 / 停止） | `LiveActivityDock` | 互斥单卡，优先流式渲染正在生成的正文，零触碰主列表 |
| 正文排版、流式 Markdown 与代码高亮 | `Streamdown` + `@streamdown/code` + `rehype-harden` | 统一消毒与相对链接基址安全策略 |
| 技能命令面板与基础交互原语 | `cmdk` + `shadcn/ui` (`radix-ui`) + `ai-elements` | 保留 Apache-2.0 来源声明与无障碍焦点管理 |

## 视觉层级规范

1. **最终回复（`final`）**：最高视觉清晰度，文档级开放排版（无冗余角色标题行），底部保留低存在感复制图标，悬停时淡入时间戳。
2. **阶段性文本输出（`commentary`）**：一等公民高可读主前景色正文 + 左侧柔和 `2px` 钴蓝叙事轴，无多余「阶段进展」标签行，复制与时间均收纳于悬停微操栏。
3. **用户输入（`user`）**：右对齐浅蓝灰圆角气泡，超长输入自动折叠并可一键展开全文，时间与复制按钮悬停淡入。
4. **执行工作组（`work_group`）**：克制的单行折叠导轨（展示步数、工具类别分布、真实耗时与异常计数），点击展开 L2 成员树与 L3 结构化详情（含行号与增删高亮的 Unified Diff 视图）。
5. **丰富运行状态条（`ThreadStatusStrip`）与会话详情**：顶栏下方单行紧凑状态带直接外显实时/持久观察状态、**已加载技能胶囊**（含 Lua 内嵌 `skill_view`）、已连接 MCP 服务数量与列表、上下文占用进度条、累计 Token、缓存命中率与模型调用次数；完整拆解与手动刷新收纳于顶栏「会话详情」弹窗。

## Review 统一要求

Review 与 Thread 完全共用 L1 / L2 / L3 接口规范、数据层与 `ConversationTimeline` 渲染组件，Review 侧以紧凑模式适配抽屉容器并保留实时/归档切换与来源代校验。
