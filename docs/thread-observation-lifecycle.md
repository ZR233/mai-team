# 会话观察与执行生命周期分离

本文由主代理定稿。目标是从职责与时序上消除“读会话会启动执行环境”的耦合，不采用 409/503、临时无模型 owner、空快照或错误吞并兜底。此前候选 `3cc1e582` 废止，不进入本次实现；新实现从 `57b8023` 起步。

## 1. 范围与已验证基线

SDK 固定 anywork v6.81.0 / `55b2006737be8cfe898630fb48d397b5ec0699b0`。已有 SDK 恢复机制、Job 租约、Input/Turn 身份、冻结快照和预算修正保持不变。`937318d` 已通过真实正常停服重开，使 PR224、PR3266 从 HostShutdown 暂停点接续到新 SDK turn 和后续工具，未重发完整 prompt。

本次协调修改 `mai-sessions` 读侧水位通知、执行 registry 的只读发布口、runtime 观察协调、`mai-protocol` 及同仓 `crates/mai-server/web`。不修改 SDK 上游，不改存储格式、不新增持久表或恢复日志，不另造命令队列、扩大 Review 取消语义或改变既有恢复策略。

## 2. 读与执行是不同责任

`get_agent`、`thread_snapshot`、`active_thread_turn_history` 和 SSE 观察入口统一依赖只读观察服务，删除这些路径的 `ensure_thread`。读取不得取得 Session 写端、装配工具、预热容器/MCP、驱动 pending、恢复 execution 或创建执行 owner。

Session 的观察者可先于执行 owner 存在。实体元数据、持久观察事实和当前实时观察分别描述，不用“当前没有 owner”冒充“没有历史”，也不用旧观察中的 Running/Closed 推断当前执行状态。

执行创建仍走现有命令与 worker 路径。Review 由持 Job 租约的 worker 准备原冻结视图和原卷、attach context、完成工具/resources/writer 后，再发布完整 resident 并显式 resume/start。读取退出这条创建链；不把等待 worker 的业务前提变成读错误。不扩大为新的 Review 命令队列或重写现有控制入口。

## 3. 单一观察事实模型

读服务按真实生命周期构建一个 `ThreadReadView`，不是按异常依次尝试若干兜底：

| 来源 | 成立条件 | 权威数据与限制 |
|---|---|---|
| `live` | registry 中完整发布、仍可观察的同代 owner 存在 | SDK 原生 `AgentSnapshot` 与每订阅独立的观察 feeds；使用现有 base 平移 |
| `durable` | 冷态基线或历史重放，archive 水位 C>0 | 同事务读出的 `HistoryExport.state`、cursor 和 runtime_epoch；它是持久切面，不是当前实时状态 |
| `checkpoint` | 无实时源、水位 C=0、确有 Current | SDK 公开 `ThreadCurrentState::to_paused_snapshot()` 的纯投影，标注 `saved_runtime_epoch`；不是已提交历史切面，不能与 export 混排 |
| `uninitialized` | 无实时源、C=0、无 Current 和 export | 仅陈述已存在的产品实体元数据与“尚无 SDK 观察事实”；不推断从未执行，不构造 SDK 空快照 |

archive 水位大于零却找不到对应切面、格式/锁/校验错误等仍然是错误，不降级成 `checkpoint` 或 `uninitialized`。缺失与错误必须区分。

`Current` 不含提交序号和完整 turns。`to_paused_snapshot()` 是 SDK 的合法暂停态投影，但会把物理 lifecycle 设为 Open、清除实时 execution、从零编号；调用者保留来源 lifecycle/execution 事实，不把该结果说成原保存态仍 Open 或存在当前执行。仅在 C=0 时使用，读后复核水位/发布代未变化；发生变化就重新建立观察切点，而非混合两代数据。

## 4. 协议明确来源与未知状态

新增必需的 `ThreadObservation`，使用带 `kind` 的类型化枚举：

- `live` / `durable` / `checkpoint`：`epoch` 使用 SDK 原生 RuntimeEpoch 的 UUID 字符串；`durableThrough` 是宿主 archive 单调游标。
- `uninitialized`：无 epoch，`durableThrough=0`。

同版 `ThreadNotificationEnvelope.epoch` 一并改为同一原生 UUID 字符串，删除有损 `connection_epoch` 哈希路径，不保留两套运行代身份。Web 本地连接 generation 仍是自身计数，不与 SDK epoch 混同。

`ThreadSnapshot` 新增必需 `observation`。schemaVersion 递增一版，Rust 生产者、TS 生成物、严格校验器与 reducer 同步更新，不保留双版本解析或兼容兜底。

**提交批次补充优先**：以同目录 `thread-commit-batch-contract.md` 为提交边界与完成重放的最终契约。一 SDK `ThreadEffectBatch` 对应一个含 `changes` 数组的增量 envelope，替换旧单数 notification；revision 为真实提交切点，不是逐变化帧计数。纯瞬态完整 Snapshot 不造提交；删除任意 16 条终态去重和裸 revision 断点，以真实提交身份幂等重放，不承诺 SDK 未提供的全程恰好一次。下文“通知”按该批次解释；如与旧完成去重措辞有冲突，以此补充为准。

增量通知不等于实时通知：既有 typed Notification 同时承载 live 提交与 durable 历史重放。每段先有完整来源基线；只有 live 或 durable 基线可消费同 epoch、连续 revision 的 Notification，checkpoint/uninitialized 不得直接接入提交增量。首次持久提交必须先从 checkpoint/uninitialized 完整 rebase 到 durable，再发送后续持久增量。来源键为完整 observation kind 与 SDK epoch，不能把三种非 live 来源折成同一个布尔值；任一来源或 epoch 变化，即使 revision 相同也重新发完整基线并退役旧 feed。

durable 增量只推进真实历史：允许真实终态的 TurnCompleted、持久 InteractionChanged、持久 usage/skills 的 ThreadRuntimeUpdated；不得写成当前 ThreadStatusChanged、ActivityChanged、StorageChanged、TurnStarted/TurnUpdated，不得把当前 MCP 或活动轮伪造成已知。服务端复用来源感知投影生成增量；Web 对合法历史增量保持严格身份、连续性与历史事件范围校验，不一律拒绝冷态，也不静默忽略不合法的当前状态变更。durable 段的通知 revision 必须等于该真实 archive cursor，其 durable 水位可按这一持久事实推进且不超过已投影范围；live revision 不能反推持久水位，仍由真实持久通知/切面推进。

完成变更只来自 SDK effect 携带的真实非 Running turn 记录，不能以 previous.active_turn 为空推导。每笔真实提交只构造一个批次、批内同一终态事实只映射一次；合法回填/rebase/重连可重新交付同一 SDK 提交，消费方以真实提交身份幂等归约，不触发任何业务执行。一个 turn id 后续还可合法产生新终态，删除按 id 或任意容量滑窗的去重，不承诺 SDK 未提供的全程恰好一次，也不新增持久去重旁表；细节以提交批次补充为准。

正常发布竞争和显式 lag 通过真实来源通知、原子基线与持久回填收敛；一次重选未得到新事实就回到相应通知等待，不在同一事实切面自旋。不采用任意 MAX_RECOVERIES 次数后关闭、要求客户端重连来替代正确状态机；真实格式、存储、游标缺口和校验错误仍显式失败，不吞错、不空快照回退。

`AgentDetail` 增加同一 `observation`，其 thread 元数据与 usage 来自同一读视图。active-turn 返回 `ThreadActiveTurnObservation { observation, history? }`；`history` 保留原 `ThreadTurnHistory` 的完整 `turn`、`items`、`context_disposition` 载荷，不缩成 `Option<Turn>`。不把“当前不可观察”与“实时已确认无活动轮”混为一谈。

所有内部调用方也须适配：不能把 `Unobserved`、冷态 `active_turn=None` 或新响应中的缺失值当作 execution 已结束。执行等待/取消收尾使用已有 SDK 执行控制和持久终态原语，不经公共读 DTO 猜测业务完成；不因读取无实时源而重建执行 owner。

执行等待的完成条件直接来自既有 `completed_thread_turn_by_identity` / `SessionReadLease::completed_turn` 的真实持久终态。Input 与 Turn 两类身份均先查终态，不能以 `snapshot.turns` 中仍有该 turn 或存在 input_id 为查询门槛；新 SDK 的活动窗口只保留 Running，恢复 turn 结束后消失不是 Unknown，也不能凭消失直接成功。先登记持久提交通知，再查终态，并在 SDK 观察或持久提交通知到达后重查，避免 SDK 终态已发布而 SQLite 尚未落盘时错过最后一次提交。Input 的显式丢弃/拒绝与执行终态分开，Consumed 不等于执行完成；保留真实错误、取消和存储失败语义。实际终态让原 await 自然返回、进入既有 finish_attempt 并结束 heartbeat，不手工补 Run、不凭 receipt 强标成功、不依赖租约过期扫描。

给 `ThreadStatus` 增加 `Unobserved`：非 live 来源使用该状态，UI 根据来源显示“尚无观察数据”或“尚未连接实时状态”，而非默认 Idle。live 保留现有真实 SDK 状态投影。冷态不把物理 owner 的 preserve-close 映射成逻辑会话归档：对仍存在的实体，不因历史 SDK lifecycle=Closed 设置 archived=true；实际删除/归档事实仍按产品自身约束处理。

此规则包括 durable 切面中 lifecycle=Closed 的情况：当前非 live 状态仍为 Unobserved，不能因此声称会话已归档。保存态自身的 lifecycle/execution 作为来源事实保留，不从 paused 投影硬编码的 Open/None 推断；它们也不等于产品逻辑归档。

非 live 来源下：

- 当前 `active_turn` 不提供；历史轮、原上下文与工具记录继续由现有 turns/timeline 读取。
- transient `activity` 与当前 `storage` 诊断不提供，不能展示上一 owner 的 attached/fault/progress 为当前事实。持久水位仍通过 observation/HistoryAdvanced 准确提供。
- usage、active skills、已持久 interactions 等沿 SDK 的真实持久事实投影，不重算或重置累计值；没有 SDK 事实时不覆盖产品已有累计事实为零。
- `active_mcp_servers` 改为可空观察字段：live 的空数组表示已知无活动连接；冷态缺失表示未知。Web 显式展示未知，不用 `?? []` 混同两者。其他依赖实时字段按同一原则，不以 serde 跳过后的 false/None 冒充已确认状态。

上述是单一 source-aware 投影，不复制第二套 SDK 投影。已有 `project_thread_snapshot`、usage/skills/history 投影继续复用；`uninitialized` 只构建产品元数据视图，不调用生产的 `ThreadSnapshot::empty` 或 `Default` SDK 快照。

## 5. 持久发布通知属于 Session，而不是 writer

把已有 `HistoryWriter.published` 的 watch 发布归属上移到 `SessionDirectory` 的既有 Slot。writer 和 read lease 订阅同一个 archive 水位，不建立第二份计数器或持久表。

Slot 的初值从真实 archive 水位读取/单调合并；读者在 writer 出现前即可订阅。writer 成功 append 后才推进该水位，不能以 SDK `flush()` 或 accepted sequence 代替 durable。进程重启仍由现有 archive 重建；reader 不初始化 Agent 数据目录或 archive。

沿用既有读锁、Slot 剪枝、subscription guard 与关闭释放机制，不让订阅持有 writer 或妨碍正常的 writer 交接。既有只读访问锁文件是协调材料，不是执行初始化。

Slot watch 仅作“数据可能前进”的通知，不能充当读基线；基线始终取 archive 同事务切点 C。Slot 可惰性播种/单调合并，不因其构造为同步而另做异步轮询。

## 6. 完整发布之后提供只读 SDK 端口

registry 的 `published && Open` 闸门是可观察 owner 的依据，不用更早的 `AgentAdmission::attach_sdk` 当成完整发布。后者先于 product projection/registry 发布，直接暴露会产生半装配窗口。

其中 `published` 是宿主在 setup/projection 完成后置位的实际就绪标志；SDK 从构造起就可能 Open，Open 本身不是装配完成证据。本次沿用现有 Open 伴随过滤，进入 Closing 后转入冷观察并 rebase，不将 Closing 当作新的业务完成事件。

在既有 registry 的发布/退出状态上提供通知与只读获取口；不建立第二份 owner registry。接收者只能得到运行代/发布代标识及生命周期中立的 SDK 观察端口，不能长期保存 `AgentHost`、resident 或 Session 写 lease。

SDK `AgentHost` clone 是生命周期租约，不能放进读 slot 或 SSE 长任务。读取服务可在 registry 持有完整 published 实例的受控同步获取阶段调用 `observe/subscribe/subscribe_events`，只返回其生命周期中立结果；返回之后释放执行对象引用。

`CommittedEvents` 内含可变游标且不 Clone，每个订阅独立创建，禁止多个客户端共享消费游标。所有真实 epoch/发布代必须校验；旧 owner 结束、旧端口 EOF 或历史 finished 不得套到新 owner 上。关闭/撤销发布先通知观察者，读端不拥有 owner 的关闭权，也不靠持有 Host 延长其生命。

registry 发布中立端口时同时提供该代真实 `history_base`，由已构造 resident 的既有 storage 取值并复制数值，读端不持 storage。不能因新代还没有 archive 行而默认 base=0；若现有某种已知非持久模式本来无 storage，保留其明确的零基语义。运行代 UUID 本身可作发布代身份，不新增恢复 token。

## 7. 先登记，再读基线，再跟随

统一读/订阅握手：

1. 登记 registry 发布变化和 Session durable 水位接收者。
2. 建立同事务历史切点 C，并获取当前已发布代的只读 SDK 基线；核对发布代仍一致。
3. 若无 live，再按第 3 节的真实来源分类。C=0 读取 Current 后复核切点；不将跨代/跨源数据混合。
4. 无 after 时发出当前来源明确的 snapshot；有 after 时保留现有历史页重放与提交切点算法，先建立可连续追赶的历史基线，再重放并接入已登记的本代 SDK feeds。不能先发最新切面、又用更旧增量把同代状态回滚。最后进入对两个通知源及本代 SDK feeds 的 select。没有轮询、sleep 重试或“查询触发启动”。

SDK 的 sequence 每个 owner 从零重启，不能裸用它作持久索引。沿用 `archive cursor = history_base + sequence`、`UNIQUE(runtime_epoch, sequence)` 及现有 `translate_snapshot/validate_commit_cut`；不生成假序号使其看起来单调。

published 代改变、live 结束或 live/cold 来源转换时发送完整 snapshot 重建观察基线，不把来源切换当成 TurnCompleted/Closed 等业务通知。Web 在来源/epoch 改变时允许基线替换，即便 revision 相同或新的持久切点小于先前尚未落盘的 live revision；durable cursor 自身绝不回退。

同代增量仍使用现有严格校验。只在真正处理完对应持久切点后推进 delivered cursor/HistoryAdvanced；断线从 durable cursor 续传，不能以 live revision 冒充已持久。冷态后续提交使用同一 source-aware 投影更新视图，历史事实不丢不重，不假扮当前活跃轮。

live 的 `durableThrough` 同样取 archive 水位，不能写成 `history_base + live.sequence`。精确 SDK 基线使用 `observe()` 的原子 view+cursor；`subscribe()` 首帧是首次轮询时的最新值，只用作后续合并观察。非 live 投影不得读取 serde 跳过的 19 项实时字段，也不得把切面中滞后的 `persistence` 当作当前 attached/持久进度。

lag/gap 只重新建立观察基线或从既有持久历史补齐，不创建执行 owner、不补造事件、不重新发用户输入。归属不明、游标非法或持久损坏依旧明确失败。

## 8. 模块与初始化时序

- `mai-sessions`：既有 archive 读取、一致水位、Slot 级发布通知；不承载产品 DTO。
- `mai-runtime` 的 focused observation 模块：协调真实来源和中立 feeds，复用现有 thread_projection；facade 的四个读入口只调用该服务。订阅与快照读取分成内聚的小模块，不继续扩大大文件。
- `mai-protocol`：来源/未知状态契约；不依赖 SDK 执行 owner 类型。
- `mai-server` / Web：原路由及 SSE，协调字段、schema、严格 reducer 和展示，不另造并行数据层。

保留唯一执行创建/注册链。Review 的工具、上下文、资源和 writer 都完成后才可发布，worker 在其 Job 租约内 resume/start；不能为了使读取成功提前创建 owner。产品实体元数据的可见与执行 owner 的可见是两个显式阶段，前者尚无 SDK 事实时正常表达 uninitialized，不强写创世 export（SDK sequence=0 并非合法 export）。

## 9. 兼容与生成物

这是同一产品内协议协调改动，直接更新全部生产者和消费者，不加旧/新形状回退。Web 在本仓 `crates/mai-server/web`，不是不可修改的外部预编译资源。

复用既有非测试类型生成入口。若现有生成只能依赖测试入口，把同一生成能力提成普通可执行入口后使用；不运行测试生成、不手写第二套 TS schema。保留既有测试，做必要静态适配，不删除 CI 或用占位默认值掩盖新字段。

## 10. 实施与验收

从干净 `57b8023` 新分支实施，保留废止的 `3cc1e582` ref，不包含其错误类型和映射。允许必要的 Rust/TS 快速编译与类型生成；**不运行测试套件或测试脚本**。稳定后由独立成员集中核对本次观察/发布变更，复用已有恢复和预算证据。

完成标准：

- 四条纯读链均无 `ensure_thread/launch/open writer`、环境准备或模型驱动；冷读不产生执行 side effect。
- C>0、C=0+Current、无事实三种冷态均有真实来源，SDK 纯投影不冒充 durable；不存在“异常时返回 empty/default”。
- registry 半装配不可见；读端不持 Host 生命周期租约；每客户端独立 SDK 游标。
- 先登记后基线，Slot 单一 durable 通知，cold→live→cold、同 revision 换 epoch、重连及 lag 的源/游标处理可核验，不用定时轮询。
- Web 识别真实未知，不把 Cold Close 当归档；协议生成物与严格校验一致。
- 正式替换后实际查看现有真实会话的冷查询/SSE及 worker 接续，记录版本/指纹与行为；不造模型任务、不重复业务来凑样本。

note/提交回执没有新真实样本时继续明确未验证，不因本次读侧正确而宣称所有工具行为已通过。PR 最终只提交不合并。
