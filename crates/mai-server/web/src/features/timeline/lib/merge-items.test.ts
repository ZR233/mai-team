import { describe, expect, it } from "vitest"

import type { TimelineItem } from "../api/timeline-api"
import { formatDuration, mergeTimelineItems } from "./merge-items"

function message(seq: number, pos: number, channel: "user" | "commentary" | "final", text: string): TimelineItem {
  return {
    kind: "message",
    key: `${seq}.${pos}`,
    source_sequence: seq,
    source_position: pos,
    item_id: `m-${seq}-${pos}`,
    turn_id: "turn-1",
    committed_at: seq * 10,
    channel,
    text,
    truncated: false,
    detail: null,
  }
}

function group(from: number, to: number, steps: number, running = 0): TimelineItem {
  return {
    kind: "work_group",
    key: `wg:${from}.0`,
    from_sequence: from,
    to_sequence: to,
    turn_id: "turn-1",
    identity_scope: "epoch-1",
    started_at: from * 10,
    finished_at: to * 10,
    duration_ms: (to - from) * 1000,
    step_count: steps,
    running_count: running,
    failed_count: 0,
    highlights: [{ category: "terminal", label: "运行命令", count: steps }],
    preview: "cargo test",
    members_url: `/threads/t/timeline/groups/v2.t.${to}.${from}.0.${to}.0`,
  }
}

describe("mergeTimelineItems", () => {
  it("merges older pages chronologically before tail items without duplicating boundaries", () => {
    const tail = [message(10, 1, "commentary", "阶段进展"), group(11, 14, 4), message(15, 1, "final", "最终结果")]
    const older = [message(1, 1, "user", "初始问题"), message(10, 1, "commentary", "旧缓存")]

    const merged = mergeTimelineItems(tail, older, "older")
    expect(merged.map((item) => item.key)).toEqual(["1.1", "10.1", "wg:11.0", "15.1"])
    expect(merged[1].kind === "message" && merged[1].text).toBe("阶段进展")
  })

  it("updates an overlapping open work group in place while keeping its stable React key", () => {
    const initial = [message(1, 1, "user", "开始"), group(2, 5, 2, 1)]
    const refreshed = [group(2, 8, 5, 0), message(9, 1, "final", "完成")]

    const merged = mergeTimelineItems(initial, refreshed, "tail")
    expect(merged).toHaveLength(3)
    expect(merged[1].key).toBe("wg:2.0")
    expect(merged[1].kind === "work_group" && merged[1].step_count).toBe(5)
    expect(merged[1].kind === "work_group" && merged[1].to_sequence).toBe(8)
  })

  it("formats compact durations accurately", () => {
    expect(formatDuration(450)).toBe("450ms")
    expect(formatDuration(5_200)).toBe("5s")
    expect(formatDuration(75_000)).toBe("1m 15s")
    expect(formatDuration(3_720_000)).toBe("1h 2m")
  })
})
