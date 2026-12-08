//! Mai 对 Web、REST 与 SSE 暴露的会话投影。

mod activity;
mod billing;
mod interaction;
mod item;
mod mode;
mod thread;
mod tool;
mod turn;
mod usage;
mod workspace;

pub use activity::{
    HistoryFault, ThreadActivity, ThreadActivityArguments, ThreadActivityKind,
    ThreadActivityToolEntry, ThreadActivityToolState, ThreadActivityTools, ThreadStorageExecution,
    ThreadStorageState,
};
pub use billing::{
    InferenceAccounting, InferenceBillingRecord, InferenceModelObservation,
    InferenceOrchestrationMetrics, InferenceTiming, InferenceUsageReport, ModelPricingSnapshot,
    PricingOutcome, UnpricedReason,
};
pub use interaction::{
    AgentSessionPlanConfirmationPurpose, CancelledInteractionState, ExpiredInteractionState,
    InteractionContent, InteractionContinuationMessage, InteractionContinuationPreset,
    InteractionPurpose, InteractionRequest, InteractionScope, MessagePresentation,
    PendingInteractionState, ResolvedToolApprovalState, ResolvedUserInputState,
    ToolApprovalInteraction, ToolApprovalRequest, ToolApprovalResolution, ToolApprovalState,
    UserInputAnswer, UserInputInteraction, UserInputState, UserQuestion, UserQuestionOption,
};
pub use item::{
    AttachmentModality, CancelledThreadAgent, CancelledThreadContent, CancelledThreadInference,
    CompletedThreadContent, CompletedThreadInference, DeniedThreadAgent, FailedThreadAgent,
    FailedThreadContent, FailedThreadInference, QueuedThreadAgent, RunningThreadAgent,
    RunningThreadInference, SkillActivation, SkillActivationCause, SkillActivationResourceBase,
    StreamingThreadContent, SucceededThreadAgent, ThreadAgentIdentity, ThreadAgentItem,
    ThreadAgentState, ThreadAttachment, ThreadContentLifecycle, ThreadContextCompactionItem,
    ThreadFileItem, ThreadInferenceItem, ThreadInferenceState, ThreadItem, ThreadItemState,
    ThreadRawItem, ThreadRawPayload, ThreadSkillItem, ThreadTextChannel, ThreadTextItem,
    ThreadThinkingItem, ThreadTurnItem, TimelineRole,
};
pub use mode::{InvalidThreadModeId, ThreadModeId};
pub use thread::{
    THREAD_SCHEMA_VERSION, Thread, ThreadActiveTurnObservation, ThreadContextDisposition,
    ThreadNotification, ThreadNotificationEnvelope, ThreadObservation, ThreadSnapshot,
    ThreadStatus, ThreadSubscriptionUpdate, ThreadTurnHistory, ThreadTurnPage, ThreadWorkspaceMode,
};
pub use tool::{
    ApprovedThreadTool, AwaitingApprovalThreadTool, CancelledThreadTool, CancellingThreadTool,
    DeniedThreadTool, FailedThreadTool, InterruptedThreadTool, QueuedThreadTool, RunningThreadTool,
    StartedThreadTool, StreamingThreadTool, SucceededThreadTool, ThreadToolFailure,
    ThreadToolFailureKind, ThreadToolInvocation, ThreadToolItem, ThreadToolOutput, ThreadToolState,
};
pub use turn::{
    BudgetLimitKind, BudgetLimitSnapshot, BudgetLimitedTurnState, BudgetUsage, CancelledTurnState,
    CompletedTurnState, FailedTurnState, ProviderFailureKind, QueuedTurnState, RetryDisposition,
    RunningTurnState, Turn, TurnCancellationCause, TurnCompletion, TurnFailure,
    TurnFailureCategory, TurnPhase, TurnRolloverOutcome, TurnState,
};
pub use usage::{
    CacheUsageSummary, McpAvailabilityDescriptor, McpHealthSnapshot, McpServerDescriptor,
    PromptPrefixChangedReason, RuntimeCostAmount, RuntimeUsageSnapshot, ThreadModelRouteSnapshot,
    ThreadRuntimeLiveUsage, ThreadRuntimeSnapshot, ThreadRuntimeUsage, ThreadRuntimeUsageState,
    ThreadTodoItem, TodoListSnapshot, TodoStatus, TokenUsageSnapshot, WorkflowRunLifecycle,
    WorkflowRuntimeRunSnapshot, WorkflowRuntimeSnapshot,
};
pub use workspace::{
    AgentReviewTargetSnapshot, AgentWorkspaceAssignmentSnapshot, AgentWorkspaceMode,
    AgentWorktreeSnapshot,
};
