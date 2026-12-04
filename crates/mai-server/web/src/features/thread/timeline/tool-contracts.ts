import { asRecord, humanize, inlinePreview, stringValue, type ParsedToolText, type ToolJsonRecord } from "./tool-json"
import type { ToolSection } from "./tool-sections"

type ToolIcon = "terminal" | "program" | "file" | "search" | "git" | "note" | "tool"
interface Payload {
  input: ParsedToolText
  output: ParsedToolText
  args: ToolJsonRecord | null
  result: ToolJsonRecord | null
  cwd?: string
}

interface Adapter {
  title: string
  icon: ToolIcon
  summary(data: Payload): string
  sections(data: Payload): ToolSection[]
}

const block = (title: string, text: string): ToolSection[] => text ? [{ kind: "code", title, text }] : []
const field = (source: ToolJsonRecord | null, ...keys: string[]) => keys.map((key) => stringValue(source?.[key])).find((value) => value.trim()) ?? ""
const asPayloadText = (value: unknown): string => typeof value === "string" ? value : value === undefined ? "" : JSON.stringify(value, null, 2)
const rawSection = (title: string, value: ParsedToolText) => block(title, value.structured ? asPayloadText(value.value) : value.text)

const execution = ({ args, result, cwd }: Payload): ToolSection[] => {
  const target = asRecord(result?.execution) ?? result
  const items = [
    { label: "Domain", value: field(target, "domain") },
    { label: "Working directory", value: field(target, "cwd", "workingDirectory") || cwd || field(args, "cwd", "workingDirectory") },
  ].filter(({ value }) => value)
  return items.length ? [{ kind: "fields", title: "Execution", items }] : []
}

const command = ({ args, input }: Payload) => {
  const value = args?.command ?? args?.cmd
  if (Array.isArray(value) && value.every((part) => typeof part === "string")) return value.map((part) => JSON.stringify(part)).join(" ")
  return stringValue(value) || (!args && typeof input.value === "string" ? input.value : "")
}
const script = ({ args, input }: Payload) => field(args, "code", "script", "program") || (!args && typeof input.value === "string" ? input.value : "")
const patch = ({ args, input }: Payload) => field(args, "patch", "input", "diff") || (!args && typeof input.value === "string" ? input.value : "")

const generic: Adapter = {
  title: "Tool",
  icon: "tool",
  summary: ({ args, result, input, output }) => field(args, "summary", "path", "query") || field(result, "summary", "message") || input.text || output.text,
  sections: ({ input, output }) => [...rawSection("Arguments", input), ...rawSection("Result", output)],
}

function structuredSection(title: string, parsed: ParsedToolText): ToolSection[] {
  const record = asRecord(parsed.value)
  if (!record) return rawSection(title, parsed)
  const items = Object.entries(record).flatMap(([key, value]) =>
    typeof value === "string" && value.length < 160 && !value.includes("\\n") || typeof value === "number" || typeof value === "boolean"
      ? [{ label: humanize(key), value: String(value), key }] : [])
  if (!items.length) return rawSection(title, parsed)
  const remaining = Object.fromEntries(Object.entries(record).filter(([key]) => !items.some((item) => item.key === key)))
  return [
    { kind: "fields", title, items: items.map(({ label, value }) => ({ label, value })) },
    ...(Object.keys(remaining).length ? block(`${title} body`, asPayloadText(remaining)) : []),
  ]
}

function structured(title: string, icon: ToolIcon, labels: [string, string], summaryKeys: string[]): Adapter {
  return {
    title, icon,
    summary: ({ args, result }) => field(args, ...summaryKeys) || field(result, ...summaryKeys),
    sections: ({ input, output }) => [...structuredSection(labels[0], input), ...structuredSection(labels[1], output)],
  }
}

const registry = new Map<string, Adapter>([
  ["generic@1", generic],
  ["builtin.run_code@3", {
    title: "Run program", icon: "program",
    summary: (data) => script(data).split(/\r?\n/).find((line) => line.trim()) ?? "",
    sections: (data) => {
      const code = script(data)
      const returned = data.result && Object.hasOwn(data.result, "returnValue") ? asPayloadText(data.result.returnValue) : null
      return [...(code ? block("Lua 5.4", code) : rawSection("Arguments", data.input)),
        ...(returned !== null ? block("Return value", returned) : rawSection("Result", data.output))]
    },
  }],
  ["builtin.exec@3", {
    title: "Run command", icon: "terminal",
    summary: (data) => command(data) || field(data.result, "message"),
    sections: (data) => {
      const cmd = command(data)
      const streams = [...block("stdout", stringValue(data.result?.stdout)), ...block("stderr", stringValue(data.result?.stderr))]
      const diagnostics = block("Diagnostics", field(data.result, "diagnostic", "message", "error"))
      const knownOutput = data.result && ["stdout", "stderr", "exitCode", "code", "outputArtifacts"].some((key) => Object.hasOwn(data.result!, key))
      return [...(cmd ? block("Command", cmd) : rawSection("Arguments", data.input)), ...execution(data), ...streams, ...diagnostics,
        ...(!knownOutput && diagnostics.length === 0 ? rawSection("Output", data.output) : [])]
    },
  }],
  ["builtin.apply_patch@1", {
    title: "Apply patch", icon: "file",
    summary: (data) => /^(\*\*\* (?:Add|Update|Delete) File: |diff --git )(.+)$/m.exec(patch(data))?.[2] || field(data.result, "summary"),
    sections: (data) => {
      const source = patch(data)
      const domainHeader = /^\*\*\* Domain: ([^\r\n]+)\r?$/m.exec(source)
      const diff = source.replace(/^\*\*\* Domain: [^\r\n]+\r?\n/m, "")
      const changes = data.result?.changedFiles
      const files = Array.isArray(changes) ? changes.filter((entry): entry is string => typeof entry === "string") : []
      return [
        ...execution(data),
        ...(domainHeader && !field(asRecord(data.result?.execution) ?? data.result, "domain")
          ? [{ kind: "fields" as const, title: "Target", items: [{ label: "Requested domain", value: domainHeader[1] }] }] : []),
        ...(diff ? [{ kind: "diff" as const, title: "Patch", text: diff }] : rawSection("Arguments", data.input)),
        ...(files.length ? [{ kind: "list" as const, title: "Changed files", items: files }] : rawSection("Result", data.output)),
      ]
    },
  }],
  ["builtin.discover_tools@1", structured("Discover tools", "search", ["Query", "Tool catalog"], ["query", "name"])],
  ["builtin.task@1", structured("Manage task", "tool", ["Operation", "Task receipt"], ["op", "operation", "id"])],
  ["mcp.call@1", structured("Call MCP tool", "tool", ["MCP arguments", "MCP result"], ["name", "tool", "server"])],
  ["mai.git@1", structured("Git", "git", ["Git operation", "Git result"], ["operation", "action", "repository", "path"])],
  ["mai.github@1", structured("GitHub", "git", ["GitHub request", "GitHub response"], ["path", "operation", "action"])],
  ["mai.review@1", structured("Review", "git", ["Review operation", "Review result"], ["operation", "action", "title"])],
  ["mai.session_note@1", structured("Session note", "note", ["Note operation", "Note result"], ["operation", "query", "path"])],
  ["mai.skill@1", structured("Skill", "tool", ["Skill arguments", "Skill result"], ["name", "skill"])],
  ["mai.search@1", structured("Search", "search", ["Search query", "Search results"], ["query", "pattern"])],
])

// 仅用于契约上线之前的真实历史工具名。
const historical = new Map([
  ["run_code", "builtin.run_code@3"], ["exec", "builtin.exec@3"], ["exec_command", "builtin.exec@3"],
  ["apply_patch", "builtin.apply_patch@1"], ["discover_tools", "builtin.discover_tools@1"],
  ["task", "builtin.task@1"], ["mcp.call", "mcp.call@1"],
])

export function toolContract(name: string, contract: string) {
  const id = contract || historical.get(name)
  if (!id) return undefined
  const adapter = registry.get(id) ?? generic
  return { id: registry.has(id) ? id : "generic@1", ...adapter, title: adapter === generic ? humanize(name) : adapter.title }
}

export function toolSummary(summary: string, adapter: Adapter, payload: Payload) {
  return inlinePreview(summary) || inlinePreview(adapter.summary(payload))
}
