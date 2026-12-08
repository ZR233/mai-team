import { useCallback } from "react"
import { useStore } from "zustand"

import type { ThreadStore, ThreadStoreState } from "@/events/thread-store"
import { isLiveThreadStatus } from "@/events/thread-observation"
import { ThreadActivityRow } from "@/features/timeline/thread-activity-row"
import { TimelineWindow } from "@/features/timeline/timeline-window"

import { THREAD_READING_AXIS } from "./thread-reading-axis"

function refreshSignal(next: ThreadStoreState, previous: ThreadStoreState) {
  const before = previous.snapshot
  const after = next.snapshot
  if (!after) return false
  return !before || (next.connection === "live" && previous.connection !== "live")
    || next.archiveThrough !== previous.archiveThrough
    || next.durableCursor !== previous.durableCursor
    || before.activeTurn?.id !== after.activeTurn?.id
    || before.activeTurn?.revision !== after.activeTurn?.revision
    || before.thread.status !== after.thread.status
    || before.activity?.tools?.latestStarted?.callId !== after.activity?.tools?.latestStarted?.callId
}

export function WorkspaceTimeline({ threadId, store }: { threadId: string; store: ThreadStore }) {
  const snapshot = useStore(store, (state) => state.snapshot)
  const subscribe = useCallback((refresh: () => void) => store.subscribe((next, previous) => {
    if (refreshSignal(next, previous)) refresh()
  }), [store])
  const turn = snapshot?.activeTurn
  const activeTurn = turn?.state.kind === "queued" || turn?.state.kind === "running" ? turn : undefined
  const activity = activeTurn && snapshot?.activity?.turnId === activeTurn.id ? snapshot.activity : undefined
  const status = snapshot?.thread.status
  // 排除法会把新的 `unobserved` 当成活动轮：这里用显式实时状态集合，冷态不显示活动行。
  const live = Boolean(activeTurn || (status && isLiveThreadStatus(status)))
  return <TimelineWindow key={threadId} source={{ kind: "thread", threadId }} subscribe={subscribe} activeTurnId={activeTurn?.id}
    observation={snapshot?.observation}
    activity={live ? (rows) => {
      const visibleCallIds = new Set(rows.flatMap((row) =>
        row.kind === "tool" && row.turn_id === activeTurn?.id && row.status === "running" ? [row.call_id] : []))
      return <div className={THREAD_READING_AXIS}>
        <ThreadActivityRow turn={activeTurn} status={status} activity={activity} visibleCallIds={visibleCallIds} />
      </div>
    } : undefined} />
}
