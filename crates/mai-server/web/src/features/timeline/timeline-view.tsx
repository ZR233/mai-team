import { memo, useMemo } from "react"

import type {
  ThreadActivity,
  ThreadItem,
  ThreadObservation,
  ThreadSnapshot,
  ThreadStatus,
  Turn,
} from "@/events/thread-events.generated"
import { isLiveThreadStatus, observationNotice } from "@/events/thread-observation"

import { TimelineMessage } from "./timeline-message"
import { ThreadActivityRow } from "./thread-activity-row"
import { buildTimelineEntries, type TimelineEntry } from "./timeline-entries"
import { buildToolActivity } from "./tool-activity"
import { WorkGroupView, WorkMemberView } from "./work-group"

export function ThreadTimeline({ snapshot, items }: { snapshot: ThreadSnapshot | null; items: ThreadItem[] }) {
  return <TimelineEntriesView items={items} activeTurn={snapshot?.activeTurn} progress={snapshot?.runtime?.progress}
    status={snapshot?.thread.status} activity={snapshot?.activity} observation={snapshot?.observation} />
}

interface LiveProps {
  activeTurn?: Turn
  progress?: string
  status?: ThreadStatus
  activity?: ThreadActivity
  observation?: ThreadObservation
}

export function TimelineEntriesView({ items, ...live }: LiveProps & { items: ThreadItem[] }) {
  const entries = useMemo(() => buildTimelineEntries(items), [items])
  return <TimelineProjectionView entries={entries} {...live} />
}

export function TimelineProjectionView({ entries, activeTurn, progress, status, activity, observation }: LiveProps & { entries: TimelineEntry[] }) {
  const visibleCallIds = useMemo(() => {
    const ids = new Set<string>()
    for (const entry of entries) {
      if (entry.kind === "item") {
        const state = entry.item.state
        if (state?.kind === "tool") {
          if (state.data?.invocation?.toolCallId) ids.add(state.data.invocation.toolCallId)
          if (state.data?.invocation?.callId) ids.add(state.data.invocation.callId)
        }
      } else {
        const pending = [...entry.group.members]
        while (pending.length) {
          const member = pending.pop()!
          for (const id of member.tool?.callIds ?? []) ids.add(id)
          for (const child of member.children) pending.push(child)
        }
      }
    }
    return ids
  }, [entries])
  const live = Boolean(activity || activeTurn?.state.kind === "running" || (status && isLiveThreadStatus(status)))
  if (!entries.length && !live) {
    const notice = observation ? observationNotice(observation) : null
    return <p className="py-12 text-center text-sm text-muted-foreground">{notice ?? "No Thread activity yet."}</p>
  }
  return <div role="feed" aria-label="Conversation timeline" className="mx-auto flex w-full min-w-0 max-w-4xl flex-col gap-3 py-5">
    <TimelineHistory entries={entries} />
    {live && <ThreadActivityRow turn={activeTurn} progress={progress} status={status} activity={activity} visibleCallIds={visibleCallIds} />}
  </div>
}

const TimelineHistory = memo(function TimelineHistory({ entries }: { entries: TimelineEntry[] }) {
  return entries.map((entry) => entry.kind === "workGroup"
    ? <WorkGroupView key={entry.key} group={entry.group} />
    : <ThreadItemCard key={entry.key} item={entry.item} />)
})

function ThreadItemCard({ item }: { item: ThreadItem }) {
  const state = item.state
  if (state?.kind === "text" && typeof state.data?.text === "string") {
    return <TimelineMessage channel={state.data.channel} text={state.data.text} status={state.data.lifecycle?.kind} />
  }
  if (state?.kind === "contextCompaction" && state.data) {
    const { beforeTokens, afterTokens } = state.data
    return <div className="flex items-center justify-between gap-2 border-y px-2 py-1.5 text-xs text-muted-foreground">
      <span>Context compacted</span>
      {beforeTokens != null && afterTokens != null && <span className="font-mono">{beforeTokens} → {afterTokens}</span>}
    </div>
  }
  return <WorkMemberView member={{ item, tool: state?.kind === "tool" ? buildToolActivity({ ...item, state }) : undefined, children: [] }} />
}
