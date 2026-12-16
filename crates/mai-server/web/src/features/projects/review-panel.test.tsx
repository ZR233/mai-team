import { QueryClient, QueryClientProvider } from "@tanstack/react-query"
import { fireEvent, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { useState } from "react"
import { afterEach, describe, expect, it, vi } from "vitest"

import type { ProjectDetail, PullRequestReviewSummary, ReviewInferenceBilling, ReviewJobSummary, ReviewRunDetail, ReviewRunSummary } from "@/api/product-types"

import { ReviewJobDetails } from "./review-job-details"
import { ReviewPanel } from "./review-panel"

const toast = vi.hoisted(() => ({ error: vi.fn(), info: vi.fn(), success: vi.fn() }))
vi.mock("sonner", () => ({ toast }))

afterEach(() => {
  vi.unstubAllGlobals()
  vi.clearAllMocks()
})

describe("pull request review pagination", () => {
  it("shows discovery counts, schedule, and the latest partial error", async () => {
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const path = String(input)
      if (path.endsWith("/review-discovery")) return jsonResponse({
        state: "partial",
        last_started_at: "2026-08-11T10:00:00Z",
        last_completed_at: "2026-08-11T10:00:05Z",
        next_scan_at: "2026-08-11T10:10:00Z",
        scanned: 24,
        eligible: 3,
        queued: 1,
        deduped: 2,
        watched: 4,
        closed: 1,
        draft: 7,
        already_reviewed: 6,
        suppressed: 1,
        errors: 1,
        last_error: "PR #19: GitHub unavailable",
      })
      if (path.endsWith("/lifecycle-status/refresh")) return jsonResponse({ checked: 0, newly_merged: 0, newly_closed: 0 })
      return jsonResponse({ ...reviewPage([], 1), total_items: 0, total_pages: 0 })
    }))

    renderWithQuery(<ReviewPanelHarness />)

    expect(await screen.findByText("Partial")).toBeVisible()
    expect(screen.getByLabelText("PR discovery status")).toHaveTextContent("24")
    expect(screen.getByLabelText("PR discovery status")).toHaveTextContent("CI watched4")
    expect(screen.getByLabelText("PR discovery status")).toHaveTextContent("Already reviewed6")
    expect(screen.getByText("PR #19: GitHub unavailable")).toBeVisible()
  })

  it("requests the selected page and replaces the aggregate rows", async () => {
    const requested: string[] = []
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const path = String(input)
      requested.push(path)
      const url = new URL(path, "http://test")
      if (url.pathname.endsWith("/pull-request-reviews/42/history")) return jsonResponse({
        items: [{ job: job("job-42", 42, "succeeded", 1) }],
        page: 1,
        page_size: 20,
        total_items: 1,
        total_pages: 1,
      })
      const page = url.searchParams.get("page")
      return jsonResponse(reviewPage(page === "2" ? [review(41, job("job-41", 41, "failed"))] : [review(42, job("job-42", 42, "succeeded"))], Number(page)))
    }))
    renderWithQuery(<ReviewPanelHarness />)

    expect(await screen.findAllByText("PR #42")).not.toHaveLength(0)
    await userEvent.click(screen.getByRole("button", { name: "Next page" }))

    expect(await screen.findAllByText("PR #41")).not.toHaveLength(0)
    await waitFor(() => expect(screen.queryByText("PR #42")).not.toBeInTheDocument())
    await userEvent.click(screen.getByRole("button", { name: "Previous page" }))
    expect(await screen.findAllByText("PR #42")).not.toHaveLength(0)
    const reviewButton = screen.getAllByText("PR #42").map((element) => element.closest("button")).find(Boolean)
    expect(reviewButton).toBeTruthy()
    await userEvent.click(reviewButton!)
    expect(await screen.findByRole("dialog", { name: /Pull request review/ })).toBeVisible()
    fireEvent.click(screen.getByTestId("force-review-page"))
    await waitFor(() => expect(screen.queryByRole("dialog", { name: /Pull request review/ })).not.toBeInTheDocument())
    expect(await screen.findAllByText("PR #41")).not.toHaveLength(0)
    expect(requested).toContain("/projects/project-1/pull-request-reviews?page=2&page_size=20")
  })

  it("shows merged as the aggregate result and removes re-review actions", async () => {
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const path = String(input)
      if (path.endsWith("/lifecycle-status/refresh")) return jsonResponse({ checked: 0, newly_merged: 0, newly_closed: 0 })
      if (path.includes("/pull-request-reviews/42/history")) return jsonResponse({
        items: [{ job: approvedJob("approved-job", 42) }],
        page: 1,
        page_size: 20,
        total_items: 1,
        total_pages: 1,
      })
      return jsonResponse({
        ...reviewPage([review(42, approvedJob("approved-job", 42), 1, "merged")], 1),
        total_items: 1,
        total_pages: 1,
      })
    }))
    renderWithQuery(<ReviewPanelHarness />)

    expect(await screen.findAllByText("Merged")).not.toHaveLength(0)
    await userEvent.click(screen.getAllByRole("button", { name: "Actions for PR #42" })[0])
    expect(screen.queryByRole("menuitem", { name: "Re-review" })).not.toBeInTheDocument()
    await userEvent.click(screen.getByRole("menuitem", { name: "View details" }))
    expect(await screen.findByText("Pull request merged")).toBeVisible()
    expect(screen.getByText("Approved")).toBeVisible()
    expect(screen.queryByRole("button", { name: "Re-review" })).not.toBeInTheDocument()
  })

  it("shows closed after refresh and removes re-review actions while retaining history", async () => {
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const path = String(input)
      if (path.endsWith("/lifecycle-status/refresh")) return jsonResponse({ checked: 0, newly_merged: 0, newly_closed: 0 })
      if (path.includes("/pull-request-reviews/43/history")) return jsonResponse({
        items: [{ job: approvedJob("closed-job", 43) }],
        page: 1,
        page_size: 20,
        total_items: 1,
        total_pages: 1,
      })
      return jsonResponse({
        ...reviewPage([review(43, approvedJob("closed-job", 43), 1, "closed")], 1),
        total_items: 1,
        total_pages: 1,
      })
    }))
    renderWithQuery(<ReviewPanelHarness />)

    expect(await screen.findAllByText("Closed")).not.toHaveLength(0)
    await userEvent.click(screen.getAllByRole("button", { name: "Actions for PR #43" })[0])
    expect(screen.queryByRole("menuitem", { name: "Re-review" })).not.toBeInTheDocument()
    await userEvent.click(screen.getByRole("menuitem", { name: "View details" }))
    expect(await screen.findByText("Pull request closed")).toBeVisible()
    expect(screen.getByText("Approved")).toBeVisible()
    expect(screen.queryByRole("button", { name: "Re-review" })).not.toBeInTheDocument()
  })

  it("renders local results before the background lifecycle refresh and refetches once complete", async () => {
    let merged = false
    let listRequests = 0
    let refreshRequests = 0
    let releaseRefresh: () => void = () => undefined
    const refreshGate = new Promise<void>((resolve) => { releaseRefresh = resolve })
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const path = String(input)
      if (path.endsWith("/lifecycle-status/refresh")) {
        refreshRequests += 1
        await refreshGate
        merged = true
        return jsonResponse({ checked: 1, newly_merged: 1, newly_closed: 0 })
      }
      listRequests += 1
      return jsonResponse({
        ...reviewPage([review(42, approvedJob("approved-job", 42), 1, merged ? "merged" : "open")], 1),
        total_items: 1,
        total_pages: 1,
      })
    }))
    renderWithQuery(<ReviewPanelHarness />)

    expect(await screen.findAllByText("Approved")).not.toHaveLength(0)
    expect(refreshRequests).toBe(1)
    releaseRefresh()
    expect(await screen.findAllByText("Merged")).not.toHaveLength(0)
    expect(listRequests).toBeGreaterThanOrEqual(2)
    expect(refreshRequests).toBe(1)
  })

  it("keeps local review data and refetches after a lifecycle refresh failure", async () => {
    let listRequests = 0
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const path = String(input)
      if (path.endsWith("/lifecycle-status/refresh")) return jsonResponse({ error: "GitHub unavailable" }, 503)
      listRequests += 1
      return jsonResponse({
        ...reviewPage([review(42, approvedJob("approved-job", 42))], 1),
        total_items: 1,
        total_pages: 1,
      })
    }))
    renderWithQuery(<ReviewPanelHarness />)

    expect(await screen.findAllByText("Approved")).not.toHaveLength(0)
    await waitFor(() => expect(listRequests).toBeGreaterThanOrEqual(2))
    expect(screen.getAllByText("PR #42").length).toBeGreaterThan(0)
  })

  it("surfaces a merged conflict from re-review without retrying the mutation", async () => {
    let queueRequests = 0
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const path = String(input)
      if (path.endsWith("/lifecycle-status/refresh")) return jsonResponse({ checked: 1, newly_merged: 0, newly_closed: 0 })
      if (path.endsWith("/pull-requests/42/review") && init?.method === "POST") {
        queueRequests += 1
        return jsonResponse({ error: "pull request #42 is already merged" }, 409)
      }
      return jsonResponse({
        ...reviewPage([review(42, approvedJob("approved-job", 42))], 1),
        total_items: 1,
        total_pages: 1,
      })
    }))
    renderWithQuery(<ReviewPanelHarness />)

    expect(await screen.findAllByText("Approved")).not.toHaveLength(0)
    await userEvent.click(screen.getAllByRole("button", { name: "Actions for PR #42" })[0])
    await userEvent.click(screen.getByRole("menuitem", { name: "Re-review" }))

    await waitFor(() => expect(toast.error).toHaveBeenCalledWith("pull request #42 is already merged"))
    expect(queueRequests).toBe(1)
  })
})

describe("pull request review history", () => {
  it("measures duration from the first running attempt instead of queue creation", async () => {
    const executedJob = job("executed-job", 42, "succeeded", 1)
    executedJob.created_at = "2026-08-11T09:00:00Z"
    executedJob.finished_at = "2026-08-11T10:01:00Z"
    const attempt = { id: "run-1", job_id: executedJob.id, attempt_index: 1, status: "completed", started_at: "2026-08-11T10:00:00Z", finished_at: executedJob.finished_at, summary: "Review completed" }
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const path = String(input)
      if (path.includes("/pull-request-reviews/42/history")) return jsonResponse({ items: [{ job: executedJob }], page: 1, page_size: 20, total_items: 1, total_pages: 1 })
      if (path.endsWith("/review-jobs/executed-job")) return jsonResponse({ ...executedJob, attempts: [attempt] })
      if (path.includes("/review-runs/run-1/timeline?")) return attemptTimelinePage("unavailable")
      if (path.endsWith("/review-runs/run-1")) return jsonResponse({ ...attempt, timeline: { kind: "unavailable" } })
      return jsonResponse({ error: `unexpected request ${path}` }, 404)
    }))
    renderWithQuery(<ReviewJobDetails projectId="project-1" repository="owner/repo" review={review(42, executedJob)} onClose={() => undefined} onRereview={() => undefined} pending={false} />)

    const duration = await screen.findByText("Duration")
    await waitFor(() => expect(duration.parentElement).toHaveTextContent("1m 0s"))
    expect(duration.parentElement).not.toHaveTextContent("1h 1m")
  })

  it("loads PL billing diagnostics and paginates older model calls", async () => {
    const executedJob = job("executed-job", 42, "succeeded", 1)
    const attempt = { id: "run-1", job_id: executedJob.id, attempt_index: 1, status: "completed", started_at: "2026-08-11T10:00:00Z", finished_at: "2026-08-11T10:01:00Z", reviewer_agent_id: "agent-1", turn_id: "turn-1", summary: "Review completed" }
    const billingPage = (nextBeforeSequence: number | null, generation: number) => ({
      records: [{ effectSequence: generation, committedAt: 1_000, turnId: "turn-1", attemptId: `attempt-${generation}`, status: "committed", billing: { inferenceId: `inference-${generation}`, provider: "DeepSeek", model: "deepseek-flash", promptGeneration: generation, promptCachePolicy: "implicit_prefix", prefixChangedReason: generation === 1 ? null : "tool_schema_changed", accounting: { usage: { inputTokens: 100, cacheReadTokens: 80, outputTokens: 20 } } } }],
      nextBeforeSequence,
    })
    const requested: string[] = []
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const path = String(input)
      requested.push(path)
      if (path.includes("/pull-request-reviews/42/history")) return jsonResponse({ items: [{ job: executedJob }], page: 1, page_size: 20, total_items: 1, total_pages: 1 })
      if (path.endsWith("/review-jobs/executed-job")) return jsonResponse({ ...executedJob, attempts: [attempt] })
      if (path.includes("/review-runs/run-1/timeline?")) return attemptTimelinePage("unavailable")
      if (path.endsWith("/review-runs/run-1")) return jsonResponse({ ...attempt, timeline: { kind: "unavailable" } })
      if (path.includes("/review-runs/run-1/billing") && path.includes("before_sequence=1")) return jsonResponse(billingPage(null, 2))
      if (path.includes("/review-runs/run-1/billing")) return jsonResponse(billingPage(1, 1))
      return jsonResponse({ error: `unexpected request ${path}` }, 404)
    }))
    renderWithQuery(<ReviewJobDetails projectId="project-1" repository="owner/repo" review={review(42, executedJob)} onClose={() => undefined} onRereview={() => undefined} pending={false} />)

    expect(await screen.findByText("Model call diagnostics")).toBeVisible()
    expect(screen.getByText("Generation").parentElement).toHaveTextContent("1")
    await userEvent.click(screen.getByRole("button", { name: "Load older" }))
    expect(await screen.findByText(/tool_schema_changed/)).toBeVisible()
    expect(requested.some((path) => path.includes("before_sequence=1"))).toBe(true)
  })

  it.each(["accepted input", "resolved detail"] as const)("shows in-flight billing using %s without including neighboring turns", async (binding) => {
    const reviewJob = job("running-job", 42, "running", 1)
    const inputId = "accepted-input"
    const turnId = "resolved-turn"
    const reviewerId = "reviewer-1"
    const attempt: ReviewRunSummary = {
      id: "run-1", job_id: reviewJob.id, attempt_index: 1, status: "running", started_at: reviewJob.created_at,
      reviewer_agent_id: reviewerId, input_id: binding === "accepted input" ? inputId : null, turn_id: null,
      history_status: "available",
      usage: { promptTokens: 0, cachedPromptTokens: 0, cacheMissTokens: 0, cacheWriteTokens: 0, completionTokens: 0, reasoningTokens: 0, totalTokens: 0, hasIncompleteUsage: false },
    }
    const detail: ReviewRunDetail = {
      ...attempt, input_id: inputId, turn_id: turnId,
      timeline: { kind: "live", signal_thread_id: reviewerId },
    }
    const record: ReviewInferenceBilling = {
      effectSequence: 2, committedAt: 1, turnId, attemptId: "model-attempt", status: "committed",
      billing: { inferenceId: "model-call", timing: { totalMillis: 12300, ttftMillis: 2300, decodeMillis: 10000 }, provider: "Example", model: "review-model", accounting: { usage: { inputTokens: 100 } } },
    }
    const requested: string[] = []
    const runPath = "/projects/project-1/review-runs/run-1"
    const billingPath = `${runPath}/billing?limit=100`
    let releaseDetail!: (value: Response) => void
    const pendingDetail = new Promise<Response>((resolve) => { releaseDetail = resolve })
    vi.stubGlobal("EventSource", class extends EventTarget { close() {} })
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const path = String(input)
      requested.push(path)
      if (path.includes("/pull-request-reviews/42/history")) return jsonResponse({ items: [{ job: reviewJob }], page: 1, page_size: 20, total_items: 1, total_pages: 1 })
      if (path.endsWith("/review-jobs/running-job")) return jsonResponse({ ...reviewJob, attempts: [attempt] })
      if (path.startsWith(`${runPath}/timeline?`)) return attemptTimelinePage("ready")
      if (path === runPath) return pendingDetail
      if (path === billingPath) return jsonResponse({ records: [
        record,
        { ...record, effectSequence: 1, turnId: "previous-turn", billing: { ...record.billing, model: "neighbor-model" } },
      ], nextBeforeSequence: null })
      return jsonResponse({ error: `unexpected request ${path}` }, 404)
    }))
    renderWithQuery(<ReviewJobDetails projectId="project-1" repository="owner/repo" review={review(42, reviewJob)} onClose={() => undefined} onRereview={() => undefined} pending={false} />)

    try {
      await waitFor(() => expect(requested).toContain(runPath))
      if (binding === "accepted input") await waitFor(() => expect(requested).toContain(billingPath))
      else expect(requested).not.toContain(billingPath)
    } finally {
      releaseDetail(jsonResponse(detail))
    }

    expect(await screen.findByText("Example · review-model")).toBeVisible()
    expect(await screen.findByText("12.3 s")).toBeVisible()
    expect(screen.getByText("2.3 s")).toBeVisible()
    expect(screen.queryByText(/neighbor-model/)).not.toBeInTheDocument()
    expect(requested.filter((path) => path.includes("/billing"))).toEqual([billingPath])
  })

  it("defaults to the latest job, avoids details without attempts, and restores executed history", async () => {
    const requested: string[] = []
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const path = String(input)
      requested.push(path)
      if (path.includes("/pull-request-reviews/42/history")) return jsonResponse({
        items: [
          { job: job("skipped-job", 42, "skipped", 0) },
          { job: job("executed-job", 42, "succeeded", 1) },
        ],
        page: 1,
        page_size: 20,
        total_items: 2,
        total_pages: 1,
      })
      if (path.endsWith("/review-jobs/executed-job")) return jsonResponse({
        ...job("executed-job", 42, "succeeded", 1),
        attempts: [{ id: "run-1", job_id: "executed-job", attempt_index: 1, status: "completed", started_at: "2026-08-11T10:00:00Z", finished_at: "2026-08-11T10:01:00Z", summary: "Review completed" }],
      })
      if (path.includes("/review-runs/run-1/timeline?")) return attemptTimelinePage("unavailable")
      if (path.endsWith("/review-runs/run-1")) return jsonResponse({ id: "run-1", job_id: "executed-job", attempt_index: 1, status: "completed", started_at: "2026-08-11T10:00:00Z", finished_at: "2026-08-11T10:01:00Z", summary: "Review completed", timeline: { kind: "unavailable" } })
      return jsonResponse({ error: `unexpected request ${path}` }, 404)
    }))
    renderWithQuery(<ReviewJobDetails projectId="project-1" repository="owner/repo" review={review(42, job("skipped-job", 42, "skipped"), 2)} onClose={() => undefined} onRereview={() => undefined} pending={false} />)

    expect(await screen.findByText("此记录未启动 Agent 会话")).toBeVisible()
    expect(requested.some((path) => path.endsWith("/review-jobs/skipped-job"))).toBe(false)

    await userEvent.click(screen.getByRole("combobox", { name: "Review history" }))
    await userEvent.click(await screen.findByRole("option", { name: /succeeded/i }))

    expect(await screen.findByText("Attempt 1")).toBeVisible()
    expect(requested.some((path) => path.endsWith("/review-jobs/executed-job"))).toBe(true)
    expect(requested.some((path) => path.endsWith("/review-runs/run-1"))).toBe(true)

    await userEvent.click(screen.getByRole("combobox", { name: "Review history" }))
    await userEvent.click(await screen.findByRole("option", { name: /skipped/i }))
    expect(await screen.findByText("此记录未启动 Agent 会话")).toBeVisible()
  })

  it("selects the first item on each history page and retries a failed history load", async () => {
    let firstPageRequests = 0
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const path = String(input)
      if (!path.includes("/pull-request-reviews/42/history")) return jsonResponse({ error: "unexpected" }, 404)
      const page = new URL(path, "http://test").searchParams.get("page")
      if (page === "1" && firstPageRequests++ === 0) return jsonResponse({ error: "temporary history failure" }, 500)
      const selected = page === "2" ? job("cancelled-job", 42, "cancelled") : job("latest-job", 42, "skipped")
      return jsonResponse({ items: [{ job: selected }], page: Number(page), page_size: 20, total_items: 21, total_pages: 2 })
    }))
    renderWithQuery(<ReviewJobDetails projectId="project-1" repository="owner/repo" review={review(42, job("latest-job", 42, "skipped"), 21)} onClose={() => undefined} onRereview={() => undefined} pending={false} />)

    expect(await screen.findByText("temporary history failure")).toBeVisible()
    await userEvent.click(screen.getByRole("button", { name: "Retry" }))
    expect(await screen.findByText("此记录未启动 Agent 会话")).toBeVisible()
    expect(screen.getByRole("combobox", { name: "Review history" })).toHaveTextContent("latest-j")

    await userEvent.click(screen.getByRole("button", { name: "Next page" }))
    await waitFor(() => expect(screen.getByRole("combobox", { name: "Review history" })).toHaveTextContent("cancelled"))
    expect(screen.getByText("此记录未启动 Agent 会话")).toBeVisible()
  })

  it("reports retained attempt inconsistency instead of claiming the agent never started", async () => {
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const path = String(input)
      if (path.includes("/pull-request-reviews/42/history")) return jsonResponse({
        items: [{ job: job("incomplete-job", 42, "succeeded", 1) }],
        page: 1,
        page_size: 20,
        total_items: 1,
        total_pages: 1,
      })
      if (path.endsWith("/review-jobs/incomplete-job")) return jsonResponse({
        ...job("incomplete-job", 42, "succeeded", 1),
        attempts: [],
      })
      return jsonResponse({ error: `unexpected request ${path}` }, 404)
    }))

    renderWithQuery(<ReviewJobDetails projectId="project-1" repository="owner/repo" review={review(42, job("incomplete-job", 42, "succeeded", 1))} onClose={() => undefined} onRereview={() => undefined} pending={false} />)

    expect(await screen.findByText("Review history is incomplete")).toBeVisible()
    expect(screen.queryByText("此记录未启动 Agent 会话")).not.toBeInTheDocument()
    expect(screen.queryByText("No attempt has started yet.")).not.toBeInTheDocument()
  })
})

function ReviewPanelHarness() {
  const [page, setPage] = useState(1)
  return <><button type="button" data-testid="force-review-page" onClick={() => setPage(2)}>Force page</button><ReviewPanel project={project} page={page} onPageChange={setPage} /></>
}

const project = {
  id: "project-1",
  name: "owner/repo",
  repository: "owner/repo",
  repository_full_name: "owner/repo",
  status: "ready",
  maintainer_agent_id: "agent-1",
} as ProjectDetail

function job(id: string, pr: number, status: ReviewJobSummary["status"], attemptCount = 0): ReviewJobSummary {
  return {
    id,
    project_id: "project-1",
    pr,
    head_sha: `${id}-head-sha`,
    source: "manual",
    reason: status === "skipped" ? "not eligible" : "test",
    status,
    attempt_count: attemptCount,
    max_attempts: 5,
    created_at: `2026-08-11T1${attemptCount}:00:00Z`,
    updated_at: `2026-08-11T1${attemptCount}:00:00Z`,
  }
}

function approvedJob(id: string, pr: number): ReviewJobSummary {
  const value = job(id, pr, "succeeded", 1)
  value.submission_receipt = {
    github_review_id: pr,
    event: "approve",
    head_sha: value.head_sha,
    submitted_at: value.updated_at,
  }
  return value
}

function review(pr: number, latestJob: ReviewJobSummary, historyCount = 1, lifecycleState: PullRequestReviewSummary["lifecycle_state"] = "open"): PullRequestReviewSummary {
  return { pr, latest_job: latestJob, history_count: historyCount, lifecycle_state: lifecycleState, state_changed_at: lifecycleState === "open" ? null : "2026-08-12T00:00:00Z" }
}

function reviewPage(reviews: PullRequestReviewSummary[], page: number) {
  return {
    reviews,
    page,
    page_size: 20,
    total_items: 21,
    total_pages: 2,
    summary: { waiting_ci: 0, queued: 0, preparing: 0, running: 0, active: 0, succeeded: 1, skipped: 0, failed: 1 },
  }
}

function renderWithQuery(children: React.ReactNode) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } })
  return render(<QueryClientProvider client={client}>{children}</QueryClientProvider>)
}

function jsonResponse(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } })
}

function attemptTimelinePage(availability: "ready" | "unavailable") {
  return jsonResponse({
    availability, items: [], durable_through: 0, refresh_cursor: "fixture-attempt-refresh",
    continuation: { kind: "end" }, consistency: "mergeable",
    coverage: { metadata_rows: 0, selected_bytes: 0, response_bytes: 0, scanned_through: null, scanned_from: null },
  })
}
