# any-agent 离线副本升级与接口交接

本入口实施 Mai #50 的数据保护事务。已核对的真实输入为配置 schema 10、产品 SQLite schema 38，
以及旧 `sessions` 目录。实现和自动测试只操作本地合成 fixture，不访问 runner、真实配置或凭据。

## 配置转换接口

配置负责人在 `mai_runtime::config` 导出以下同步接口：

```rust
pub fn migrate_any_agent_config(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> anyhow::Result<()>;
```

`source` 指向暂存归档中的旧 `config.toml` 副本；源配置版本必须为 10。函数只能读取该输入，
将完整的新配置写入尚不存在的 `destination`，并验证其新 schema、模型路由及产品设置。
新配置 `schema_version` 必须大于 10。保留用户配置和凭据引用，不访问环境中的实际账号，
也不替用户默认选择 provider。错误返回给事务编排器，不能以默认配置覆盖失败输入。
编排器负责最终文件权限、同步、目录发布和恢复现场。若转换端采用自己的错误类型，
调用端通过 `Into<anyhow::Error>` 转换即可，CLI 已接好该转换。

`mai_server::maintenance::migrate_any_agent_data` 接收相同参数形状的 `FnOnce`，
生产 CLI 直接调用上述配置接口；测试注入只处理 fixture 的闭包，生产没有配置替代实现。

## 受影响数据与产品契约

产品副本从 schema 38 升至 39。新空库直接使用 39，服务启动拒绝 38，不在启动时自动迁移。
历史 `mai-migrate-references` 仍只负责 37→38，需要随后执行本次副本升级。

| 数据 | 副本中的处理 | 原件保护 |
| --- | --- | --- |
| 整个源目录，包括空目录、隐藏文件、旧 sessions、资源和 SQLite sidecar | 逐文件 SHA256、长度、源权限入册 | `archive/original/` 完整字节复制，文件 0400、目录 0500，外层目标 0700 |
| 所有通过 SQLite 文件头识别的数据库 | 从私有临时克隆执行 backup、integrity_check、user_version 校验 | `archive/sqlite/` 保存包含已提交 WAL 的一致快照，manifest 关联原相对路径 |
| 设置、账号、MCP、GitHub、Relay、项目身份及关联、计划和任务历史 | 原样保留产品数据；增加 `any_agent_archive_id` | 原库和一致备份均保留 |
| 活跃任务 | `planning/awaiting_approval/executing/reviewing` 转 `cancelled`，清空活动 Agent 指针 | 原状态保留于归档原库 |
| Review 终态、结果、用量、时间、history JSON 和提交回执 | 保留；可用旧 history 改为现有 `pl_v2_archived` 指示，关联本次 archive ID | 新执行存储不导入旧会话 |
| 活跃 Review Job/Run | Job 转 `cancelled`，Run 转 `interrupted`；释放租约和重试时间 | `submission_intent_json`、`submission_receipt_json` 原样保留，待对账 intent 计数入册 |
| 自动 Review、CI watch | 暂停自动 Review，清空 CI watch，避免重启后重新准入旧 head | 原调度事实在归档中；原先启用自动 Review 的项目 ID 也在 manifest 中保留，供对账后显式恢复 |
| 旧容器和物理绑定 | Agent 标记资源失败并清空 container ID；删除 applied binding；未完引用变更转 `superseded` | 不调用 Docker，不删除任何真实资源；旧身份在原库中 |
| 旧清理队列 | 活跃清理改 `cancelled`，防止新实例回收旧资源 | 不伪造成功回执 |

归档指示沿用当前 Web/SSE 已支持的业务形状，不把旧 workspace JSON 转换工作混入本事务。
会话不按旧 PL schema 重放；manifest 记录实际版本，不把版本较旧的原件自动升级。
损坏的 `history.sqlite` 或产品库文件会使迁移停止。符号链接、特殊文件和源外部资源不会被跟随；
这类源必须先由部署负责人制作明确的受保护归档，否则入口拒绝发布。

## 事务、幂等与恢复

调用方必须明确声明源是停服目录或已一致快照。摘要比较可以检测变化，不能证明跨文件时序一致；
运行中的目录不能作为快照输入。若源已经有 `.mai-server.lock`，迁移会只读打开并尝试独占，
绝不在源目录创建文件。源没有锁时依赖调用方的停服/快照保证。

目标与源互不包含；目标父目录必须已存在。迁移在目标同一父目录建立 0700 暂存目录和独占目标锁，
先复制原件，再在暂存克隆打开 SQLite。产品副本的全部状态变换和版本提交处于同一 SQLite 事务。
配置转换及源清单复核成功后保护归档，写入 manifest，并同步每个文件、目录。
Linux 使用 `renameat2(RENAME_NOREPLACE)` 原子发布，随后同步父目录；已存在的空目录也不会覆盖。

失败或进程中断时目标尚不可见，`.目标.any-agent-UUID.pending` 留在父目录；
常规错误额外写私有 `failure.json`。修复后重跑会建立新暂存目录，不信任或续写旧半成品，
也不会删除旧现场。若进程在 rename 后中断，重跑会校验已发布的每个文件、权限和产品版本，
相同源快照直接返回原 manifest。源已变化、目标已写入新业务或清单损坏时拒绝覆盖，
应选择新的目标目录。发布后的 `verify` 主要用于候选实例启动前；启动后的业务写入会改变摘要。

该工具只归档输入目录实际包含的文件。目录之外的 Docker 可写层、命名卷、引用源码及宿主挂载，
由部署负责人另外做成套保护副本并记录 inventory；此离线入口不访问 daemon、不清理资源。
回退时恢复旧二进制、旧配置、原库及其关联资源的整套快照。已有新业务写入时先保全新数据，
不能把旧二进制指向 schema 39，不能只换回某一张表。

## 本地命令与隔离部署交接

```bash
mai-migrate-any-agent migrate \
  --source /srv/mai/snapshots/stopped-data \
  --target /srv/mai/candidates/any-agent-data \
  --source-state consistent-snapshot
mai-migrate-any-agent verify --target /srv/mai/candidates/any-agent-data
```

停服原目录输入使用 `--source-state stopped`。CLI 输出只含路径、摘要、计数和版本；
manifest、原件和失败目录都在私有目录中。源配置文件内容不进入收据。

根执行者须在 runner 上自行准备独立端口、数据目录、Docker daemon 与必要镜像后启动候选。
以下是待部署负责人审核执行的本地命令形状，不由子代理执行：

```bash
env DOCKER_HOST=unix:///run/mai-any-agent-candidate/docker.sock \
  MAI_BIND_ADDR=127.0.0.1:18081 \
  /opt/mai-candidate/mai-server --data-path /srv/mai/candidates/any-agent-data
```

安装和更新脚本只安装迁移工具，不自动对现有目录执行本次跨版本迁移。
旧的 `mai-migrate-pl-sessions` 原地迁移命令及 PL 专用维护代码已退役；
历史部署文档中的该命令不适用于本次候选版本。
升级前必须先选择新目录；不能直接让更新脚本将 schema 38 活库作为新服务数据源。
release 包含 `mai-migrate-any-agent` 和 SHA256SUMS，安装、更新都校验 release 清单并安装工具；
源码安装随 `cargo build -p mai-server` 构建并安装该入口。

## 验证

```bash
bash scripts/test-any-agent-migration.sh
bash scripts/test-mai-server-scripts.sh
```

第一个脚本生成独立 Cargo workspace，直接引用本 worktree 的真实 mai-store 与维护模块。
隔离图不加载在线 registry/runtime，也不加载新 SDK 工具依赖，避开过渡期旧 pl-tool 精确锁定
schemars 1.2.2 与新 SDK 要求 >=1.2.3 的冲突。不提交或改写产品 Cargo.lock。
配置协作接口需由对应子代理实现后，再由根执行者进行整个生产 CLI 和 release 的集成构建。
