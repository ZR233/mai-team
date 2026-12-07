# 真实旧 SDK 夹具的来源

这些 Current/SQLite 文件不是手写 v3 JSON，也不是对新 SDK 输出改版本号。

- MAI 写端源：`6eb605494bfc6e195eb2210969686965e3f998b4` 的完整 `crates/mai-sessions/src`。
- SDK：`cc1e9763e80e0c6b33c3e87f3b840546a8c3e4ce`。
- 生成方式：`generate.rs` 使用真实旧 AgentHost、旧模型/工具接口和原 SessionStores/SessionLease。
  受控模型先调用资源工具，再单独调用旧 SDK `finish_turn`。
- 固定业务输入：UUID `018fa111-1111-7111-8111-111111111111`、消息 `fixture-message`、
  轮次 `fixture-turn`、调用 `resource-call`/`report-call`、
  资源字节 `abc` 及标准 SHA-256 测试向量。
- 旧写端完成后，通过旧公开读取接口确认 Current v3、13 条历史提交、资源/报告交付和终态轮次。
  旧 SDK 还实际完成 `restore_without_model` 和资源摘要验证。
- `old-readback.json` 是旧接口读回的 Current/effects/deliveries/turn，不是迁移后的推导值。
- `schema.json` 是该真实旧 SQLite 的 sqlite_master 只读输出。
- `SHA256SUMS` 固定本次提交的原始样本与生成源码。运行代 UUID、时间、耗时是旧 SDK
  自行产生的真实事实，重新生成时这些值和整文件哈希会不同，不应批量归一化成伪事实。

在项目根执行，参数必须为**不存在的隔离 scratch 目录**：

```bash
bash crates/mai-sessions/tests/fixtures/v3/regenerate.sh <不存在的scratch路径>
```

脚本只执行 Git 只读查询，将固定基线源提取到 scratch，使用基线依赖与 lock 离线构建，
不切分支、不改工作区 Cargo、不操作真实库。旧 SDK 与依赖必须已在本地缓存。
完整原写端代码只在 scratch，不作为升级后的产品 fallback 编译。

首个提交样本来自 `legacy-session-generator/fixture-v3-complete`；随后已实际执行
当前 `regenerate.sh` 到独立 `legacy-regeneration-proof/fixture-v3` 再证明生成链。
中间一次错误生成把 finish_turn 与资源调用放在同批次，被旧 SDK `SoloBatch` 拒绝；
失败样本未纳入此目录。
