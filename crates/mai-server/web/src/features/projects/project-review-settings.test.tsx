import { render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, describe, expect, it, vi } from "vitest"

import type { ProjectDetail } from "@/api/product-types"

import { ProjectReviewSettings, parseConcurrentReviews } from "./project-review-settings"

const toast = vi.hoisted(() => ({ error: vi.fn(), success: vi.fn() }))
vi.mock("sonner", () => ({ toast }))

afterEach(() => {
  vi.unstubAllGlobals()
  vi.clearAllMocks()
})

function fixtureProject(overrides: Partial<ProjectDetail> = {}): ProjectDetail {
  return {
    id: "project-1",
    name: "owner/repo",
    status: "ready",
    maintainer_agent_id: "agent-1",
    auto_review_enabled: true,
    max_concurrent_reviews: 1,
    current_reviewer_agent_ids: ["reviewer-1"],
    reviewer_extra_prompt: null,
    agents: [],
    ...overrides,
  } as ProjectDetail
}

function renderSettings(project: ProjectDetail, refresh: () => Promise<unknown> = async () => undefined) {
  return render(<ProjectReviewSettings key={project.id} project={project} refresh={refresh} />)
}

function stubPatch(result: { status: number; body?: string } = { status: 200, body: "{}" }) {
  const patches: Array<Record<string, unknown>> = []
  vi.stubGlobal("fetch", vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
    patches.push(JSON.parse(String(init?.body)) as Record<string, unknown>)
    return new Response(result.body ?? "", { status: result.status, headers: { "content-type": "application/json" } })
  }))
  return patches
}

describe("parseConcurrentReviews", () => {
  it("只接受 1–16 的整数字符串", () => {
    expect(parseConcurrentReviews("1")).toBe(1)
    expect(parseConcurrentReviews("16")).toBe(16)
    expect(parseConcurrentReviews(" 3 ")).toBe(3)
    for (const invalid of ["", "0", "-1", "1.5", "17", "abc", "1e2"]) {
      expect(parseConcurrentReviews(invalid)).toBeNull()
    }
  })
})

describe("project review settings", () => {
  it("提交统一的保存 payload 并提示成功", async () => {
    const patches = stubPatch()
    const refresh = vi.fn(async () => undefined)
    renderSettings(fixtureProject({ max_concurrent_reviews: 2 }), refresh)

    const concurrency = screen.getByLabelText("Max concurrent reviews")
    await userEvent.clear(concurrency)
    await userEvent.type(concurrency, "3")
    await userEvent.click(screen.getByRole("switch", { name: "Enable automatic review" }))
    await userEvent.type(screen.getByLabelText("Reviewer instructions"), "Focus on security")

    const save = screen.getByRole("button", { name: "Save review settings" })
    expect(save).toBeEnabled()
    expect(screen.getByText("Unsaved changes")).toBeVisible()
    await userEvent.click(save)

    await waitFor(() => expect(patches).toEqual([
      { auto_review_enabled: false, max_concurrent_reviews: 3, reviewer_extra_prompt: "Focus on security" },
    ]))
    expect(refresh).toHaveBeenCalledTimes(1)
    expect(toast.success).toHaveBeenCalledWith("Review settings saved")
  })

  it("关闭自动 Review 时仍能保存并发配置", async () => {
    const patches = stubPatch()
    renderSettings(fixtureProject({ auto_review_enabled: false, max_concurrent_reviews: 1 }))

    const concurrency = screen.getByLabelText("Max concurrent reviews")
    await userEvent.clear(concurrency)
    await userEvent.type(concurrency, "8")
    await expect(screen.getByRole("switch", { name: "Enable automatic review" })).not.toBeChecked()
    await userEvent.click(screen.getByRole("button", { name: "Save review settings" }))

    await waitFor(() => expect(patches).toEqual([
      { auto_review_enabled: false, max_concurrent_reviews: 8, reviewer_extra_prompt: "" },
    ]))
  })

  it("已有非空提示词清空后保存 payload 为空字符串，远端刷新后 dirty 归零", async () => {
    const patches = stubPatch()
    const { rerender } = renderSettings(fixtureProject({ max_concurrent_reviews: 1, reviewer_extra_prompt: "old guidance" }))

    await userEvent.clear(screen.getByLabelText("Reviewer instructions"))
    const save = screen.getByRole("button", { name: "Save review settings" })
    expect(save).toBeEnabled()
    await userEvent.click(save)

    // 清空已有提示词必须发送空字符串；null 会被后端当缺省而无法清空。
    await waitFor(() => expect(patches).toEqual([
      { auto_review_enabled: true, max_concurrent_reviews: 1, reviewer_extra_prompt: "" },
    ]))
    // 模拟 refresh 后远端已读回空值：无改动状态恢复，未保存小字消失。
    rerender(<ProjectReviewSettings key="project-1" project={fixtureProject({ max_concurrent_reviews: 1, reviewer_extra_prompt: null })} refresh={async () => undefined} />)
    expect(screen.getByLabelText("Reviewer instructions")).toHaveValue("")
    expect(screen.getByRole("button", { name: "Save review settings" })).toBeDisabled()
    expect(screen.queryByText("Unsaved changes")).not.toBeInTheDocument()
  })

  it("无改动时不允许保存", async () => {
    const patches = stubPatch()
    renderSettings(fixtureProject())
    expect(screen.getByRole("button", { name: "Save review settings" })).toBeDisabled()
    expect(screen.queryByText("Unsaved changes")).not.toBeInTheDocument()
    expect(patches).toEqual([])
  })

  it("空、0、负数、小数和超上限的并发输入不发请求", async () => {
    const patches = stubPatch()
    renderSettings(fixtureProject())
    const save = screen.getByRole("button", { name: "Save review settings" })
    for (const text of ["", "0", "-1", "1.5", "17"]) {
      const concurrency = screen.getByLabelText("Max concurrent reviews")
      await userEvent.clear(concurrency)
      if (text) await userEvent.type(concurrency, text)
      expect(save).toBeDisabled()
    }
    // 区内可见校验错误与 aria-invalid 同步出现。
    expect(screen.getByText("Enter a whole number from 1 to 16.")).toBeVisible()
    expect(screen.getByLabelText("Max concurrent reviews")).toHaveAttribute("aria-invalid", "true")
    expect(screen.getByLabelText("Max concurrent reviews")).toHaveAttribute("aria-describedby", "review-concurrency-hint review-concurrency-error")
    expect(patches).toEqual([])
  })

  it("保存失败时保留草稿并展示错误", async () => {
    stubPatch({ status: 500, body: "server unavailable" })
    renderSettings(fixtureProject({ max_concurrent_reviews: 1 }))

    const concurrency = screen.getByLabelText("Max concurrent reviews")
    await userEvent.clear(concurrency)
    await userEvent.type(concurrency, "4")
    await userEvent.click(screen.getByRole("button", { name: "Save review settings" }))

    expect(await screen.findByText(/Save failed: server unavailable\. Your edits are kept\./)).toBeVisible()
    expect(toast.error).toHaveBeenCalledWith("server unavailable")
    expect(concurrency).toHaveValue("4")
    expect(screen.getByRole("button", { name: "Save review settings" })).toBeEnabled()
  })

  it("保存进行中时禁用按钮防止重复提交", async () => {
    let release!: () => void
    const gate = new Promise<void>((resolve) => { release = resolve })
    vi.stubGlobal("fetch", vi.fn(async () => {
      await gate
      return new Response("{}", { status: 200, headers: { "content-type": "application/json" } })
    }))
    renderSettings(fixtureProject())
    await userEvent.type(screen.getByLabelText("Reviewer instructions"), "x")

    await userEvent.click(screen.getByRole("button", { name: "Save review settings" }))
    const saving = screen.getByRole("button", { name: "Saving…" })
    expect(saving).toBeDisabled()

    release()
    await waitFor(() => expect(screen.getByRole("button", { name: "Save review settings" })).toBeEnabled())
    expect(screen.queryByRole("button", { name: "Saving…" })).not.toBeInTheDocument()
  })

  it("切换项目后草稿重新初始化，不串用上一个项目的编辑", async () => {
    const { rerender } = renderSettings(fixtureProject({ id: "project-1", max_concurrent_reviews: 1 }))
    await userEvent.type(screen.getByLabelText("Reviewer instructions"), "draft for one")

    rerender(<ProjectReviewSettings key="project-2" project={fixtureProject({ id: "project-2", max_concurrent_reviews: 4, reviewer_extra_prompt: "two" })} refresh={async () => undefined} />)
    expect(screen.getByLabelText("Max concurrent reviews")).toHaveValue("4")
    expect(screen.getByLabelText("Reviewer instructions")).toHaveValue("two")
  })

  it("同一项目的远端刷新不覆盖编辑中的草稿，未编辑时跟随远端", async () => {
    const { rerender } = renderSettings(fixtureProject({ max_concurrent_reviews: 1 }))
    // 未编辑时远端刷新跟随最新值。
    rerender(<ProjectReviewSettings key="project-1" project={fixtureProject({ max_concurrent_reviews: 2 })} refresh={async () => undefined} />)
    expect(screen.getByLabelText("Max concurrent reviews")).toHaveValue("2")
    // 编辑中再次刷新：草稿保留，不被覆盖。
    await userEvent.type(screen.getByLabelText("Reviewer instructions"), "editing")
    rerender(<ProjectReviewSettings key="project-1" project={fixtureProject({ max_concurrent_reviews: 5 })} refresh={async () => undefined} />)
    expect(screen.getByLabelText("Max concurrent reviews")).toHaveValue("2")
    expect(screen.getByLabelText("Reviewer instructions")).toHaveValue("editing")
  })
})
