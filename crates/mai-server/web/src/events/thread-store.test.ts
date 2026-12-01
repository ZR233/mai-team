import { describe, expect, it } from "vitest"

import { ThreadStoreRegistry } from "@/events/thread-store"
import { envelope, snapshot, turn } from "@/events/thread-test-fixtures"

describe("ThreadStoreRegistry", () => {
  it("交错发布不会污染另一个 Thread", () => {
    const registry = new ThreadStoreRegistry()
    const a = registry.get("thread-a"), b = registry.get("thread-b")
    const ga = a.getState().begin(), gb = b.getState().begin()
    a.getState().replace(ga, snapshot(), "epoch-a", 0)
    b.getState().replace(gb, snapshot("thread-b"), "epoch-b", 0)
    a.getState().apply(ga, envelope())
    expect(b.getState().lastEventSeq).toBe(0)
    expect(a.getState().lastEventSeq).toBe(1)
  })

  it("旧 generation 不能修改重新订阅后的状态", () => {
    const store = new ThreadStoreRegistry().get("thread-a")
    const old = store.getState().begin(), current = store.getState().begin()
    store.getState().replace(old, snapshot("thread-b"), "old", 1)
    store.getState().replace(current, snapshot(), "new", 4)
    store.getState().apply(old, envelope())
    expect(store.getState().snapshot).toEqual(snapshot())
    expect(store.getState().epoch).toBe("new")
    expect(store.getState().lastEventSeq).toBe(4)
  })

  it("首帧就固定 epoch，第一条 stale epoch 通知也必须拒绝", () => {
    const store = new ThreadStoreRegistry().get("thread-a")
    const generation = store.getState().begin()
    store.getState().replace(generation, snapshot(), "new", 0)
    expect(() => store.getState().apply(generation, envelope())).toThrow(/epoch changed/)
    expect(store.getState().lastEventSeq).toBe(0)
  })

  it("两个短 Turn 已全部结束仍逐批标记 History 变化", () => {
    const store = new ThreadStoreRegistry().get("thread-a")
    const generation = store.getState().begin()
    store.getState().replace(generation, snapshot(), "epoch-a", 10)
    for (const [baseEventSeq, id] of [[10, "one"], [12, "two"]] as const) {
      store.getState().apply(generation, envelope({ baseEventSeq, eventSeq: baseEventSeq + 1,
        notification: { type: "snapshotUpdated", snapshot: snapshot("thread-a", { activeTurn: turn("thread-a", id) }), historyChanged: true } }))
      store.getState().apply(generation, envelope({ baseEventSeq: baseEventSeq + 1, eventSeq: baseEventSeq + 2 }))
    }
    expect(store.getState().snapshot?.activeTurn).toBeUndefined()
    expect(store.getState().lastEventSeq).toBe(14)
    expect(store.getState().historyVersion).toBe(5)
  })

  it("通知必须在本 generation 的首帧之后，重复首帧不能回退水位", () => {
    const store = new ThreadStoreRegistry().get("thread-a")
    const generation = store.getState().begin()
    expect(() => store.getState().apply(generation, envelope())).toThrow(/before authoritative snapshot/)
    store.getState().replace(generation, snapshot(), "epoch-a", 8)
    expect(() => store.getState().replace(generation, snapshot(), "epoch-a", 0)).toThrow(/Duplicate/)
    store.getState().begin()
    expect(() => store.getState().apply(store.getState().generation, envelope())).toThrow(/before authoritative snapshot/)
  })
})
