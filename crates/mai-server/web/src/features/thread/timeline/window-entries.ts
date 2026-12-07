import type { TimelineGapRow, TimelineRow, TimelineTextRow, TimelineToolRow } from "./window-api"

export function mergeWindowRows(current: readonly TimelineRow[], incoming: readonly TimelineRow[], source: "tail" | "older"): TimelineRow[] {
  const rows = new Map(current.map((row) => [positionKey(row), row]))
  for (const row of incoming) {
    const key = positionKey(row)
    const known = rows.get(key)
    if (!known) rows.set(key, row)
    else if (known.kind === "tool" && row.kind === "tool" && known.call_id === row.call_id) {
      rows.set(key, { ...(source === "tail" ? mergeTool(known, row) : mergeTool(row, known)), key: known.key })
    } else if (known.kind === "gap" && row.kind !== "gap") {
      rows.set(key, row)
    } else if (source === "tail" && known.kind === "text" && row.kind === "text" && (known.truncated || !row.truncated)) {
      rows.set(key, { ...row, key: known.key })
    }
  }
  return [...rows.values()].sort((a, b) => a.source_sequence - b.source_sequence || a.source_position - b.source_position)
}

function positionKey(row: TimelineRow) {
  return `${row.source_sequence}:${row.source_position}`
}

function mergeTool(older: TimelineToolRow, newer: TimelineToolRow): TimelineToolRow {
  return {
    ...newer,
    name: newer.name ?? older.name,
    turn_id: newer.turn_id ?? older.turn_id,
    parent_known: newer.parent_known || older.parent_known,
    parent_call_id: newer.parent_known ? newer.parent_call_id : older.parent_call_id,
    status: newer.status === "running" ? older.status : newer.status,
    detail: newer.detail ?? older.detail,
  }
}

interface ToolNode { key: string; row: TimelineToolRow; sourceKeys: string[]; children: ToolNode[] }
export type WindowEntry =
  | { kind: "text"; key: string; row: TimelineTextRow }
  | { kind: "gap"; key: string; row: TimelineGapRow }
  | { kind: "tools"; key: string; tools: ToolNode[]; count: number; turnId: string | null; running: boolean; name: string | null; failed: number }

function scopedCall(row: TimelineToolRow) {
  return JSON.stringify([row.identity_scope ?? row.key, row.call_id])
}

/** 工具在最早已知的源位点出现，后续状态更新并入原行；同组的父子关系不依赖 ordinal。 */
export function buildWindowEntries(rows: readonly TimelineRow[]): WindowEntry[] {
  const knownTurns = new Map<string, Set<string>>()
  for (const row of rows) {
    if (row.kind !== "tool" || row.turn_id === null) continue
    const scope = scopedCall(row)
    const turns = knownTurns.get(scope) ?? new Set<string>()
    turns.add(row.turn_id)
    knownTurns.set(scope, turns)
  }
  const callKey = (row: TimelineToolRow) => {
    const scope = scopedCall(row)
    const turns = knownTurns.get(scope)
    // 仅在同一作用域内、唯一已知归属时补未知 turn；不合并跨代或歧义观察。
    const turn = row.turn_id ?? (turns?.size === 1 ? turns.values().next().value : null)
    return JSON.stringify([scope, turn, row.turn_id === null && (turns?.size ?? 0) > 1 ? row.key : null])
  }
  const calls = new Map<string, TimelineToolRow>()
  const sourceKeys = new Map<string, string[]>()
  for (const row of rows) {
    if (row.kind !== "tool") continue
    const key = callKey(row)
    const previous = calls.get(key)
    if (previous) sourceKeys.get(previous.key)!.push(row.key)
    else sourceKeys.set(row.key, [row.key])
    calls.set(key, previous ? { ...mergeTool(previous, row), key: previous.key } : row)
  }

  const entries: WindowEntry[] = []
  let group: TimelineToolRow[] = []
  const flush = () => {
    if (!group.length) return
    entries.push({ kind: "tools", key: group[0].key, tools: nestTools(group, sourceKeys), count: group.length,
      turnId: group[0].turn_id, name: [...group].reverse().find((row) => row.status === "running" && row.name)?.name ?? group[0].name, running: group.some((row) => row.status === "running"), failed: group.filter(isProblem).length })
    group = []
  }
  for (const row of rows) {
    if (row.kind === "tool") {
      const call = calls.get(callKey(row))!
      if (call.key !== row.key) continue
      if (group.length && (call.turn_id !== group[0].turn_id || call.identity_scope !== group[0].identity_scope)) flush()
      group.push(call)
    } else {
      flush()
      if (row.kind === "gap") entries.push({ kind: "gap", key: row.key, row })
      else entries.push({ kind: "text", key: row.key, row })
    }
  }
  flush()
  return entries
}

function nestTools(rows: TimelineToolRow[], sourceKeys: Map<string, string[]>): ToolNode[] {
  const nodes = rows.map((row): ToolNode => ({ key: row.key, row, sourceKeys: sourceKeys.get(row.key)!, children: [] }))
  const unique = new Map<string, ToolNode | null>()
  for (const node of nodes) unique.set(node.row.call_id, unique.has(node.row.call_id) ? null : node)
  const parentFor = (node: ToolNode) => node.row.parent_known && node.row.parent_call_id !== null ? unique.get(node.row.parent_call_id) : undefined
  const roots: ToolNode[] = []
  for (const node of nodes) {
    const parent = parentFor(node)
    const seen = new Set([node])
    let ancestor = parent
    while (ancestor && !seen.has(ancestor)) {
      seen.add(ancestor)
      ancestor = parentFor(ancestor)
    }
    if (!parent || ancestor) roots.push(node)
    else parent.children.push(node)
  }
  return roots
}

export function toolHasProblem(node: ToolNode): boolean {
  return isProblem(node.row) || node.children.some(toolHasProblem)
}

function isProblem(row: TimelineToolRow) {
  return row.status === "failed" || row.status === "cancelled" || row.status === "interrupted"
}

/** 前插可能补出同一工具更早的观察或同一组的开头；用重叠的源键继承展示身份。 */
export function retainWindowEntryKeys(entries: WindowEntry[], previous: WindowEntry[]): WindowEntry[] {
  type Identity = { tool: string; group: string }
  const bySource = new Map<string, Identity>()
  const remember = (node: ToolNode, group: string) => {
    for (const key of node.sourceKeys) bySource.set(key, { tool: node.key, group })
    for (const child of node.children) remember(child, group)
  }
  for (const entry of previous) {
    if (entry.kind === "tools") for (const node of entry.tools) remember(node, entry.key)
  }

  const usedGroups = new Set<string>()
  const usedTools = new Set<string>()
  return entries.map((entry) => {
    if (entry.kind !== "tools") return entry
    let groupKey: string | undefined
    const retainTool = (node: ToolNode): ToolNode => {
      let key = node.key
      for (const source of node.sourceKeys) {
        const prior = bySource.get(source)
        if (!prior) continue
        if (groupKey === undefined && !usedGroups.has(prior.group)) groupKey = prior.group
        if (!usedTools.has(prior.tool)) {
          key = prior.tool
          break
        }
      }
      usedTools.add(key)
      return { ...node, key, children: node.children.map(retainTool) }
    }
    const tools = entry.tools.map(retainTool)
    const key = groupKey ?? entry.key
    usedGroups.add(key)
    return { ...entry, key, tools }
  })
}
