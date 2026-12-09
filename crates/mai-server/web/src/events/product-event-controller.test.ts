import { QueryClient, QueryClientProvider, QueryObserver } from "@tanstack/react-query"
import { cleanup, render } from "@testing-library/react"
import { createElement } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { AgentSummary, ProductEventEnvelope, ProductResyncRequired, ProjectSummary } from "@/api/product-types"
import { queryKeys } from "@/api/queries"
import { applyProductEvent, ProductEventController } from "@/events/product-event-controller"

const agent = {
  id: "agent-1",
  name: "Maintainer",
  resource: { state: "ready", error: null },
  provider_id: "openai",
  provider_name: "OpenAI",
  model: "future-model",
  created_at: "2026-01-01T00:00:00Z",
  updated_at: "2026-01-01T00:00:00Z",
  usage: {
    promptTokens: 0,
    cachedPromptTokens: 0,
    cacheMissTokens: 0,
    cacheWriteTokens: 0,
    hasIncompleteUsage: false,
    completionTokens: 0,
    reasoningTokens: 0,
    totalTokens: 0,
  },
} satisfies AgentSummary

describe("product event cache projection", () => {
  it("applies complete entity snapshots without reloading the list", () => {
    const client = new QueryClient()
    client.setQueryData<AgentSummary[]>(queryKeys.agents, [])

    applyProductEvent(client, event("agent_created", { agent }))

    expect(client.getQueryData(queryKeys.agents)).toEqual([agent])
  })

  it("invalidates only the affected project when the event has no entity snapshot", () => {
    const client = new QueryClient()
    const first = ["projects", "project-1"] as const
    const second = ["projects", "project-2"] as const
    client.setQueryData<ProjectSummary>(first, { id: "project-1", name: "One", status: "ready", maintainer_agent_id: "a", auto_review_enabled: true, max_concurrent_reviews: 1, current_reviewer_agent_ids: [] })
    client.setQueryData<ProjectSummary>(second, { id: "project-2", name: "Two", status: "ready", maintainer_agent_id: "b", auto_review_enabled: false, max_concurrent_reviews: 2, current_reviewer_agent_ids: [] })

    applyProductEvent(client, event("project_review_queued", { project_id: "project-1" }))

    expect(client.getQueryState(first)?.isInvalidated).toBe(true)
    expect(client.getQueryState(second)?.isInvalidated).toBe(false)
  })

  it("invalidates only the discovery snapshot for a discovery update", () => {
    const client = new QueryClient()
    const discovery = queryKeys.projectReviewDiscovery("project-1")
    const reviewJobs = queryKeys.projectPullRequestReviews("project-1")
    client.setQueryData(discovery, { state: "scanning" })
    client.setQueryData(reviewJobs, { reviews: [] })

    applyProductEvent(client, event("project_review_discovery_updated", { project_id: "project-1" }))

    expect(client.getQueryState(discovery)?.isInvalidated).toBe(true)
    expect(client.getQueryState(reviewJobs)?.isInvalidated).toBe(false)
  })

  it("ignores future product events without invalidating unrelated caches", () => {
    const client = new QueryClient()
    client.setQueryData(queryKeys.providers, { providers: [] })

    applyProductEvent(client, event("future_product_event", { value: 1 }))

    expect(client.getQueryState(queryKeys.providers)?.isInvalidated).toBe(false)
  })

  it("invalidates only the affected project references for a references change", () => {
    const client = new QueryClient()
    const first = queryKeys.projectReferences("project-1")
    const firstStatus = queryKeys.projectReferencesStatus("project-1")
    const second = queryKeys.projectReferences("project-2")
    client.setQueryData(first, { configuration: { revision: 0, bindings: [] } })
    client.setQueryData(firstStatus, { state: "pending" })
    client.setQueryData(second, { configuration: { revision: 0, bindings: [] } })

    applyProductEvent(client, event("project_references_changed", { project_id: "project-1", revision: 2 }))

    expect(client.getQueryState(first)?.isInvalidated).toBe(true)
    expect(client.getQueryState(firstStatus)?.isInvalidated).toBe(true)
    expect(client.getQueryState(second)?.isInvalidated).toBe(false)
  })

  it("invalidates the application status without touching the durable configuration", () => {
    const client = new QueryClient()
    const configuration = queryKeys.projectReferences("project-1")
    const status = queryKeys.projectReferencesStatus("project-1")
    client.setQueryData(configuration, { configuration: { revision: 1, bindings: [] } })
    client.setQueryData(status, { state: "pending" })

    applyProductEvent(client, event("agent_reference_application_changed", {
      project_id: "project-1",
      agent_id: "agent-1",
      operation_id: "op-1",
      state: "applied",
    }))

    expect(client.getQueryState(status)?.isInvalidated).toBe(true)
    expect(client.getQueryState(configuration)?.isInvalidated).toBe(false)
  })

  it("invalidates the registered source list for a source change", () => {
    const client = new QueryClient()
    const list = queryKeys.referenceSources
    const projects = queryKeys.projects
    client.setQueryData(list, [])
    client.setQueryData(projects, [])

    applyProductEvent(client, event("reference_source_changed", { source_id: "source-1", state: "ready" }))

    expect(client.getQueryState(list)?.isInvalidated).toBe(true)
    expect(client.getQueryState(projects)?.isInvalidated).toBe(false)
  })
})

class ProductEventSource extends EventTarget {
  static readonly CONNECTING = 0
  static readonly OPEN = 1
  static readonly CLOSED = 2
  static instances: ProductEventSource[] = []
  readyState: number = ProductEventSource.CONNECTING
  readonly close = vi.fn(() => { this.readyState = ProductEventSource.CLOSED })

  constructor(readonly url: string) {
    super()
    ProductEventSource.instances.push(this)
  }

  resync(payload: ProductResyncRequired) {
    this.dispatchEvent(new MessageEvent("product_resync_required", { data: JSON.stringify(payload) }))
  }

  open() {
    this.readyState = ProductEventSource.OPEN
    this.dispatchEvent(new Event("open"))
  }

  fail(state: typeof ProductEventSource.CONNECTING | typeof ProductEventSource.CLOSED) {
    this.readyState = state
    this.dispatchEvent(new Event("error"))
  }
}

describe("产品 SSE 断档恢复", () => {
  let client: QueryClient
  const threadQuery = ["thread-timeline-earlier", "thread-1"]

  beforeEach(() => {
    vi.useFakeTimers()
    ProductEventSource.instances = []
    vi.stubGlobal("EventSource", ProductEventSource)
    client = new QueryClient({ defaultOptions: { queries: { gcTime: Infinity, staleTime: Infinity, retry: false } } })
    client.setQueryData(queryKeys.projects, [])
    client.setQueryData(queryKeys.providers, { providers: [] })
    client.setQueryData(threadQuery, [])
  })

  afterEach(() => {
    cleanup()
    client.clear()
    vi.useRealTimers()
    vi.unstubAllGlobals()
  })

  const mount = () => render(createElement(QueryClientProvider, { client }, createElement(ProductEventController)))

  it("没有收到任何事件 ID 就断线时，在浏览器重连成功后刷新缓存", () => {
    mount()
    const [source] = ProductEventSource.instances
    source.open()
    expect(client.getQueryState(queryKeys.projects)?.isInvalidated).toBe(false)

    source.fail(ProductEventSource.CONNECTING)
    source.fail(ProductEventSource.CONNECTING)
    expect(client.getQueryState(queryKeys.projects)?.isInvalidated).toBe(false)
    expect(source.close).not.toHaveBeenCalled()
    expect(vi.getTimerCount()).toBe(0)

    source.open()
    expect(client.getQueryState(queryKeys.projects)?.isInvalidated).toBe(true)
    expect(client.getQueryState(queryKeys.providers)?.isInvalidated).toBe(true)
    expect(client.getQueryState(threadQuery)?.isInvalidated).toBe(false)
    client.setQueryData(queryKeys.projects, [])
    source.open()
    expect(client.getQueryState(queryKeys.projects)?.isInvalidated).toBe(false)
  })

  it("HTTP 错误终止连接时退避新建连接，恢复后刷新并忽略旧连接的错误", () => {
    mount()
    const [old] = ProductEventSource.instances
    old.fail(ProductEventSource.CLOSED)
    expect(old.close).toHaveBeenCalledTimes(1)
    old.fail(ProductEventSource.CLOSED)
    expect(vi.getTimerCount()).toBe(1)
    expect(client.getQueryState(queryKeys.projects)?.isInvalidated).toBe(false)

    vi.advanceTimersByTime(499)
    expect(ProductEventSource.instances).toHaveLength(1)
    vi.advanceTimersByTime(1)
    const replacement = ProductEventSource.instances[1]
    expect(replacement.url).toBe("/events/product")
    replacement.open()
    expect(client.getQueryState(queryKeys.projects)?.isInvalidated).toBe(true)
    expect(client.getQueryState(threadQuery)?.isInvalidated).toBe(false)
  })

  it("lagged 刷新已挂载的产品查询，保留浏览器的补放连接", async () => {
    const queryFn = vi.fn(async () => [{ id: "project-1" }])
    const observer = new QueryObserver(client, { queryKey: queryKeys.projects, queryFn })
    const unsubscribe = observer.subscribe(() => {})
    try {
      mount()
      const [source] = ProductEventSource.instances
      source.resync({ lastEventId: 37, reason: { lagged: { dropped: 4 } } })

      expect(queryFn).toHaveBeenCalledTimes(1)
      expect(client.getQueryState(queryKeys.providers)?.isInvalidated).toBe(true)
      expect(client.getQueryState(threadQuery)?.isInvalidated).toBe(false)
      expect(source.close).not.toHaveBeenCalled()
      await vi.advanceTimersByTimeAsync(10_000)
      expect(ProductEventSource.instances).toEqual([source])
      expect(client.getQueryData(queryKeys.projects)).toEqual([{ id: "project-1" }])
    } finally {
      unsubscribe()
    }
  })

  it.each(["historyGap", "replayFailed"] as const)("%s 关闭旧连接并使用无游标的地址重连", (reason) => {
    mount()
    const [old] = ProductEventSource.instances
    old.resync({ lastEventId: 128, reason })
    expect(client.getQueryState(queryKeys.projects)?.isInvalidated).toBe(true)
    expect(old.close).toHaveBeenCalledTimes(1)

    // 旧实例迟到的信号不影响退避，也不创建第二个计时器。
    old.resync({ lastEventId: null, reason })
    expect(vi.getTimerCount()).toBe(1)
    vi.advanceTimersByTime(499)
    expect(ProductEventSource.instances).toHaveLength(1)
    vi.advanceTimersByTime(1)
    const replacement = ProductEventSource.instances[1]
    expect(replacement.url).toBe("/events/product")

    // 刷新已完成，但在订阅恢复前还可能有产品变更。
    client.setQueryData(queryKeys.projects, [])
    old.dispatchEvent(new Event("open"))
    expect(client.getQueryState(queryKeys.projects)?.isInvalidated).toBe(false)
    replacement.dispatchEvent(new Event("open"))
    expect(client.getQueryState(queryKeys.projects)?.isInvalidated).toBe(true)
  })

  it("连续补放失败时按退避延迟重建，真实产品事件恢复后重置退避", () => {
    mount()
    ProductEventSource.instances[0].resync({ lastEventId: null, reason: "historyGap" })
    vi.advanceTimersByTime(500)

    const second = ProductEventSource.instances[1]
    second.dispatchEvent(new Event("open"))
    second.resync({ lastEventId: null, reason: "replayFailed" })
    vi.advanceTimersByTime(999)
    expect(ProductEventSource.instances).toHaveLength(2)
    vi.advanceTimersByTime(1)

    const third = ProductEventSource.instances[2]
    third.dispatchEvent(new MessageEvent("agent_created", { data: JSON.stringify(event("agent_created", { agent })) }))
    expect(client.getQueryData(queryKeys.agents)).toEqual([agent])
    third.resync({ lastEventId: 128, reason: "historyGap" })
    vi.advanceTimersByTime(500)
    expect(ProductEventSource.instances).toHaveLength(4)
  })

  it("卸载时关闭当前连接，并忽略卸载后的事件", () => {
    const { unmount } = mount()
    const [source] = ProductEventSource.instances
    unmount()
    source.resync({ lastEventId: null, reason: "replayFailed" })
    source.fail(ProductEventSource.CLOSED)

    expect(source.close).toHaveBeenCalledTimes(1)
    expect(client.getQueryState(queryKeys.projects)?.isInvalidated).toBe(false)
    expect(vi.getTimerCount()).toBe(0)
  })

  it("退避期间卸载会撤销定时器，不再创建连接", () => {
    const { unmount } = mount()
    const [source] = ProductEventSource.instances
    source.resync({ lastEventId: null, reason: "replayFailed" })
    expect(vi.getTimerCount()).toBe(1)
    unmount()
    expect(vi.getTimerCount()).toBe(0)
    vi.advanceTimersByTime(10_000)
    expect(source.close).toHaveBeenCalledTimes(1)
    expect(ProductEventSource.instances).toEqual([source])
  })
})

function event(type: string, payload: Record<string, unknown>): ProductEventEnvelope {
  return { sequence: 1, timestamp: "2026-01-01T00:00:00Z", type, ...payload }
}
