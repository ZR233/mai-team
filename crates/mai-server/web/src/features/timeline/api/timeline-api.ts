import { api } from "@/api/client"

export type TimelineChannel = "user" | "commentary" | "final"
export type TimelineToolStatus = "running" | "succeeded" | "failed" | "cancelled" | "interrupted"
export type TimelineToolCategory =
  | "terminal"
  | "program"
  | "patch"
  | "search"
  | "git"
  | "note"
  | "skill"
  | "mcp"
  | "tool"

export interface WorkGroupHighlight {
  category: TimelineToolCategory
  label: string
  count: number
}

export interface TimelineMessageItem {
  kind: "message"
  key: string
  source_sequence: number
  source_position: number
  item_id: string | null
  turn_id: string | null
  committed_at: number | null
  channel: TimelineChannel
  text: string
  truncated: boolean
  detail: string | null
}

export interface TimelineWorkGroupItem {
  kind: "work_group"
  key: string
  from_sequence: number
  to_sequence: number
  turn_id: string | null
  identity_scope: string | null
  started_at: number | null
  finished_at: number | null
  duration_ms: number | null
  step_count: number
  running_count: number
  failed_count: number
  highlights: WorkGroupHighlight[]
  preview: string | null
  members_url: string
}

export interface TimelineNoticeItem {
  kind: "notice"
  key: string
  source_sequence: number
  source_position: number
  committed_at: number | null
  reason: "deferred_effect" | "context_changed"
  detail: string | null
}

export type TimelineItem = TimelineMessageItem | TimelineWorkGroupItem | TimelineNoticeItem

export interface TimelinePage {
  items: TimelineItem[]
  loaded_skills?: string[]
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

export interface WorkGroupMember {
  key: string
  call_id: string
  tool_id: string
  title: string
  category: TimelineToolCategory
  summary: string
  status: TimelineToolStatus
  parent_call_id: string | null
  exit_code: number | null
  started_at: number | null
  finished_at: number | null
  duration_ms: number | null
  detail: string | null
  children: WorkGroupMember[]
}

export interface TimelineWorkGroupPage {
  members: WorkGroupMember[]
  total_count: number
  failed_count: number
  next_cursor: number | null
}

export interface DetailField {
  label: string
  value: string
}

export interface DiffStats {
  files: number
  additions: number
  deletions: number
}

export type DetailSectionKind =
  | "markdown"
  | "code"
  | "diff"
  | "terminal"
  | "error"
  | "fields"
  | "text"

export interface DetailSection {
  id: string
  kind: DetailSectionKind
  label: string
  language: string | null
  content: string | null
  fields: DetailField[]
  stats: DiffStats | null
  truncated: boolean
  next_offset: number | null
  total_bytes: number | null
}

export interface TimelineDetail {
  title: string | null
  sections: DetailSection[]
}

export type TimelineSourceRef =
  | { kind: "thread"; threadId: string }
  | { kind: "review"; projectId: string; runId: string }

export function timelinePath(source: TimelineSourceRef) {
  if (source.kind === "thread") return `/threads/${encodeURIComponent(source.threadId)}/timeline`
  return `/projects/${encodeURIComponent(source.projectId)}/review-runs/${encodeURIComponent(source.runId)}/timeline`
}

type TimelineRead = { kind: "latest"; after?: string } | { kind: "earlier"; before: string }

const TOKEN_RE = /^[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)*$/

export async function getTimelinePage(path: string, signal: AbortSignal, read: TimelineRead) {
  const params = new URLSearchParams({ limit: "20" })
  if (read.kind === "earlier") params.set("before", read.before)
  else if (read.after !== undefined) params.set("after", read.after)
  const page = await api<TimelinePage>(`${path}?${params}`, { signal })
  if (!Number.isSafeInteger(page.durable_through) || page.durable_through < 0) {
    throw new Error("时间线水位格式无效")
  }
  if (typeof page.refresh_cursor !== "string" || page.refresh_cursor.length === 0) {
    throw new Error("时间线刷新游标无效")
  }
  if (
    page.continuation?.kind !== "end"
    && !(page.continuation?.kind === "earlier" && typeof page.continuation.before === "string" && page.continuation.before.length > 0)
  ) {
    throw new Error("时间线续页游标无效")
  }
  if (!["ready", "waiting", "unavailable"].includes(page.availability)) {
    throw new Error("时间线可用性状态无效")
  }
  if (page.consistency !== "mergeable" && page.consistency !== "reload_required") {
    throw new Error("时间线一致性状态无效")
  }
  return page
}

export function getWorkGroupPage(
  basePath: string,
  membersUrl: string,
  options: { cursor?: number; limit?: number; failuresOnly?: boolean; signal: AbortSignal },
) {
  const prefix = `${basePath}/groups/`
  if (!membersUrl.startsWith(prefix) || !TOKEN_RE.test(membersUrl.slice(prefix.length))) {
    throw new Error("无效的工作组链接")
  }
  const params = new URLSearchParams()
  if (options.cursor !== undefined && options.cursor > 0) params.set("cursor", String(options.cursor))
  if (options.limit !== undefined) params.set("limit", String(options.limit))
  if (options.failuresOnly) params.set("failures_only", "true")
  const query = params.toString()
  return api<TimelineWorkGroupPage>(query ? `${membersUrl}?${query}` : membersUrl, { signal: options.signal })
}

export function getTimelineDetail(
  basePath: string,
  detailUrl: string,
  options: { section?: string; offset?: number; signal: AbortSignal },
) {
  const prefix = `${basePath}/details/`
  if (!detailUrl.startsWith(prefix) || !TOKEN_RE.test(detailUrl.slice(prefix.length))) {
    throw new Error("无效的时间线详情链接")
  }
  const params = new URLSearchParams()
  if (options.section) params.set("section", options.section)
  if (options.offset !== undefined && options.offset > 0) params.set("offset", String(options.offset))
  const query = params.toString()
  return api<TimelineDetail>(query ? `${detailUrl}?${query}` : detailUrl, { signal: options.signal })
}
