# 会话重启接续与 session note 容量修复

## 目标、来源与边界

停服重开后，继续原会话中的未完成工作，而不是新建空会话重发完整任务。参照 anywork，复用 SDK 的恢复点、续跑幂等回执和工具持久回执；mai 只承担宿主启动调度、Review 归属和输出预算适配。

## 当前升级来源（2026-12）

- 产品基线：`origin/main=bf923c0f6d9fe61c1f45cbde185a3d59b90aed3f`。
- SDK：统一从 `55b2006737be8cfe898630fb48d397b5ec0699b0` 更新到上游主线 `3c5ce1e0fdedd0292864abfabc2762b805313d95`，同源依赖与锁文件一起更新，不宽泛刷新第三方依赖。
- 上游 PR #844 已关闭 #843，session-note 的低层输入、分页、补丁及结构化诊断改由 SDK 单源契约负责；Mai 不复制工具实现，也不为旧 pin 保留双分支。
- SDK 新事件观察用于原子状态和唤醒，不替代 Mai 的历史/网页订阅、durable 终态屏障与业务恢复准入；只有职责等价且经过验证的重复接入才可删除。
- 产品 schema 41、billing-v2 和接续回执约束保持不变。禁止删除、重置或伪造生产 marker、账本和历史审查身份。Current/journal 源码零 diff 仅是静态依据，实际旧数据开库与恢复仍需验证。
- MCP 的共享公开类型与上游统一使用 `rust-sdk` revision `14ebd2dd41cffcebb50b164baa2f4ae0ead8ad29`，保留宿主传输 features，不在 crates.io 与 Git 两份同名类型之间建立转换兜底。
- 旧 v3 离线候选转换只省略历史 effect 中已退役的 `stepPreemptions: []` 空集合；非空、null 或畸形值仍按无损校验拒绝，未知字段同样不得丢弃。缺少 opaque `version` 返回校验错误而非 panic。源 Current、archive、资源及索引身份的保留约束不变；这不代表获准在正式数据上执行旧格式迁移。

## 一、职责与事实源

用户追加要求：清理重复实现，尽量复用 anywork 已有功能。处理范围是本次涉及的恢复、操作回执、工具输出预算和 note 路径，不扩大为无关全仓重构。先核对新 SDK/同源 crate 的公开导出，有可直接依赖的能力就接入；不能把复制一份 anywork 私有实现称为复用，也不为一个控制面引入整个 Studio 宿主。

暂停原因、恢复 token、operation identity 校验与工具回执均由 SDK 定义，不在 mai 再建相同状态机、序列化镜像或宽松 fallback。能直接传递 SDK 类型就不要维护字段相同、只做搬运的平行类型；确有跨持久层/运行时边界的适配应说明其独立职责。

清理被新调用链替代的旧入口、重复分支和无实际消费者的 helper，同步必要调用方与文档，不保留两套旧/新恢复路径。mai 的 Job 租约、业务归属和自身 receipt 存储仍有真实职责，不为了减少行数删掉安全守卫。预算若只有 anywork 宿主私有实现而无公共复用入口，保持一个最小有界适配，不再额外复制通用预算/重试框架。

`mai-sessions` 继续拥有数据目录租约、Current 快照、快照代际保护和写端 attach；它不决定业务任务是否应该复活。SDK 拥有恢复点、暂停原因、续跑 token、操作回执与已完成工具回执。运行时的专注恢复协调模块只把这两层接起来，不在大型装配文件中堆积恢复业务逻辑。

Review 的 Job、租约和 `submission_receipt` 继续是任务调度与已提交事实源。Run 保持一次 SDK turn 尝试的含义；恢复产生新 turn 时允许新 attempt，但必须接续原会话和原上下文，不重新添加完整审查 prompt。

## 二、恢复政策与启动顺序

自动恢复范围：
- SDK 已准入但尚未处理的 pending 输入，使用 `drive_pending`。
- 恢复点明确为 `HostShutdown` 或 `ProcessInterrupted` 的未完成 execution，使用 SDK 的 checkpoint 续跑。
- `UserStop` 不自动恢复；`StepLimit`、`ExecutionFailed` 和原因不明的旧状态不擅自当作停服中断。已成功、永久失败或被用户取消的业务任务不复活。
- 模型不可用时保持持久暂停和可恢复状态，不删除输入，不发起错误模型的空会话。

宿主启动必须先取得独占会话租约、恢复 owner、接回持久写端、重新注册工具与必要依赖，再发布执行。恢复协调和正常输入调度共享现有排他机制，不能两个 owner 或两个启动任务同时驱动同一会话。

恢复点从 `Current::recovery_continuation()` 取得，不复制维护第二套 token。调用 `resume_from_checkpoint(ResumeRequest, InputDriverOptions, saved_epoch)` 时，operation identity 由 agent 身份和该恢复点身份稳定派生；digest 表达同一请求语义。先查询 `read_resume` 并复用已知回执，重复启动不生成第二个逻辑恢复操作。

SDK 对新 turn/input 的合法身份映射以真实 `ContinuationOperation` 为准，不预设新旧 input 必须相同或不同；禁止将新 turn 的事件写入旧历史归档。绑定、订阅和持久化顺序必须确保首次新事件不会先于业务归属建立而丢失。

输入身份与 turn 身份即使底层都是字符串也不可互换。续跑操作返回的 `turn_id` 只能作为真实 turn 保存和查询；`input_id` 仅在 SDK 有真实受理输入事实时记录，无输入的 continuation 不得伪造受理输入。已知实际 turn 后，等待完成、最终回复、历史归档和 timeline 归属应沿同一真实 turn 解析；输入索引只负责从真实 input 找到对应 turn，不能拿 turn 值去匹配 `$.inputId`。所有受影响生产者与消费者一起更新，保留历史持久数据的可读取性，不以宽松猜测掩盖新记录身份错误。

身份在绑定阶段确立；收尾只保留原始身份并更新结果，绝不通过历史 fallback 再推导或回填 `input_id`。`input_id=NULL, turn_id=真实 turn` 是新 continuation 的合法状态，不是旧格式的证据。旧数据隔离仅在有可核验证据证明为旧身份格式时使用；读取错误、历史缺失或无法判定的身份不得自动降级为 legacy 而吞掉。

真实 turn 的历史优先使用 SDK 已有定位能力；需要读 effect 分页时沿 opaque continuation 回溯到该 turn 起点或明确结束，不能固定只查最新一页就声称完整。Live Review timeline 也必须能以真实 turn 绑定，不可把无新输入的活跃续跑显示成“等待输入”。计费列表按 Run 的真实身份选择对应 SDK 查询，不拿 turn 伪装 input；没有公开查询能力时明确报告能力限制，不能返回整个会话账目充当本轮。

正常关停通过 SDK 支持的停止/关停控制面表达 `HostShutdown`，等待必要状态与回执落盘后释放 owner。用户主动停止仍表达 `UserStop`，不得把所有 stop 调用统一改成主机关停。异常退出的恢复识别复用 SDK 的 `ProcessInterrupted` 语义，不自建通用事务日志。

## 三、Review 接续与外部副作用

恢复中的 Job 仍需租约排他并绑定原 PR/head；保留旧 Run 的真实中断结果，不把它伪造为成功。按 SDK 实际新 turn 创建/绑定续接 attempt，关联旧任务的方式优先使用现有身份和元数据，不先增加一套冗余恢复账本。

在新建审查 prompt 前先判定是否存在符合恢复政策的原会话恢复点。恢复路径不重做仓库级完整分析初始化；只重建运行所需的工具、工作区和订阅，并接续原上下文。

Review 会话不能由通用 `ensure_thread` 路径无条件启动恢复，否则历史查询或普通 owner 装配也可能越过 Job 租约驱动审查。通用恢复协调点对 Review 延后执行，由持租约的 worker 在确定 Job 未终结且未提交、会话恢复点有效后接管；新 attempt 与 SDK 实际 input/turn 的绑定和事件消费同属这条受控路径。

现有 `job_id + attempt_index + input_id/turn_id` 优先表达新旧尝试的归属，本轮不为展示来源单独新增 `resumed_from_run_id` 或升级产品 schema。若现有身份不足以保证恢复操作与 attempt 的原子/幂等映射，先给出具体冲突，不得通过漏建 Run 或先无主执行再补记录绕过。

已存在 `submission_receipt` 的任务不得再次发 Review。已完成工具按 SDK 持久回执恢复，不无条件重放。遇到外部写可能已经发生但结果不确定的窗口，应复用已有 intent/receipt 查询与幂等机制；不能通过盲重试 GitHub 写或 note patch 掩盖不确定性。

取消同样按真实身份分派：Input 使用 SDK 的指定输入取消能力；Turn 使用 SDK 的指定 execution/turn 取消能力，或在现有 owner 排他内确认当前 turn 匹配后停止。不得把 turn 作为输入取消，也不得无条件按 agent 停止而误伤已切换到另一 Job 的会话。匹配任务已结束时幂等结束，不取消其他任务。

如果 SDK 接续与现有 Run/input/timeline 约定发生实质冲突，执行者保留现场，报告具体接口与最小选项，由主代理调整契约。不得自行退回“新会话完整重跑”。

## 四、输出预算与 session note

调查发现 mai 的 receipt sink 把单操作最大结果上限直接预扣为已占内存，而 anywork 仅登记上限，在结果实际产生时逐步 charge。高并发小结果因此可能被 mai 的大额预留提前耗尽额度。此差异足以解释容量拒绝机制，但 #3168 的未开始拒绝记录尚未完整取得，不能将其写为唯一已证实的历史根因。

采用 anywork 的两阶段语义：
1. reserve 登记该操作允许的最大输出，不把尚未产生的字节作为实际占用。
2. charge 在接纳实际字节前检查并扣减操作、线程、进程预算；超限拒绝后不得已将无界内容放入内存。
3. 保留每操作上限、96 MiB 线程/384 MiB 进程以及 128 队列等现有硬边界，除非源码证明某项应按现有机制统一调整。
4. 操作取消、失败、部分写入和落盘完成都必须正确释放占用；队列背压、持久写失败仍真实传播，不能通过提大阈值或忽略错误修复。

### 笔记契约与宿主职责

低层字段、补丁语法、分页结束方式和错误路径以当前 SDK 工具声明及结构化诊断为准。末页省略 `nextStartLine` / `nextCursor`，显式 null 输入会被拒绝。Mai 不再保留旧 null 游标语义的兼容示例，也不通过英文错误消息分类恢复。

`invalid_argument`、`revision_mismatch`、`stale_cursor`、`patch_failed` 表示可按诊断修正的确定拒绝：先重读并核对目标记录，已存在则不重复写，未写入才修正重提；每项操作最多三次修正重试。明确 `notStarted:true` 的容量拒绝最多三次有限退避；执行/持久化失败、副作用未知、重试耗尽或最终对账失败仍停止。不得重复相同失败补丁或退回临时文件。

Mai 保留的产品约束是：初始化仅写不可变 PR/head、之后只追加完整问题记录；终审固定 revision 通读全部台账并核对最新状态；版本变化从首页重读；最终一次逻辑提交。SDK 的 `unchanged` 是幂等成功，不应误判成写入失败。重复页或无进展游标不能作为完整对账证据。

## 五、验证、部署与交付

在隔离主题分支实现。开发做受影响范围的编译与必要关键回归，稳定版本集中验收 SDK 注册、笔记分页/拒绝诊断、恢复、精确取消和外部提交防重；不默认全仓测试。旧任务的一次性禁测、固定模型与旧 PR 基线不再作为当前约束。

正式目标沿用 `runner@10.3.10.194` 的 `mai-server.service` 与现有数据目录。构建包含 Web/内置资源的 locked release 后核对哈希，正常关停、安装版本化产物、更新 ExecStart 并启动；保留旧二进制和其余配置，不备份、复制或重置生产数据库。发现不可逆迁移或旧会话兼容性冲突时暂停替换，重新确认，不以清 marker 或空会话重审绕过。

观察自然已有任务约 10–15 分钟，记录历史、真实 Input/Turn/attempt、实际 note 调用和执行/提交回执。只保留必要身份、时间、计数与错误，不泄露凭据或私密正文；不为制造证据另发计费模型任务、重复 Review 或手动重审已完成 PR。

本项目明确缺陷局部修复后复验、同步正式版本；上游问题按固定版本、工具回执和最小安全复现查重提 issue。最终 PR 写明升级来源、删除/保留的兜底、验证与生产观察，候选不足或任务尚未完成时明确未覆盖，不把健康或 running 状态当作审查成功。

## 首次生产观察后确认的宿主接入修正（c99f3e0 之后）

首次替换已实际读入旧 Current 并发起 checkpoint 接管，但执行未完成。源码与新输入记录证明
`MissingNativeControls` 不是旧工具快照被重放：SDK 使用当前 registry 的 frozen plan 并覆盖保存的
工具声明；mai 只注册了三个顶层控制，缺 `wait`、`end_turn`，因此所有 Native 请求同样失败。

- **顶层控制**：直接复用 SDK 的 `wait::register()` / `end_turn::register()` 成品注册，在 `turn/tool_sets.rs` 仅附加产品展示契约；由 SDK 同时提供顶层控制暴露、inline 执行以及计时/结束能力位。顶层控制为 `discover_tools`、`run_code`、`task`、`wait`、`end_turn` 五项，不再自拼装 `prepare + attach` 包装。
- **恢复准备**：进程内 `ProjectReviewContext` 重启后为空，恢复分支不得据此对既有冻结卷执行
  `rm -rf /workspace/repo` 或重克隆；缺上下文时明确阻塞并保留现场，由持租约方按持久 Job/历史 Run、
  SDK source turn 与容器/工作区收据重建后再接管。新任务初始化保持独立边界。
- **恢复资格**：`saved_project_reviewer_recovery` 携带 Job 上下文，按 `ContinuationPoint.source_turn_id`
  与该 Job 持久化的 attempt turn 精确比对（另需 PR/reviewer 一致）；外 Job 恢复点不接管、不销毁、
  不静默重发完整 prompt。
- **启动清理**：旧 Run 仍如实记为 Interrupted，但对可接管冷 checkpoint 的 reviewer 不主动取消 SDK 执行
  （`reviewer_recovery_resumable` 判定）；取消装配失败向上传播，不伪装成已取消。

> 顶层控制的注册方式、冻结快照策略展开与冷控制可表达边界，以补充文档
> 《SDK 接入与冷控制边界补充》为准：`docs/session-continuation-sdk-boundaries.md`。
