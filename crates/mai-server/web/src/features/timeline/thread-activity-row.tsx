import { CircleDot, CirclePause, LoaderCircle, TriangleAlert } from "lucide-react"

import type { ThreadActivity, ThreadStatus, Turn, TurnPhase } from "@/events/thread-events.generated"

import { inlinePreview } from "./tool-json"
import { CompactWorkRow, WorkDetails } from "./work-row"
import { TimelineActivityRail } from "./timeline-activity"

const labels: Record<ThreadActivity["kind"] | TurnPhase, string> = {
  preparing: "Preparing context", thinking: "Thinking", responding: "Writing response",
  planning: "Planning", runningTool: "Running tools", persisting: "Saving",
  waitingApi: "Waiting for model", awaitingApproval: "Waiting for tool approval",
  awaitingInput: "Waiting for your input", stopping: "Stopping",
}

export function ThreadActivityRow({ status, activity, turn, progress, visibleCallIds }: {
  status?: ThreadStatus; activity?: ThreadActivity; turn?: Turn; progress?: string; visibleCallIds: ReadonlySet<string>
}) {
  if (status === "closed" || status === "faulted") return null
  const phase = turn?.state.kind === "running" ? turn.state.data.phase : undefined
  // 状态与活动各有 revision，切换帧间不把上一种等待的摘要沿用到下一种。
  const matchesStatus = status === "waitingInteraction" ? activity?.kind === "awaitingInput"
    : status === "waitingTool" ? activity?.kind !== "awaitingInput"
      : status !== "idle" || Boolean(phase)
  const current = matchesStatus ? activity : undefined
  const kind = current?.kind
  const explicit = status === "waitingInteraction" ? labels.awaitingInput
    : status === "cancelling" || status === "closing" ? labels.stopping : status === "queued" ? "Queued" : undefined
  const label = explicit ?? (kind ? labels[kind] : phase ? labels[phase] : status === "running" ? labels.thinking : status === "waitingTool" ? labels.runningTool : undefined)
  if (!label) return null
  const paused = label === labels.awaitingInput || label === labels.awaitingApproval
  const activeTools = kind === "runningTool" || kind === "awaitingApproval" ? (current?.tools?.active ?? []) : []
  const unmatched = activeTools.filter((entry) => entry.state !== "finished" && !visibleCallIds.has(entry.callId))
  const tool = unmatched[0]
  const summary = !explicit || paused ? inlinePreview(tool?.summary || current?.summary || (!paused ? progress : "") || "") : ""
  return <TimelineActivityRail>
    <div role="status" data-thread-activity>
      <CompactWorkRow icon={paused ? CirclePause : label === labels.stopping ? TriangleAlert : tool ? CircleDot : LoaderCircle}
        label={label} summary={summary.toLowerCase() !== label.toLowerCase() ? summary : ""} active={!paused}
        details={unmatched.length > 1 ? () => <WorkDetails>
          {unmatched.map((entry) => <CompactWorkRow key={entry.callId}
            icon={entry.state === "awaitingApproval" ? CirclePause : CircleDot} label={entry.name}
            summary={entry.summary} active={entry.state === "running" || entry.state === "cancelling"}
            status={entry.state === "awaitingApproval" ? labels.awaitingApproval : entry.state === "cancelling" ? labels.stopping : undefined} />)}
        </WorkDetails> : undefined} />
    </div>
  </TimelineActivityRail>
}
