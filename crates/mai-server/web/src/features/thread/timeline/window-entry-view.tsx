import { Button } from "@/components/ui/button"

import { TimelineDisclosure } from "./disclosure"
import { ArchivedTimelineMessage } from "./timeline-view"
import { useTimelineRowState } from "./use-timeline-row-state"
import { WindowDetails } from "./window-details"
import { toolHasProblem, type WindowEntry } from "./window-entries"

type ToolGroup = Extract<WindowEntry, { kind: "tools" }>
type ToolNode = ToolGroup["tools"][number]
const INITIAL_STEPS = 120
const MORE_STEPS = 100

export function WindowEntryView({ threadId, entry, activeTurnId }: { threadId: string; entry: WindowEntry; activeTurnId?: string }) {
  if (entry.kind === "tools") return <WindowToolGroup threadId={threadId} entry={entry} active={entry.turnId === activeTurnId} />
  const { row } = entry
  return (
    <>
      {entry.kind === "text"
        ? <ArchivedTimelineMessage channel={entry.row.channel} text={entry.row.text} />
        : <p className="border-s-2 border-border ps-3 text-sm text-muted-foreground">
            {(entry.row.reason === "deferred_effect" ? "This part of the history was deferred." : "The conversation context changed here.")}
          </p>}
      {(row.detail || (entry.kind === "text" && entry.row.truncated)) && (
        <div className={entry.kind === "text" && entry.row.channel === "user" ? "self-end" : undefined}>
          {entry.kind === "text" && entry.row.truncated && <p className="text-xs text-muted-foreground">Preview truncated</p>}
          {row.detail && <DetailToggle threadId={threadId} path={row.detail} rowKey={row.key} format={entry.kind === "text" ? "markdown" : "plain"} />}
        </div>
      )}
    </>
  )
}

function WindowToolGroup({ threadId, entry, active }: { threadId: string; entry: ToolGroup; active: boolean }) {
  const [expanded = false, setExpanded] = useTimelineRowState<boolean>(`window-work:${entry.key}`, false)
  const [failuresOnly = false, setFailuresOnly] = useTimelineRowState<boolean>(`window-failures:${entry.key}`, false)
  const [visible = INITIAL_STEPS, setLimit] = useTimelineRowState<number>(`window-limit:${entry.key}`, INITIAL_STEPS)
  const tools = expanded ? (failuresOnly ? entry.tools.filter(toolHasProblem) : entry.tools) : []
  return (
    <div data-timeline-group className="min-w-0">
      <div className="flex min-w-0 flex-wrap items-center gap-1">
        <TimelineDisclosure open={expanded} onToggle={() => setExpanded(!expanded)}>
          <span className="min-w-0 font-medium [overflow-wrap:anywhere]">{entry.name ?? "Work steps"}</span>
          <span className="text-muted-foreground">{`${entry.count} steps`}</span>
          {entry.running && <span className="text-muted-foreground">{(active ? "running" : "Last recorded as running")}</span>}
          {entry.failed > 0 && <span className="font-medium text-destructive">{`${entry.failed} failed`}</span>}
          {!entry.running && entry.failed === 0 && <span className="text-muted-foreground">completed</span>}
        </TimelineDisclosure>
        {expanded && entry.failed > 0 && <Button variant="ghost" size="sm" aria-pressed={failuresOnly} onClick={() => setFailuresOnly(!failuresOnly)}>
          {failuresOnly ? "All steps" : "Failures only"}
        </Button>}
      </div>
      {expanded && <div className="ms-3 border-s border-border ps-2">
        {tools.length > visible && <Button variant="ghost" size="sm" onClick={() => setLimit(visible + MORE_STEPS)}>
          {`Show earlier ${tools.length - visible} steps`}
        </Button>}
        {tools.slice(-visible).map((node) => <WindowTool key={node.key} threadId={threadId} node={node} />)}
      </div>}
    </div>
  )
}

function WindowTool({ threadId, node }: { threadId: string; node: ToolNode }) {
  const { row, children, key } = node
  const [expanded = false, setExpanded] = useTimelineRowState<boolean>(`window-tool:${key}`, false)
  const label = <>
    <span className="min-w-0 font-medium [overflow-wrap:anywhere]">{row.name ?? row.call_id}</span>
    <span className={toolHasProblem(node) ? "text-destructive" : "text-muted-foreground"}> {row.status}</span>
    {children.some(toolHasProblem) && <span className="text-destructive">Nested step failed</span>}
  </>
  if (!children.length && !row.detail) return <p className="px-2 py-1 text-sm">{label}</p>
  return (
    <div>
      <TimelineDisclosure open={expanded} onToggle={() => setExpanded(!expanded)}>{label}</TimelineDisclosure>
      {expanded && <div className="ms-3 space-y-1 border-s border-border ps-2">
        {row.detail && <DetailToggle threadId={threadId} path={row.detail} rowKey={key} format="plain" />}
        {children.map((child) => <WindowTool key={child.key} threadId={threadId} node={child} />)}
      </div>}
    </div>
  )
}

function DetailToggle({ threadId, path, rowKey, format }: { threadId: string; path: string; rowKey: string; format: "markdown" | "plain" }) {
  const [open = false, setOpen] = useTimelineRowState<boolean>(`window-detail:${rowKey}`, false)
  return (
    <div className="min-w-0">
      <Button variant="ghost" size="sm" aria-expanded={open} onClick={() => setOpen(!open)}>
        {(open ? "Hide detail" : "Load detail")}
      </Button>
      {open && <WindowDetails threadId={threadId} path={path} format={format} />}
    </div>
  )
}
