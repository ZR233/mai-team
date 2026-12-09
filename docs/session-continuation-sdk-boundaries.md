# SDK 接入与冷控制边界补充

本文由主代理维护，补充《会话接续与 session note 设计》。原有 Job 租约、真实 Input/Turn 身份、已有持久回执、恢复归属及非破坏性约束不变。

## 复用 SDK 成品注册

Native 顶层控制固定为 `discover_tools`、`run_code`、`task`、`wait`、`end_turn`。其中 `wait` 与 `end_turn` 直接使用 SDK 的 `register()`，只附加产品展示契约。不自行拼装 schema、inline 标记、权限能力或平行控制工具包装。

这既避免重复实现，也保证注册的顶层暴露、执行方式与计时/结束能力位符合 SDK 的同一份契约。数量正确不等于注册有效。

## 冻结快照脚本只有一套校验

两种策略共用目录、非 symlink、Git common-dir、干净状态及 detached HEAD 校验；存活路径只输出一行 `existing <真实SHA>` 并退出。

只有快照缺失时才展开策略尾段，不用 `eval` 或包含脚本文本的动态变量：

- `ExistingOnly`：明确失败，不创建目录、prune/add worktree、清卷、克隆或重新生成快照。
- `CreateIfAbsent`：沿原创建能力生成快照，只输出一行 `created <真实SHA>`。

恢复调用全链只允许一次 `ExistingOnly`，不因内存上下文丢失落到创建路径。原可变工作卷与合法产物保留。

## 冷控制按 SDK 实际可表达的事实返回

产品取消请求与 SDK 暂停记录不能混为一谈。共享取消规划只选择目标的真实执行身份或未消费输入，常驻及临时控制 owner 共用正式 SDK 控制原语。

1. 目标 turn 有匹配的持久 `execution.id`：使用 `interrupt_execution(expected)`。它不要求活跃模型任务，可以形成目标来源的 `UserStop`。保存之后关闭时必须保留该 `UserStop`，不能再变成可自动恢复的 `HostShutdown`。
2. 目标是尚未消费的受理输入：使用 `discard_input`，保留 `Discarded` 事实。取消该输入不意味着取消其他输入。若仍有其他待处理工作，接受 SDK 在临时 owner 关闭时形成自己的 `HostShutdown` 点，后续只恢复未取消的工作。
3. 存在目标 Running turn，但没有可核对的 execution 身份或身份不匹配：明确返回不支持本次取消的错误，保留现场且零状态写入。不能吞 `InvalidIdentity`、把 `Ok(false)` 当成功，也不能退回取消当前其他 turn。
4. 已完成的目标可以幂等返回；不存在或归属不明的目标不能被描述为已经产生取消事实，不能越会话操作。

冷 owner 不装配模型、工具或普通执行缓存，不驱动 pending，不先恢复模型执行再抢着取消。继续复用产品 lifecycle 互斥、Session 独占租约、`restore_without_model`、writer attach、SDK 持久化和关闭能力，不新增产品侧停止日志、reason 镜像、marker 或对 Current 的手工编辑。

### 已确认限制

v6.81.0 公开 SDK 控制面不能对 `execution=None` 且仍有 Running turn 的旧暂停点形成可核验 `UserStop`。本轮不修改 SDK 上游，也不绕过校验。此类冷取消明确失败；不能称完整冷取消已实现。该限制不改变 HostShutdown/ProcessInterrupted 的正常接续目标，也不允许在 startup 收尾旧数据库 Run 时取消可恢复 SDK 暂停点。

SDK 的 `UserStop` 是停止执行的持久事实，turn 的最终结算可由 SDK 后续生命周期处理；不能为了让表面 turn 状态立即变终态而自行改写记录。验收要核对目标来源、`UserStop` 持久化、关闭后的 reason，以及产品自动恢复排除 UserStop；仅剩 Running 记录本身不等于仍获准自动运行。

## 读取与执行生命周期分离

用户已明确要求从根本时序和架构修复。此前“冷 Review 无 context 时返回 409”的设计废止；未合入候选 `3cc1e582` 不得构建或部署，不以提前拒绝、换状态码、降级日志或 try/catch 兜底替代以下职责分离。

会话详情、快照、active turn 与 SSE 是观察接口，不负责创建或驱动执行 owner。它们不得调用 `ensure_thread`、取得 Session 写端/环境租约、启动容器或 MCP，也不得触发 pending 驱动与恢复。读取是否成功不应依赖 Job worker 是否已经装配执行环境。

读侧复用 SDK 自身导出的 `HistoryExport.state`、产品既有 `SessionReadLease` 历史页与同事务持久水位，以及已有快照/历史投影。零切面且确有 Current 时只用 SDK 公开 `to_paused_snapshot()` 纯投影，并明确标为 checkpoint 来源；它不冒充已提交切面。无任何 SDK 事实时只陈述真实实体元数据与 uninitialized，不强写创世 export、不伪造空快照、不用临时 `restore_without_model` owner 补读路径。具体协议、发布与订阅时序以 [会话观察与执行生命周期分离](thread-observation-lifecycle.md) 为准。

观察订阅的生命周期要独立于执行 writer 和 owner。冷态读取权威持久切面；执行 owner 真正就绪后，按同一运行代、水位和游标契约衔接现成实时观察 feed，避免遗漏、重复与旧运行代混入。现成的 `HistoryAdvanced`、断线游标及提交切点校验应收敛复用，不另建影子持久状态或靠轮询猜测就绪。

Review 执行 owner 仍由持 Job 租约的 worker 负责：恢复原冻结视图与原卷、附加完整 context、准备工具和 writer 后，才一次性发布完整 owner 并驱动 SDK 接续。通用观察路径退出执行创建责任，不能发布半装配或无工具的通用 resident。既有用户停止、取消身份、恢复归属与外部副作用约束保持不变，不为此次读写分离另造命令队列或扩大业务语义。

只读接口的 live-only 字段、初始观察事实、冷到热衔接屏障及组件 API，需据实际公开能力与既有产品实现定稿。缺少事实时明确缺口，不把私有宿主实现冒充 SDK API，也不能以看起来正常的空值代替真实未知。原 HTTP 日志缺 method/path/身份的限制仍须保留；不能声称已唯一定位具体请求。

## 验证与交付口径

遵守用户要求，不运行测试。源码静态核对与编译通过只说明对应范围可构建，不证明业务成功。部署前绑定最终完整提交与程序指纹，正式启动后观察原会话历史、同 Job/head 的接管、后续模型/工具事件、session note 和提交回执。

无真实 note 或提交回执样本时明确记为未验证；不制造模型任务、盲重放已完成外部操作，或用健康检查代替业务验收。7efb9a1 已被静态打回，其构建产物禁止部署。
