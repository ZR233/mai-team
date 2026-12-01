# 自动审查日志读取与恢复

## 已确认的问题

自动审查的 GitHub GET 工具只接受 JSON，但 Actions job 日志返回文本，run 日志返回 ZIP。工具声明也明确告诉模型不支持这些响应，导致部分审查以无法取得 CI 证据结束。普通 JSON API 的校验没有错；缺失的是 Actions 日志的独立读取边界。

另外发现两处生命周期问题：文件工具没有接收 reviewer 实际挂载的冻结项目视图，因而拒绝读取 `/project/repo`；服务重启时先装配 Thread 工具、后恢复容器和 MCP，因而无法恢复已有 reviewer。

大响应的附件读取仍依赖已经停止写入的旧产品 trace 表。附件文件存在时也会被报告为找不到调用记录。

## 实现边界

- `mai-github` 只处理明确列出的 job、step、run 和 attempt 日志端点。沿用现有项目和仓库权限检查，不接受模型提供的任意下载地址。
- 文本按 UTF-8 读取；ZIP 在阻塞线程展开，保留每个日志文件名，不解包到宿主文件系统。下载和展开分别限制为 64 MiB，最多 4096 个文件；路径异常、重复文件、损坏和超限都显式失败。
- 日志不进入 JSON/ETag 缓存。普通 JSON API 仍执行原有字段筛选、条件请求及格式检查。临时 HTTP 故障沿用现有有界重试，格式错误不重试、不回退到 JSON 猜测。
- 模型的日志预览及附件收据合计最多 32 KiB。完整内容只落盘一次，正式会话结果保留预览和收据，避免长日志重复进入会话历史。
- `read_tool_artifact` 从 PL 已提交的正式工具结果查收据，按 Agent、调用和附件身份校验；支持 GitHub 输出以及原始 exec / 后续 write_stdin 输出。逐页读取，不重建旧 trace 表，也不保持第二套历史。
- 文件工具只增加当前 reviewer 冻结视图的读权限，写权限和其他项目隔离保持原来的明确约束。
- 恢复顺序改为：恢复或挂接 Review 上下文 → 确保容器和 MCP 已就绪 → 装配 Thread 工具。

## 验证方法

回归先验证旧 GitHub GET 对真实 `text/plain` 响应失败，再验证独立日志边界能够读取相同响应。重启恢复的两项顺序测试在旧实现上失败，修复后通过。其余测试覆盖 ZIP、多字节字符、声明长度与流式长度超限、解压超限、错误类型、重定向认证头、只读视图边界，以及不依赖旧 trace 的会话附件重开读取。

真实验证使用只读 Actions 日志 API；示例 `read-actions-logs` 从 stdin 接收认证信息，避免写入命令行或日志。生产部署继续使用已有 PL 和 schema，单独构建相同修复的生产分支，避免在故障恢复时附带会话格式迁移。部署前保存停服数据库、配置和旧二进制；保留历史目录及 Docker 数据。

CI 本身失败、取消、没有匹配用例或模型供应商的永久错误仍然按正式事实报告，不能通过跳过检查或文本猜测把它们变成成功。

## 官方接口依据

- [下载 job 日志](https://docs.github.com/en/rest/actions/workflow-jobs#download-job-logs-for-a-workflow-run)
- [下载 run 日志](https://docs.github.com/en/rest/actions/workflow-runs#download-workflow-run-logs)
