import type { ReviewJobSummary, ReviewRunSummary, TokenUsage } from "@/api/product-types"

const usageFields = ["promptTokens", "cachedPromptTokens", "cacheMissTokens", "cacheWriteTokens", "completionTokens", "reasoningTokens", "totalTokens"] as const

export interface ReviewUsageProjection {
  total: TokenUsage | null
  attempts: Record<string, TokenUsage>
}

export function reviewJobIsActive(job: ReviewJobSummary) {
  switch (job.status) {
    case "queued":
    case "preparing":
    case "running":
    case "retry_waiting":
    case "submission_pending":
    case "reconciling": return true
    case "succeeded":
    case "failed":
    case "cancelled":
    case "superseded":
    case "skipped": return false
  }
}

export function reviewSkipReasonLabel(reason?: ReviewJobSummary["skip_reason"]) {
  switch (reason) {
    case "pull_request_closed": return "Pull request closed"
    case "draft": return "Pull request is a draft"
    case "ci_pending": return "Required checks are pending"
    case "already_reviewed_current_head": return "Current head already reviewed"
    case null:
    case undefined:
      return "No longer eligible"
  }
}

export function latestReviewAttempt(attempts: ReviewRunSummary[]) {
  return attempts.reduce<ReviewRunSummary | null>((latest, attempt) => {
    if (!latest) return attempt
    const currentIndex = attempt.attempt_index ?? 0
    const latestIndex = latest.attempt_index ?? 0
    if (currentIndex !== latestIndex) return currentIndex > latestIndex ? attempt : latest
    return attempt.started_at > latest.started_at ? attempt : latest
  }, null)
}

export function projectReviewUsage(attempts: ReviewRunSummary[]): ReviewUsageProjection {
  const sorted = attempts
    .map((attempt, position) => ({ attempt, position }))
    .sort((left, right) => compareAttempts(left.attempt, right.attempt) || left.position - right.position)
  const attemptsById: Record<string, TokenUsage> = {}
  const total = emptyUsage()
  let hasUsage = false
  let previous: { reviewerAgentId: string; usage: TokenUsage } | null = null

  for (const { attempt } of sorted) {
    const current = normalizeUsage(attempt.usage)
    if (!current || usageIsEmpty(current)) continue

    const reviewerAgentId = attempt.reviewer_agent_id || ""
    const previousUsage = reviewerAgentId && previous?.reviewerAgentId === reviewerAgentId ? previous.usage : null
    const canSubtract = previousUsage && usageFields.every((field) => current[field] >= previousUsage[field])
    const incremental = canSubtract ? subtractUsage(current, previousUsage) : current
    previous = reviewerAgentId ? { reviewerAgentId, usage: current } : null
    if (usageIsEmpty(incremental)) continue

    attemptsById[attempt.id] = incremental
    addUsage(total, incremental)
    hasUsage = true
  }

  return { total: hasUsage ? total : null, attempts: attemptsById }
}

export function cacheHitRate(usage?: TokenUsage | null) {
  if (!usage) return null
  const cacheInputTokens = usage.cachedPromptTokens + usage.cacheMissTokens
  if (cacheInputTokens <= 0) return null
  return Math.min(100, Math.max(0, usage.cachedPromptTokens / cacheInputTokens * 100))
}

function compareAttempts(left: ReviewRunSummary, right: ReviewRunSummary) {
  const indexDifference = (left.attempt_index ?? 0) - (right.attempt_index ?? 0)
  if (indexDifference !== 0) return indexDifference
  return left.started_at.localeCompare(right.started_at)
}

function normalizeUsage(usage?: TokenUsage): TokenUsage | null {
  if (!usage) return null
  return {
    ...Object.fromEntries(usageFields.map((field) => [field, normalizeTokenCount(usage[field])])),
    hasIncompleteUsage: Boolean(usage.hasIncompleteUsage),
  } as unknown as TokenUsage
}

function normalizeTokenCount(value: number) {
  return Number.isFinite(value) ? Math.max(0, Math.trunc(value)) : 0
}

function emptyUsage(): TokenUsage {
  return { promptTokens: 0, cachedPromptTokens: 0, cacheMissTokens: 0, cacheWriteTokens: 0, hasIncompleteUsage: false, completionTokens: 0, reasoningTokens: 0, totalTokens: 0 }
}

function usageIsEmpty(usage: TokenUsage) {
  return usageFields.every((field) => usage[field] === 0)
}

function subtractUsage(current: TokenUsage, previous: TokenUsage): TokenUsage {
  return {
    ...Object.fromEntries(usageFields.map((field) => [field, current[field] - previous[field]])),
    hasIncompleteUsage: current.hasIncompleteUsage,
  } as unknown as TokenUsage
}

function addUsage(total: TokenUsage, usage: TokenUsage) {
  for (const field of usageFields) total[field] += usage[field]
  total.hasIncompleteUsage ||= usage.hasIncompleteUsage
}
