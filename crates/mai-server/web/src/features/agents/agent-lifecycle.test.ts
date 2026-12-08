import { describe, expect, it } from "vitest"

import type { AgentSummary } from "@/api/product-types"
import { THREAD_SCHEMA_VERSION, type ThreadStatus } from "@/events/thread-events.generated"
import { agentCanRunThread, agentPresentationStatus } from "@/features/agents/agent-lifecycle"

/** 夹具用的 SDK 运行代 UUID；协议要求 epoch 是原生 UUID 字符串。 */
const LIVE_EPOCH = "0b7c6d4e-2f1a-4c3b-9d8e-5a1f2b3c4d5e"

describe("PL Thread 与 Agent 产品资源状态", () => {
  it("只允许可继续执行的 Thread 状态接收新消息", () => {
    // `unobserved` 表示读不到实时 SDK 状态，不等于不可运行：冷态仍要允许发起新一轮，
    // 由服务端按租约与生命周期决定能否真正开始。
    const accepting: ThreadStatus[] = ["idle", "queued", "running", "waitingTool", "waitingInteraction", "unobserved"]
    const rejecting: ThreadStatus[] = ["cancelling", "closing", "closed", "faulted"]

    expect(accepting.map((status) => agentCanRunThread(agent(status)))).toEqual(
      accepting.map(() => true),
    )
    expect(rejecting.map((status) => agentCanRunThread(agent(status)))).toEqual(
      rejecting.map(() => false),
    )
  })

  it("产品资源状态与 PL Thread 状态保持正交", () => {
    expect(agentPresentationStatus(agent("running", "deleting"))).toBe("deleting")
    expect(agentCanRunThread(agent("idle", "provisioning"))).toBe(false)
    expect(agentPresentationStatus(agent("waitingTool"), { status: "running" })).toBe("running")
    expect(agentPresentationStatus(agent("running"), { status: "closed" })).toBe("closed")
  })
  it("审批只改变等待工具的显示标签，不替换 Thread 状态", () => {
    const current = agent("idle")
    expect(agentPresentationStatus(current, { status: "waitingTool", activityKind: "awaitingApproval" })).toBe("awaitingApproval")
    expect(agentPresentationStatus(current, { status: "waitingInteraction", activityKind: "awaitingApproval" })).toBe("waitingInteraction")
    expect(agentCanRunThread(current, "waitingTool")).toBe(true)
  })

  it("产品列表缺少 runtime 时，仍可由权威 SSE 快照恢复状态", () => {
    const summary = { ...agent("idle"), runtime: undefined }
    expect(agentPresentationStatus(summary)).toBe("unavailable")
    expect(agentPresentationStatus(summary, { status: "waitingInteraction" })).toBe("waitingInteraction")
    expect(agentCanRunThread(summary, "idle")).toBe(true)
  })
})

function agent(
  status: ThreadStatus,
  resourceState: AgentSummary["resource"]["state"] = "ready",
): AgentSummary {
  return {
    id: "agent-1",
    name: "Agent",
    resource: { state: resourceState, error: null },
    runtime: {
      schemaVersion: THREAD_SCHEMA_VERSION,
      revision: 1,
      observation: { kind: "live" as const, epoch: LIVE_EPOCH, durableThrough: 0 },
      thread: {
        id: "agent-1",
        projectId: "project-1",
        title: "Agent",
        mode: "mode.simple",
        workspaceMode: "local",
        workspacePath: "/workspace/repo",
        rootThreadId: "agent-1",
        role: "executor",
        agentPath: "agent-1",
        status,
        createdAt: 1,
        updatedAt: 1,
        archived: false,
      },
      interactions: [],
    },
    provider_id: "provider",
    provider_name: "Provider",
    model: "model",
    created_at: "2026-08-26T00:00:00Z",
    updated_at: "2026-08-26T00:00:00Z",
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
  }
}
