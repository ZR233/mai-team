/**
 * 单个工具调用条目 → ToolActivity 展示模型。
 *
 * 聚合三件事：结局判定（ToolOutcome 穷尽映射，替代字符串散落比较）、
 * 标题与一行摘要、以及由 tool-sections 构建的结构化分区。
 * 视图组件只消费本模块产出的模型，不做业务推导。
 */

import type { ThreadItem, ThreadToolInvocation, ThreadToolOutput } from "@/events/thread-events.generated"

import { asRecord, humanize, inlinePreview, numberValue, parseToolText, stringValue, type ToolJsonRecord } from "./tool-json"
import { formatDuration } from "./duration"
import { toolContract, toolSummary as contractSummary } from "./tool-contracts"
import { buildToolInputSections, buildToolResultSections, type ToolSection } from "./tool-sections"

/** 工具调用的终局/进行状态；分组行据此统计失败数与活跃态。 */
export type ToolOutcome = "active" | "completed" | "failed" | "denied" | "timedOut" | "interrupted"

export interface ToolArtifactView {
  id?: string
  label: string
}

export interface ToolActivity {
  id: string
  title: string
  summary: string
  outcome: ToolOutcome
  contract?: string
  icon?: string
  callIds: string[]
  parentToolCallId?: string
  duration: string | null
  exitCode?: number
  statusLabel: string
  sections: ToolSection[]
  artifacts: ToolArtifactView[]
  /** 原始 JSON 折叠区；仅在载荷是结构化 JSON 时给出。 */
  rawArguments: string | null
  rawResult: string | null
}

/** state.kind === "tool" 的 ThreadItem。 */
export type ToolCallItem = ThreadItem & { state: Extract<ThreadItem["state"], { kind: "tool" }> }

const TOOL_TITLES: Record<string, string> = {
  exec: "Run command",
  write_stdin: "Continue process",
  read_file: "Read file",
  list_files: "List files",
  search_files: "Search files",
  apply_patch: "Apply patch",
  read_session_note: "Read session note",
  search_session_note: "Search session note",
  write_session_note: "Write session note",
  apply_session_note_patch: "Update session note",
  github_api_request: "GitHub API request",
  update_todo_list: "Update working list",
}

export function buildToolActivity(item: ToolCallItem): ToolActivity {
  const tool = item.state.data
  const invocation: ThreadToolInvocation | undefined = tool?.invocation
  const state = tool?.state
  const name = stringValue(invocation?.name)
  const rawArguments = stringValue(invocation?.arguments)
  const output = state ? toolOutput(state) : undefined
  const resultText = stringValue(output?.result ?? (state && streamedOutput(state)))
  const input = parseToolText(rawArguments)
  const parsedResult = output ? parseToolText(resultText) : { value: resultText, text: resultText, structured: false }
  const args = asRecord(input.value)
  const result = asRecord(parsedResult.value)
  const adapter = toolContract(name, stringValue(invocation?.presentationContract))
  const payload = { input, output: parsedResult, args, result, cwd: invocation?.workingDirectory }
  const exitCode = numberValue(output?.exitCode) ?? (!adapter || adapter.id === "builtin.exec@3" ? numberValue(result?.exitCode ?? result?.code) : undefined)
  const outcome = state ? toolOutcome(item, !adapter || adapter.id === "builtin.exec@3" ? result : null, exitCode) : "failed"
  const reason = state?.kind === "failed" ? state.data?.failure?.message
    : state?.kind === "denied" || state?.kind === "interrupted" || state?.kind === "cancelled" ? state.data?.reason : undefined
  const malformed = !name || !state
  const details = () => {
    const sections = adapter ? adapter.sections(payload) : [
      ...buildToolInputSections(name, input), ...buildToolResultSections(name, parsedResult),
    ]
    if (reason) sections.push({ kind: "text", title: state?.kind === "denied" ? "Denied" : "Error", text: reason })
    if (malformed) sections.push({ kind: "code", title: "Original record", text: JSON.stringify(item, null, 2) })
    return sections
  }
  let sections: ToolSection[] | undefined
  return {
    id: item.id,
    title: malformed ? "Tool record" : adapter?.title ?? (Object.hasOwn(TOOL_TITLES, name) ? TOOL_TITLES[name] : humanize(name)),
    summary: adapter ? contractSummary(stringValue(invocation?.summary), adapter, payload) : inlinePreview(stringValue(invocation?.summary)) || toolSummary(name, args, result, input.text, parsedResult.text),
    contract: adapter?.id,
    icon: adapter?.icon,
    callIds: [...new Set([invocation?.toolCallId, invocation?.callId].map(stringValue).filter(Boolean))],
    parentToolCallId: stringValue(invocation?.parentToolCallId) || undefined,
    outcome,
    statusLabel: state?.kind === "awaitingApproval" ? "Waiting for tool approval" : state?.kind === "cancelling" ? "Stopping" : humanize(outcome),
    duration: outcome === "active" ? null : formatDuration(item.createdAt, item.updatedAt),
    exitCode,
    get sections() { return sections ??= details() },
    artifacts: artifactViews([...(Array.isArray(output?.outputArtifacts) ? output.outputArtifacts : []), ...(Array.isArray(output?.attachments) ? output.attachments : []), ...(Array.isArray(result?.outputArtifacts) ? result.outputArtifacts : [])]),
    rawArguments: rawArguments || null,
    rawResult: resultText || null,
  }
}

/** 失败性结局：用于分组行的失败计数与警示图标。 */
export function isFailedOutcome(outcome: ToolOutcome): boolean {
  return outcome === "failed" || outcome === "denied" || outcome === "timedOut" || outcome === "interrupted"
}

function toolOutcome(item: ToolCallItem, result: ToolJsonRecord | null, exitCode?: number): ToolOutcome {
  const state = item.state.data.state
  if (state.kind === "failed" && state.data?.failure?.kind === "timedOut") return "timedOut"
  if (result?.timedOut === true) return "timedOut"
  if (exitCode !== undefined && exitCode !== 0) return "failed"

  switch (state.kind) {
    case "queued":
    case "cancelling":
    case "started":
    case "streaming":
    case "awaitingApproval":
    case "approved":
    case "running":
      return "active"
    case "interrupted":
      return "interrupted"
    case "failed":
      return "failed"
    case "denied":
      return "denied"
    case "cancelled":
      return "interrupted"
    case "succeeded":
      return "completed"
  }
  return "failed"
}

function toolOutput(state: ToolCallItem["state"]["data"]["state"]): ThreadToolOutput | undefined {
  switch (state.kind) {
    case "succeeded":
      return state.data?.output
    case "failed":
      return state.data?.output
    case "queued":
    case "cancelling":
    case "interrupted":
    case "started":
    case "streaming":
    case "awaitingApproval":
    case "approved":
    case "running":
    case "denied":
    case "cancelled":
      return undefined
  }
}

/** 仍在流式执行的工具已观测输出；终态输出只在 `ThreadToolOutput` 里。 */
function streamedOutput(state: ToolCallItem["state"]["data"]["state"]): string | undefined {
  switch (state.kind) {
    case "running":
    case "cancelling":
      return state.data?.streamedOutput
    case "queued":
    case "interrupted":
    case "started":
    case "streaming":
    case "awaitingApproval":
    case "approved":
    case "succeeded":
    case "failed":
    case "denied":
    case "cancelled":
      return undefined
  }
}

function artifactViews(artifacts: unknown[] | undefined): ToolArtifactView[] {
  if (!Array.isArray(artifacts)) return []
  return artifacts.flatMap((artifact, index) => {
    const record = asRecord(artifact)
    if (!record) return []
    const label = stringValue(record.filename) || stringValue(record.path) || stringValue(record.name) || stringValue(record.label) || `Artifact ${index + 1}`
    const id = stringValue(record.id) || undefined
    return [{ id, label }]
  })
}

function toolSummary(
  name: string,
  args: ToolJsonRecord | null,
  result: ToolJsonRecord | null,
  argumentText: string,
  resultText: string,
): string {
  switch (name) {
    case "exec":
    case "exec_command":
      return inlinePreview(stringValue(args?.command) || stringValue(result?.message) || "Shell command")
    case "write_stdin":
      return inlinePreview(`Process ${stringValue(args?.processId) || stringValue(result?.processId) || "update"}`)
    case "read_file":
      return pathWithRange(args ?? result)
    case "list_files":
      return inlinePreview(stringValue(args?.path) || stringValue(result?.path) || "Workspace")
    case "search_files":
      return joinSummary(stringValue(args?.query) || stringValue(result?.query), stringValue(args?.path) || stringValue(result?.path))
    case "apply_patch":
      return patchPaths(args) || changedFilesSummary(result) || "Workspace changes"
    case "read_session_note":
      return lineRangeSummary(result ?? args) || "Session note"
    case "search_session_note":
      return joinSummary(stringValue(args?.query) || stringValue(result?.query), countSummary(result, "match"))
    case "write_session_note":
    case "apply_session_note_patch":
      return revisionSummary(result ?? args)
    case "github_api_request":
      return joinSummary(stringValue(args?.method) || "GET", stringValue(args?.path) || githubResultLabel(result))
    default:
      return genericSummary(args, result, argumentText, resultText)
  }
}

function genericSummary(args: ToolJsonRecord | null, result: ToolJsonRecord | null, argumentText: string, resultText: string): string {
  for (const record of [args, result]) {
    if (!record) continue
    for (const key of ["summary", "message", "path", "query", "status"]) {
      const value = stringValue(record[key])
      if (value) return inlinePreview(value)
    }
  }
  return inlinePreview(argumentText || resultText || "Tool activity")
}

function pathWithRange(record: ToolJsonRecord | null): string {
  if (!record) return "File"
  const path = stringValue(record.path) || "File"
  const range = lineRangeSummary(record)
  return range ? `${path} · ${range}` : path
}

function lineRangeSummary(record: ToolJsonRecord | null): string {
  if (!record) return ""
  const start = numberValue(record.startLine)
  const end = numberValue(record.endLine)
  if (start === undefined) return ""
  return end === undefined || end === start ? `line ${start}` : `lines ${start}–${end}`
}

function revisionSummary(record: ToolJsonRecord | null): string {
  if (!record) return "Session note"
  const revision = numberValue(record.revision ?? record.expectedRevision)
  const status = stringValue(record.status)
  return joinSummary(status, revision === undefined ? "Session note" : `revision ${revision}`)
}

function countSummary(record: ToolJsonRecord | null, noun: string): string {
  const count = numberValue(record?.count)
  return count === undefined ? "" : `${count} ${noun}${count === 1 ? "" : "es"}`
}

function patchPaths(record: ToolJsonRecord | null): string {
  const patch = stringValue(record?.input ?? record?.patch)
  if (!patch) return ""
  const paths = [...patch.matchAll(/^\*\*\* (?:Add|Update|Delete) File: (.+)$/gm)].map((match) => match[1]).filter(Boolean)
  return paths.length > 0 ? inlinePreview(paths.join(", ")) : "Workspace changes"
}

function changedFilesSummary(record: ToolJsonRecord | null): string {
  const files = Array.isArray(record?.changedFiles) ? record.changedFiles.map((file) => stringValue(file) || "file") : []
  return files.length > 0 ? inlinePreview(files.join(", ")) : ""
}

function githubResultLabel(record: ToolJsonRecord | null): string {
  return stringValue(record?.html_url) || (record?.id === undefined ? "GitHub" : `Review ${inlinePreview(stringValue(record.id))}`)
}

function joinSummary(first: string, second: string): string {
  return inlinePreview([first, second].filter(Boolean).join(" · ") || "Tool activity")
}
