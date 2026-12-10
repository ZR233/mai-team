import { expect, test, type Page, type Route } from "@playwright/test"

/**
 * 项目 Review 设置区域的端到端冒烟（沿用仓库现有 e2e mock 风格）。
 *
 * fixture 是有状态的：有效 PATCH 会持久化并发数/开关/提示词，保存后重载页面能读回
 * 新值；`failNext()` 让下一次 PATCH 返回 500 以验证失败反馈。每个用例独立安装自己的
 * fixture（fullyParallel 下互不共享闭包状态）。
 *
 * desktop/tablet/mobile 三个视口都会执行每个用例；不依赖真实服务端。
 */

type PatchBody = Record<string, unknown>

/** fixture 内维护的项目设置持久化状态；PATCH 有效即更新。 */
interface ProjectSettingsState {
  autoReviewEnabled: boolean
  maxConcurrentReviews: number
  reviewerExtraPrompt: string | null
}

function detailFrom(state: ProjectSettingsState, id = "project-1") {
  return {
    id,
    name: id === "project-1" ? "owner/repo" : "owner/other",
    repository: id === "project-1" ? "owner/repo" : "owner/other",
    repository_full_name: id === "project-1" ? "owner/repo" : "owner/other",
    status: "ready",
    maintainer_agent_id: "agent-1",
    auto_review_enabled: state.autoReviewEnabled,
    max_concurrent_reviews: state.maxConcurrentReviews,
    current_reviewer_agent_ids: ["reviewer-1"],
    reviewer_extra_prompt: state.reviewerExtraPrompt,
    agents: [],
    auth_status: "ready",
    mcp_status: "ready",
  }
}

function json(route: Route, body: unknown, status = 200) {
  return route.fulfill({ status, contentType: "application/json", body: JSON.stringify(body) })
}

function installSettingsFixture(page: Page) {
  const states: Record<string, ProjectSettingsState> = {
    "project-1": { autoReviewEnabled: true, maxConcurrentReviews: 1, reviewerExtraPrompt: null },
    "project-2": { autoReviewEnabled: true, maxConcurrentReviews: 3, reviewerExtraPrompt: "Tighten error handling" },
  }
  const patchBodies: PatchBody[] = []
  const control = { failNextPatch: false }
  void page.addInitScript(() => {
    // 安静的 SSE 替身：产品事件流保持连接但不推送事件，避免后台刷新干扰断言。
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
      constructor(url: string | URL) {
        super()
        this.url = String(url)
        window.setTimeout(() => this.onopen?.(new Event("open")), 0)
      }
      close() {
        this.readyState = QuietEventSource.CLOSED
      }
    }
    Object.defineProperty(window, "EventSource", { configurable: true, value: QuietEventSource })
  })
  void page.route("**/*", async (route) => {
    const request = route.request()
    if (request.isNavigationRequest()) return route.continue()
    const path = new URL(request.url()).pathname
    const listMatch = path === "/projects"
    const detailMatch = /^\/projects\/([^/]+)$/.exec(path)
    if (!listMatch && !detailMatch) return route.continue()
    if (listMatch) return json(route, [detailFrom(states["project-1"]!), detailFrom(states["project-2"]!, "project-2")])
    const id = detailMatch![1]!
    const state = states[id]
    if (!state) return route.continue()
    if (request.method() !== "PATCH") return json(route, detailFrom(state, id))
    const body = request.postDataJSON() as PatchBody
    patchBodies.push(body)
    if (control.failNextPatch) {
      control.failNextPatch = false
      return json(route, { error: "server unavailable" }, 500)
    }
    const concurrency = body.max_concurrent_reviews
    const valid = typeof concurrency === "number" && Number.isInteger(concurrency) && concurrency >= 1 && concurrency <= 16
    if (!valid) return json(route, { error: "max_concurrent_reviews must be an integer from 1 to 16" }, 422)
    // 有效 PATCH 持久化到闭包状态：保存后的 GET 读回新值。
    states[id] = {
      autoReviewEnabled: Boolean(body.auto_review_enabled),
      maxConcurrentReviews: concurrency,
      reviewerExtraPrompt: typeof body.reviewer_extra_prompt === "string" ? body.reviewer_extra_prompt : null,
    }
    return json(route, detailFrom(states[id]!, id))
  })
  return { patchBodies, failNext() { control.failNextPatch = true } }
}

test("Review 设置读取已保存值，保存后持久化并在重载后读回", async ({ page }) => {
  const { patchBodies } = installSettingsFixture(page)

  await page.goto("/projects/project-1?view=repository")

  const settings = page.getByRole("region", { name: "Review settings" })
  await expect(settings).toBeVisible()
  // 已保存值读取正确：并发数 1、自动 Review 开启。
  await expect(page.getByLabel("Max concurrent reviews")).toHaveValue("1")
  await expect(page.getByRole("switch", { name: "Enable automatic review" })).toBeChecked()
  const save = page.getByRole("button", { name: "Save review settings" })
  await expect(save).toBeDisabled()

  await page.getByLabel("Max concurrent reviews").fill("4")
  await page.getByLabel("Reviewer instructions").fill("Focus on error handling")
  await expect(page.getByText("Unsaved changes")).toBeVisible()
  await expect(save).toBeEnabled()
  await save.click()

  await expect(page.getByText("Review settings saved")).toBeVisible()
  expect(patchBodies).toEqual([
    { auto_review_enabled: true, max_concurrent_reviews: 4, reviewer_extra_prompt: "Focus on error handling" },
  ])
  // 保存成功并刷新后回到无改动状态。
  await expect(save).toBeDisabled()
  await expect(page.getByText("Unsaved changes")).toHaveCount(0)

  // 重载页面：fixture 持久化生效，读回保存后的值而不是旧值 1。
  await page.reload()
  await expect(page.getByLabel("Max concurrent reviews")).toHaveValue("4")
  await expect(page.getByLabel("Reviewer instructions")).toHaveValue("Focus on error handling")

  // 清空已有提示词再次保存：PATCH 里 null 被后端当缺省，清空必须发送空字符串。
  await page.getByLabel("Reviewer instructions").fill("")
  await expect(page.getByText("Unsaved changes")).toBeVisible()
  await save.click()
  await expect(page.getByText("Review settings saved").nth(1)).toBeVisible()
  expect(patchBodies[1]).toEqual({ auto_review_enabled: true, max_concurrent_reviews: 4, reviewer_extra_prompt: "" })
  await expect(save).toBeDisabled()
  await page.reload()
  await expect(page.getByLabel("Max concurrent reviews")).toHaveValue("4")
  await expect(page.getByLabel("Reviewer instructions")).toHaveValue("")
})

test("服务端保存失败保留草稿并展示错误，切换项目不携带旧值", async ({ page }) => {
  const { failNext } = installSettingsFixture(page)

  await page.goto("/projects/project-1?view=repository")
  await page.getByLabel("Max concurrent reviews").fill("6")
  failNext()
  await page.getByRole("button", { name: "Save review settings" }).click()

  const settings = page.getByRole("region", { name: "Review settings" })
  await expect(settings.getByText(/Save failed: server unavailable\. Your edits are kept\./)).toBeVisible()
  await expect(page.getByLabel("Max concurrent reviews")).toHaveValue("6")
  await expect(page.getByText("Unsaved changes")).toBeVisible()

  // 切换到另一个项目：设置区只显示该项目的已保存值，project-1 的编辑值不串用。
  await page.goto("/projects/project-2?view=repository")
  await expect(page.getByLabel("Max concurrent reviews")).toHaveValue("3")
  await expect(page.getByLabel("Reviewer instructions")).toHaveValue("Tighten error handling")
  await expect(page.getByText("Unsaved changes")).toHaveCount(0)
})

test("超出范围的并发输入禁用保存且不发请求", async ({ page }) => {
  const { patchBodies } = installSettingsFixture(page)

  await page.goto("/projects/project-1?view=repository")

  const concurrency = page.getByLabel("Max concurrent reviews")
  const save = page.getByRole("button", { name: "Save review settings" })
  await concurrency.fill("0")
  await expect(save).toBeDisabled()
  await expect(page.getByText("Enter a whole number from 1 to 16.")).toBeVisible()
  await concurrency.fill("17")
  await expect(save).toBeDisabled()
  expect(patchBodies).toEqual([])
})
