import { describe, expect, it } from "vitest"

import type { ThreadItem, ThreadItemState, ThreadToolInvocation, TimelineRole } from "@/events/thread-events.generated"

import { formatDuration } from "./duration"
import { buildTimelineEntries } from "./timeline-entries"

function item(ordinal: number, state: ThreadItemState, timelineRole?: TimelineRole): ThreadItem {
  return { id: String(ordinal), threadId: "thread", turnId: "turn", ordinal, revision: 1, createdAt: 1, updatedAt: 21, state, timelineRole }
}

const completed = { kind: "completed", data: { completedAt: 21 } } as const
const text = (ordinal: number, role?: TimelineRole) => item(ordinal, {
  kind: "text", data: { channel: "final", text: String(ordinal), lifecycle: completed },
}, role)
const tool = (ordinal: number, name: string, parentToolCallId?: string) => {
  const invocation: ThreadToolInvocation = { toolCallId: String(ordinal), name, parentToolCallId }
  return item(ordinal, { kind: "tool", data: { invocation, state: { kind: "running", data: {} } } })
}

describe("时间线工作组", () => {
  it("按序自然封组，hidden 不产生行也不切断工作组", () => {
    const first = tool(1, "exec")
    const hidden = text(2, "hidden")
    const thinking = item(3, { kind: "thinking", data: { lifecycle: completed, summary: ["verify"] } })
    const boundary = text(4, "boundary")
    const last = text(5, "work")
    expect(buildTimelineEntries([last, hidden, boundary, thinking, first])).toEqual([
      { kind: "workGroup", key: "work:1", group: expect.objectContaining({
        count: 2, active: true, duration: null,
        members: [expect.objectContaining({ item: first }), expect.objectContaining({ item: thinking })],
      }) },
      { kind: "item", key: "item:4", item: boundary },
      { kind: "workGroup", key: "work:5", group: expect.objectContaining({ count: 1, duration: "20s" }) },
    ])
  })

  it("可见显式边界覆盖工具的旧默认角色，旧文字仍独立展示", () => {
    expect(buildTimelineEntries([
      { ...tool(1, "exec"), timelineRole: "boundary" }, text(2), item(3, {
        kind: "inference", data: { inferenceId: "inference", model: "example", state: { kind: "running", data: null } },
      }),
    ]).map(({ key }) => key)).toEqual(["item:1", "item:2"])
  })

  it("只关联同一组内有明确身份的 Program，不吞掉孤立或跨边界调用", () => {
    const child = tool(1, "exec", "2")
    const program = tool(2, "run_code")
    const unknown = tool(3, "exec", "missing")
    const later = tool(5, "exec", "2")
    const result = buildTimelineEntries([child, program, unknown, text(4), later])
    expect(result[0]).toMatchObject({ group: { count: 3, members: [
      { item: program, children: [{ item: child }] }, { item: unknown, children: [] },
    ] } })
    expect(result[2]).toMatchObject({ group: { members: [{ item: later, children: [] }] } })
  })

  it("自关联及相互关联不会递归或吞条目", () => {
    const a = tool(1, "run_code", "2")
    const b = tool(2, "run_code", "1")
    const self = tool(3, "run_code", "3")
    expect(buildTimelineEntries([a, b, self])[0]).toMatchObject({ group: {
      members: [a, b, self].map((item) => ({ item, children: [] })),
    } })
  })
})

describe("格式化真实时长", () => {
  it("按秒级时间戳格式化，拒绝非法时间", () => {
    expect([formatDuration(0, 0.5), formatDuration(0, 18), formatDuration(0, 125), formatDuration(0, 180)]).toEqual(["<1s", "18s", "2m 5s", "3m"])
    expect([formatDuration(undefined, 1), formatDuration(2), formatDuration(2, 1)]).toEqual([null, null, null])
  })
})
