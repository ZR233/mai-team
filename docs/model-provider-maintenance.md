# 账号与模型目录维护

## 单一来源

`pl_model` 提供账号模板、模型目录、协议能力、推理参数、上下文限制和价格。Mai 的配置通过
`AgentModelConfig` 保存 `AccountConfig` 和角色路由。模板账号保存实例 ID、名称、endpoint 覆盖、
凭据及 headers。模型声明与传输规则来自上游目录和用户显式配置。Mai 查询接口将这些事实投影为自有
的无密钥 DTO。

配置版本 12 按模型 ID 索引账号的 `catalog.models`。内置模型的覆盖值不会把模型改成手动添加。自定义账号写入时每个模型使用 `id` 与 `options`，例如 `{"id":"local","options":{"context_window":32768,"protocol":{"api":"responses"}}}`。模型请求头只能经凭据更新接口设置。运行时从 `CatalogModel.spec` 读取请求配置，从 `rates` 读取价格。

## 传输边界

SDK 根据已解析的路由执行协议与连接模式。每个 `AccountId` 独立保存凭据和 endpoint。同一模板可以
创建多个账号。Agent 使用一次解析的 `ResolvedModelRoute`。换模时由 SDK 原子安装新路由，执行使用
该轮已冻结的选择。

## 产品消费

- `GET /provider-catalog` 返回 canonical snapshot，并以确定性 `revision` 作为 ETag。
- 账号查询返回脱敏配置、可选模型和凭据状态。Web 新建表单、模型选择及推理强度从这些接口读取。
- 账号编辑支持模板实例与自定义账号。角色路由按独立产品操作更新。
- 凭据更新分别表达保留、设置和清除。账号身份、模板、endpoint、协议及认证方式共同限定可保留的
  凭据作用域。Token、环境变量值以及账号或模型 headers 仅用于写入和发起授权调用。
- 旧配置只在离线升级中解析，见[配置迁移与 runner 验收](any-agent-upgrade.md)。

目录加载失败时 UI 显示错误与重试，不能退回陈旧常量。未知 preset、model、mode 或 icon 必须由
通用组件展示。

## Web Search 能力规划

Web Search 默认配置为 `Cached`。按所选账号、模型与工具暴露能力选择 SDK hosted tool 或
`pl-tool-search` 的独立工具：

1. 校验配置是否启用。
2. 根据当前已解析 provider、协议和模型能力形成 hosted candidate。
3. 按当前 provider、角色路由、provider 配置顺序确定 standalone candidate。
4. 当前模型可调用 function tool 时优先 additive standalone；否则使用 exclusive hosted。
5. 无路径时明确区分缺凭证、provider 不支持和模型不支持。

`GET/PUT /settings/web-search` 返回配置及 planner、explorer、executor、reviewer 四个角色的公共
resolution。Web 只展示 configured/effective mode、实际路径和不可用原因，不复刻上述算法。

OpenAI preset 当前声明 Responses hosted 与 OpenAI Search API standalone 能力。任何未来 preset
只要使用已支持 dialect 并在 PL catalog 声明能力，Studio 和 Mai 都会自动获得相同行为。

## MiMo 资料

MiMo 的两个 preset（API 与 Token Plan）在 PL 中共享 `mimo` catalog，并复用 Chat Completions
HTTP transport，不增加专用 provider enum/runtime。

- 文档索引：<https://platform.xiaomimimo.com/llms.txt>
- 定价、限流和上下文：<https://platform.xiaomimimo.com/static/docs/pricing.md>
- 模型更新：<https://platform.xiaomimimo.com/static/docs/updates/model.md>
- OpenAI-compatible Chat API：<https://platform.xiaomimimo.com/static/docs/api/chat/openai-api.md>
- Token Plan：<https://platform.xiaomimimo.com/token-plan>

## 更新清单

1. 只在 PL canonical catalog 修改 preset/model 元数据和 wire policy。
2. 验证 registry 唯一性、catalog 引用、effective model 冲突和 revision 稳定性。
3. 使用 future provider/model fixture 验证 Web 与 Flutter 无 ID 分支。
4. 重新编译部署 mai；确认 `/provider-catalog` ETag 变化且 `/providers` 自动获得新模型。
5. 对受影响 transport 执行真实 smoke turn，并检查日志不泄漏凭证、不发生静默 fallback。

Responses-compatible 网关的额外 header 保存在账号实例的 `http_headers` 中，HTTP 和 WebSocket
使用同一账号路由配置。

模型目录中的输出容量只描述供应商能力。角色执行、独立搜索和内置智谱视觉工具均不设置额外的输出 Token 上限。供应商仍可限制单次生成。自动审查遇到 SDK 的 OutputLimit 时，在原任务上按现有重试预算续接，保留提交核对。上下文超限不按输出截断处理。

模型输出 token 字段使用类型化策略 `omit | max_output_tokens | max_completion_tokens | max_tokens`。
产品投影必须同时携带 provider wire protocol：Responses 的 `omit` 不得回退成 Chat Completions 的
`max_tokens`。这类策略属于模型 wire 元数据，不由 Web 根据模型或 provider ID 推断。
