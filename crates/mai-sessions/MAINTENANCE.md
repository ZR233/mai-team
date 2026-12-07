# Anywork v6.79.0：Current v3 → v4 离线候选

迁移工具只从**静止快照**产出完整的独立候选，不安装、不切换配置、不写入源库，也不取得正常会话锁。
升级后的在线代码只读写新文件。若检测到旧 Current、归档或共享计费库，会报告需要离线维护，不会自动切换、跳过或另开空账本。

## 输入与输出

从快照内任一非空 Agent 目录及其 UUID 指定 `any-agent-v1/agents/<UUID>` 布局；工具会处理该布局中**全部非空 Agent**，并且只转换一次全布局共享的账本。
源目录只读；候选父目录必须已存在，输出必须不存在，且不能在源会话布局或源资源目录内。
必须先按运维流程取得完整静止快照。非空 SQLite WAL 或待处理的回滚日志会导致拒绝，但没有日志并不能证明服务已停止。

\`\`\`bash
cargo run -p mai-sessions --locked --bin mai-session-v3-candidate -- \
  <快照内Agent目录> <快照资源目录> <该Agent的UUID> <不存在的候选目录>
\`\`\`

候选包含 `any-agent-v1/agents/<UUID>/current-v4.json`、`archive-v2.sqlite3`、独立复制的
`thread-resources`、源存在时的 `any-agent-v1/billing-v2.sqlite3`，以及迁移报告。报告记录各会话源摘要、
提交数、共享账本摘要和记录数、资源 ID 及 SDK 对照 pin。不能把多个候选的账本合并或直接覆盖在线目录。

## 保留的事实与失败边界

- 源格式以 Mai `main` 对应的 `3c9d1a286395bb82506765c7e69b77b26ed7d538` SDK 为对照；目标是
  Anywork 正式发布 `v6.79.0`（`d63b02d4084e684551e6b7cd07156af1c19a4a4e`）。
- 归档用只读 immutable SQLite backup 复制，保留每个历史游标、运行代、SDK 序号、轮次与任务索引。
  转换后由目标 SDK 解码，未知字段或校验不一致时不输出。
- 已知资源位置先验证旧引用、归属、长度和真实摘要，再保持 Mai 的内容寻址身份，
  转成 SDK 的 `{resourceId, bytes, mediaType}`。不会猜测未知工具业务 JSON 中的资源所有权。
- 账本保留 `cursor`、`inference_id`、Agent、Turn 及 `turn_inputs` 键；仅转换记录载荷。
  SDK 的 `legacyAccounting` 保留旧估算、价格快照与来源，`standard`、`actual` 都标作旧口径未知，
  不重算、不重复记账。支持的旧模型结算封装通过 SDK 的旧解码验证后原样保留。
- 旧账本或会话损坏、活跃执行、未知格式、无法等价保留的字段、混合版本、源在转换期间变化，
  均中止整份候选并保留原快照。修正输入或补充对应转换后，从原快照重新生成新候选。

只有完成所有转换并同步文件后才发布 \`CANDIDATE-READY\`；它仅供运营另行评估，**不是安装或发布批准**。
进程中断遗留的无标记目录不能接入系统，不覆盖该目录重试；应选新的候选路径。
