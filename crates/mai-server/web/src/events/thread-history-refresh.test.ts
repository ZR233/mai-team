import { describe, expect, it, vi } from "vitest"

import { ThreadHistoryRefresh } from "@/events/thread-history-refresh"

function deferred() {
  let resolve!: () => void
  const promise = new Promise<void>((done) => { resolve = done })
  return { promise, resolve }
}

describe("Thread History 回读", () => {
  it("两个短 Turn 在一次查询期间结束时，完成后补读最新历史", async () => {
    const first = deferred()
    const read = vi.fn().mockReturnValueOnce(first.promise).mockResolvedValue(undefined)
    const refresh = new ThreadHistoryRefresh(read)
    refresh.request()
    refresh.request()
    refresh.request()
    expect(read).toHaveBeenCalledTimes(1)
    first.resolve()
    await vi.waitFor(() => expect(read).toHaveBeenCalledTimes(2))
  })

  it("切换 Thread 后不再执行排队的回读", async () => {
    const first = deferred()
    const read = vi.fn().mockReturnValue(first.promise)
    const refresh = new ThreadHistoryRefresh(read)
    refresh.request()
    refresh.request()
    refresh.dispose()
    first.resolve()
    await Promise.resolve()
    refresh.request()
    expect(read).toHaveBeenCalledTimes(1)
  })

  it("失败后新事实仍会触发回读", async () => {
    const read = vi.fn().mockRejectedValueOnce(new Error("offline")).mockResolvedValue(undefined)
    const refresh = new ThreadHistoryRefresh(read)
    refresh.request()
    await Promise.resolve()
    refresh.request()
    await vi.waitFor(() => expect(read).toHaveBeenCalledTimes(2))
  })
})
