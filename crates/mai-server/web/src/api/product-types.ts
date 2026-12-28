export type Id = string

import type { Thread, ThreadObservation, ThreadSnapshot, Turn } from "@/events/thread-events.generated"

export interface TokenUsage {
  promptTokens: number
  cachedPromptTokens: number
  /** PL 有效缓存样本中的未命中输入。 */
  cacheMissTokens: number
  cacheWriteTokens: number
  /** 提供方缺少用量字段或返回了相互矛盾的字段。 */
  hasIncompleteUsage: boolean
  completionTokens: number
  reasoningTokens: number
  totalTokens: number
}

export interface AgentSummary {
  id: Id
  parent_id?: Id | null
  task_id?: Id | null
  project_id?: Id | null
  role?: string | null
  review_run_id?: Id | null
  profile_id?: string | null
  name: string
  resource: {
    state: "provisioning" | "ready" | "deleting" | "failed" | "deleted"
    error?: string | null
  }
  /**
   * PL canonical Thread 快照的产品投影；资源创建或销毁窗口中可以暂时缺席。
   *
   * 这是 `mai_protocol::AgentSummary::runtime` 的真实形状（`ThreadSnapshot`），
   * 不是 framework 生命周期投影。
   */
  runtime?: ThreadSnapshot
  /** 由 PL typed effect 历史投影出的最近一条终态 Turn。 */
  last_turn?: Turn
  container_id?: string | null
  docker_image?: string
  provider_id: string
  provider_name: string
  model: string
  reasoning_effort?: string | null
  created_at: string
  updated_at: string
  usage: TokenUsage
}

export interface AgentDetail extends AgentSummary {
  thread: Thread
  /**
   * 与 `thread` 同源的观察来源。
   *
   * `thread` 只承载产品元数据，SDK 观察事实由它表达；不能从 `thread` 或 `activeTurn` 的
   * 缺失值推断 execution 已结束。
   */
  observation: ThreadObservation
}

export interface EnvironmentSummary {
  id: Id
  title?: string
  name?: string
  status?: string
  root_agent?: AgentSummary
  [key: string]: unknown
}

export interface EnvironmentDetail extends EnvironmentSummary {
  root_agent: AgentDetail
}

export interface ProjectSummary {
  id: Id
  name: string
  repository?: string
  repository_full_name?: string
  status: string
  maintainer_agent_id: Id
  /** 自动 Review 总开关；关闭时不再自动扫描入队，但配置仍可保存。 */
  auto_review_enabled: boolean
  /** 同时执行的 Review Job 上限；范围 1–16，默认 1。扩容立即生效，缩容不打断在途任务。 */
  max_concurrent_reviews: number
  /** 活动 Job 的 Reviewer 集合；展示投影，不是准入或所有权事实源。 */
  current_reviewer_agent_ids: string[]
  /** 追加到每次 Reviewer 提示词之后的项目说明；空表示未配置。 */
  reviewer_extra_prompt?: string | null
  review?: Record<string, unknown>
  [key: string]: unknown
}

export type ReviewRunOutcome = "review_submitted" | "closed_with_comment" | "ci_evidence_incomplete" | "no_eligible_pr" | "failed"
export type ReviewDecision = "approve" | "request_changes" | "comment"
export type ReviewHistoryStatus = "available" | "not_started" | "pl_v2_archived" | "unavailable"

export interface ReviewRunSummary {
  id: Id
  job_id?: Id | null
  attempt_index?: number
  status: string
  pr?: number | null
  summary?: string | null
  error?: string | null
  started_at: string
  finished_at?: string | null
  outcome?: ReviewRunOutcome | null
  review_event?: ReviewDecision | null
  reviewer_agent_id?: string | null
  input_id?: string | null
  turn_id?: string | null
  usage: TokenUsage
  history_status: ReviewHistoryStatus
  history_archive_id?: string | null
  history_archived_at?: string | null
  [key: string]: unknown
}

export type ReviewJobStatus = "queued" | "preparing" | "running" | "retry_waiting" | "submission_pending" | "reconciling" | "succeeded" | "failed" | "cancelled" | "superseded" | "skipped"
export type ReviewSkipReason = "pull_request_closed" | "draft" | "ci_pending" | "already_reviewed_current_head"

export interface ReviewFailure {
  category: string
  code?: string | null
  http_status?: number | null
  message: string
  retry: unknown
}

export interface ReviewEnvironmentWarning {
  code: string
  image: string
  cached_image_id: string
  message: string
  observed_at: string
}

export interface ReviewSubmissionReceipt {
  github_review_id: number
  event: ReviewDecision
  head_sha: string
  html_url?: string | null
  submitted_at: string
}

export interface ReviewSubmissionIntent {
  job_id: Id
  head_sha: string
  event: ReviewDecision
  body_hash: string
  comment_count: number
  created_at: string
}

export interface ReviewJobSummary {
  id: Id
  project_id: Id
  pr: number
  head_sha: string
  source: string
  reason: string
  status: ReviewJobStatus
  attempt_count: number
  max_attempts: number
  first_retryable_failure_at?: string | null
  next_attempt_at?: string | null
  reviewer_agent_id?: Id | null
  active_run_id?: Id | null
  failure?: ReviewFailure | null
  environment_warning?: ReviewEnvironmentWarning | null
  skip_reason?: ReviewSkipReason | null
  submission_intent?: ReviewSubmissionIntent | null
  submission_receipt?: ReviewSubmissionReceipt | null
  created_at: string
  updated_at: string
  finished_at?: string | null
}

export interface ReviewJobDetail extends ReviewJobSummary {
  attempts: ReviewRunSummary[]
}

export interface PullRequestReviewStatusSummary {
  waiting_ci: number
  queued: number
  preparing: number
  running: number
  active: number
  succeeded: number
  skipped: number
  failed: number
}

export type ProjectReviewDiscoveryState = "disabled" | "idle" | "scanning" | "partial" | "backoff"

export interface ProjectReviewDiscoverySnapshot {
  state: ProjectReviewDiscoveryState
  last_started_at?: string | null
  last_completed_at?: string | null
  next_scan_at?: string | null
  scanned: number
  eligible: number
  queued: number
  deduped: number
  watched: number
  closed: number
  draft: number
  already_reviewed: number
  suppressed: number
  errors: number
  last_error?: string | null
}

export interface ReviewCiWait {
  reason: "checks_pending" | "evidence_incomplete"
  head_sha: string
  since: string
  next_check_at: string
}

export type PullRequestReviewSummary = {
  pr: number
  history_count: number
  lifecycle_state: "open" | "merged" | "closed"
  state_changed_at?: string | null
} & (
  | { latest_job: ReviewJobSummary; waiting_ci?: never }
  | { waiting_ci: ReviewCiWait; latest_job?: never }
)

export interface PullRequestStateRefreshSummary {
  checked: number
  newly_merged: number
  newly_closed: number
}

export interface PullRequestReviewPage {
  reviews: PullRequestReviewSummary[]
  page: number
  page_size: number
  total_items: number
  total_pages: number
  summary: PullRequestReviewStatusSummary
}

export interface PullRequestReviewHistoryItem {
  job: ReviewJobSummary
}

export interface PullRequestReviewHistoryPage {
  items: PullRequestReviewHistoryItem[]
  page: number
  page_size: number
  total_items: number
  total_pages: number
}

export interface ReviewRunDetail extends ReviewRunSummary {
  timeline:
    | { kind: "waiting" }
    | { kind: "live"; signal_thread_id: string }
    | { kind: "archived" }
    | { kind: "unavailable" }
}

export interface ReviewInferenceBilling {
  effectSequence: number
  committedAt: number
  turnId: string
  attemptId: string
  status: "committed" | "rejected" | "cancelled" | "failed"
  billing: {
    timing?: {
      totalMillis: number
      ttftMillis?: number | null
      decodeMillis?: number | null
    } | null
    inferenceId: string
    provider: string
    model: string
    promptGeneration?: number | null
    promptCachePolicy?: string | null
    prefixChangedReason?: string | null
    accounting: {
      usage: {
        inputTokens?: number | null
        outputTokens?: number | null
        cacheReadTokens?: number | null
        cacheWriteTokens?: number | null
        reasoningTokens?: number | null
        totalTokens?: number | null
      }
    }
  }
}

export interface ReviewInferenceBillingPage {
  records: ReviewInferenceBilling[]
  nextBeforeSequence?: number | null
}

export interface ReviewRunsResponse {
  runs: ReviewRunSummary[]
}

export interface ProjectDetail extends ProjectSummary {
  agents: AgentSummary[]
  auth_status?: string
  mcp_status?: string
}

export interface TaskSummary {
  id: Id
  title: string
  status: string
  plan_status: string
  plan_version: number
  planner_agent_id?: Id
  current_agent_id?: Id | null
  agent_count: number
  review_rounds: number
  created_at: string
  updated_at: string
  last_error?: string | null
  final_report?: string | null
  [key: string]: unknown
}

export interface TaskDetail extends TaskSummary {
  plan: {
    status: string
    version: number
    title?: string | null
    markdown?: string | null
    revision_feedback?: string | null
    saved_at?: string | null
    approved_at?: string | null
  }
  plan_history: Array<{ version: number; saved_at?: string | null; revision_feedback?: string | null }>
  reviews: Array<{ id: string; round: number; passed: boolean; findings: string; summary: string; created_at: string }>
  agents: AgentSummary[]
  selected_agent_id: Id
  selected_agent: AgentDetail
  artifacts: Array<{ id: string; name: string; size_bytes: number; created_at: string }>
}

export interface ProviderTransportProfile {
  protocol: string
  supported_connection_modes: string[]
  default_connection_mode: string
}

export interface ProviderModel {
  id: string
  display_name: string
  description: string | null
  context_window: number | null
  max_context_window: number | null
  max_output_tokens: number | null
  transport: ProviderTransportProfile
  max_output_token_field: "omit" | "max_output_tokens" | "max_completion_tokens" | "max_tokens" | null
  capabilities: {
    input: string[]
    output: string[]
    streaming: boolean
    temperature: boolean
    reasoning: boolean
    web_search: boolean
    function_calling: boolean
    parallel_tool_calls: boolean
    custom_tools: boolean
    freeform_tools: boolean
  }
  reasoning: { label: string | null; default: string | null; candidates: string[] } | null
  enabled: boolean
  selectable_for_text: boolean
  pricing: Record<string, unknown> | null
}

export interface CustomProviderModel {
  id: string
  options?: Record<string, unknown>
}

export interface ProviderInstance {
  id: string
  config: {
    preset: string | null
    name: string
    base_url: string
    protocol: string
    authentication: "api_key" | "chat_gpt"
  }
  models: ProviderModel[]
  has_api_key: boolean
  has_bearer_token_env: boolean
  has_http_headers: boolean
  models_with_headers: string[]
}

export interface ProviderPreset {
  id: string
  display_name: string
  description: string | null
  base_url: string
  suggested_model: string
  model_catalog_id: string
  icon_key: string | null
  protocol: string
  supports_model_discovery: boolean
  credential: { label: string; env_var: string | null }
  service_capabilities: {
    web_search: { hosted_responses: boolean; hosted_dialect: string; standalone: string | null }
    prompt_cache_dialect: string
    responses_programmatic_tool_calling: boolean
  }
}

export interface ProviderCatalog {
  schema_version: number
  revision: string
  presets: ProviderPreset[]
  model_catalogs: Record<string, { id: string; models: ProviderModel[] }>
}

export interface ProvidersResponse {
  providers: ProviderInstance[]
}

export interface ProviderTestResponse {
  ok: boolean
  provider_id: string
  provider_name: string
  transport: ProviderTransportProfile
  model: string
  base_url: string
  latency_ms: number
  output_preview: string
  usage?: TokenUsage | null
  error?: string | null
}

export interface ProductEventEnvelope {
  sequence: number
  timestamp: string
  type: string
  [key: string]: unknown
}

export interface ProductResyncRequired {
  lastEventId: number | null
  reason: { lagged: { dropped: number } } | "replayFailed" | "historyGap"
}

export interface AgentModelPreference {
  provider: string
  model: string
  effort?: string | null
}

export interface ResolvedAgentModelPreference {
  provider_id: string
  provider_name: string
  transport: ProviderTransportProfile
  model: string
  model_name: string
  reasoning_effort: string | null
  context_tokens: number | null
  max_context_tokens: number | null
  output_tokens: number | null
}

export interface AgentConfigResponse {
  planner?: AgentModelPreference | null
  explorer?: AgentModelPreference | null
  executor?: AgentModelPreference | null
  reviewer?: AgentModelPreference | null
  effective_planner?: ResolvedAgentModelPreference | null
  effective_explorer?: ResolvedAgentModelPreference | null
  effective_executor?: ResolvedAgentModelPreference | null
  effective_reviewer?: ResolvedAgentModelPreference | null
  validation_error?: string | null
}

export interface SkillSummary {
  name: string
  description: string
  path: string
  scope: string
  enabled: boolean
  [key: string]: unknown
}

export interface SkillsResponse {
  roots: string[]
  skills: SkillSummary[]
  errors: Array<{ path: string; message: string }>
}

export interface GitAccountSummary {
  id: string
  provider: string
  label: string
  login?: string | null
  token_kind: string
  scopes: string[]
  status: string
  is_default: boolean
  has_token: boolean
  last_error?: string | null
  installation_id?: number | null
  installation_account?: string | null
}

export interface GitAccountsResponse {
  accounts: GitAccountSummary[]
  default_account_id?: string | null
}

export interface WebSearchSettingsResponse {
  config: {
    mode: string
    context_size?: string | null
    allowed_domains: string[]
    location?: { country?: string | null; region?: string | null; city?: string | null; timezone?: string | null } | null
  }
  roles: Record<string, {
    configured_mode: string
    effective_mode: string
    availability: string
    path?: string | null
    provider_id?: string | null
    model?: string | null
  }>
}

export interface McpServerAggregate {
  descriptor: { id: string; source: string; transport: string; endpoint: string; builtIn: boolean }
  enabled: boolean
  availability: string
  ready_agents: number
  failed_agents: number
  checking_agents: number
  total_agents: number
  tool_count: number
  messages: string[]
  last_checked_at?: number | null
  config?: {
    scope: string
    enabled: boolean
    required: boolean
    command?: string | null
    args: string[]
    env_keys: string[]
    cwd?: string | null
    url?: string | null
    header_names: string[]
    bearer_token_env?: string | null
    has_bearer_token: boolean
    startup_timeout_secs?: number | null
    tool_timeout_secs?: number | null
    enabled_tools?: string[] | null
    disabled_tools: string[]
  } | null
}

export interface McpServersResponse { servers: McpServerAggregate[] }

export interface RelayStatus {
  enabled: boolean
  connected: boolean
  relay_url?: string | null
  node_id?: string | null
  message?: string | null
}

export interface RelaySettings {
  enabled: boolean
  url: string
  has_token: boolean
  node_id: string
}

export interface GithubAppSettings {
  app_id?: string | null
  base_url: string
  public_url?: string | null
  has_private_key: boolean
  app_slug?: string | null
  github_name?: string | null
  app_html_url?: string | null
  owner_login?: string | null
  owner_type?: string | null
  bot_login?: string | null
  bot_user_id?: number | null
  install_url?: string | null
  manage_url?: string | null
}

export interface GithubInstallationSummary {
  id: number
  account_login: string
  account_type: string
  repository_selection?: string | null
  events: string[]
}

export interface GithubRepositorySummary {
  id: number
  owner: string
  name: string
  full_name: string
  private: boolean
  clone_url: string
  html_url: string
  default_branch?: string | null
}

export interface RepositoryPackageSummary {
  name: string
  image: string
  tag: string
  html_url: string
}

export interface RuntimeDefaults { default_docker_image: string }
