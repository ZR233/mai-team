# Review 与 Thread 使用同一套 Timeline

## 目标与已核实事实

用户明确要求 Review 使用同一套 timeline。本轮基于 PR #56 的 `527c4c66fbe0dff374077eeb96a27ca5a8613d64` 继续实施。原 Review 虽复用条目投影和消息组件，仍单独本地切页、拼接实时快照，并未使用 Thread 的窗口、详情和 Virtuoso 容器；这些平行路径应删除。

Review attempt 通过 `projectId/runId` 定位。Reviewer agent 可以复用，attempt 的真实隔离边界是已提交的 `input_id`，真正 Turn ID 可能到收尾才确定。不能将 reviewer UUID 当成“该 attempt 的完整历史”。

存活的 reviewer 在资源与 Thread 生命周期允许时可经 Thread SSE 观察，但该订阅是整个 Thread，不提供 attempt 隔离。普通删除会登记会话退役，底层归档到保留期才清除；清除后仍需依赖 Review 自身留存的 `history_json`。

保留的 `ThreadTurnHistory` 包含投影后的 item、ordinal、revision 与展示信息，不保留原始 effect 游标和片段位置。因此不能假定运行中会话与保留归档有相同的行坐标，也不能仅把 Review URL 替换成 Thread URL。

## 统一的边界

两处都使用同一个来源化 Timeline 入口：

- Thread 来源由产品 Thread 身份定位。
- Review 来源由项目与 run 定位；服务端验证项目归属，并解析该 run 的 reviewer、input 与归档状态。
- 页面只负责选择来源及呈现领域状态，不在 Review 页面维护另一套窗口、详情或滚动状态机。

共享实现负责响应类型、游标、行数及响应字节预算、前插和增量合并、恢复、详情分页、条目投影与虚拟化。差异只留在可信来源解析和读取适配：一侧读会话 effect，一侧在必要时读持久化的 Review 投影归档。

应优先复用已有负责会话读取和 timeline 投影的模块，提取聚焦的公共协作单元；不要把 Review 业务判断或分页实现继续堆进 `AgentRuntime` facade。不为这个适配另造前端框架、runtime 或滚动 owner。

## Review 数据来源与生命周期

1. **未绑定输入**：返回明确的等待状态，不回退成 reviewer 的全 Thread 历史；界面使用共享等待或空态组件。
2. **运行中**：只读取该 run 已绑定 input 的会话记录。分页扫描可以遇到其他 input 的不可见记录，但不得把它们作为内容或详情返回；稀疏页续读及预算仍遵循共享规则。
3. **完成后**：使用该 run 保留的投影归档。即使 agent 或底层会话已清理，仍能阅读已保存的历史。
4. **没有保留历史**：明确不可用，不伪造空 Turn、完整详情或重建不属于该 attempt 的数据。

来源解析是访问策略；来源适配是存储表示转换。两者不得扩展为 Review 专属页面装配器或平行的分组规则。Review 已存的 `history_json` 不删除、不破坏；不引入不必要的表迁移。投影归档缺失的原始输入、输出或字节不能伪称已留存，详情只交付真实可用内容。

当前归档存储是 JSON 快照。响应预算不等于 SQLite 物理 I/O 或 JSON 解码预算，不宣称本次已经把既有快照存储改成逐行物理读取。

## 来源代与共享游标

统一页面提供 opaque `refresh_cursor`；最新刷新将其作为 `after` 传回。该游标绑定 scope、来源代和水位，旧页 `before` 与详情锚点也绑定相同身份。Thread 和 Review 均使用该协议，不保留旧数字 `after`。

来源代用于区分 Review 的运行中会话与完成归档。归档 ordinal 不可冒充原始 effect sequence。来源代变化时：

- 最新刷新明确返回 `reload_required`，不得将两种坐标的行无缝拼接；
- 旧页与详情锚点失效，给出可识别的恢复结果，不静默读取其他来源；
- 共享数据层取消或忽略旧在途响应，明确重载后重置窗口、展开状态和自动加载预算。

跨项目、跨 run、跨 Thread 的游标或详情来源必须拒绝。切换 attempt 使用不同的共享缓存 scope，不能复用上一次 attempt 的行、详情缓存或在途结果。

## 前端与接口职责

将现有 Thread timeline 数据 hook、API、详情加载、行与 Virtuoso 容器整理成真正共享的模块。Thread workspace 和 Review activity 只传入来源、刷新信号及必要的展示上下文。

Review run detail 的 HTTP 响应不再内嵌整段 `history.items`。保留状态、结论与 timeline 绑定/等待信息；持久化模型与 HTTP DTO 分离，避免为缩小响应而破坏内部归档存储。所有内部调用方、类型、夹具与测试同步替换，不保留旧新两种 history 消费路径。

运行中的 Thread SSE 仅向共享窗口提供 `historyAdvanced` 等刷新信号，不把 reviewer 的整条快照拼进 Review 内容。项目事件和现有 run 状态查询用于发现 input 绑定和归档完成；现有绑定本身不发提交信号，不能假定一个项目事件解决全部刷新。停止后的 SSE 或 agent 清理不应阻止留存归档读取。

Review 外层保留 PR/job/attempt 选择、审核状态和结论。移除旧本地 40 条切页、独立 `LiveReviewTimeline` 内容拼接以及整段归档的旧响应消费者。Thread 与 Review 使用同一套消息、活动摘要、详情和可访问交互，继续由 Virtuoso 独占虚拟化、前插锚定和底部跟随。

## 验收与交付

- 从代码调用链证明两处经过相同窗口、详情和 viewport，而非仅相同 class。
- 覆盖同 reviewer 的两个 input 隔离、未绑定输入、归档完成来源代变化、agent/会话清理后读取、无保留详情、错误 scope 游标和 UTF-8 详情。
- 浏览器覆盖 Review 的历史续读、详情与下一片、运行刷新、切 attempt 取消、阅读锚定与回底；保留状态与结论，核对 Thread 无回归。
- 采集 Review 桌面、展开和窄屏实际截图并标明隔离数据；不能用 UI mock 证明真实持久化或 SSE。
- 开发阶段快速检查，稳定后独立集中验收；仅复验受影响路径，复用仍适用证据。
- 在既有 PR #56 上普通推送补充提交、验证和截图；不合并、不部署。
