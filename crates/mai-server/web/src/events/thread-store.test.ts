import { beforeEach, describe, expect, it } from "vitest"

import {
  THREAD_SCHEMA_VERSION,
  type ThreadNotification,
  type ThreadNotificationEnvelope,
  type ThreadSnapshot,
} from "@/events/thread-events.generated"
import { ThreadStoreRegistry } from "@/events/thread-store"

/** 夹具用的 SDK 运行代 UUID；协议要求 epoch 是原生 UUID 字符串。 */
const LIVE_EPOCH = "0b7c6d4e-2f1a-4c3b-9d8e-5a1f2b3c4d5e"

describe("ThreadStoreRegistry", () => {
  let registry: ThreadStoreRegistry

  beforeEach(() => { registry = new ThreadStoreRegistry() })

  it("交错发布不会污染另一个 Thread", () => {
    const a = registry.get("thread-a")
    const b = registry.get("thread-b")
    const generationA = a.getState().begin()
    const generationB = b.getState().begin()
    a.getState().replace(generationA, snapshot("thread-a"))
    b.getState().replace(generationB, snapshot("thread-b"))

    a.getState().apply(generationA, envelope("thread-a", { type: "turnStarted", turn: turn("thread-a") }))
    b.getState().apply(generationB, envelope("thread-b", { type: "turnStarted", turn: turn("thread-b") }))

    expect(a.getState().snapshot?.activeTurn?.id).toBe("thread-a:turn")
    expect(b.getState().snapshot?.activeTurn?.id).toBe("thread-b:turn")
  })

  it("旧 generation 不能修改重新订阅后的状态", () => {
    const store = registry.get("thread-a")
    const oldGeneration = store.getState().begin()
    const currentGeneration = store.getState().begin()
    store.getState().replace(oldGeneration, snapshot("thread-a", "stale"))
    store.getState().replace(currentGeneration, snapshot("thread-a", "current"))
    expect(store.getState().snapshot?.thread.title).toBe("current")
  })

  it("广播 epoch 变化会拒绝迟到帧", () => {
    const store = registry.get("thread-a")
    const generation = store.getState().begin()
    store.getState().replace(generation, snapshot("thread-a"))
    store.getState().apply(generation, envelope("thread-a", { type: "turnStarted", turn: turn("thread-a") }))
    const lateEpoch = envelope("thread-a", { type: "turnStarted", turn: turn("thread-a") },
      { epoch: "6f1b0c2d-3a4e-4b5c-8d9e-0f1a2b3c4d5e", baseRevision: 1, revision: 2 })
    expect(() => store.getState().apply(generation, lateEpoch)).toThrow(/epoch changed/)
    // 即使 revision 相同，来源变化也必须整帧重基而不是拼增量。
    const sameRevision = envelope("thread-a", { type: "threadStatusChanged", status: "running" },
      { epoch: "6f1b0c2d-3a4e-4b5c-8d9e-0f1a2b3c4d5e", baseRevision: 1, revision: 1 })
    expect(() => store.getState().apply(generation, sameRevision)).toThrow(/epoch changed/)
  })

  it("首帧到达前拒绝通知", () => {
    const store = registry.get("thread-a")
    const generation = store.getState().begin()
    expect(() => store.getState().apply(generation, envelope("thread-a", { type: "turnStarted", turn: turn("thread-a") }))).toThrow(/before authoritative snapshot/)
  })
})

function snapshot(threadId: string, title = threadId): ThreadSnapshot {
  return {
    schemaVersion: THREAD_SCHEMA_VERSION,
    revision: 0,
    observation: { kind: "live", epoch: LIVE_EPOCH, durableThrough: 0 },
    thread: {
      id: threadId,
      projectId: "",
      title,
      mode: "mode.simple",
      workspaceMode: "local",
      workspacePath: "",
      rootThreadId: threadId,
      role: "planner",
      agentPath: "root",
      status: "idle",
      createdAt: 1,
      updatedAt: 1,
      archived: false,
    },
    interactions: [],
  }
}

function turn(threadId: string) {
  return { id: `${threadId}:turn`, threadId, revision: 0, state: { kind: "queued" as const, data: { queuedAt: 2 } }, updatedAt: 2 }
}

function envelope(
  threadId: string,
  notification: ThreadNotification,
  overrides: { epoch?: string; baseRevision?: number; revision?: number } = {},
): ThreadNotificationEnvelope {
  const revision = overrides.revision ?? 1
  return {
    threadId,
    epoch: overrides.epoch ?? LIVE_EPOCH,
    baseRevision: overrides.baseRevision ?? 0,
    revision,
    emittedAt: revision,
    changes: [notification],
  }
}
