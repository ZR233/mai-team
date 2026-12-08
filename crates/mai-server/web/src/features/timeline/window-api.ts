import { api } from "@/api/client"

interface TimelineSource {
  key: string
  source_sequence: number
  source_position: number
  item_id: string | null
  identity_scope: string | null
  turn_id: string | null
  committed_at: number | null
  detail: string | null
}

export type TimelineTextRow = TimelineSource & { kind: "text"; channel: "user" | "commentary" | "final"; text: string; truncated: boolean }
export type TimelineToolRow = TimelineSource & {
  kind: "tool"
  call_id: string
  name: string | null
  parent_call_id: string | null
  parent_known: boolean
  status: "running" | "succeeded" | "failed" | "cancelled" | "interrupted"
}
export type TimelineGapRow = TimelineSource & { kind: "gap"; reason: "deferred_effect" | "context_changed" }
export type TimelineRow = TimelineTextRow | TimelineToolRow | TimelineGapRow

export interface TimelinePage {
  rows: TimelineRow[]
  continuation: { kind: "earlier"; before: string } | { kind: "end" }
  consistency: "mergeable" | "reload_required"
  durable_through: number
  refresh_cursor: string
  availability: "ready" | "waiting" | "unavailable"
  coverage: {
    metadata_rows: number
    selected_bytes: number
    response_bytes: number
    scanned_through: number | null
    scanned_from: number | null
  }
}

interface TimelineDetails {
  rows: TimelineRow[]
  result: string | null
  next_offset: number | null
}

export type TimelineSourceRef =
  | { kind: "thread"; threadId: string }
  | { kind: "review"; projectId: string; runId: string }

export function timelinePath(source: TimelineSourceRef) {
  if (source.kind === "thread") return `/threads/${encodeURIComponent(source.threadId)}/timeline`
  return `/projects/${encodeURIComponent(source.projectId)}/review-runs/${encodeURIComponent(source.runId)}/timeline`
}

type TimelineRead = { kind: "latest"; after?: string } | { kind: "earlier"; before: string }

export async function getTimelinePage(path: string, signal: AbortSignal, read: TimelineRead) {
  const params = new URLSearchParams({ limit: "40" })
  if (read.kind === "earlier") params.set("before", read.before)
  else if (read.after !== undefined) params.set("after", read.after)
  const page = await api<TimelinePage>(`${path}?${params}`, { signal })
  if (!Number.isSafeInteger(page.durable_through) || page.durable_through < 0) {
    throw new Error("Invalid timeline frontier")
  }
  if (typeof page.refresh_cursor !== "string" || page.refresh_cursor.length === 0) {
    throw new Error("Invalid timeline refresh cursor")
  }
  if (page.continuation?.kind !== "end"
    && !(page.continuation?.kind === "earlier" && typeof page.continuation.before === "string" && page.continuation.before.length > 0)) {
    throw new Error("Invalid timeline continuation")
  }
  if (!["ready", "waiting", "unavailable"].includes(page.availability)) {
    throw new Error("Invalid timeline availability")
  }
  if (page.consistency !== "mergeable" && page.consistency !== "reload_required") {
    throw new Error("Invalid timeline consistency")
  }
  return page
}

export function getTimelineDetails(basePath: string, path: string, offset: number | null, signal: AbortSignal) {
  const prefix = `${basePath}/details/`
  if (!path.startsWith(prefix) || !/^[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)*$/.test(path.slice(prefix.length))) {
    throw new Error("Invalid timeline detail link")
  }
  const suffix = offset === null ? "" : `?${new URLSearchParams({ offset: String(offset) })}`
  return api<TimelineDetails>(`${path}${suffix}`, { signal })
}
