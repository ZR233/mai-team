import { describe, expect, it } from "vitest"

import {
  THREAD_SCHEMA_VERSION,
  type InteractionRequest,
  type ThreadActivity,
  type ThreadNotificationEnvelope,
  type ThreadSnapshot,
  type ThreadStorageState,
  type Turn,
} from "@/events/thread-events.generated"
import { applyThreadNotificationBatch, ThreadProjectionError, validateThreadSnapshot } from "@/events/thread-reducer"

/** 夹具用的 SDK 运行代 UUID；协议要求 epoch 是原生 UUID 字符串。 */
const LIVE_EPOCH = "0b7c6d4e-2f1a-4c3b-9d8e-5a1f2b3c4d5e"

describe("Thread reducer 权威首帧与 typed 通知", () => {
  it("拒绝跨 Thread 通知、水位缺口与非逐帧 +1", () => {
    expect(() => applyThreadNotificationBatch(snapshot("thread-a"), envelope("thread-b", { type: "turnStarted", turn: turn("thread-b") }))).toThrow(ThreadProjectionError)
    expect(() => applyThreadNotificationBatch(snapshot("thread-a"), envelope("thread-a", { type: "turnStarted", turn: turn("thread-a") }, { baseRevision: 3, revision: 4 }))).toThrow(/revision gap/)
    expect(() => applyThreadNotificationBatch(snapshot("thread-a"), envelope("thread-a", { type: "turnStarted", turn: turn("thread-a") }, { revision: 2 }))).toThrow(/advance by one/)
  })

  it("只用 active Turn 生命周期维护当前 Turn，不伪造历史", () => {
    const started = applyThreadNotificationBatch(snapshot("thread-a"), envelope("thread-a", { type: "turnStarted", turn: turn("thread-a") }))
    expect(started.activeTurn?.id).toBe("thread-a:turn")
    expect("items" in started).toBe(false)

    const advanced = applyThreadNotificationBatch(started, envelope("thread-a", {
      type: "turnUpdated",
      turn: { ...turn("thread-a"), revision: 1, state: { kind: "running", data: { startedAt: 2, phase: "thinking" } }, updatedAt: 2 },
    }, { baseRevision: 1, revision: 2 }))
    expect(advanced.activeTurn?.state).toEqual({ kind: "running", data: { startedAt: 2, phase: "thinking" } })

    const completed = applyThreadNotificationBatch(advanced, envelope("thread-a", {
      type: "turnCompleted",
      turn: { ...turn("thread-a"), state: { kind: "completed", data: { startedAt: 2, completedAt: 3, completion: "normal" } } },
    }, { baseRevision: 2, revision: 3 }))
    expect(completed.activeTurn).toBeUndefined()
  })

  it("终态 Turn 与当前 active Turn 不一致时保留当前 Turn", () => {
    const started = applyThreadNotificationBatch(snapshot("thread-a"), envelope("thread-a", { type: "turnStarted", turn: turn("thread-a") }))
    const other = applyThreadNotificationBatch(started, envelope("thread-a", {
      type: "turnCompleted",
      turn: { ...turn("thread-a"), id: "thread-a:other" },
    }, { baseRevision: 1, revision: 2 }))
    expect(other.activeTurn?.id).toBe("thread-a:turn")
  })

  it("拒绝跨 Thread 的 Turn 载荷", () => {
    expect(() => applyThreadNotificationBatch(snapshot("thread-a"), envelope("thread-a", { type: "turnStarted", turn: turn("thread-b") }))).toThrow(/Turn belongs to Thread/)
  })

  it("interaction 按身份 upsert 并拒绝 revision 回退", () => {
    const pending = interaction("thread-a", "interaction-1", 0)
    const added = applyThreadNotificationBatch(snapshot("thread-a"), envelope("thread-a", { type: "interactionChanged", interaction: pending }))
    expect(added.interactions.map((entry) => entry.interactionId)).toEqual(["interaction-1"])

    const resolved = applyThreadNotificationBatch(added, envelope("thread-a", {
      type: "interactionChanged",
      interaction: interaction("thread-a", "interaction-1", 1),
    }, { baseRevision: 1, revision: 2 }))
    expect(resolved.interactions).toHaveLength(1)
    expect(resolved.interactions[0]?.revision).toBe(1)

    expect(() => applyThreadNotificationBatch(resolved, envelope("thread-a", {
      type: "interactionChanged",
      interaction: interaction("thread-a", "interaction-1", 0),
    }, { baseRevision: 2, revision: 3 }))).toThrow(/revision regressed/)
  })

  it("在连续 revision 中应用权威 Thread 状态，保留其余快照", () => {
    const before = snapshot("thread-a")
    const after = applyThreadNotificationBatch(before, envelope("thread-a", { type: "threadStatusChanged", status: "waitingInteraction" }))
    expect(after).toEqual({ ...before, revision: 1, thread: { ...before.thread, status: "waitingInteraction" } })
    expect(() => applyThreadNotificationBatch(after, envelope("thread-a", {
      type: "activityChanged", activity: activity("thread-b"),
    }, { baseRevision: 1, revision: 2 }))).toThrow(/Activity belongs to Thread/)
  })

  it("runtime、activity 与 storage 都是 typed 状态帧", () => {
    const withRuntime = applyThreadNotificationBatch(snapshot("thread-a"), envelope("thread-a", {
      type: "threadRuntimeUpdated",
      runtime: runtime("thread-a"),
    }))
    expect(withRuntime.runtime?.usage.model).toBe("test-model")

    const withActivity = applyThreadNotificationBatch(withRuntime, envelope("thread-a", {
      type: "activityChanged",
      activity: activity("thread-a"),
    }, { baseRevision: 1, revision: 2 }))
    expect(withActivity.activity?.kind).toBe("runningTool")

    const clearedActivity = applyThreadNotificationBatch(withActivity, envelope("thread-a", {
      type: "activityChanged",
      activity: null,
    }, { baseRevision: 2, revision: 3 }))
    expect(clearedActivity.activity).toBeUndefined()

    const withStorage = applyThreadNotificationBatch(clearedActivity, envelope("thread-a", {
      type: "storageChanged",
      storage: storageState(),
    }, { baseRevision: 3, revision: 4 }))
    expect(withStorage.storage?.fault).toBe("writeFailed")
  })

  it("空批次推进真实提交切点，非法批次不部分生效且首帧必须属于目标 Thread", () => {
    const empty = applyThreadNotificationBatch(snapshot("thread-a"), envelope("thread-a"))
    expect(empty.revision).toBe(1)
    expect(empty.thread.status).toBe("idle")
    expect(empty.activeTurn).toBeUndefined()
    expect(() => applyThreadNotificationBatch(snapshot("thread-a"),
      envelope("thread-a", { type: "turnStarted", turn: turn("thread-b") }))).toThrow(/Turn belongs to Thread/)
    expect(validateThreadSnapshot("thread-a", snapshot("thread-a")).thread.id).toBe("thread-a")
    expect(() => validateThreadSnapshot("thread-a", snapshot("thread-b"))).toThrow(/snapshot mismatch/)
  })

  it("首帧校验 runtime 与 interaction 的所有权", () => {
    const wrongRuntime = { ...snapshot("thread-a"), runtime: runtime("thread-b") }
    expect(() => validateThreadSnapshot("thread-a", wrongRuntime)).toThrow(/Runtime snapshot belongs to Thread/)

    const wrongInteraction = { ...snapshot("thread-a"), interactions: [interaction("thread-b", "interaction-1", 0)] }
    expect(() => validateThreadSnapshot("thread-a", wrongInteraction)).toThrow(/Interaction interaction-1 belongs to Thread/)
  })
})

function snapshot(threadId: string): ThreadSnapshot {
  return {
    schemaVersion: THREAD_SCHEMA_VERSION,
    revision: 0,
    observation: { kind: "live", epoch: LIVE_EPOCH, durableThrough: 0 },
    thread: {
      id: threadId,
      projectId: "",
      title: threadId,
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

function turn(threadId: string): Turn {
  return { id: `${threadId}:turn`, threadId, revision: 0, state: { kind: "queued", data: { queuedAt: 1 } }, updatedAt: 1 }
}

function interaction(threadId: string, interactionId: string, revision: number): InteractionRequest {
  return {
    interactionId,
    scope: { threadId, turnId: `${threadId}:turn`, purpose: { kind: "general" } },
    revision,
    content: { kind: "userInput", data: { questions: [], state: { kind: "pending", data: { operationId: interactionId } } } },
    createdAt: 1,
    updatedAt: 1,
  }
}

function runtime(threadId: string) {
  return {
    threadId,
    usage: {
      hasIncompleteUsage: false,
      model: "test-model",
      latestContextTokens: 0,
      promptTokens: 0,
      completionTokens: 0,
      cachedPromptTokens: 0,
      cacheWriteTokens: 0,
      reasoningTokens: 0,
      inferenceCount: 0,
      totalTokens: 0,
      cacheUsage: { inputTokens: 0, cacheReadTokens: 0, hasIncompleteUsage: false },
      hasUnpricedUsage: false,
      updatedAt: 1,
    },
    turnCompletionTokens: 0,
    turnDecodeMillis: 0,
    activeSkills: [],
    activeMcpServers: [],
    activeLspServers: [],
    updatedAt: 1,
  }
}

function activity(threadId: string): ThreadActivity {
  return {
    threadId,
    identity: `activity:${threadId}:turn:runningTool`,
    revision: 0,
    turnId: `${threadId}:turn`,
    kind: "runningTool",
    summary: "cargo test",
    summaryTruncated: false,
    tools: { count: 1, active: [] },
  }
}

function storageState(): ThreadStorageState {
  return {
    fault: "writeFailed",
    faultGeneration: 2,
    execution: "paused",
    pressurePaused: false,
    resumeRequired: true,
    canResume: false,
    lastError: "disk full",
  }
}

function envelope(
  threadId: string,
  notification?: ThreadNotificationEnvelope["changes"][number],
  overrides: { epoch?: string; baseRevision?: number; revision?: number } = {},
): ThreadNotificationEnvelope {
  const revision = overrides.revision ?? 1
  return {
    threadId,
    epoch: overrides.epoch ?? LIVE_EPOCH,
    baseRevision: overrides.baseRevision ?? 0,
    revision,
    emittedAt: revision,
    changes: notification === undefined ? [] : [notification],
  }
}
