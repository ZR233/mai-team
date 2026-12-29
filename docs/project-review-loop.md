# Project Review 生命周期

本文档记录项目 PR 审查的持久化生命周期、重试和 GitHub 提交契约。

## 领域对象

一次逻辑审查由 `ProjectReviewJob` 表示。Job 固定绑定项目、PR 和目标 head SHA，是排队、恢复、重试和最终提交的唯一事实源。一个 Job 可以产生多条 `ProjectReviewRun`；每条 Run 只表示一次 Agent turn 尝试，并通过 `job_id`、`attempt_index` 关联 Job。

Job 状态机为：

```text
Queued -> Preparing -> Running -> SubmissionPending -> Reconciling -> Succeeded
                     \-> RetryWaiting ----------------------/
                     \-> Failed | Cancelled | Superseded
```

`RetryWaiting` 是活跃状态，不是最终失败。`ProjectSummary.review_status` 是活动 Job 集合的只读投影，不能反向驱动 Job，也不能被 selector 状态覆盖。

## 项目配置与多消费者

项目的 `max_concurrent_reviews` 是同时执行的 Job 上限，默认 `1`，范围为 `1–16`。
创建、读取与更新项目 API 使用同一个字段，更新时缺省表示不修改；显式 `null`、
非整数和范围外值均拒绝。旧项目迁移为 `1`，原全局 `[review].max_concurrent_reviews`
不再作为配置入口，避免文件与项目界面各自声明一个上限。

项目页的 Review 设置区域统一展示自动 Review、并发数和 Reviewer 提示词，提供
范围说明、未保存状态、保存中状态和失败反馈。自动 Review 关闭时仍可保存配置；
切换项目不能串用草稿。保存成功后立即唤醒调度，无需重启服务。

Reviewer 提示词在 PATCH 中缺省表示不修改，空字符串表示清空。界面必须发送空字符串
落实“留空表示无提示词”的约定，不能把 `null` 当作清空。自动 Review 的撤销只发生在
持久化配置从 `true` 转为 `false` 时；重复保存 `false` 或只改并发上限不取消手动审查。

扩容允许及时领取更多 Job。缩容只限制新领取，不取消既有尝试；在途任务自然结束后
收敛到新上限。该上限不是整台服务的总配额，提高并发会增加同时占用的模型、Docker
与 GitHub 资源。并行任务不保证按入队顺序完成。

持久化 Job 是每个消费者唯一的执行意图。数据库在同一个领取事务中读取项目上限、
统计未过期的执行租约并检查同 PR 排他，不能仅以本地任务数或内存 Semaphore 保证容量。
每个领取者拥有独立 owner；到期重试和提交结果核对优先，等待重试不占执行容量，
也不阻塞其他 PR。旧 head 已 Superseded 但执行租约未释放时，仍计入容量并阻止
同 PR 的新 head 执行。每个 Job 拥有独立 Reviewer、canonical Thread 和工作区。

`ProjectSummary.current_reviewer_agent_ids` 表示活动 Job 的 Reviewer 集合，替换
单个 `current_reviewer_agent_id`；它是展示投影，不是准入或所有权事实源。
项目状态优先反映运行中的任务，其次准备、提交核对、等待重试和排队；
仍有活动任务时，另一个任务结束不能把项目置为 Idle。状态聚合与保存必须串行化，
避免旧快照覆盖新状态或刚保存的并发配置。

## 持久化入队与幂等

独立 discovery scheduler 和 `pull_request` webhook 必须先执行确定性的 eligibility 判断，再把
合格 PR 直接写入持久化 Job 队列。`check_run`、`check_suite`、`workflow_run`
的 `completed` 事件是持久化唤醒信号：只要项目仍启用自动审查，就直接写入或
命中现有 Job，最终 eligibility 留到 Job 被 claim 后、创建 Reviewer 前执行。生产
路径不使用内存 relay 队列或内存 PR 池保存执行意图。

- 同一 `project + PR` 只保留一个非终态 Job；相同 head 的后续 completed delivery
  更新现有 Job，不重复排队。
- 新 head 到达时，旧 head 的未完成 Job 进入 `Superseded`。
- 同一 webhook delivery 对同一 PR 幂等；一个 check suite delivery 可以分别为多个关联 PR 建立 Job。
- GitHub 对 fork PR 发送的 `workflow_run` 可能没有 `pull_requests`；此时使用同项目、
  同 head 的持久化 Job 历史或 CI watch 恢复 PR，不把完成信号静默确认为
  `Ignored`。
- 手动重新审查遇到同一 PR 的活跃 Job 时直接返回该 Job，不访问 GitHub、也不创建重复 generation。
- 历史 Job 已终止时，手动重新审查可以创建新 Job。
- 扫描和直接通过准入的 Webhook 遇到同一 head 的 `Failed` Job 时不创建新 generation：只要原 Job 仍有尝试预算且
  没有未解决的 `SubmissionIntent`，就在批量事务内把原 Job 恢复为 `Queued`，清除已删除的
  Reviewer 所有权并继续递增原 `attempt_count`。永久失败、尝试预算耗尽或提交结果仍有歧义时计为
  suppressed。新 head 和手动重新审查不受此规则影响。
- `pull_request` webhook 单 PR eligibility 读取失败时不写内存队列，由 relay
  的失败确认机制重投；当前事件仅因 CI 尚未完成而不满足 eligibility 时，按
  `project + PR` 持久化 CI watch。相同 PR 的后续 delivery 更新同一 watch，新
  head 原子替换旧 head。

`pull_request` 的 `opened`、`reopened`、`synchronize`、`ready_for_review`，以及
`check_run`、`check_suite`、`workflow_run` 的 `completed` 会唤醒对应 PR。`push`
不创建 Review Job，仍只同步默认分支与项目缓存。

server 启动后每分钟最多复核 10 条到期的 CI watch，按项目交错并优先检查较久未查的记录。
独立 discovery 每 10 分钟执行一次全量兜底扫描。已关闭或转为 draft 的 PR 只读取详情。
check-run 已确认 CI 在运行时省略旧式状态、Review 历史和提交时间请求。
CI 仍运行时通过 head CAS 延期。同 head 的重复信号保留原检查时间，GitHub 限流时保存服务端的
等待时间。变为合格时通过同一个 PR 单活事务入队并删除 watch，当前 head 已审查时也删除 watch。

## 等待 CI 与审查队列

每个 PR 在列表中只有一行。当前提交仍有检查未结束时，显示等待起点、下次复查时间和提交号。
等待 CI 不占审查名额，也不创建审查历史。打开详情才读取该提交的未完成检查，旧提交的审查保留在历史中。
列表统计和分页来自同一次数据库读取，最近一次扫描的统计单独显示。

收到新提交且 CI 仍未结束时，保存观察记录和将旧任务标为已替代在同一事务完成。
旧任务无法继续正常续租，执行器通常在下一次心跳（间隔 15 秒）感知并取消工作。
已有提交意图但没有回执的任务仍需核对提交结果。重复观察同一提交不取消其任务。
扫描和 Webhook 在读取 GitHub 前记录时间，避免迟到的结果覆盖随后收到的其他提交。
已有观察记录时，检查完成事件交给定时复查统一处理，避免每个检查单独发起整轮查询。

## Discovery 契约

discovery 是 Runtime 独立拥有的调度能力，不依附项目 worker 或 Review Job 执行生命周期。
selector 是其中确定性的 Rust 读取阶段：只读取 GitHub 并形成批量准入输入，不创建 Agent、
不调用模型、不提交 review，也不在 GitHub 网络读取期间持有 SQLite 写事务。

周期扫描使用：

```text
state=open&sort=created&direction=asc&per_page=20&page=N
```

必须完整读取所有 open PR 页面。每页按 PR number 升序评估，最多并发检查四个候选。
单候选读取失败记录为 partial error，其余候选继续；项目身份或 PR 分页读取失败则整轮失败，
不得写入任何 Job 或 watch。单 PR webhook 路径复用相同规则：

1. draft 跳过。
2. `queued`、`requested`、`waiting`、`pending`、`in_progress` 等未完成 CI 状态会阻塞；CI conclusion 不参与阻塞判断。
3. 按稳定的 reviewer GitHub user ID 查找最近一次带 `submitted_at` 的 review。
4. 当前 head SHA 与该 review 的 `commit_id` 都存在时，以两者是否精确相等作为权威判据：相等表示
   当前 head 已审查，不相等则必须重审。不能用 Git commit 时间覆盖这个结论，因为延迟推送、
   cherry-pick、rebase 或 force-push 都可能让新 head 的 commit 时间早于 review 提交时间。
5. 只有缺少可比较的 head SHA 或 review `commit_id` 时，才退回时间判断：当前 head 提交时间晚于
   最近 review 时允许重审，否则视为已经审查；时间也不可用时允许进入后续准入，避免静默漏审。
6. PR 作者、其他人的 review 状态和 `mergeable_state` 不参与过滤。

全部 GitHub 读取结束后，合格候选和 CI pending 候选在一个短 `BEGIN IMMEDIATE` 事务中
分别批量写入 Job 和持久化 CI watch。任一写入失败整批回滚；同 head 去重、新 head
supersede、CI watch 原子 upsert 和 PR 单活约束均复用同一 Store 不变量。只有真正进入
`Queued` 的新 Job 或受控恢复 Job 发布 `project_review_queued`，deduped、watched 和
suppressed 只进入 discovery 计数。

discovery 同时统计 `closed`、`draft` 和 `already_reviewed`。这些字段表示 selector 在 GitHub
读取阶段直接跳过的候选，和 Store 在批量准入阶段产生的 `suppressed` 不同。每个判定为
`already_reviewed` 的候选还会以 debug 日志记录项目、PR 和 head SHA，便于核对“当前 head 已审”的
判断；不能把 `eligible=0` 或 `suppressed=0` 当作所有 open PR 都已经正确审查的证据。

周期兜底必须保留独立的端到端回归：当前 head 与最近 review `commit_id` 不同、但当前 head 的
Git commit 时间早于 review 提交时间时，完整 discovery 扫描仍必须把该 PR 写入批量准入输入并
形成 Queue Job。只覆盖单 PR webhook eligibility 不足以证明定期兜底没有退化。

scheduler 在服务启动时立即扫描，此后以每轮开始时间为基准按固定 10 分钟周期运行；扫描超过
一个周期时跳过已经错过的 tick，从完成时重新安排下一轮，避免补跑风暴。项目并发上限为 2，
同项目绝不重叠。开启自动 Review、项目资源转为 Ready 或相关配置变化会唤醒 scheduler；
读取失败按 1 秒起步、最高 600 秒的指数退避重试。scheduler 关机时取消并排空当前扫描。
discovery 快照与 `ProjectSummary.review_status` 正交，不能覆盖活跃 Job 投影。

## Claim、租约与启动恢复

worker 只从数据库原子 claim 到期 Job。claim 写入实例 owner，租约为 60 秒，每 15 秒续租。
数据库事务保证同一 Job 只有一个 owner、同 PR 不重叠、项目执行租约不超过持久化上限。
关停先停止新领取，再取消并排空该项目全部消费者；不得遗留脱离项目生命周期的后台执行。

正常停服取消的执行保留真实尝试次数。仍有尝试额度且归档完成时，原任务交还队列，不触发或延长失败重试窗口。已发起的提交仍走回执核对流程。

服务收到退出信号时立即关闭本地 Review 准入并通知消费者取消，HTTP、relay 与 Review
排空并行进行。Review 取消须按绑定 Input 或 Turn 精确通知 SDK execution；未启动输入
须确认已持久丢弃，已启动轮须等待持久终态、SDK task 终止和工具 cleanup，不能仅退出
观察等待后就当作排空。单轮收尾预算为 120 秒，无法确认时保留 Run/租约并上报关停错误，
随后才关闭剩余 Thread 和会话资源。应用总关闭预算为 180 秒，超时明确报错，
不记作排空成功；systemd 的 `TimeoutStopSec` 应大于该预算，部署使用 210 秒。
schema 40→41 升级会删除旧单 Reviewer 列，必须先停止旧版本实例，不能滚动保留旧二进制
访问已升级数据库；现存 Job、Run、Thread 和历史保留。

心跳仍每 15 秒续 60 秒租约，心跳专用数据库锁等待为 5 秒、单次操作预算 7 秒，
临时争用时，只有上次确认的租约仍足以覆盖等待和完整的下一次续租操作时才重试。失败不会延长本地租期。拿到写锁后以实际时间检查租约，不能用排队前的时间续活过期 owner。

非手动 Job 被 claim 后必须再次读取当前 head、review 历史和 CI。此时 CI 仍在运行
则在同一事务中进入 `Skipped(CiPending)` 并登记 CI watch，不创建 Reviewer；
下一条不同 completed delivery 可以建立下一代 Job，completed delivery 丢失时由
watch 复核补入。若最终检查与跳过事务之间有新 completed delivery 更新了当前 Job，
delivery 条件写入失败，worker 必须重新读取同一个 Job 并再次检查，不能丢失这个
唤醒信号。

同一 Job 只允许一个逻辑执行者占用其 Reviewer。尚未到期的 `RetryWaiting` 或
`Reconciling` 不阻塞其他 PR；到期后优先恢复原 Job。保留的 Thread 只能由自己的 Job 续跑，
不同 Job 不得竞争或复用同一个 Reviewer。

新 head 将运行中的旧 Job 标为 `Superseded` 时保留其租约。旧 worker 在下一次心跳发现失去有效状态后取消 Agent turn、清理 reviewer 并主动释放租约；若旧实例消失，新 Job 最多等待旧租约自然过期。

server 启动时：

- 已有 GitHub 回执的 Job 直接视为成功。
- 有提交意图但无回执的 Job 进入 `Reconciling`。
- 无提交副作用的过期 `Preparing`、`Running` Job 进入立即到期的 `RetryWaiting`，对应 Run 标为 `Interrupted`。
- Run 归档失败属于持久化边界失败，worker 保留 Job 的 `active_run_id` 与租约，等待过期恢复先归档 Run，再转换 Job；不得把它当成普通 Review 失败提前清空 Run 所有权。
- 对旧版本已经留下的“Job 无 `active_run_id`、Run 仍未结束”状态，仅在 Job 没有其他 active Run 且租约已失效时归档为 `Interrupted`；恢复不删除 attempt 记录，也不覆盖仍有效的执行者。
- 尚未过期的租约继续等待，支持滚动部署时的跨实例排他。
- Thread repository 发生不可恢复的 revision conflict 时，server 以 fail-stop 方式退出并由生产
  supervisor 自动重启；启动所有权修复根据全部非终态 Job 的 durable `reviewer_agent_id`
  恢复合法 owner 集合，只删除没有 Job ownership 的孤儿 Reviewer。
- worker 每次领取 Job 前也执行所有权修复，清理因取消、超时或旧版本缺陷留下的无主
  Reviewer；修复失败时不领取新 Job，等待下一轮重试。修复必须保护创建与绑定的窄窗口：
  marker 对应的 Job 尚合法时不能因 `reviewer_agent_id` 尚未回写而删除 Reviewer，
  也不能把其他消费者仍在运行的 Run 归档或取消。
- 恢复和停用调度时按项目查询所有未结束的 `Syncing`、`Running` Run。历史页面可独立分页。
- 无法证明规范历史的旧 Run 保留历史行与 `active_run_id`，仅隔离其自身及同 PR 的接管，
  不阻止同项目其他 PR 领取，也不因恢复失败重新开放已经提交过的 POST。

## Reviewer 与 Thread 生命周期

Reviewer 是普通 project agent，但生命周期绑定 Job，而不是单次 Run。

- 首次尝试创建 Reviewer、canonical Thread、精确 head 工作区和只读默认分支上下文。
- Reviewer 身份和冻结审查上下文同时交给运行时。调用方在 canonical Thread 注册后通过 Agent 列表、项目详情和创建事件发现 Reviewer。
- Reviewer system prompt 带有不可变的 Job ID、PR 和 head marker。若服务在 Agent 已持久化、但 `reviewer_agent_id` 尚未回写 Job 的窄窗口重启，只能由 marker 完全匹配的同一 Job 认领；不同 head 或不同 generation 不得复用。
- 可重试失败保留同一个 Reviewer、Thread 和会话笔记；下一次尝试启动新的 continuation turn，不重放失败 turn。
- 普通重启后，产品先恢复 Reviewer 身份；第一次查询进度或继续尝试时按 ID 惰性恢复持久化
  `ThreadActorState`，并按 Job 固定的 head SHA 重建工作区和 Review 上下文。启动过程不全量驻留
  所有 Agent。
- Thread 丢失或损坏是永久失败，不以空 Thread 静默重审。
- 只有 Job 进入 `Succeeded`、`Failed`、`Cancelled` 或 `Superseded` 后才删除 Reviewer、live Thread、上下文和工作区；终态清理也使用 marker 找回尚未写入 Job 的 Reviewer，timeline 只保留在 Run 的不可变 `ThreadTurnHistory` 归档中。

### 项目审查入口与按需阅读

Review 从本 Job 配置分支的只读基线 `/project/repo` 导出 `.agents/skills/`，包含入口声明、
正文和参考资料。仓库内相对链接会实体化；绝对、越界、悬空或循环链接导致准备失败。
`/workspace/repo` 中的 PR 修改只作为审查对象，不能改变本次规则。普通项目缓存刷新也不能改变本次来源。

希望强制执行项目审查流程时，在基线提交 `.agents/skills/mai-review.json`：

```json
{"requiredSkills":["project-review"]}
```

将短入口放在 `.agents/skills/project-review/SKILL.md`，使用同名 `name`。在入口中描述必要证据、
风险分级、允许的外部操作和补读条件。例如，只有调用链无法判断锁的释放责任时才要求
`skill_view` 读取 `project-review` 的 `references/locking.md`。入口可以进一步限制操作，不能扩大产品授权。
没有声明或数组为空时，没有额外的机器必读项，基线项目指令仍有效。不能从变更语言、技能简介或相邻技能推断必读项。

Mai 选择可信来源、管理快照和容器挂载。普通线程与 Review 都使用 Anywork 的注册表、同名选择、
调用权限、列表与查看工具。Review 将必读名称随冻结审查清单交付，按完整目录校验，不依赖列表首屏。
声明错误、必读项缺失、歧义、禁用或无法调用时报告来源与原因，不让其他来源的同名技能代替。

初始化发现台账后查看技能清单，先读必读入口，再检查补丁、调用链、CI 和已有证据，按缺口补读。
只有本次审查线程成功读取可信项目主文档的记录才满足入口要求；列目录、读参考、直接读文件和模型自述均不算。
参考文件按路径保留工具记录，不覆盖正文激活。GitHub 写入前再次核对，缺少凭据时先补读；
恢复后不能确认也不得放行。必读内容无法取得时明确报告失败，不提交结论。技能激活不替代问题定位、
影响举证、判级、台账对账、CI 核验或提交回执。

PL v2 的 schema 31→32 升级是一次明确例外：部署窗口先正常取消并清理所有 Review Agent，完整
v1 数据库离线归档，在线库不转换旧 Thread/Timeline。升级健康后按最新 PR head 为被取消目标建立
新的 Review Job/Run，不能把旧 Review Thread 当作损坏数据恢复。

## 结构化错误与重试

PL 通过 `TurnFailure` 传递错误类别、provider code、HTTP status、用户可读消息与 `RetryDisposition`。Mai 不解析模型错误字符串来识别 `server_is_overloaded`。

PL 在单次模型请求内部仍可重试瞬态 provider 错误，但仅限尚未产生工具副作用的阶段。内部重试耗尽后，结构化失败交给 Job scheduler。

每个 Job 最多五次尝试。第一次可重试失败开启 30 分钟窗口，后续四次本地退避依次为 5 秒、30 秒、2 分钟、5 分钟，并加入确定性的正负 20% jitter。Provider `Retry-After` 更长时优先使用。GitHub 限流的等待可以越过本地窗口，仍受五次尝试上限约束。普通重试窗口只限制启动新尝试。

项目 Review 的 GitHub JSON 读取与工具共用按凭据隔离的 ETag 缓存。账号身份缓存十分钟，
固定提交 SHA 的 Git 对象缓存一小时。PR head、CI 状态与 Review 回执每次向 GitHub 校验。
HTTP 403 或 429 指示限流时，同一 GitHub App 安装的后续读取等待 `Retry-After` 或配额重置时间。
没有等待时间时使用一分钟退避，普通 403 权限错误按原路径返回。

Job 因永久错误或重试窗口结束进入 `Failed` 后，后续 discovery 若确认 PR 仍满足 eligibility，
可以使用同一 Job 的剩余尝试预算开启新的恢复窗口。恢复不复用已经按终态清理的 Reviewer，
不重置 `attempt_count`，也不允许绕过未解决的 `SubmissionIntent`；因此外部凭据、Provider 或
运行环境恢复后能够继续审查，同时每个 head 仍受单个逻辑 Job 的硬上限约束。

鉴权、权限、输入校验、目标不存在和 Thread 损坏立即永久失败。head 变化进入 `Superseded`。瞬态 GitHub、relay 和工作区错误可进入 Job 重试，但同样必须持久化为结构化失败。

模型正常结束但报告业务 `failed` 时，Run 和 Job 均记录 `validation / reviewer_reported_failure` 结构化诊断，保留模型消息；缺少有效消息时使用固定说明。该诊断为永久失败，不改变五次预算、discovery 恢复和 CI 门禁政策。SDK 执行故障仍沿原错误分类处理，不能与业务失败混淆。

## Watchdog

- 主代理和 Review Thread 使用 PL 的无限模型步数。Mai 不在预算耗尽后自动重发输入。
- `Running` 的一小时五分钟绝对截止是 Mai 的资源保护 watchdog；到期后取消仍无终态的
  Turn，并将尝试记录为可重试故障。它不改变 PL 的模型步数或会话历史。
- `Preparing` 最长 5 分钟。
- `Running` 连续 10 分钟没有模型、工具或进程 revision 进展时取消 turn。
- 活跃 `exec` 使用其 `timeoutSeconds + 60 秒` 与 10 分钟中的较大值。
- GitHub 提交 sidecar 最长 2 分钟。
- `Reconciling` 通常在 5 分钟内每 10 秒查询一次。GitHub 限流期间等待配额恢复，之后继续查询已提交的回执。
- 终态 Reviewer 清理最长 2 分钟。

租约心跳更新失败时重新读取 Job：如果当前 Job 已有有效提交回执，则只停止心跳并允许 turn 正常完成收尾；其他租约丢失或读取失败场景立即取消本地尝试，避免无法确认 owner 时继续产生副作用。取消 Agent turn 会同时触发 PL 对受管 exec 进程的清理。

## GitHub 最终提交幂等

首次发送的授权事务同时核对真实调用 Turn/Input 对应的当前 Run、Reviewer、本机实际领取的
owner、未过期租约和项目可提交状态。停用或 supersede 先发生时必须拒绝发送。已经授权并
发出的外部请求不能假装撤回：迟到成功回执仍须耐久保存，响应丢失只能按原 intent 只读对账，
不能因取消或换代复活终态再 POST。模型不可自行提供或推断执行 owner。

Reviewer 调查期间不得提交单条评论。最终 review POST 前，Mai 必须先持久化 `SubmissionIntent`，包括 Job ID、head SHA、event、正文 hash、评论数量和创建时间。服务端自动在 review 正文追加：

```html
<!-- mai-review-job:{job_id} -->
```

POST 成功后持久化 GitHub review ID、event、commit SHA、URL 和提交时间。若请求结果不确定、响应解析失败、回执落盘失败或服务重启，Job 只能进入 `Reconciling`：按隐藏标记和 head SHA 查询 GitHub，找到后补写回执，不得再次发送完整 POST。

Continuation 只允许把同时包含当前 Job 隐藏标记、且 commit SHA 等于固定 head 的 review 视为本 Job 已提交。其他 Job、其他 head 或无标记的历史 review 仅作为审查上下文，不能据此返回 `review_submitted`。

Review 请求的 `comments` 若存在必须是数组（空数组也合法），错误类型在记录 intent 和发送前拒绝。Lua 调用方应省略空 comments 或使用 `json.array({})`，不能以 `{}` 代替空数组。

能可靠确认 GitHub HTTP 422 校验拒绝、且 Review 未创建时，记录结构化拒绝并释放原 intent，允许同一有效 owner 修正请求后提交；这不属于“发送结果未知”。`Line could not be resolved` 仍保留专用诊断及一次 body-only 恢复约束：正文、event 和 head 必须保持一致。网络错误、5xx、无法可靠辨识的拒绝响应及缺少可信回执的成功响应仍进入对账，未解决 intent 不允许第二次 POST。

GitHub 回执是成功的硬条件：已有回执时，即使最终模型 JSON 或 turn 收尾失败，Job 仍成功；模型声称 `review_submitted` 但没有持久化回执时，Job 以 `missing_submission_receipt` 永久失败。

## API 与展示

列表和详情 API 以 Job 为主对象，详情按 `attempt_index` 展示各次 Run。Web 必须把
`RetryWaiting`、`Reconciling` 显示为活跃阶段，并展示结构化错误、下次重试时间、
SubmissionIntent 和 GitHub receipt。可用的 v2 Run detail 返回业务结果和不可变
`ThreadTurnHistory`，不得重新订阅已经删除的 Reviewer Thread。

schema 32 继续保留旧 Job/Run、intent、receipt、状态、用量和时间事实，但旧 Timeline 只存在于
`framework-archives/pl-v2-<timestamp>/`。对应 Run 返回 `history_status = pl_v2_archived`、归档 ID
和时间；Web 显示明确的离线归档说明，不发起旧 Thread 请求，不使用加载失败或损坏文案。旧终态
不自动重放；迁移前受控取消的目标在新服务健康后按最新 head 重新入队。

`GET /projects/{id}/review-discovery` 返回 Runtime 内存快照，状态为 `disabled`、`idle`、
`scanning`、`partial` 或 `backoff`，并包含上次开始/完成、下次计划时间、scanned、eligible、
queued、deduped、watched、closed、draft、already_reviewed、suppressed、errors 和最近错误。
`closed`、`draft`、`already_reviewed` 是 selector skip reason 计数，`suppressed` 仅表示 Store 因
尝试预算耗尽或提交结果有歧义而拒绝恢复的 Job。快照不写产品数据库；重启后先进入 `scanning`
并立即生成新结果。

每次快照变化发布 `project_review_discovery_updated` SSE。Web Review 页面用该事件精确失效
discovery query，同时保留 60 秒低频刷新作为断线兜底；状态卡与 Job 状态、Run 状态分开展示。
