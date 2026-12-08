import { Wrench } from "lucide-react"

import { Tool, ToolContent, ToolHeader, ToolStatusBadge } from "@/components/ai-elements/tool"
import { Button } from "@/components/ui/button"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible"

import { TimelineMessage } from "./timeline-message"
import { useTimelineRowState } from "./use-timeline-row-state"
import { WindowDetails } from "./window-details"
import { toolHasProblem, type WindowEntry } from "./window-entries"

type ToolGroup = Extract<WindowEntry, { kind: "tools" }>
type ToolNode = ToolGroup["tools"][number]
const INITIAL_STEPS = 120
const MORE_STEPS = 100

export function WindowEntryView({ timelinePath, entry, activeTurnId }: { timelinePath: string | null; entry: WindowEntry; activeTurnId?: string }) {
  if (entry.kind === "tools") return <WindowToolGroup timelinePath={timelinePath} entry={entry} active={entry.turnId === activeTurnId} />
  const { row } = entry
  return (
    <>
      {entry.kind === "text"
        ? <TimelineMessage channel={entry.row.channel} text={entry.row.text} archived />
        : <p className="border-s-2 border-border ps-3 text-sm text-muted-foreground">
            {entry.row.reason === "deferred_effect" ? "This part of the history was deferred." : "The conversation context changed here."}
          </p>}
      {(row.detail || (entry.kind === "text" && entry.row.truncated)) && (
        <div className={entry.kind === "text" && entry.row.channel === "user" ? "w-full min-w-0 self-end text-end" : undefined}>
          {entry.kind === "text" && entry.row.truncated && <p className="text-xs text-muted-foreground">Preview truncated</p>}
          {timelinePath && row.detail && <DetailToggle timelinePath={timelinePath} path={row.detail} rowKey={row.key} format={entry.kind === "text" ? "markdown" : "plain"} />}
        </div>
      )}
    </>
  )
}

function WindowToolGroup({ timelinePath, entry, active }: { timelinePath: string | null; entry: ToolGroup; active: boolean }) {
  const [expanded = false, setExpanded] = useTimelineRowState<boolean>(`window-work:${entry.key}`, false)
  const [failuresOnly = false, setFailuresOnly] = useTimelineRowState<boolean>(`window-failures:${entry.key}`, false)
  const [visible = INITIAL_STEPS, setLimit] = useTimelineRowState<number>(`window-limit:${entry.key}`, INITIAL_STEPS)
  const tools = expanded ? (failuresOnly ? entry.tools.filter(toolHasProblem) : entry.tools) : []
  return (
    <Tool data-timeline-group open={expanded} onOpenChange={setExpanded}>
      <ToolHeader icon={Wrench}>
        <span className="font-medium">Execution activity</span>
        <span className="text-muted-foreground">{entry.count} {entry.count === 1 ? "step" : "steps"}</span>
        {entry.running && <ToolStatusBadge state="running">{active ? "Running" : "Last recorded as running"}</ToolStatusBadge>}
        {entry.failed > 0 && <ToolStatusBadge state="failed">{`${entry.failed} failed`}</ToolStatusBadge>}
        {!entry.running && entry.failed === 0 && <ToolStatusBadge state="completed">Completed</ToolStatusBadge>}
      </ToolHeader>
      <ToolContent className="ms-3 border-s ps-2">
        {expanded && <>
          {entry.failed > 0 && <Button variant="ghost" size="sm" aria-pressed={failuresOnly} onClick={() => setFailuresOnly(!failuresOnly)}>
            {failuresOnly ? "All steps" : "Failures only"}
          </Button>}
          {tools.length > visible && <Button variant="ghost" size="sm" onClick={() => setLimit(visible + MORE_STEPS)}>
            {`Show earlier ${tools.length - visible} steps`}
          </Button>}
          {tools.slice(-visible).map((node) => <WindowTool key={node.key} timelinePath={timelinePath} node={node} />)}
        </>}
      </ToolContent>
    </Tool>
  )
}

const toolStatuses = {
  running: ["running", "Running"],
  succeeded: ["completed", "Succeeded"],
  failed: ["failed", "Failed"],
  cancelled: ["failed", "Cancelled"],
  interrupted: ["failed", "Interrupted"],
} as const

function WindowTool({ timelinePath, node }: { timelinePath: string | null; node: ToolNode }) {
  const { row, children, key } = node
  const [expanded = false, setExpanded] = useTimelineRowState<boolean>(`window-tool:${key}`, false)
  const [state, status] = toolStatuses[row.status]
  const label = <>
    <span className="min-w-0 font-medium wrap-anywhere">{row.name ?? row.call_id}</span>
    <ToolStatusBadge state={state}>{status}</ToolStatusBadge>
    {children.some(toolHasProblem) && <span className="text-destructive">Nested step failed</span>}
  </>
  if (!children.length && !row.detail) return <div className="flex min-w-0 flex-wrap items-center gap-2 px-2 py-1 text-xs">{label}</div>
  return (
    <Tool open={expanded} onOpenChange={setExpanded}>
      <ToolHeader>{label}</ToolHeader>
      <ToolContent className="ms-3 space-y-1 border-s ps-2">
        {expanded && <>
          {timelinePath && row.detail && <DetailToggle timelinePath={timelinePath} path={row.detail} rowKey={key} format="plain" />}
          {children.map((child) => <WindowTool key={child.key} timelinePath={timelinePath} node={child} />)}
        </>}
      </ToolContent>
    </Tool>
  )
}

function DetailToggle({ timelinePath, path, rowKey, format }: { timelinePath: string | null; path: string; rowKey: string; format: "markdown" | "plain" }) {
  const [open = false, setOpen] = useTimelineRowState<boolean>(`window-detail:${rowKey}`, false)
  return (
    <Collapsible open={open} onOpenChange={setOpen} className="min-w-0">
      <CollapsibleTrigger asChild>
        <Button variant="ghost" size="sm">{open ? "Hide detail" : "Load detail"}</Button>
      </CollapsibleTrigger>
      <CollapsibleContent className="min-w-0 text-start">
        {open && <WindowDetails timelinePath={timelinePath} path={path} format={format} />}
      </CollapsibleContent>
    </Collapsible>
  )
}
