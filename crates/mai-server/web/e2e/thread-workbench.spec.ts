import { expect, test, type Page, type Route } from "@playwright/test"

import type { TimelineDetail, TimelineItem, TimelinePage, TimelineWorkGroupPage } from "../src/features/timeline/api/timeline-api"

test.beforeEach(async ({ page }) => {
  const updates = {
    "thread-a": snapshotUpdate("thread-a"),
    "thread-b": snapshotUpdate("thread-b"),
    "thread-c": activeSnapshotUpdate("thread-c"),
  }
  await installThreadStreamFixture(page, updates)
  await installApiFixture(page)
})

async function installThreadStreamFixture(page: Page, updates: Record<string, unknown>) {
  await page.addInitScript(({ updates }) => {
    class FixtureEventSource extends EventTarget {
      static readonly CONNECTING = 0
      static readonly OPEN = 1
      static readonly CLOSED = 2
      readonly url: string
      readonly withCredentials = false
      readyState = FixtureEventSource.OPEN
      onopen: ((event: Event) => void) | null = null
      onmessage: ((event: MessageEvent) => void) | null = null
      onerror: ((event: Event) => void) | null = null

      constructor(url: string | URL) {
        super()
        this.url = String(url)
        window.setTimeout(() => {
          if (this.readyState === FixtureEventSource.CLOSED) return
          this.onopen?.(new Event("open"))
          const update = Object.entries(updates).find(([threadId]) => this.url.includes(`/threads/${threadId}/events`))?.[1]
          if (update) this.dispatchEvent(new MessageEvent("snapshot", { data: JSON.stringify(update) }))
        }, 0)
      }

      close() {
        this.readyState = FixtureEventSource.CLOSED
      }
    }
    Object.defineProperty(window, "EventSource", { configurable: true, value: FixtureEventSource })
  }, { updates })
}

test("Thread 切换使用隔离 store，消息发送到目标 Thread", async ({ page }) => {
  await page.goto("/chat/env-a")
  await expect(page.getByText("Alpha message")).toBeVisible()
  await expect(page.getByText("Beta message")).toHaveCount(0)

  if ((page.viewportSize()?.width ?? 0) < 1024) {
    await page.getByRole("button", { name: "Open Chat" }).click()
  }
  await page.getByRole("button", { name: /Environment B/ }).click()
  await expect(page).toHaveURL(/\/chat\/env-b$/)
  await expect(page.getByText("Beta message")).toBeVisible()
  await expect(page.getByText("Alpha message")).toHaveCount(0)

  await page.getByRole("button", { name: "选择技能" }).click()
  await page.getByRole("option", { name: /project-review/ }).click()
  await page.keyboard.press("Escape")
  await page.getByRole("textbox", { name: "输入消息" }).fill("Continue B")
  const request = page.waitForRequest((candidate) => candidate.url().endsWith("/threads/thread-b/messages") && candidate.method() === "POST")
  await page.getByRole("button", { name: "发送" }).click()
  expect((await request).postDataJSON()).toMatchObject({ message: "Continue B", skill_mentions: ["project-review"] })
})

test("Thread timeline 在全部视口可用，阶段性输出优先、L1/L2/L3 按需展开", async ({ page }) => {
  const consoleProblems: string[] = []
  page.on("console", (message) => {
    if (message.type() === "error" || message.type() === "warning") consoleProblems.push(message.text())
  })
  await page.goto("/chat/env-a")
  await expect(page.getByText("Alpha message")).toBeVisible()
  await expect(page.getByRole("feed", { name: "会话时间线" })).toBeVisible()
  await expect(page.getByRole("article", { name: "阶段性输出" })).toContainText("Checked the runtime boundary")
  await expect(page.getByRole("article", { name: "助手回复" })).toContainText("Alpha message")
  // 丰富状态栏直接外显已加载技能与上下文信息
  const statusStrip = page.getByLabel("会话运行状态")
  await expect(statusStrip).toContainText("project-review")
  await expect(statusStrip).toContainText("rust-code-quality")
  await expect(statusStrip).toContainText("1.2K / 128.0K")

  await page.getByRole("button", { name: "会话详情" }).click()
  const popover = page.getByRole("dialog")
  await expect(popover.getByText("future-model")).toBeVisible()
  await expect(popover.getByText("1,380")).toBeVisible()
  await expect(popover.getByText(/1\.2K \/ 128\.0K/)).toBeVisible()
  await page.keyboard.press("Escape")

  const scroller = page.locator("[data-virtuoso-scroller]")
  await scroller.focus()
  await page.keyboard.press("Home")
  const earlier = page.getByRole("button", { name: /加载更早记录/ })
  if (await earlier.count()) await earlier.click()
  await scroller.focus()
  await page.keyboard.press("Home")
  await expect(page.getByText("Earlier thread-a context")).toBeVisible()

  await expect.poll(() => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth + 1)).toBe(true)
  expect(consoleProblems).toEqual([])
})

test("L2 工作组成员分页与 L3 结构化详情分段读取", async ({ page }) => {
  await page.goto("/chat/env-a")
  const response = page.getByRole("article", { name: "助手回复" })
  await expect(response.getByRole("table")).toBeVisible()
  await expect(response.getByRole("link", { name: "Review artifact" })).toHaveAttribute("href", "/artifacts/fixture-review/download")

  const work = page.getByRole("button", { name: /已执行 2 步/ })
  await work.scrollIntoViewIfNeeded()
  await expect(work).toHaveAttribute("aria-expanded", "false")
  await work.click()
  await expect(work).toHaveAttribute("aria-expanded", "true")

  const execRow = page.getByRole("button", { name: /cargo test -p mai-runtime/ })
  await expect(execRow).toBeVisible()
  await execRow.click()
  await expect(page.getByText(/Read src\/runtime\.rs/)).toBeVisible()
  await page.getByRole("button", { name: /加载更多内容/ }).click()
  await expect(page.getByText(/UTF-8: 完成/)).toBeVisible()
})

test("尾页刷新使用 after，并在 reload_required 时显式恢复", async ({ page }) => {
  let reloading = false
  await page.route("**/threads/thread-a/timeline?*", (route) => {
    const params = new URL(route.request().url()).searchParams
    if (params.has("before") || !reloading) return route.fallback()
    const base = timelinePage("thread-a", null)
    const items = base.items.map((item): TimelineItem =>
      item.kind === "message" && item.channel === "final" ? { ...item, text: "Recovered timeline" } : item,
    )
    return json(route, {
      ...base,
      items,
      durable_through: 21,
      refresh_cursor: "fixture-refresh-21",
      consistency: params.has("after") ? "reload_required" : "mergeable",
    })
  })
  await page.goto("/chat/env-a")
  await expect(page.getByText("Alpha message")).toBeVisible()
  reloading = true
  const incremental = page.waitForRequest((request) => new URL(request.url()).searchParams.get("after") === "fixture-refresh-20")
  await page.getByRole("button", { name: "会话详情" }).click()
  await page.getByRole("button", { name: "刷新时间线" }).click()
  await incremental
  const reload = page.getByRole("button", { name: "重新加载最新" })
  await expect(reload).toBeVisible()
  await expect(page.getByText("Alpha message")).toBeVisible()
  await expect(page.getByText("Recovered timeline")).toHaveCount(0)
  await reload.click()
  await expect(page.getByText("Recovered timeline")).toBeVisible()
  await expect(reload).toHaveCount(0)
})

test("运行中 Turn 显示已提交历史和实时活动舱", async ({ page }) => {
  await page.goto("/chat/env-c")
  await expect(page.getByRole("article", { name: "用户消息" })).toContainText("Review current pull request")
  await expect(page.getByRole("feed", { name: "会话时间线" })).toContainText("思考中")
})

async function installApiFixture(page: Page) {
  await page.route("**/*", async (route) => {
    const request = route.request()
    if (request.isNavigationRequest()) return route.continue()
    const url = new URL(request.url())
    const path = url.pathname
    if (path === "/environments") return json(route, [environment("env-a", "Environment A", "thread-a"), environment("env-b", "Environment B", "thread-b")])
    if (path === "/environments/env-a") return json(route, environment("env-a", "Environment A", "thread-a"))
    if (path === "/environments/env-b") return json(route, environment("env-b", "Environment B", "thread-b"))
    if (path === "/environments/env-c") return json(route, environment("env-c", "Environment C", "thread-c"))
    if (path === "/providers") return json(route, providerFixture())
    if (path === "/skills") return json(route, {
      skills: [{ name: "project-review", description: "Review project changes", path: "/skills/project-review/SKILL.md", scope: "project", enabled: true }],
      roots: ["/skills"],
      errors: [],
    })
    const timeline = path.match(/^\/threads\/([^/]+)\/timeline$/)
    if (timeline) return json(route, timelinePage(decodeURIComponent(timeline[1]), url.searchParams.get("before")))
    if (path === "/threads/thread-a/timeline/groups/v2.thread-a.20.12.0.13.0") {
      return json(route, workGroupFixture())
    }
    if (path === "/threads/thread-a/timeline/details/v2.thread-a.tool.12.1.13.1") {
      const offset = url.searchParams.get("offset")
      return json(route, detailFixture(offset))
    }
    if (path.startsWith("/threads/") && path.endsWith("/messages") && request.method() === "POST") {
      return json(route, { turn_id: "turn-next" })
    }
    return route.continue()
  })
}

function workGroupFixture(): TimelineWorkGroupPage {
  return {
    total_count: 2,
    failed_count: 1,
    next_cursor: null,
    members: [
      {
        key: "12.1",
        call_id: "c1",
        tool_id: "exec",
        title: "运行命令",
        category: "terminal",
        summary: "cargo test -p mai-runtime",
        status: "succeeded",
        parent_call_id: null,
        exit_code: 0,
        started_at: 100,
        finished_at: 103,
        duration_ms: 3000,
        detail: "/threads/thread-a/timeline/details/v2.thread-a.tool.12.1.13.1",
        children: [],
      },
      {
        key: "13.2",
        call_id: "c2",
        tool_id: "exec",
        title: "运行命令",
        category: "terminal",
        summary: "cargo clippy --all-targets",
        status: "failed",
        parent_call_id: null,
        exit_code: 101,
        started_at: 103,
        finished_at: 105,
        duration_ms: 2000,
        detail: null,
        children: [],
      },
    ],
  }
}

function detailFixture(offset: string | null): TimelineDetail {
  const first = "Read src/runtime.rs\n"
  const nextOffset = Buffer.byteLength(first, "utf8")
  if (offset === String(nextOffset)) {
    return {
      title: "运行命令",
      sections: [
        {
          id: "stdout",
          kind: "terminal",
          label: "标准输出",
          language: null,
          content: "UTF-8: 完成",
          fields: [],
          stats: null,
          truncated: false,
          next_offset: null,
          total_bytes: nextOffset + 14,
        },
      ],
    }
  }
  return {
    title: "运行命令",
    sections: [
      {
        id: "command",
        kind: "code",
        label: "执行命令",
        language: "bash",
        content: "cargo test -p mai-runtime",
        fields: [],
        stats: null,
        truncated: false,
        next_offset: null,
        total_bytes: 25,
      },
      {
        id: "stdout",
        kind: "terminal",
        label: "标准输出",
        language: null,
        content: first,
        fields: [],
        stats: null,
        truncated: true,
        next_offset: nextOffset,
        total_bytes: nextOffset + 14,
      },
    ],
  }
}

function timelinePage(threadId: string, before: string | null): TimelinePage {
  if (threadId === "thread-c") {
    return pageReply(
      [
        {
          kind: "message",
          key: "1.1",
          source_sequence: 1,
          source_position: 1,
          item_id: "c-u1",
          turn_id: "thread-c:running",
          committed_at: 100,
          channel: "user",
          text: "Review current pull request",
          truncated: false,
          detail: null,
        },
      ],
      { kind: "end" },
      1,
      "fixture-refresh-c",
    )
  }
  if (before) {
    return pageReply(
      [
        {
          kind: "message",
          key: "1.1",
          source_sequence: 1,
          source_position: 1,
          item_id: `${threadId}:older:user`,
          turn_id: `${threadId}:turn-older`,
          committed_at: 50,
          channel: "user",
          text: `Earlier ${threadId} context`,
          truncated: false,
          detail: null,
        },
      ],
      { kind: "end" },
      20,
      "fixture-refresh-20",
    )
  }
  const text = threadId === "thread-b" ? "Beta message" : "Alpha message"
  return pageReply(
    [
      {
        kind: "message",
        key: "11.1",
        source_sequence: 11,
        source_position: 1,
        item_id: `${threadId}:user`,
        turn_id: `${threadId}:turn`,
        committed_at: 100,
        channel: "user",
        text: "Review the Rust service for correctness and maintainability.",
        truncated: false,
        detail: null,
      },
      {
        kind: "work_group",
        key: "wg:12.0",
        from_sequence: 12,
        to_sequence: 13,
        turn_id: `${threadId}:turn`,
        identity_scope: "fixture",
        started_at: 100,
        finished_at: 105,
        duration_ms: 5000,
        step_count: 2,
        running_count: 0,
        failed_count: 1,
        highlights: [{ category: "terminal", label: "运行命令", count: 2 }],
        preview: "cargo test -p mai-runtime",
        members_url: `/threads/${threadId}/timeline/groups/v2.${threadId}.20.12.0.13.0`,
      },
      {
        kind: "message",
        key: "14.1",
        source_sequence: 14,
        source_position: 1,
        item_id: `${threadId}:commentary`,
        turn_id: `${threadId}:turn`,
        committed_at: 106,
        channel: "commentary",
        text: "Checked the runtime boundary and focused the review on actionable findings.",
        truncated: false,
        detail: null,
      },
      {
        kind: "message",
        key: "15.1",
        source_sequence: 15,
        source_position: 1,
        item_id: `${threadId}:final`,
        turn_id: `${threadId}:turn`,
        committed_at: 110,
        channel: "final",
        text: `## Rust service review\n\n${text}\n\n| Check | Result |\n| --- | --- |\n| Ownership | Explicit |\n\n\`\`\`rust\nfn verify(source: &str) -> bool {\n    !source.is_empty()\n}\n\`\`\`\n\n[Review artifact](/artifacts/fixture-review/download)`,
        truncated: false,
        detail: null,
      },
    ],
    threadId === "thread-a" ? { kind: "earlier", before: "older-thread-a" } : { kind: "end" },
    20,
    "fixture-refresh-20",
  )
}

function pageReply(
  items: TimelineItem[],
  continuation: TimelinePage["continuation"],
  durable_through: number,
  refresh_cursor: string,
): TimelinePage {
  return {
    items,
    continuation,
    consistency: "mergeable",
    durable_through,
    refresh_cursor,
    availability: "ready",
    coverage: { metadata_rows: items.length, selected_bytes: 1024, response_bytes: 2048, scanned_from: 1, scanned_through: durable_through },
  }
}

function providerFixture() {
  return {
    providers: [{
      id: "future-provider",
      config: { preset: "future-provider", name: "Future Cloud", base_url: "https://future.invalid/v1", capabilities: {}, catalog: {} },
      models: [{
        slug: "future-model",
        display_name: "Future Model",
        parameters: [{ name: "effort", candidates: ["balanced", "max"] }],
        transport: { protocol: "responses", supported_connection_modes: ["http"], default_connection_mode: "http" },
      }],
      has_api_key: true,
      has_http_headers: false,
    }],
  }
}

function json(route: Route, body: unknown) {
  return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(body) })
}

function environment(id: string, name: string, threadId: string) {
  const agent = {
    id: threadId,
    name: `${name} Agent`,
    role: "planner",
    resource: { state: "ready", error: null },
    runtime: threadSnapshot(threadId, name),
    usage: usageSnapshot(),
    provider_id: "future-provider",
    provider_name: "Future Cloud",
    model: "future-model",
    created_at: "2026-08-11T00:00:00Z",
    updated_at: "2026-08-11T00:00:00Z",
    thread: thread(threadId, name),
  }
  return { id, name, status: "executing", root_agent_id: agent.id, thread_count: 1, docker_image: "ubuntu:24.04", created_at: agent.created_at, updated_at: agent.updated_at, root_agent: agent }
}

function snapshotUpdate(threadId: string) {
  return { type: "snapshot", snapshot: threadSnapshot(threadId, threadId) }
}

function activeSnapshotUpdate(threadId: string) {
  return {
    type: "snapshot",
    snapshot: {
      ...threadSnapshot(threadId, threadId),
      activeTurn: { id: `${threadId}:running`, threadId, revision: 1, state: { kind: "running", data: { startedAt: 1, phase: "thinking" } }, updatedAt: 1 },
    },
  }
}

function usageSnapshot() {
  return { hasIncompleteUsage: false, model: "future-model", contextWindow: 128000, latestContextTokens: 1200, promptTokens: 1200, completionTokens: 180, cachedPromptTokens: 400, cacheWriteTokens: 0, cacheMissTokens: 800, reasoningTokens: 80, inferenceCount: 1, totalTokens: 1380, hasUnpricedUsage: false, updatedAt: 1 }
}

function threadSnapshot(threadId: string, title: string) {
  return {
    schemaVersion: 15,
    revision: 1,
    observation: { kind: "live", epoch: "00000000-0000-0000-0000-000000000001", durableThrough: 0 },
    thread: thread(threadId, title),
    interactions: [],
    runtime: { threadId, usage: usageSnapshot(), activeSkills: ["project-review", "rust-code-quality"], activeMcpServers: [], activeLspServers: [], updatedAt: 2 },
  }
}

function thread(id: string, title: string) {
  return { id, projectId: "", title, mode: "mode.simple", workspaceMode: "local", workspacePath: "/workspace", rootThreadId: id, role: "planner", agentPath: "root", status: "idle", createdAt: 1, updatedAt: 1, archived: false }
}
