import { expect, test, type Page, type Route } from "@playwright/test"

import type { TimelinePage, TimelineRow } from "../src/features/timeline/window-api"

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => {
    class QuietEventSource extends EventTarget {
      static readonly CONNECTING = 0
      static readonly OPEN = 1
      static readonly CLOSED = 2
      readonly url: string
      readonly withCredentials = false
      readyState = QuietEventSource.OPEN
      onopen: ((event: Event) => void) | null = null
      onmessage: ((event: MessageEvent) => void) | null = null
      onerror: ((event: Event) => void) | null = null
      private relay = (signal: Event) => {
        const { url, name, data } = (signal as CustomEvent<{ url: string; name: string; data?: unknown }>).detail
        if (this.readyState === QuietEventSource.OPEN && this.url === url) {
          this.dispatchEvent(new MessageEvent(name, { data: JSON.stringify(data ?? {}) }))
        }
      }
      constructor(url: string | URL) {
        super()
        this.url = String(url)
        window.addEventListener("fixture-review-sse", this.relay)
        window.setTimeout(() => this.onopen?.(new Event("open")), 0)
      }
      close() {
        this.readyState = QuietEventSource.CLOSED
        window.removeEventListener("fixture-review-sse", this.relay)
      }
    }
    Object.defineProperty(window, "EventSource", { configurable: true, value: QuietEventSource })
  })
  await installReviewFixture(page)
})

test("PR 聚合列表分页并在详情切换执行和未执行历史", async ({ page }) => {
  await page.goto("/projects/project-1?view=review")

  await expect(page.getByLabel("PR discovery status")).toContainText("Idle")
  await expect(page.getByLabel("PR discovery status")).toContainText("CI watched2")
  await expect(pullRequestEntry(page, 42)).toBeVisible()
  await expect(page.getByLabel("Review job summary")).toContainText("1 succeeded")
  await pullRequestEntry(page, 42).click()
  await expect(page.getByText("此记录未启动 Agent 会话")).toBeVisible()

  await page.getByRole("combobox", { name: "Review history" }).click()
  await page.getByRole("option", { name: /succeeded/i }).click()
  await expect(page.getByText("Attempt 1")).toBeVisible()
  await expect(page.getByText("Review completed").first()).toBeVisible()
  await expect(page.getByRole("feed", { name: "Conversation timeline" })).toBeVisible()
  const response = page.getByRole("article", { name: "Mai Team response" }).filter({ hasText: "Review response from shared Timeline" })
  await expect(response).toContainText("Review response from shared Timeline")

  await page.keyboard.press("Escape")
  await expect(page.getByRole("dialog")).toHaveCount(0)
  const pagination = page.getByRole("navigation", { name: "Pull request review pages" })
  const next = (page.viewportSize()?.width ?? 0) < 640
    ? pagination.getByRole("button", { name: /^next$/i })
    : pagination.getByRole("button", { name: "Next page" })
  await next.click()
  await expect(page).toHaveURL(/review_page=2/)
  await expect(pullRequestEntry(page, 41)).toBeVisible()
  await expect(page.getByText("PR #42")).toHaveCount(0)
})

test("Merged 覆盖主列表结果并保留原始 review 历史", async ({ page }) => {
  await page.goto("/projects/project-1?view=review&review_page=2")

  await expect(pullRequestEntry(page, 41)).toBeVisible()
  const merged = (page.viewportSize()?.width ?? 0) < 1024
    ? pullRequestEntry(page, 41).getByText("Merged")
    : page.getByRole("table").getByText("Merged")
  await expect(merged).toBeVisible()
  await pullRequestEntry(page, 41).click()
  await expect(page.getByText("Pull request merged")).toBeVisible()
  await expect(page.getByText("Approved", { exact: true })).toBeVisible()
  await expect(page.getByRole("button", { name: "Re-review" })).toHaveCount(0)

  await page.keyboard.press("Escape")
  await pullRequestEntry(page, 40).click()
  await expect(page.getByText("Pull request closed")).toBeVisible()
  await expect(page.getByText("Approved", { exact: true })).toBeVisible()
  await expect(page.getByRole("button", { name: "Re-review" })).toHaveCount(0)
})

test("Review 归档使用共享旧页、虚拟滚动和分段详情，可截图", async ({ page }, info) => {
  // Timeline 挂载后可能自动加载旧页，必须在导航前注册监听。
  const older = page.waitForRequest((request) => {
    const url = new URL(request.url())
    return url.pathname === `${reviewRunPath}/timeline` && url.searchParams.get("before") === "fixture-review-older"
  })
  await openExecutedReview(page)
  const feed = page.getByRole("feed", { name: "Conversation timeline" })
  await expect(feed.getByText("Review response from shared Timeline")).toBeVisible()
  await page.screenshot({ path: info.outputPath("review-timeline.png") })
  const scroller = feed.locator('[data-virtuoso-scroller]')
  await scroller.focus()
  await scroller.press("Home")
  await older
  await expect(page.getByText(/earlier history loaded/i)).toBeVisible()
  // 前插保留锚点；再次滚到起点后才查找刚挂载的早期条目。
  await scroller.press("End")
  await scroller.press("Home")
  await expect(feed.getByText("Review pull request #42.")).toBeVisible()
  await feed.getByRole("button", { name: "Load detail", exact: true }).click()
  await expect(feed.getByText("Scoped review evidence")).toBeVisible()
  await feed.getByRole("button", { name: "Load more detail" }).click()
  await expect(feed.getByText(/UTF-8: 完成/)).toBeVisible()
  await page.screenshot({ path: info.outputPath("review-timeline-expanded.png") })
  await feed.getByRole("button", { name: "Jump to latest" }).click()
  await expect(feed.getByText("Review response from shared Timeline")).toBeVisible()
})

test("Review 等待绑定、按提交信号刷新、显式重载归档并隔离 attempt", async ({ page }) => {
  let phase: "waiting" | "live" | "archived" = "waiting"
  let committed = false
  const liveRun = { ...reviewRun, id: "run-2", attempt_index: 2, status: "running", finished_at: null }
  await page.route("**/review-jobs/executed-job", (route) => json(route, {
    ...reviewJob("executed-job", 42, "succeeded", 2), attempts: [reviewRun, liveRun],
  }))
  await page.route("**/review-runs/run-2", (route) => json(route, {
    ...liveRun, status: phase === "archived" ? "succeeded" : "running",
    input_id: phase === "waiting" ? null : "input-2",
    timeline: phase === "live" ? { kind: "live", signal_thread_id: "reviewer-1" } : { kind: phase },
  }))
  await page.route("**/review-runs/run-2/timeline?*", (route) => {
    const after = new URL(route.request().url()).searchParams.get("after")
    if (phase === "waiting") return json(route, { ...timelineReply([], "fixture-waiting", 0), availability: "waiting" })
    if (phase === "archived") return json(route, {
      ...timelineReply(after ? [] : [reviewText(1, "Archived second attempt")], "fixture-archived", 1),
      consistency: after ? "reload_required" : "mergeable",
    })
    return json(route, timelineReply([reviewText(1, "Live second attempt"),
      ...(committed ? [reviewText(2, "A new committed message")] : [])], committed ? "fixture-live-2" : "fixture-live-1", committed ? 2 : 1))
  })
  await page.addInitScript(() => {
    const request = window.fetch.bind(window)
    window.fetch = (input, init) => {
      const url = new URL(String(input), window.location.origin)
      if (url.pathname.endsWith("/run-2/timeline") && url.searchParams.get("after") === "fixture-archived") {
        init?.signal?.addEventListener("abort", () => { document.documentElement.dataset.reviewRefreshAborted = "true" }, { once: true })
      }
      return request(input, init)
    }
  })
  await openExecutedReview(page)
  const feed = page.getByRole("feed", { name: "Conversation timeline" })
  await page.getByRole("button", { name: /Attempt 2/ }).click()
  await expect(feed.getByText("Waiting for review input…")).toBeVisible()
  phase = "live"
  await reviewFixtureEvent(page, "/events/product", "project_review_queued", { type: "project_review_queued", project_id: "project-1" })
  await expect(feed.getByText("Live second attempt")).toBeVisible()
  const refresh = page.waitForRequest((request) => new URL(request.url()).searchParams.get("after") === "fixture-live-1")
  committed = true
  await reviewFixtureEvent(page, "/threads/reviewer-1/events", "historyAdvanced", { type: "historyAdvanced", threadId: "reviewer-1", durableThrough: 2 })
  await refresh
  await expect(feed.getByText("A new committed message")).toBeVisible()
  phase = "archived"
  await reviewFixtureEvent(page, "/events/product", "project_review_queued", { type: "project_review_queued", project_id: "project-1" })
  await expect(page.getByRole("button", { name: /Reload latest/ })).toBeVisible()
  await expect(feed.getByText("Archived second attempt")).toHaveCount(0)
  await page.getByRole("button", { name: /Reload latest/ }).click()
  await expect(feed.getByText("Archived second attempt")).toBeVisible()
  await expect(feed.getByText("Live second attempt")).toHaveCount(0)
  let release!: () => void
  const pending = new Promise<void>((resolve) => { release = resolve })
  const refreshRunTwo = (url: URL) => url.pathname.endsWith("/run-2/timeline") && url.searchParams.get("after") === "fixture-archived"
  await page.route(refreshRunTwo, async (route) => {
    await pending
    await route.abort()
  })
  try {
    const started = page.waitForRequest((request) => refreshRunTwo(new URL(request.url())))
    await page.getByRole("button", { name: "Refresh latest" }).click()
    await started
    await page.getByRole("button", { name: /Attempt 1/ }).click()
    await expect(page.locator("html")).toHaveAttribute("data-review-refresh-aborted", "true")
    await expect(feed.getByText("Review response from shared Timeline")).toBeVisible()
  } finally {
    release()
  }
  await expect(feed.getByText("Archived second attempt")).toHaveCount(0)
})

async function openExecutedReview(page: Page) {
  await page.goto("/projects/project-1?view=review")
  await pullRequestEntry(page, 42).click()
  await page.getByRole("combobox", { name: "Review history" }).click()
  await page.getByRole("option", { name: /succeeded/i }).click()
}

function reviewFixtureEvent(page: Page, url: string, name: string, data: unknown) {
  return page.evaluate((detail) => window.dispatchEvent(new CustomEvent("fixture-review-sse", { detail })), { url, name, data })
}

function pullRequestEntry(page: Page, pr: number) {
  return (page.viewportSize()?.width ?? 0) < 1024
    ? page.locator("button.min-w-0").filter({ hasText: `PR #${pr}` }).first()
    : page.getByText(`PR #${pr}`).first()
}

async function installReviewFixture(page: Page) {
  await page.route("**/*", async (route) => {
    const request = route.request()
    if (request.isNavigationRequest()) return route.continue()
    const url = new URL(request.url())
    const path = url.pathname
    if (path === "/projects") return json(route, [projectSummary])
    if (path === "/projects/project-1") return json(route, projectDetail())
    if (path === "/projects/project-1/review-discovery") return json(route, {
      state: "idle",
      last_started_at: "2026-08-11T10:00:00Z",
      last_completed_at: "2026-08-11T10:00:05Z",
      next_scan_at: "2026-08-11T10:10:00Z",
      scanned: 21,
      eligible: 1,
      queued: 0,
      deduped: 1,
      watched: 2,
      closed: 0,
      draft: 16,
      already_reviewed: 1,
      suppressed: 1,
      errors: 0,
      last_error: null,
    })
    if (path === "/projects/project-1/pull-request-reviews") {
      const pageNumber = Number(url.searchParams.get("page") || "1")
      return json(route, reviewPage(pageNumber))
    }
    if (path === "/projects/project-1/pull-request-reviews/lifecycle-status/refresh") {
      return json(route, { checked: 2, newly_merged: 0, newly_closed: 0 })
    }
    if (path === "/projects/project-1/pull-request-reviews/41/history") return json(route, {
      items: [{ job: approvedReviewJob("approved-job", 41) }],
      page: 1,
      page_size: 20,
      total_items: 1,
      total_pages: 1,
    })
    if (path === "/projects/project-1/pull-request-reviews/40/history") return json(route, {
      items: [{ job: approvedReviewJob("closed-job", 40) }],
      page: 1,
      page_size: 20,
      total_items: 1,
      total_pages: 1,
    })
    if (path === "/projects/project-1/pull-request-reviews/42/history") return json(route, {
      items: [
        { job: reviewJob("skipped-job", 42, "skipped", 0) },
        { job: reviewJob("executed-job", 42, "succeeded", 1) },
      ],
      page: 1,
      page_size: 20,
      total_items: 2,
      total_pages: 1,
    })
    if (path === "/projects/project-1/review-jobs/executed-job") return json(route, {
      ...reviewJob("executed-job", 42, "succeeded", 1),
      attempts: [reviewRun],
    })
    if (path === reviewRunPath) return json(route, { ...reviewRun, timeline: { kind: "archived" } })
    if (path === `${reviewRunPath}/timeline`) return json(route, reviewArchivePage(url.searchParams.has("before")))
    if (path === `${reviewRunPath}/timeline/details/fixture.review`) return json(route, {
      rows: [], result: url.searchParams.has("offset") ? " · UTF-8: 完成" : "Scoped review evidence",
      next_offset: url.searchParams.has("offset") ? null : 22,
    })
    return route.continue()
  })
}

function reviewPage(page: number) {
  const reviews = page === 2
    ? [
      { pr: 41, latest_job: approvedReviewJob("approved-job", 41), history_count: 1, lifecycle_state: "merged", state_changed_at: "2026-08-12T00:00:00Z" },
      { pr: 40, latest_job: approvedReviewJob("closed-job", 40), history_count: 1, lifecycle_state: "closed", state_changed_at: "2026-08-12T00:30:00Z" },
    ]
    : [{ pr: 42, latest_job: reviewJob("skipped-job", 42, "skipped", 0), history_count: 2, lifecycle_state: "open", state_changed_at: null }]
  return {
    reviews,
    page,
    page_size: 20,
    total_items: 21,
    total_pages: 2,
    summary: { active: 0, succeeded: 1, skipped: 19, failed: 1 },
  }
}

function reviewJob(id: string, pr: number, status: string, attemptCount: number) {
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

function approvedReviewJob(id: string, pr: number) {
  const value = reviewJob(id, pr, "succeeded", 1)
  return {
    ...value,
    submission_receipt: {
      github_review_id: pr,
      event: "approve",
      head_sha: value.head_sha,
      submitted_at: value.updated_at,
    },
  }
}

const reviewRun = {
  id: "run-1",
  job_id: "executed-job",
  attempt_index: 1,
  status: "completed",
  started_at: "2026-08-11T10:00:00Z",
  finished_at: "2026-08-11T10:01:00Z",
  summary: "Review completed",
  history_status: "available",
}

const reviewRunPath = "/projects/project-1/review-runs/run-1"

function reviewText(sequence: number, text: string, detail: string | null = null): TimelineRow {
  return {
    key: `${sequence}.1`, source_sequence: sequence, source_position: 1, turn_id: "turn-1",
    item_id: `review-message-${sequence}`, committed_at: sequence, identity_scope: null, detail,
    kind: "text", channel: sequence === 1 ? "user" : "final", text, truncated: detail !== null,
  }
}

function timelineReply(rows: TimelineRow[], refresh_cursor: string, durable_through: number): TimelinePage {
  return {
    rows, durable_through, refresh_cursor, availability: "ready", consistency: "mergeable", continuation: { kind: "end" },
    coverage: { metadata_rows: rows.length, selected_bytes: 0, response_bytes: 0, scanned_through: null, scanned_from: null },
  }
}

function reviewArchivePage(older: boolean): TimelinePage {
  if (older) return timelineReply([reviewText(1, "Review pull request #42.", `${reviewRunPath}/timeline/details/fixture.review`)], "fixture-review-refresh", 18)
  return {
    ...timelineReply([
      ...Array.from({ length: 16 }, (_, index) => reviewText(index + 2, `Review analysis note ${index + 1}`)),
      reviewText(18, "## Review response from shared Timeline\n\nThe change is correct overall; add one focused regression before merge."),
    ], "fixture-review-refresh", 18),
    continuation: { kind: "earlier", before: "fixture-review-older" },
  }
}

const projectSummary = {
  id: "project-1",
  name: "owner/repo",
  repository: "owner/repo",
  repository_full_name: "owner/repo",
  status: "ready",
  maintainer_agent_id: "agent-1",
  auto_review_enabled: true,
  max_concurrent_reviews: 2,
  current_reviewer_agent_ids: ["reviewer-1"],
}

function projectDetail() {
  const agent = {
    id: "agent-1",
    name: "Maintainer",
    role: "planner",
    resource: { state: "ready", error: null },
    runtime: {
      identity: { id: "agent-1", parentId: null, role: "planner", depth: 0 },
      state: { kind: "idle", data: null },
      pendingInputs: 0,
      progress: null,
      lastTurn: null,
      revision: 1,
      eventSequence: 1,
      updatedAt: 1,
    },
    provider_id: "fixture",
    provider_name: "Fixture",
    model: "fixture-model",
    created_at: "2026-08-11T00:00:00Z",
    updated_at: "2026-08-11T00:00:00Z",
    token_usage: { promptTokens: 0, cachedPromptTokens: 0, cacheWriteTokens: 0, completionTokens: 0, reasoningTokens: 0, totalTokens: 0 },
    thread: { id: "agent-1", projectId: "project-1", title: "Maintainer", mode: "simple", rootThreadId: "agent-1", role: "planner", agentPath: "root", status: "idle", createdAt: 1, updatedAt: 1, archived: false },
  }
  return { ...projectSummary, agents: [agent], auth_status: "ready", mcp_status: "ready" }
}

function json(route: Route, body: unknown) {
  return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(body) })
}
