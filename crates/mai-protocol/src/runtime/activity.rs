//! 会话当前活动及持久化状态的公共投影。

use serde::{Deserialize, Serialize};

/// 当前轮次中正在进行的活动阶段。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadActivityKind {
    /// 正在准备执行，或尚未观测到更具体的前台阶段。
    Preparing,
    /// API 请求已发出，正在等候返回。
    WaitingApi,
    /// attempt 运行中且只观测到 reasoning。
    Thinking,
    /// attempt 运行中且已观测到输出正文，或最新 attempt 已提交且无 tool call。
    Responding,
    /// 最新 attempt 已提交且携带 tool call，但任务尚未开始。
    Planning,
    /// 存在运行中的工具任务。
    RunningTool,
    /// 运行中的工具任务在等待显式权限决定。
    AwaitingApproval,
    /// 存在等待用户回答的交互请求。
    AwaitingInput,
    /// 当前 Turn 正在被打断，或运行中的任务已请求取消。
    Stopping,
}

/// 活跃工具参数的可用程度。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadActivityArguments {
    /// 参数完整且提取出命令行：摘要即完整命令行。
    CommandLine,
    /// 参数完整但提取不出命令行：摘要是工具名称。
    Opaque,
    /// 参数仍在流式生成：摘要是工具名称。
    Streaming,
    /// 该调用的参数事实当前不可读：摘要是工具名称。
    Unavailable,
}

/// 一条工具调用的执行状态。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadActivityToolState {
    Running,
    AwaitingApproval,
    Cancelling,
    /// 该调用已经结束，结果见时间线条目。
    Finished,
}

/// 一条活跃工具的身份、摘要与执行状态。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadActivityToolEntry {
    pub call_id: String,
    /// 运行中任务的稳定身份；该调用尚未进入任务表时为 `None`。
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// 工具 ID，例如 `exec`。
    pub name: String,
    /// 命令行摘要或工具名称，由 `arguments` 决定。
    pub summary: String,
    pub arguments: ThreadActivityArguments,
    /// 该调用当前的执行状态。
    pub state: ThreadActivityToolState,
    /// 该调用的 canonical 接纳序号（durable 条目事实）；内存投影不可读时为 `None`（不是 0）。
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<u64>,
    /// 该调用 canonical 接纳时间；内存投影不可读时为 `None`。
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
}

/// 当前并行执行的工具集合。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadActivityTools {
    /// 活跃工具数量。
    pub count: u32,
    /// 其中处于后台的活跃工具数量。
    ///
    /// 前台正在等待模型输出或仍在准备时，正在跑的工具都是后台工具；前台就是工具本身时该值为 0。
    /// 它是“前台阶段”的正交补充，因此模型继续回复时客户仍能看到后台还有多少工具在跑。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub background: u32,
    /// 活跃工具，按接纳序号升序。
    #[serde(default)]
    pub active: Vec<ThreadActivityToolEntry>,
    /// 最近启动的活跃工具。
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_started: Option<ThreadActivityToolEntry>,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// Thread 当前执行活动的权威小摘要。
///
/// `identity` 绑定**当前这一步活动**：Turn、当前 attempt（准备阶段为 `preparing`）与实际前台
/// `kind` 一起决定身份。于是同一活动内流式正文增长不会换身份，而 API/思考/工具/交互之间的真实
/// 前台切换会换身份——客户端因此可以按身份固定活动行并在真实切换时重置展开状态。活动结束以
/// `None` 表达（见 [`crate::ThreadNotification::ActivityChanged`]），迟到帧不会恢复旧活动。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadActivity {
    pub thread_id: String,
    /// 稳定活动身份：`activity:{turn_id}:{step}:{kind}`。
    pub identity: String,
    /// 该活动自其身份建立以来的单调递增版本。
    ///
    /// 身份不变时每次活动事实变化递增（含只有流式进展、尚未提交的更新）；身份变化即新活动，版本
    /// 重新从 0 开始。它**不是** canonical 提交水位，也不是状态流 envelope 的 `revision`。
    pub revision: u64,
    pub turn_id: String,
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_id: Option<String>,
    /// 当前 attempt；`preparing` 阶段为 `None`。
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    pub kind: ThreadActivityKind,
    /// 最新非空逻辑行；见 [`ACTIVITY_SUMMARY_LIMIT`]。
    pub summary: String,
    /// 摘要是否因长度上限被截断。
    #[serde(default)]
    pub summary_truncated: bool,
    /// `responding` 阶段的实时流式正文预览（有界 UTF-8 片段，不含内部推理）。
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streamed_text: Option<String>,
    #[serde(default)]
    pub tools: ThreadActivityTools,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HistoryFault {
    QueueFull,
    WriteFailed,
    WriterUnavailable,
    NoProgress,
    CheckpointFailed,
    BlobFailed,
}

/// 存储安全间隙下 Thread 的执行阶段。
///
/// 它是 core 存储执行阶段的 typed 投影：暂停不是失败，也不是 Turn 终态，只说明新的推理准入在
/// 安全间隙上停住，直到存储重新可用。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadStorageExecution {
    #[default]
    Running,
    Pausing,
    Paused,
}

/// Thread 的存储状态：typed 故障、水位与恢复阶段。
///
/// 每个字段都必须来自 typed 事实（runtime 持久化协调器的 typed fault/水位，或 core 的存储执行
/// 阶段）；**不得**从错误文本推断故障类别。`None` 一律表示未知，不表示零，也不表示健康。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadStorageState {
    /// 当前已记录的存储故障类别；缺失表示没有已记录的故障事实。
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault: Option<HistoryFault>,
    /// 手动恢复命令需要匹配的故障代数。
    ///
    /// 保存重试（`retry_thread_history`）与显式继续（`resume_thread_history`）都按它命名自己要
    /// 恢复的那次故障；代数不匹配即拒绝，旧决定不能解除新故障。
    #[serde(default)]
    pub fault_generation: u64,
    /// 已接纳的提交水位；缺失表示未知。
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_sequence: Option<u64>,
    /// 已落盘的提交水位；缺失表示未知。
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable_sequence: Option<u64>,
    /// 存储安全间隙下的执行阶段。
    #[serde(default)]
    pub execution: ThreadStorageExecution,
    /// 是否因存储压力暂停了新推理准入。
    #[serde(default)]
    pub pressure_paused: bool,
    /// 是否必须由用户显式继续（`resume_thread_history`）才恢复新模型/工具准入。
    ///
    /// `pressure_paused` 是自动恢复的短暂背压；本字段是**硬故障**留下的显式闸门：即使重试保存后
    /// 故障类别已清空、也不再有压力，`true` 仍表示准入被闩住，只有一次核验过的显式继续才解除。
    /// `execution == Paused` 且 `resume_required == false` 且 `pressure_paused == false` 表示已恢复正常。
    #[serde(default)]
    pub resume_required: bool,
    /// 现在显式继续是否真的会被后端接受。
    ///
    /// 与 `resume_required` 的区别是**就绪性**：`resume_required` 只说明硬故障闩住了准入；本字段还要
    /// 求恢复已被核验（保存重试的目标水位已 durable、没有仍在报告的硬故障、没有未上交的批次、也没有
    /// 字节阈值挡住）。只有一个计算点：core 安全点从自己的 typed 事实算出这份就绪性，后端命名代数时
    /// 还要求该后端自己核验过同一代次（该核验经 `StoragePressure::recovered_generation` 进入 owner，
    /// 不是并列的第二份状态）；投影直接采用它，writer 无从提供可被 OR 进来的第二份就绪位，否则旧代次
    /// writer 的成功会在 core 仍有新故障时代替 owner 点亮继续入口。它不是错误文本推断，也不等同于
    /// “没有故障”。UI 只能用本字段启用继续按钮；后端仍会重查以防竞态。
    #[serde(default)]
    pub can_resume: bool,
    /// core 提供的原始错误文本（若存在）。它**不是**故障类别的来源，仅用于诊断显示。
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}
