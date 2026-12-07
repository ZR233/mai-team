import { describe, expect, it } from "vitest"

import type { TimelineToolRow } from "./window-api"
import { buildWindowEntries, mergeWindowRows } from "./window-entries"

const tool = (sequence: number, callId: string, overrides: Partial<TimelineToolRow> = {}): TimelineToolRow => ({
  kind: "tool", key: `${sequence}.1`, source_sequence: sequence, source_position: 1, item_id: callId,
  identity_scope: "scope-1", turn_id: "turn-1", committed_at: sequence, detail: null,
  call_id: callId, name: null, parent_call_id: null, parent_known: false, status: "running", ...overrides,
})

describe("已提交时间线片段合并", () => {
  it("旧页只补未知字段，保持源位点次序、终态与嵌套工具", () => {
    const parent = tool(40, "parent", { name: "run_code" })
    const newer = tool(41, "child", { status: "failed", detail: "/threads/a/timeline/details/v1.a.41.1" })
    const older = tool(41, "child", { name: "exec", parent_known: true, parent_call_id: "parent" })
    const otherTurn = tool(42, "child", { turn_id: "turn-2", name: "read_file" })
    const mergedChild = { ...newer, name: "exec", parent_known: true, parent_call_id: "parent" }
    const rows = mergeWindowRows([newer, otherTurn], [parent, older], "older")
    expect(rows).toEqual([parent, mergedChild, otherTurn])
    expect(buildWindowEntries(rows)).toEqual([
      { kind: "tools", key: "40.1", count: 2, turnId: "turn-1", running: true, failed: 1, name: "run_code",
        tools: [{ key: parent.key, row: parent, sourceKeys: [parent.key], children: [
          { key: mergedChild.key, row: mergedChild, sourceKeys: [mergedChild.key], children: [] },
        ] }] },
      { kind: "tools", key: "42.1", count: 1, turnId: "turn-2", running: true, failed: 0, name: "read_file",
        tools: [{ key: otherTurn.key, row: otherTurn, sourceKeys: [otherTurn.key], children: [] }] },
    ])
  })

  it("同代且唯一归属的交付归并到原调用，不把另一运行代的同名调用合并", () => {
    const call = tool(10, "child", { parent_known: true, parent_call_id: "parent" })
    const delivery = tool(11, "child", { turn_id: null, status: "succeeded" })
    const other = tool(12, "child", { identity_scope: "scope-2", turn_id: null })
    expect(buildWindowEntries([call, delivery, other])).toEqual([
      { kind: "tools", key: "10.1", count: 1, turnId: "turn-1", running: false, failed: 0, name: null,
        tools: [{ key: call.key, row: { ...delivery, key: call.key, turn_id: "turn-1", parent_known: true, parent_call_id: "parent" },
          sourceKeys: [call.key, delivery.key], children: [] }] },
      { kind: "tools", key: "12.1", count: 1, turnId: null, running: true, failed: 0, name: null,
        tools: [{ key: other.key, row: other, sourceKeys: [other.key], children: [] }] },
    ])
  })
})
