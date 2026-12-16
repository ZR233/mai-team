// 由 `cargo xtask generate thread-types` 从 mai-protocol 生成。

// 协议 schema 版本：严格校验必须引用本常量，不得另写版本值。
export const THREAD_SCHEMA_VERSION: number = 15;

export type AgentSessionPlanConfirmationPurpose = { expectedRevision: number, operationId: string, argumentHash: string, planHash: string, };

export type ApprovedThreadTool = null;

export type AttachmentModality = "image" | "video" | "file";

export type AwaitingApprovalThreadTool = null;

export type BudgetLimitKind = "modelStep" | "toolCall" | "wait" | "wallClock" | "agentCount" | "agentDepth" | "finalization";

export type BudgetLimitSnapshot = { kind: BudgetLimitKind, usage: BudgetUsage, };

export type BudgetLimitedTurnState = { startedAt: number | null, completedAt: number, limit: BudgetLimitSnapshot, rollover: TurnRolloverOutcome, };

export type BudgetUsage = { modelSteps: number, toolCalls: number, waitCalls: number, elapsedMs: number, };

export type CacheUsageSummary = {
/**
 * 计入累计的有效样本 input 总量，已包含 cache read。
 */
inputTokens: number,
/**
 * 计入累计的有效样本 cache read 总量。
 */
cacheReadTokens: number,
/**
 * `cache_read_tokens / input_tokens`；累计 input 为零时为 `None`。
 */
hitRate?: number,
/**
 * 是否存在被排除在累计之外的缺失或矛盾样本。
 */
hasIncompleteUsage: boolean, };

export type CancelledInteractionState = { operationId: string, cancelledAt: number, reason: string, };

export type CancelledThreadAgent = { cancelledAt: number, reason: string, };

export type CancelledThreadContent = { cancelledAt: number, reason: string, };

export type CancelledThreadInference = { cancelledAt: number, reason: string, };

export type CancelledThreadTool = { cancelledAt: number, reason: string, };

export type CancelledTurnState = { startedAt: number | null, requestedAt: number, completedAt: number, cause: TurnCancellationCause, };

export type CancellingThreadTool = { streamedOutput: string, };

export type CompletedThreadContent = { completedAt: number, };

export type CompletedThreadInference = { completedAt: number, usage: TokenUsageSnapshot, };

export type CompletedTurnState = { startedAt: number | null, completedAt: number, completion: TurnCompletion, };

export type DeniedThreadAgent = { deniedAt: number, reason: string, };

export type DeniedThreadTool = { deniedAt: number, reason: string, };

export type ExpiredInteractionState = { operationId: string, expiredAt: number, };

export type FailedThreadAgent = { failedAt: number, error: string, };

export type FailedThreadContent = { failedAt: number, error: string, };

export type FailedThreadInference = { failedAt: number, error: string, };

export type FailedThreadTool = { failedAt: number, failure: ThreadToolFailure, output?: ThreadToolOutput, };

export type FailedTurnState = { startedAt: number | null, completedAt: number, failure: TurnFailure, };

export type HistoryFault = "queueFull" | "writeFailed" | "writerUnavailable" | "noProgress" | "checkpointFailed" | "blobFailed";

export type InteractionContent = { "kind": "userInput", "data": UserInputInteraction } | { "kind": "toolApproval", "data": ToolApprovalInteraction };

export type InteractionContinuationMessage = { "type": "resolution" } | { "type": "question", question_id: string, };

export type InteractionContinuationPreset = { message: InteractionContinuationMessage, presentation: MessagePresentation, };

export type InteractionPurpose = { "kind": "general" } | { "kind": "agentSessionPlanConfirmation", "data": AgentSessionPlanConfirmationPurpose };

export type InteractionRequest = { interactionId: string, scope: InteractionScope, revision: number, content: InteractionContent, continuation?: InteractionContinuationPreset, createdAt: number, updatedAt: number, };

export type InteractionScope = { threadId: string, turnId: string, itemId?: string, toolId?: string, agentPath?: string, purpose: InteractionPurpose, };

export type InterruptedThreadTool = { interruptedAt: number, reason: string, };

export type JsonValue = number | string | boolean | Array<JsonValue> | { [key in string]: JsonValue } | null;

export type McpAvailabilityDescriptor = { server: McpServerDescriptor, availability: string, message: string | null, lastCheckedAt: number | null, toolCount: number | null, };

export type McpHealthSnapshot = { generation: number, servers: Array<McpAvailabilityDescriptor>, };

export type McpServerDescriptor = { id: string, source: string, transport: string, endpoint: string, builtIn: boolean, };

export type MessagePresentation = "visible" | "hidden";

export type PendingInteractionState = { operationId: string, };

export type PromptPrefixChangedReason = "initial" | "promptScopeChanged" | "providerChanged" | "modelChanged" | "baseInstructionsChanged" | "globalInstructionsChanged" | "modeRoleChanged" | "skillCatalogChanged" | "workspaceInstructionsChanged" | "requestPropertiesChanged" | "fixedPrefixChanged" | "toolSchemaChanged" | "contextCompacted" | "contextAppended" | "contextRecovered";

export type ProviderFailureKind = "authentication" | "authorization" | "capacity" | "outputLimit" | "configuration" | "transport" | "protocol" | "unknown";

export type QueuedThreadAgent = null;

export type QueuedThreadTool = null;

export type QueuedTurnState = { queuedAt: number, };

export type ResolvedToolApprovalState = { operationId: string, resolvedAt: number, decision: ToolApprovalResolution, reason: string | null, };

export type ResolvedUserInputState = { operationId: string, resolvedAt: number, answers: { [key in string]: UserInputAnswer }, };

export type RetryDisposition = { "kind": "retryable", retry_after_ms?: number, } | { "kind": "permanent" };

export type RunningThreadAgent = null;

export type RunningThreadInference = null;

export type RunningThreadTool = { streamedOutput?: string, };

export type RunningTurnState = { startedAt: number, phase: TurnPhase, };

export type RuntimeCostAmount = { currency: string, amount: number, };

export type SkillActivation = { name: string, source: string, providerId: string, resourceBase: SkillActivationResourceBase, turnId: string, cause: SkillActivationCause, activatedAt: number, };

export type SkillActivationCause = { "kind": "tool", toolCallId: string, } | { "kind": "userGesture", invocationId: string, };

export type SkillActivationResourceBase = { "kind": "directory", path: string, } | { "kind": "url", url: string, } | { "kind": "opaque", description: string, };

export type StartedThreadTool = null;

export type StreamingThreadContent = null;

export type StreamingThreadTool = null;

export type SucceededThreadAgent = { completedAt: number, summary: string, };

export type SucceededThreadTool = { completedAt: number, output: ThreadToolOutput, };

export type Thread = { id: string, projectId: string, title: string, mode: ThreadModeId,
/**
 * 会话工作区模式，历史数据缺失时取 `local`。
 */
workspaceMode: ThreadWorkspaceMode,
/**
 * 会话工作区地址，历史数据缺失时取空字符串。
 */
workspacePath: string, rootThreadId: string, parentThreadId?: string, role: string, agentPath: string, status: ThreadStatus, createdAt: number, updatedAt: number,
/**
 * 服务端最近一次成功受理用户消息的时间（Unix 秒）。
 *
 * 已受理的排队输入也计入。字段缺失时，列表排序使用 `created_at`。
 */
lastUserMessageAt?: number, archived: boolean, };

export type ThreadActivity = { threadId: string,
/**
 * 稳定活动身份：`activity:{turn_id}:{step}:{kind}`。
 */
identity: string,
/**
 * 该活动自其身份建立以来的单调递增版本。
 *
 * 身份不变时每次活动事实变化递增（含只有流式进展、尚未提交的更新）；身份变化即新活动，版本
 * 重新从 0 开始。它**不是** canonical 提交水位，也不是状态流 envelope 的 `revision`。
 */
revision: number, turnId: string, inputId?: string,
/**
 * 当前 attempt；`preparing` 阶段为 `None`。
 */
attemptId?: string, kind: ThreadActivityKind,
/**
 * 最新非空逻辑行；见 [`ACTIVITY_SUMMARY_LIMIT`]。
 */
summary: string,
/**
 * 摘要是否因长度上限被截断。
 */
summaryTruncated: boolean,
/**
 * `responding` 阶段的实时流式正文预览（有界 UTF-8 片段，不含内部推理）。
 */
streamedText?: string, tools: ThreadActivityTools, };

export type ThreadActivityArguments = "commandLine" | "opaque" | "streaming" | "unavailable";

export type ThreadActivityKind = "preparing" | "waitingApi" | "thinking" | "responding" | "planning" | "runningTool" | "awaitingApproval" | "awaitingInput" | "stopping";

export type ThreadActivityToolEntry = { callId: string,
/**
 * 运行中任务的稳定身份；该调用尚未进入任务表时为 `None`。
 */
taskId?: string,
/**
 * 工具 ID，例如 `exec`。
 */
name: string,
/**
 * 命令行摘要或工具名称，由 `arguments` 决定。
 */
summary: string, arguments: ThreadActivityArguments,
/**
 * 该调用当前的执行状态。
 */
state: ThreadActivityToolState,
/**
 * 该调用的 canonical 接纳序号（durable 条目事实）；内存投影不可读时为 `None`（不是 0）。
 */
ordinal?: number,
/**
 * 该调用 canonical 接纳时间；内存投影不可读时为 `None`。
 */
startedAt?: number, };

export type ThreadActivityToolState = "running" | "awaitingApproval" | "cancelling" | "finished";

export type ThreadActivityTools = {
/**
 * 活跃工具数量。
 */
count: number,
/**
 * 其中处于后台的活跃工具数量。
 *
 * 前台正在等待模型输出或仍在准备时，正在跑的工具都是后台工具；前台就是工具本身时该值为 0。
 * 它是“前台阶段”的正交补充，因此模型继续回复时客户仍能看到后台还有多少工具在跑。
 */
background?: number,
/**
 * 活跃工具，按接纳序号升序。
 */
active: Array<ThreadActivityToolEntry>,
/**
 * 最近启动的活跃工具。
 */
latestStarted?: ThreadActivityToolEntry, };

export type ThreadAgentIdentity = { id: string, path: string, parentPath?: string, role: string, task: string, depth: number, };

export type ThreadAgentItem = { identity: ThreadAgentIdentity, state: ThreadAgentState, };

export type ThreadAgentState = { "kind": "queued", "data": QueuedThreadAgent } | { "kind": "running", "data": RunningThreadAgent } | { "kind": "succeeded", "data": SucceededThreadAgent } | { "kind": "denied", "data": DeniedThreadAgent } | { "kind": "cancelled", "data": CancelledThreadAgent } | { "kind": "failed", "data": FailedThreadAgent };

export type ThreadAttachment = { id: string, modality: AttachmentModality, mediaType: string, filename?: string, width?: number, height?: number, byteSize: number, };

export type ThreadContentLifecycle = { "kind": "streaming", "data": StreamingThreadContent } | { "kind": "completed", "data": CompletedThreadContent } | { "kind": "failed", "data": FailedThreadContent } | { "kind": "cancelled", "data": CancelledThreadContent };

export type ThreadContextCompactionItem = { beforeTokens: number | null, afterTokens: number | null, compactedAt: number, };

export type ThreadContextDisposition = "active" | "rolledBack";

export type ThreadFileItem = { path: string, mediaType?: string, completedAt: number, };

export type ThreadInferenceItem = { inferenceId: string, model: string, state: ThreadInferenceState, };

export type ThreadInferenceState = { "kind": "running", "data": RunningThreadInference } | { "kind": "completed", "data": CompletedThreadInference } | { "kind": "failed", "data": FailedThreadInference } | { "kind": "cancelled", "data": CancelledThreadInference };

export type ThreadItem = { id: string, threadId: string, turnId: string, ordinal: number, revision: number, createdAt: number, updatedAt: number, state: ThreadItemState, timelineRole?: TimelineRole, };

export type ThreadItemState = { "kind": "raw", "data": ThreadRawItem } | { "kind": "text", "data": ThreadTextItem } | { "kind": "thinking", "data": ThreadThinkingItem } | { "kind": "tool", "data": ThreadToolItem } | { "kind": "agent", "data": ThreadAgentItem } | { "kind": "turn", "data": ThreadTurnItem } | { "kind": "inference", "data": ThreadInferenceItem } | { "kind": "skill", "data": ThreadSkillItem } | { "kind": "file", "data": ThreadFileItem } | { "kind": "contextCompaction", "data": ThreadContextCompactionItem };

export type ThreadModeId = string;

export type ThreadModelRouteSnapshot = { providerId: string, model: string, effort?: string, revision: number, available: boolean, unavailableReason?: string, };

export type ThreadNotification = { "type": "threadStatusChanged", status: ThreadStatus, } | { "type": "turnStarted", turn: Turn, } | { "type": "turnUpdated", turn: Turn, } | { "type": "turnCompleted", turn: Turn, } | { "type": "interactionChanged", interaction: InteractionRequest, } | { "type": "threadRuntimeUpdated", runtime: ThreadRuntimeSnapshot, } | { "type": "activityChanged", activity: ThreadActivity | null, } | { "type": "storageChanged", storage: ThreadStorageState | null, };

export type ThreadNotificationEnvelope = { threadId: string,
/**
 * 生产端 SDK 运行代（`RuntimeEpoch` 的 UUID 字符串），与读取观察的 epoch 同源。
 */
epoch: string, baseRevision: number, revision: number, emittedAt: number,
/**
 * 一笔真实提交导出的全部 typed 变化；空数组是合法的空提交批次。
 */
changes: Array<ThreadNotification>, };

export type ThreadObservation = { "kind": "live", epoch: string, durableThrough: number, } | { "kind": "durable", epoch: string, durableThrough: number, } | { "kind": "checkpoint", epoch: string, durableThrough: number, } | { "kind": "uninitialized" };

export type ThreadRawItem = { payloads: Array<ThreadRawPayload>, notice: string, recordedAt: number, };

export type ThreadRawPayload = { format: string, version: number, content: string, };

export type ThreadRuntimeLiveUsage = { turnId: string, attemptId: string, completionTokens?: number, decodeMillis?: number, latestContextTokens?: number, state: ThreadRuntimeUsageState, observationSequence: number, };

export type ThreadRuntimeSnapshot = { threadId: string, modelRoute?: ThreadModelRouteSnapshot, usage: ThreadRuntimeUsage,
/**
 * 当前推理尝试的临时用量。持久累计值见 `usage`。
 */
liveUsage?: ThreadRuntimeLiveUsage, turnCompletionTokens: number, turnDecodeMillis: number, todo?: TodoListSnapshot, activeSkills: Array<string>,
/**
 * live 来源下空数组表示已确认没有活动连接；非 live 来源缺失表示未知。
 */
activeMcpServers?: Array<string>, activeLspServers: Array<string>, progress?: string, mcpHealth?: McpHealthSnapshot, workflow?: WorkflowRuntimeSnapshot, updatedAt: number, };

export type ThreadRuntimeUsage = { hasIncompleteUsage: boolean, model: string, contextWindow?: number, latestContextTokens: number, promptTokens: number, completionTokens: number, cachedPromptTokens: number, cacheWriteTokens: number, reasoningTokens: number, inferenceCount: number, totalTokens: number, cacheUsage: CacheUsageSummary, estimatedCosts?: Array<RuntimeCostAmount>, estimatedCacheSavings?: Array<RuntimeCostAmount>, hasUnpricedUsage: boolean, promptGeneration?: number, promptCachePolicy?: string, prefixChangedReason?: PromptPrefixChangedReason, updatedAt: number, };

export type ThreadRuntimeUsageState = "live" | "authoritative";

export type ThreadSkillItem = { activation: SkillActivation, };

export type ThreadSnapshot = { schemaVersion: number, revision: number, thread: Thread,
/**
 * 本次观察的真实来源与持久水位；消费方不得据缺失值推断执行状态。
 */
observation: ThreadObservation, activeTurn?: Turn, interactions: Array<InteractionRequest>, runtime?: ThreadRuntimeSnapshot,
/**
 * 当前执行活动的摘要，空值表示没有活动。
 */
activity?: ThreadActivity,
/**
 * 当前会话存储状态，缺失表示未知。
 */
storage?: ThreadStorageState, };

export type ThreadStatus = "idle" | "queued" | "running" | "waitingTool" | "waitingInteraction" | "cancelling" | "closing" | "closed" | "faulted" | "unobserved";

export type ThreadStorageExecution = "running" | "pausing" | "paused";

export type ThreadStorageState = {
/**
 * 当前已记录的存储故障类别；缺失表示没有已记录的故障事实。
 */
fault?: HistoryFault,
/**
 * 手动恢复命令需要匹配的故障代数。
 *
 * 保存重试（`retry_thread_history`）与显式继续（`resume_thread_history`）都按它命名自己要
 * 恢复的那次故障；代数不匹配即拒绝，旧决定不能解除新故障。
 */
faultGeneration: number,
/**
 * 已接纳的提交水位；缺失表示未知。
 */
acceptedSequence?: number,
/**
 * 已落盘的提交水位；缺失表示未知。
 */
durableSequence?: number,
/**
 * 存储安全间隙下的执行阶段。
 */
execution: ThreadStorageExecution,
/**
 * 是否因存储压力暂停了新推理准入。
 */
pressurePaused: boolean,
/**
 * 是否必须由用户显式继续（`resume_thread_history`）才恢复新模型/工具准入。
 *
 * `pressure_paused` 是自动恢复的短暂背压；本字段是**硬故障**留下的显式闸门：即使重试保存后
 * 故障类别已清空、也不再有压力，`true` 仍表示准入被闩住，只有一次核验过的显式继续才解除。
 * `execution == Paused` 且 `resume_required == false` 且 `pressure_paused == false` 表示已恢复正常。
 */
resumeRequired: boolean,
/**
 * 现在显式继续是否真的会被后端接受。
 *
 * 与 `resume_required` 的区别是**就绪性**：`resume_required` 只说明硬故障闩住了准入；本字段还要
 * 求恢复已被核验（保存重试的目标水位已 durable、没有仍在报告的硬故障、没有未上交的批次、也没有
 * 字节阈值挡住）。只有一个计算点：core 安全点从自己的 typed 事实算出这份就绪性，后端命名代数时
 * 还要求该后端自己核验过同一代次（该核验经 `StoragePressure::recovered_generation` 进入 owner，
 * 不是并列的第二份状态）；投影直接采用它，writer 无从提供可被 OR 进来的第二份就绪位，否则旧代次
 * writer 的成功会在 core 仍有新故障时代替 owner 点亮继续入口。它不是错误文本推断，也不等同于
 * “没有故障”。UI 只能用本字段启用继续按钮；后端仍会重查以防竞态。
 */
canResume: boolean,
/**
 * core 提供的原始错误文本（若存在）。它**不是**故障类别的来源，仅用于诊断显示。
 */
lastError?: string, };

export type ThreadSubscriptionUpdate = { "type": "snapshot", snapshot: ThreadSnapshot, } | { "type": "notification", notification: ThreadNotificationEnvelope, } | { "type": "historyAdvanced", threadId: string, durableThrough: number, };

export type ThreadTextChannel = "user" | "parentAgent" | "commentary" | "final";

export type ThreadTextItem = { channel: ThreadTextChannel, text: string, attachments?: Array<ThreadAttachment>, lifecycle: ThreadContentLifecycle, };

export type ThreadThinkingItem = { summary?: Array<string>, content?: Array<string>, lifecycle: ThreadContentLifecycle, };

export type ThreadTodoItem = { step: string, status: TodoStatus, };

export type ThreadToolFailure = { kind: ThreadToolFailureKind, message: string, };

export type ThreadToolFailureKind = "execution" | "timedOut" | "budgetLimited";

export type ThreadToolInvocation = { toolCallId: string, callId?: string, providerItemId?: string, name: string, presentationContract?: string, summary?: string, parentToolCallId?: string, arguments?: string, workingDirectory?: string, taskId?: string, };

export type ThreadToolItem = { invocation: ThreadToolInvocation, state: ThreadToolState, };

export type ThreadToolOutput = { result: string, attachments?: Array<ThreadAttachment>, outputArtifacts?: Array<JsonValue>, exitCode?: number, };

export type ThreadToolState = { "kind": "queued", "data": QueuedThreadTool } | { "kind": "cancelling", "data": CancellingThreadTool } | { "kind": "interrupted", "data": InterruptedThreadTool } | { "kind": "started", "data": StartedThreadTool } | { "kind": "streaming", "data": StreamingThreadTool } | { "kind": "awaitingApproval", "data": AwaitingApprovalThreadTool } | { "kind": "approved", "data": ApprovedThreadTool } | { "kind": "running", "data": RunningThreadTool } | { "kind": "succeeded", "data": SucceededThreadTool } | { "kind": "failed", "data": FailedThreadTool } | { "kind": "denied", "data": DeniedThreadTool } | { "kind": "cancelled", "data": CancelledThreadTool };

export type ThreadTurnHistory = { turn: Turn, items: Array<ThreadItem>, contextDisposition: ThreadContextDisposition, };

export type ThreadTurnItem = { state: TurnState, inputId?: string, };

export type ThreadTurnPage = { turns: Array<ThreadTurnHistory>, nextCursor?: string, };

export type ThreadWorkspaceMode = "local" | "worktree";

export type TimelineRole = "hidden" | "work" | "boundary";

export type TodoListSnapshot = { callId: string, agentId?: string, path?: string, parentPath?: string, explanation?: string, items: Array<ThreadTodoItem>, };

export type TodoStatus = "pending" | "inProgress" | "completed";

export type TokenUsageSnapshot = { promptTokens: number, completionTokens: number, cachedPromptTokens: number, cacheWriteTokens: number, cacheMissTokens: number, reasoningTokens: number, inferenceCount: number, totalTokens: number, };

export type ToolApprovalInteraction = { request: ToolApprovalRequest, state: ToolApprovalState, };

export type ToolApprovalRequest = { name: string, arguments: JsonValue, workingDirectory: string | null, parentAgentId: string | null, };

export type ToolApprovalResolution = "approved" | "denied";

export type ToolApprovalState = { "kind": "pending", "data": PendingInteractionState } | { "kind": "resolved", "data": ResolvedToolApprovalState } | { "kind": "cancelled", "data": CancelledInteractionState } | { "kind": "expired", "data": ExpiredInteractionState };

export type Turn = {
/**
 * 本轮次对应的已受理输入。
 */
inputId?: string, id: string, threadId: string, revision: number, state: TurnState, updatedAt: number, };

export type TurnCancellationCause = { "kind": "unspecified" } | { "kind": "userRequested" } | { "kind": "runtimeShutdown" } | { "kind": "agentClosed" } | { "kind": "interrupted" } | { "kind": "recovery" } | { "kind": "coalesced", "data": { target_turn_id: string, } };

export type TurnCompletion = "normal" | "interactionRequested";

export type TurnFailure = { category: TurnFailureCategory, providerKind?: ProviderFailureKind, code?: string, httpStatus?: number, message: string, retry: RetryDisposition, };

export type TurnFailureCategory = "provider" | "providerCapacity" | "tool" | "validation" | "protocol" | "internal";

export type TurnPhase = "preparing" | "thinking" | "responding" | "planning" | "runningTool" | "persisting";

export type TurnRolloverOutcome = { "kind": "notAttempted" } | { "kind": "succeeded" } | { "kind": "failed", "data": { error: string, } };

export type TurnState = { "kind": "queued", "data": QueuedTurnState } | { "kind": "running", "data": RunningTurnState } | { "kind": "completed", "data": CompletedTurnState } | { "kind": "cancelled", "data": CancelledTurnState } | { "kind": "failed", "data": FailedTurnState } | { "kind": "budgetLimited", "data": BudgetLimitedTurnState };

export type UserInputAnswer = { answers: Array<string>, };

export type UserInputInteraction = { questions: Array<UserQuestion>, state: UserInputState, };

export type UserInputState = { "kind": "pending", "data": PendingInteractionState } | { "kind": "resolved", "data": ResolvedUserInputState } | { "kind": "cancelled", "data": CancelledInteractionState } | { "kind": "expired", "data": ExpiredInteractionState };

export type UserQuestion = { id: string, header: string, question: string, isOther: boolean, isSecret: boolean, options?: Array<UserQuestionOption>, };

export type UserQuestionOption = { label: string, description: string, };

export type WorkflowRunLifecycle = "active" | "terminal";

export type WorkflowRuntimeRunSnapshot = { lineageId: string, runId: string, modeId: ThreadModeId, graphRevision: number, graphHash: string, lifecycle: WorkflowRunLifecycle, currentStateId: string, startedAt: number, updatedAt: number, };

export type WorkflowRuntimeSnapshot = { revision: number, currentRun?: WorkflowRuntimeRunSnapshot, };
