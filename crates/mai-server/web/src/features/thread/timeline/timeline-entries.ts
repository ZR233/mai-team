import type { ThreadItem, TimelineRole } from "@/events/thread-events.generated"

import { formatDuration } from "./duration"
import { buildToolActivity, isFailedOutcome, type ToolActivity } from "./tool-activity"

export type ReasoningItem = ThreadItem & { state: Extract<ThreadItem["state"], { kind: "thinking" }> }
export interface WorkMember {
  item: ThreadItem
  tool?: ToolActivity
  children: WorkMember[]
}

export interface WorkGroup {
  members: WorkMember[]
  count: number
  duration: string | null
  failedCount: number
  active: boolean
  reasoningActive: boolean
}

export type TimelineEntry =
  | { kind: "item"; key: string; item: ThreadItem }
  | { kind: "workGroup"; key: string; group: WorkGroup }

export function buildTimelineEntries(items: readonly ThreadItem[]): TimelineEntry[] {
  const entries: TimelineEntry[] = []
  let pending: ThreadItem[] = []
  const flush = () => {
    if (pending.length === 0) return
    entries.push({ kind: "workGroup", key: `work:${pending[0].id}`, group: workGroup(pending) })
    pending = []
  }

  for (const item of [...items].sort((a, b) => a.ordinal - b.ordinal || a.id.localeCompare(b.id))) {
    switch (timelineRole(item)) {
      case "hidden": break
      case "work": pending.push(item); break
      case "boundary":
        flush()
        entries.push({ kind: "item", key: `item:${item.id}`, item })
        break
    }
  }
  flush()
  return entries
}

function timelineRole(item: ThreadItem): TimelineRole {
  const role = item.timelineRole
  if (role === "hidden" || role === "work" || role === "boundary") return role
  switch (item.state?.kind) {
    case "agent":
    case "file":
    case "skill":
    case "thinking":
    case "tool": return "work"
    case "inference":
    case "turn": return "hidden"
    case "contextCompaction":
    case "raw":
    case "text": return "boundary"
  }
  return "boundary"
}

export function reasoningPreview(item: ReasoningItem) {
  const summary = [...(Array.isArray(item.state.data?.summary) ? item.state.data.summary : [])].reverse().find((part) => typeof part === "string" && part.trim())
  return summary?.split(/\r?\n/).reverse().find((line) => line.trim())?.trim() ?? ""
}

function workGroup(items: ThreadItem[]): WorkGroup {
  const members: WorkMember[] = items.map((item) => ({
    item,
    tool: item.state?.kind === "tool" ? buildToolActivity({ ...item, state: item.state }) : undefined,
    children: [],
  }))
  // 只关联同一组中身份唯一的 Program；跨边界、歧义或循环均保持原位。
  const parents = new Map<string, WorkMember | null>()
  for (const member of members) {
    if (member.tool?.contract !== "builtin.run_code@3") continue
    for (const id of member.tool.callIds) parents.set(id, parents.has(id) ? null : member)
  }
  const parentOf = new Map<WorkMember, WorkMember>()
  for (const member of members) {
    const id = member.tool?.parentToolCallId
    const parent = id && parents.get(id)
    if (parent && parent !== member) parentOf.set(member, parent)
  }
  const roots = members.filter((member) => {
    const parent = parentOf.get(member)
    if (!parent) return true
    const seen = new Set([member])
    for (let cursor: WorkMember | undefined = parent; cursor; cursor = parentOf.get(cursor)) {
      if (seen.has(cursor)) return true
      seen.add(cursor)
    }
    parent.children.push(member)
    return false
  })

  const reasoningActive = items.some((item) => item.state?.kind === "thinking" && item.state.data?.lifecycle?.kind === "streaming")
  const active = reasoningActive || members.some((member) => {
    const state = member.item.state
    return member.tool?.outcome === "active" || (state?.kind === "agent" && ["queued", "running"].includes(state.data?.state?.kind))
  })
  const failedCount = members.filter(({ item, tool }) => {
    if (tool) return isFailedOutcome(tool.outcome)
    const state = item.state
    return (state?.kind === "agent" && state.data?.state?.kind === "failed")
      || (state?.kind === "thinking" && state.data?.lifecycle?.kind === "failed")
  }).length
  const start = items.reduce((value, item) => Math.min(value, item.createdAt), Infinity)
  const end = items.reduce((value, item) => Math.max(value, item.updatedAt), -Infinity)
  return { members: roots, count: items.length, failedCount, active, reasoningActive, duration: active ? null : formatDuration(start, end) }
}
