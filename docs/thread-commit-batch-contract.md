# SDK 提交批次、观察快照与持久断点

本补充由主代理定稿。它覆盖旧实施中“每个 typed change 自增一个 revision”、按 turn id 滑窗去重、裸 revision SSE id 的做法，并与 `thread-observation-lifecycle.md` 的四源只读、完整发布、无 owner 租约及真实终态等待契约共同适用。schema15 仍未正式发布，直接同版替换内部 Rust/TS 接口，不做旧新双解析、别名或版本谈判。

## 为什么改边界而不是改计数公式

同源 SDK `55b2006` 已提供 `HistoryExport { effect: Arc<ThreadEffectBatch>, state, output_claim }`。一个 effect 是一笔真实提交；它可以映射成多项产品视图变化，也可以没有产品可见变化。SDK sequence 是该 owner 的提交序列，archive cursor 是宿主的持久提交位置。把多项变化拆成多个自增“通知 revision”会破坏与原生提交切点的关系。

直接沿用 SDK 的原子提交边界，删除这套重复帧计数。代价是协调更新一个内部 envelope 及其 Rust/TS 生产者消费者；收益是 GET 基线、SSE 增量与持久断点均能按真实切面解释，不靠空转、数字修正或放宽连续性处理错位。

## 三类消息的责任

1. **Snapshot**：完整真实观察切面。四来源、发布/退出、换代、显式重同步，以及未产生新提交的实时瞬态观察变化，均通过真实完整快照表达。它可以与前帧 revision 相同，不因此虚构新 SDK 提交或持久进度。
2. **Notification 批次**：增量段中的一笔真实 SDK 提交，对应零项或多项 typed changes；整个批次原子消费。
3. **HistoryAdvanced**：只确认真实持久事实，并受已经投影/交付的范围约束。live 的逻辑提交位置不能代替它。

初始/换代快照可以吸收其切点以前的提交，不要求把快照已覆盖的历史再伪装成增量；但指定 after 的持久回放仍必须先按原切点、顺序回填，再接 live，不得先 latest 后补旧 delta。

## 单版 envelope

保留既有 thread/schema/epoch/base/revision 的公共含义，替换单数 `notification` 为：

```rust
changes: Vec<ThreadNotification>
```

wire 使用现有 camelCase 规则。删除旧单数载荷路径，不同时支持两种形状。复用既有真实 typed change 变体，不为“填序号”新增伪变化。`Lagged` 是订阅信号，不是 SDK 提交变化，不纳入 changes；没有真实生产调用的旧变体一并删除，显式 lag 沿观察层重基或错误通道处理，不给它编造提交号。

- 一笔 `HistoryExport.effect` 在增量段最多构造一个 envelope，所有从该笔提交导出的视图变化一次装入 `changes`。
- `epoch` 为该笔提交的 SDK 原生 UUID 字符串。
- 切点继续使用已校验的 `history_base + effect.sequence`；真实 archive 行应与之相符，必须验证 epoch/sequence/cursor 的关系，不手写替代计数。
- `baseRevision` 是前一个已投影提交切点，`revision` 是这笔真实提交切点。在同一连续增量段仍严格校验 `revision == baseRevision + 1` 的 SDK 真实提交连续性，而不是逐 change 的连续性；不能弱化为仅“大于”。完整 Snapshot 重基后以该真实切点重新开始。
- 真实提交即使 `changes=[]` 也交付一个批次并推进逻辑 revision。这不是虚构 no-op 事件，也不允许跳过该提交后再补造序号。
- 有实际提交但 SDK/持久窗口出现缺口时，按既有显式回填/重基机制处理；不可把缺口解释成无变化，不得吞存储/校验错误。

## 快照与增量的时序

live 同笔提交内的多项变化只能作为一个原子单元出现，不能先改 status 再在另一个序号改活动轮。Web 先验证整批身份、基线、顺序和全部 changes，全部成功后才发布新视图；混合合法/非法变化不得部分生效。

SDK `ThreadSubscription` 的瞬态值可能与当前已投影提交切点相同。此时有实际观察变化可发完整 Snapshot，保留原提交 revision。若其快照已经超前于当前 committed feed，不得先投递 latest 再拼旧提交：先消费/回填到对应真实提交切点，或走有依据的完整重同步切点并退役旧 feed。纯瞬态更新不取得 archive cursor，不通过额外自增 revision 造提交。

所有完整 Snapshot 都来自真实 SDK/持久事实或明确的零水位投影，不构造 SDK 空快照。Web 在当前连接 generation 内按完整观察替换，同 revision 也可更新；旧连接/旧代迟到帧仍拒绝。

## 来源与水位

来源键仍为完整 kind 与 SDK epoch；任何 kind/epoch 变化完整 rebase。checkpoint/uninitialized 不能直接接提交批次，首个持久事实先切到 durable 完整基线。

- **live 批次**：推进视图的真实提交切点，包括空 changes；不能据此推进 durableThrough 或断点 id。
- **durable 批次**：revision 是该真实 archive cursor，推进视图与该来源已投影持久水位，包括空 changes；不超过实际持久/已投影范围，不回退。
- **durable changes**：仍只允许真实终态、持久 interaction 和持久 usage/skills 等已定历史范围；当前 status/activity/storage/active_turn/MCP 继续未知。批次不是放宽历史范围的借口。
- checkpoint 的水位仍为 0，durable 来源须有正水位的真实行；空 changes 的真实提交本身是一行，不能把它误当 C0。

## 完成事实与幂等重放

SDK 没有额外“本次完成”标志。`effect.turn` 来自 turn 集合变化，其中非 Running 的记录才是这笔提交携带的真实终态事实。`output_claim` 是可靠输出预留，不当作完成标志。

同一 turn id 可能在后续 SDK resume 中重新 Running 并产生新的真实终态。**删除 `terminal_marks` 和任意 16 条滑窗；不能按 turn id 或只按终态内容假定全程只完成一次。** 在一个提交批次内，同一 SDK 终态事实只映射一次，不再额外凭 previous.active_turn 为空补造完成。

提交身份是 SDK epoch 与 sequence，宿主持久 cursor 提供已确认断点。合法 rebase/重连/回填可能再次交付同一真实提交，这是至少一次的状态事实重放，不是新的业务命令；消费者幂等归约，不触发模型、作业、GitHub review 等副作用。不能用缓存吞掉同 turn 的后续新提交，也不新增持久去重旁表。旧文档中“live→durable 不得再交付完成”若意味着超出 SDK 的全程恰好一次保证，以本节为准；应禁止的是自造/重复生成没有 SDK 提交依据的完成。

## 唯一持久断点格式

SSE 只在真实可交付持久 cursor 大于 0 时发 `id: history:N`。没有持久断点时不发 id；**删除裸 revision id 旁路**，不把 live revision 当断点。客户端 C0 首帧无 id，重连不发 after；保持已有的正数 after 契约。

客户端只生成/接受规范的正数持久断点。query `after` 是创建 EventSource 时的起始下界；header `Last-Event-ID` 是该连接后续自动重连的实际进度，URL 不会随原生重连自动改写。因此双值都合法且 header 大于等于 query 时，使用 header 继续；这不是两个同义值“取较大者”的兜底，而是明确的首连种子/后续进度时序。header 小于 query 才是回退冲突。仅有一项就使用该项；完全缺省才是新订阅。

任何已提供项自身非法、裸 revision、0 或真正回退冲突时明确参数错误，不能因另一项有效就吞掉错误，不能悄悄新订阅/latest。不增加旧格式兼容解析；合法标准重连不应先报400再依赖客户端额外重订阅“自愈”。

## 实施与验收顺序

1. 后端执行者从冻结 `79314a5` 修 protocol envelope、聚合投影/validator、SDK 提交时序、SSE id/解析及实际 Rust 消费者；删除帧计数、滑窗去重和旧单数路径，逐字同步主代理文档。只做必要编译，不测试/Web/release/生产。
2. 后端实际提交后，主执行者在自己的 `1a92b168` feature 分支普通整合，再用现成普通 xtask 生成 TS，原子消费 changes、严格校验、适配原夹具和唯一持久断点；不手写第二套 schema。此依赖不能并行猜生成形状。
3. 集中核对一提交多 changes、空 changes、同切点瞬态 Snapshot、同 turn 后续新终态、source kind 换代、C0 无 id 与正数断点、SDK 终态早于落盘。用户禁止测试，编译/静态与真实正式观察的证据和未覆盖项分开报告。
4. 全部整合完成才独立验收、正式版本化替换观察并提唯一 PR，不合并；当前任何冻结中间态均不发布。
