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

function timelinePath(threadId: string) {
  return `/threads/${encodeURIComponent(threadId)}/timeline`
}

type TimelineRead = { kind: "latest"; after?: number } | { kind: "earlier"; before: string }

export async function getTimelinePage(threadId: string, signal: AbortSignal, read: TimelineRead) {
  const params = new URLSearchParams({ limit: "40" })
  if (read.kind === "earlier") params.set("before", read.before)
  else if (read.after !== undefined) params.set("after", String(read.after))
  const page = await api<TimelinePage>(`${timelinePath(threadId)}?${params}`, { signal })
  if (!Number.isSafeInteger(page.durable_through) || page.durable_through < 0) {
    throw new Error("Invalid timeline frontier")
  }
  if (page.continuation?.kind !== "end"
    && !(page.continuation?.kind === "earlier" && typeof page.continuation.before === "string" && page.continuation.before.length > 0)) {
    throw new Error("Invalid timeline continuation")
  }
  if (page.consistency !== "mergeable" && page.consistency !== "reload_required") {
    throw new Error("Invalid timeline consistency")
  }
  return page
}

export function getTimelineDetails(threadId: string, path: string, offset: number | null, signal: AbortSignal) {
  const prefix = `${timelinePath(threadId)}/details/`
  if (!path.startsWith(prefix) || !/^[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)*$/.test(path.slice(prefix.length))) {
    throw new Error("Invalid timeline detail link")
  }
  const suffix = offset === null ? "" : `?${new URLSearchParams({ offset: String(offset) })}`
  return api<TimelineDetails>(`${path}${suffix}`, { signal })
}
