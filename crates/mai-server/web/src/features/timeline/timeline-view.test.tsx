import { render, screen, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { describe, expect, it } from "vitest"

import {
  THREAD_SCHEMA_VERSION,
  type Thread,
  type ThreadItem,
  type ThreadItemState,
  type ThreadSnapshot,
  type ThreadToolState,
} from "@/events/thread-events.generated"

import { ThreadTimeline, TimelineEntriesView } from "./timeline-view"

/** 夹具用的 SDK 运行代 UUID；协议要求 epoch 是原生 UUID 字符串。 */
const LIVE_EPOCH = "0b7c6d4e-2f1a-4c3b-9d8e-5a1f2b3c4d5e"

let sequence = 0

function item(state: ThreadItemState, overrides: Partial<ThreadItem> = {}): ThreadItem {
  sequence += 1
  return {
    id: `item-${sequence}`,
    threadId: "thread-1",
    turnId: "turn-1",
    ordinal: sequence,
    revision: 1,
    createdAt: 0,
    updatedAt: 18,
    state,
    ...overrides,
  }
}

function toolCall(name: string, state: ThreadToolState = succeeded(), argumentsText = ""): ThreadItem {
  return item({
    kind: "tool",
    data: { invocation: { toolCallId: "call", name, arguments: argumentsText }, state },
  })
}

function succeeded(result = ""): ThreadToolState {
  return { kind: "succeeded", data: { completedAt: 18, output: { result, exitCode: 0 } } }
}

function completed(at = 18) {
  return { kind: "completed", data: { completedAt: at } } as const
}

function snapshot(): ThreadSnapshot {
  return {
    schemaVersion: THREAD_SCHEMA_VERSION,
    revision: 1,
    observation: { kind: "live", epoch: LIVE_EPOCH, durableThrough: 0 },
    thread: thread(),
    interactions: [],
  }
}

function thread(): Thread {
  return {
    id: "thread-1",
    projectId: "",
    title: "thread",
    mode: "mode.simple",
    workspaceMode: "local",
    workspacePath: "",
    rootThreadId: "thread-1",
    role: "root",
    agentPath: "root",
    status: "idle",
    createdAt: 1,
    updatedAt: 1,
    archived: false,
  }
}

describe("ThreadTimeline PL v2 原生时间线", () => {
  it("连续工具调用折叠为分组并可展开", async () => {
    render(<ThreadTimeline snapshot={snapshot()} items={[
      toolCall("exec", succeeded(), JSON.stringify({ command: "cargo test" })),
      toolCall("read_file", succeeded(), JSON.stringify({ path: "README.md" })),
    ]} />)

    expect(screen.getByText("2 work items")).toBeVisible()
    expect(screen.getByText("18s")).toBeVisible()
    await userEvent.click(screen.getByRole("button", { name: /2 work items/ }))
    expect(screen.getByText("Run command")).toBeVisible()
    expect(screen.getByText("Read file")).toBeVisible()
  })

  it("运行中的工具和思考使用各自 tagged state", () => {
    render(<ThreadTimeline snapshot={snapshot()} items={[
      toolCall("exec", { kind: "running", data: { streamedOutput: "working" } }),
      item({ kind: "thinking", data: { content: ["still thinking"], lifecycle: { kind: "streaming", data: null } } }),
    ]} />)

    expect(screen.getByText("Run command")).toBeVisible()
    expect(screen.getByText("Active")).toBeVisible()
    expect(screen.getByText(/still thinking/)).toBeVisible()
  })

  it("完成的思考默认折叠，展开后显示内容", async () => {
    render(<ThreadTimeline snapshot={snapshot()} items={[
      item({ kind: "thinking", data: { summary: ["Checking configuration"], content: ["details"], lifecycle: completed() } }),
    ]} />)

    await userEvent.click(screen.getByRole("button", { name: /1 work item/ }))
    expect(screen.getByText("Checking configuration")).toBeVisible()
    await userEvent.click(screen.getByRole("button", { name: /Reasoning Checking configuration/ }))
    expect(screen.getByText(/details/)).toBeVisible()
  })

  it("直接渲染生产 Review 使用的 PL v2 tagged ThreadItem", () => {
    const productionItem = item({
      kind: "text",
      data: { channel: "final", text: "原生 PL v2 Review 结果", lifecycle: completed(2) },
    }, { id: "turn-1:mail:1", revision: 0, createdAt: 1, updatedAt: 2 })

    render(<TimelineEntriesView items={[productionItem]} />)

    const timeline = screen.getByRole("feed", { name: "Conversation timeline" })
    const response = within(timeline).getByRole("article", { name: "Mai Team response" })
    expect(response).toHaveAttribute("data-priority", "primary")
    expect(within(response).getByText("原生 PL v2 Review 结果")).toBeVisible()
  })

  it("渲染文字与技能加载，并隐藏其余协议内部条目", () => {
    render(<ThreadTimeline snapshot={snapshot()} items={[
      item({ kind: "text", data: { channel: "user", text: "please review", lifecycle: completed() } }),
      item({ kind: "text", data: { channel: "commentary", text: "正在检查生命周期。", lifecycle: completed() } }),
      item({ kind: "skill", data: { activation: { name: "review", source: "system", providerId: "local", resourceBase: { kind: "directory", path: "/skills/review" }, turnId: "turn-1", cause: { kind: "tool", toolCallId: "call" }, activatedAt: 1 } } }),
      item({ kind: "raw", data: { payloads: [{ format: "legacy", version: 1, content: "{}" }], notice: "unsupported codec", recordedAt: 1 } }),
      item({ kind: "file", data: { path: "secret.txt", completedAt: 1 } }),
      item({ kind: "contextCompaction", data: { beforeTokens: 10, afterTokens: 5, compactedAt: 1 } }),
    ]} />)

    expect(screen.getByText("please review")).toBeVisible()
    expect(screen.getByText("正在检查生命周期。")).toBeVisible()
    expect(screen.getAllByRole("button", { name: /1 work item/ })).toHaveLength(2)
    expect(screen.queryByText("Skill loaded")).not.toBeInTheDocument()
    expect(screen.queryByText("secret.txt")).not.toBeInTheDocument()
    expect(screen.queryByText("unsupported codec")).not.toBeInTheDocument()
  })

  it("代理过程输出与最终回复都保持主正文层级", () => {
    render(<ThreadTimeline snapshot={snapshot()} items={[
      item({ kind: "text", data: { channel: "commentary", text: "正在检查生命周期。", lifecycle: completed() } }),
      item({ kind: "text", data: { channel: "final", text: "检查完成，没有发现阻塞问题。", lifecycle: completed() } }),
    ]} />)

    const update = screen.getByRole("article", { name: "Mai Team update" })
    const response = screen.getByRole("article", { name: "Mai Team response" })
    expect(update).toHaveAttribute("data-priority", "primary")
    expect(response).toHaveAttribute("data-priority", "primary")
    expect(within(update).getByText("正在检查生命周期。")).toBeVisible()
    expect(within(response).getByText("检查完成，没有发现阻塞问题。")).toBeVisible()
  })

  it("仅在 canonical Turn running 状态显示尾部活动行", () => {
    const active = snapshot()
    active.activeTurn = {
      id: "turn-1",
      threadId: "thread-1",
      revision: 1,
      state: { kind: "running", data: { startedAt: 1, phase: "runningTool" } },
      updatedAt: 1,
    }
    active.runtime = {
      threadId: "thread-1",
      usage: { hasIncompleteUsage: false, model: "test", latestContextTokens: 0, promptTokens: 0, completionTokens: 0, cachedPromptTokens: 0, cacheWriteTokens: 0, reasoningTokens: 0, inferenceCount: 0, totalTokens: 0, cacheUsage: { inputTokens: 0, cacheReadTokens: 0, hasIncompleteUsage: false }, hasUnpricedUsage: false, updatedAt: 1 },
      turnCompletionTokens: 0,
      turnDecodeMillis: 0,
      activeSkills: [], activeMcpServers: [], activeLspServers: [], progress: "正在执行测试", updatedAt: 1,
    }

    const { rerender } = render(<ThreadTimeline snapshot={active} items={[]} />)
    expect(screen.getByText("Running tools")).toBeVisible()
    expect(screen.getByText(/正在执行测试/)).toBeVisible()
    rerender(<ThreadTimeline snapshot={snapshot()} items={[]} />)
    expect(screen.queryByText("Running tools")).not.toBeInTheDocument()
  })
})

it("按需查看真实嵌套调用与工具输出，折叠行只显示一个摘要", async () => {
  const invocation = { toolCallId: "parent", name: "code", presentationContract: "builtin.run_code@3", arguments: "return 1", summary: "Check the repository" }
  const nested = { toolCallId: "child", name: "exec", arguments: '{"command":"git status"}', parentToolCallId: "parent" }
  const parent = item({ kind: "tool", data: { invocation, state: succeeded("1") } })
  const child = item({ kind: "tool", data: { invocation: nested, state: succeeded('{"stdout":"clean","stderr":""}') } })
  render(<TimelineEntriesView items={[parent, child]} />)

  expect(screen.queryByText("Check the repository")).not.toBeInTheDocument()
  await userEvent.click(screen.getByRole("button", { name: /2 work items/ }))
  const header = screen.getByRole("button", { name: /Run program Check the repository/ })
  expect(header.querySelector("p")).toBeNull()
  expect(within(header).getAllByText("Check the repository")).toHaveLength(1)
  expect(screen.queryByText("git status")).not.toBeInTheDocument()
  await userEvent.click(header)
  expect(screen.getByText("Lua 5.4")).toBeVisible()
  const nestedRegion = screen.getByRole("region", { name: "Nested calls" })
  expect(within(nestedRegion).getByText("git status")).toBeVisible()
  await userEvent.click(within(nestedRegion).getByRole("button", { name: /Run command git status/ }))
  expect(screen.getByText("stdout", { selector: "h5" })).toBeVisible()
  expect(screen.queryByText("stderr")).not.toBeInTheDocument()
})

it("权威状态与活动区分用户输入和工具授权", () => {
  const current = snapshot()
  const activity: NonNullable<ThreadSnapshot["activity"]> = {
    threadId: "thread-1", turnId: "turn-1", identity: "activity-1", revision: 2,
    kind: "awaitingApproval", summary: "Execute command", summaryTruncated: false, tools: { count: 1, active: [] },
  }
  const { rerender } = render(<ThreadTimeline snapshot={{ ...current, thread: { ...current.thread, status: "waitingTool" }, activity }} items={[]} />)
  expect(screen.getByRole("status")).toHaveTextContent("Waiting for tool approval")
  rerender(<ThreadTimeline snapshot={{ ...current, thread: { ...current.thread, status: "waitingInteraction" }, activity }} items={[]} />)
  expect(screen.getByRole("status")).toHaveTextContent("Waiting for your input")
  expect(screen.queryByText("Execute command")).not.toBeInTheDocument()
  expect(screen.queryByText("Waiting for tool approval")).not.toBeInTheDocument()
  rerender(<ThreadTimeline snapshot={current} items={[]} />)
  expect(screen.queryByRole("status")).not.toBeInTheDocument()
})

it("活动摘要缺少 active 列表时仍显示，同时不虚构子调用", () => {
  const current = snapshot()
  const activity: ThreadSnapshot["activity"] = JSON.parse(JSON.stringify({
    threadId: current.thread.id, turnId: "turn-1", identity: "activity-1", revision: 1,
    kind: "runningTool", summary: "Running checks", summaryTruncated: false, tools: { count: 0 },
  }))
  render(<ThreadTimeline snapshot={{ ...current, thread: { ...current.thread, status: "waitingTool" }, activity }} items={[]} />)

  const row = screen.getByRole("status")
  expect(row).toHaveTextContent("Running checks")
  expect(within(row).queryByRole("button")).not.toBeInTheDocument()
})

it("推理记录省略空 summary 和 content 时没有可展开的空详情", async () => {
  render(<TimelineEntriesView items={[item({ kind: "thinking", data: { lifecycle: completed() } })]} />)
  await userEvent.click(screen.getByRole("button", { name: /1 work item/ }))

  expect(screen.getByText("Reasoning")).toBeVisible()
  expect(screen.queryByRole("button", { name: /Reasoning/ })).not.toBeInTheDocument()
})
