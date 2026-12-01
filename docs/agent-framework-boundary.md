# Mai 与 PL 的宿主边界

本文描述适配 Anywork 主线的目标契约。升级前的部署和会话格式见 [旧版接入记录](pl-mainline-8fd235ac.md)。

## 产品身份与执行所有权

Mai 管理项目、任务、Agent 产品身份、容器、工作区、GitHub 和 Review Job/Run。PL 管理同一
Agent 绑定的原生 Thread，包括输入、轮次、模型循环、工具执行、恢复事实和历史。HTTP 与 Web
分别消费产品资源状态和 PL 的执行投影。

产品资源就绪后按需装配 Thread。同一产品 Agent 的并发装配共享唯一 owner，父子 Agent 的工作区
和模型选择在建立归属时冻结。读历史可以从冷存储完成。无可用模型的会话可以读取，显式启用新路由
后才能继续执行。销毁时先拒绝新的执行和订阅，再等待原生 owner、捕获任务和 MCP 释放资源，最后
回收对应容器及卷。失败保留原资源句柄，供同一关闭流程重试。

Review Job 的 `reviewer_agent_id` 是 reviewer ownership 的持久事实。项目的
`current_reviewer_agent_id` 是可重建投影。启动修复查询所有仍持有 reviewer 的非终态 Job，
尚未驻留的 Thread 可以继续由现有 Job 持有。归档、Run 终态和 Job 释放所有权在 Mai 产品事务中提交。

## 原生会话存储和 Review 归档

PL 的原生宿主绑定 `ThreadHandle`、Current 与 History。Current 保存续跑所需的工作状态，
History 保存可分页读取的不可变事实。调用账本记录供应商实际请求及其结算，同一逻辑调用中的重试
各有自己的身份。Mai 按 Agent 身份选择目录，按产品策略决定存储保留期。

- 恢复从经过校验的 Current 启动暂停 owner。执行入口按产品策略显式续跑。精确取消以输入 ID
  或实际 Turn ID 为目标，排队输入的丢弃与活动轮次的中断使用各自的 PL 操作。
- 原生实时事件可以先于持久化。涉及归档或不可逆 GitHub 副作用的路径必须等待对应事实通过
  持久化边界。Review 归档保存可追溯的输入和 Turn 身份，区分已受理未开始、已运行、缺失和损坏。
  缺失历史的成功 Run 无法归档为成功。
- Review 计费读取使用明确关联的输入、Turn 和调用身份。记录未结算、保存失败或旧账单粒度较粗时，
  汇总携带对应的覆盖状态。归档的 Review 结果和用量在 reviewer 会话按保留期回收后仍可访问。
  导入的旧框架 attempt 单独展示。旧 attempt 保存的计量进入归档用量，供应商请求次数只统计有
  原生账本收据的实际请求。已保存的旧 inbox 消息继续使用原受理序号和摘要核对。
- 读取、恢复和写入使用同一套 PL 格式及验证规则。宿主的计费、统计和历史查询共享源事实，
  避免在产品层通过字符串或时间窗口重建身份。

## 历史升级与回退

会话格式升级是停服维护操作。在线服务遇到旧会话布局时应报出待迁移状态。迁移工具在数据目录
独占锁下识别 Mai Agent 和源库版本，备份 SQLite 及 WAL 已提交状态和外置资源。用 PL 旧版解码器
读取 schema 11、12，旁路写入 PL 的新布局并回读验证。核对会话归属、历史、待处理输入、外置资源
和可证实的计费事实，通过后发布迁移结果。原始数据作为可校验的升级和回退依据保留。

一次迁移记录每个会话的来源与结果。出现损坏、身份不符或发布失败时停止后续转换，已有成功收据
可供重试判定。旧版本回退从升级前备份和对应二进制恢复。中间验证产物按维护命令的实际报告处理。

## 工具和容器执行

PL 负责统一工具声明、执行注册、调用、工具等待、并发和输出捕获。Mai 提供类型化产品工具和执行
权限，按角色注册对应能力。Review 会话的工具目录只安装 Review 允许的角色能力，协作工具不会暴露。
普通项目和任务的协作使用冻结的 PL Profile 选择，Mai 根据同一工作区回执建立产品资源。

命令、文件和 Git 从同一容器执行环境派生，工作区租约持有执行器及关联进程。Mai 管理 Docker 容器
选址、授权、产物发布与共享参考源码挂载。授权按容器内 POSIX 路径生效。Review 的 `/project/repo`
和 `/references` 是额外只读根，写入依照 `/workspace` 中的回执约束。Mai 当前分派 directory
角色，无法满足的 worktree 回执直接报错。

Agent 和 sidecar 镜像提供与 Cargo 固定版本一致的 `pl-remote-helper`。部署先更新这两种镜像，再
启动候选服务。每套测试实例使用自己的 Docker daemon，避免启动时的孤儿清理触及其他 Mai 实例。

PL MCP 运行时负责连接、工具发现、健康、刷新和失败隔离。stdio 配置按 Agent sidecar 执行，现有
Streamable HTTP 配置继续从宿主直连。按 scope 和密钥选择有效配置由 Mai 负责，公开状态只包含脱敏
描述和健康信息。关闭会话时先回收相关连接，再删除 sidecar。

## Skill 与 Review 指令

Mai 决定系统、项目和用户来源、禁用设置和容器物化。项目 canonical 路径是 `.agents/skills`，
Review 使用其固定 revision 的项目来源。PL 在装配时冻结可授权来源，在 `skills_list` 和
`skills_view` 调用时发现目录、验证和加载正文及支持文件。激活以 PL 发出的 `SkillActivation` 和
历史事实为准。

Review 的固定开发者指令由 Mai 根据 `ProjectReviewContext` 加入装配。它定义初始化 findings
ledger 后的项目 Skill 选择阶段。项目提供 `rust-code-quality` 时，涉及 Rust/Cargo 的 Review 先加载
该基线，再处理它指向的项目 Skill。Review 提交的 `commit_id` 必须等于服务端重新核对的 PR head，
GitHub 收据、事件及隐藏 Job marker 都应对应同一次 Run。

## 实时事件和历史

Thread SSE 从 PL 的原生观察点建立基线，以 epoch 与事件序号交付实时更新。订阅滞后、序号间断或
owner 换代时重新连接并获取基线。已经完成的轮次和可分页正文来自同一个 PL History 所有者。
浏览器以稳定身份合并实时和历史查询结果。项目、任务、Review、账号和设置仍通过独立产品事件流。

## 项目仓库

项目 Docker volume 保存 canonical 仓库。bare mirror 用于 fetch 和派生隔离工作区，默认分支
working tree 用于项目上下文。项目创建、启动修复、默认分支 push 与 Review preparation 在项目级
同步锁下更新，维护者工作区保留自身改动。每次 Review 固定当次 GitHub PR head 并建立相应工作区。
