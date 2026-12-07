import { useMemo, useState } from "react"
import { useStore } from "zustand"

import { ApiError } from "@/api/client"
import type { ThreadStore } from "@/events/thread-store"

import { THREAD_READING_AXIS } from "../thread-reading-axis"
import { ThreadActivityRow } from "./thread-activity-row"
import { useEarlierHistory } from "./use-earlier-history"
import { TimelineRowState } from "./use-timeline-row-state"
import { useTimelineWindow } from "./use-timeline-window"
import { useWindowEntries } from "./use-window-entries"
import { VirtualTimeline } from "./virtual-timeline"
import { WindowEntryView } from "./window-entry-view"
import { WindowHistoryControls } from "./window-history-controls"

export function WorkspaceTimeline({ threadId, store }: { threadId: string; store: ThreadStore }) {
  const window = useTimelineWindow(threadId, store)
  const rowState = useMemo(() => new Map<string, boolean | number>(), [window.viewKey])
  const snapshot = useStore(store, (state) => state.snapshot)
  const turn = snapshot?.activeTurn
  const activeTurn = turn?.state.kind === "queued" || turn?.state.kind === "running" ? turn : undefined
  const activity = activeTurn && snapshot?.activity?.turnId === activeTurn.id ? snapshot.activity : undefined
  const status = snapshot?.thread.status
  const live = Boolean(activeTurn || (status && !["idle", "closed", "faulted"].includes(status)))
  const visibleCallIds = useMemo(() => new Set(window.rows.flatMap((row) =>
    row.kind === "tool" && row.turn_id === activeTurn?.id && row.status === "running" ? [row.call_id] : [])), [window.rows, activeTurn?.id])
  const entries = useWindowEntries(window.rows)
  // 该端点的 404 同时表示 Agent 不存在或 Thread 已删除，不从错误字符串猜测原因。
  const unavailable = window.tailError instanceof ApiError && window.tailError.status === 404
  const earlier = useEarlierHistory(window, unavailable)
  const empty = !live && !window.tailError && window.durableThrough !== null && window.nextBefore === null && !window.reloadSuggested
    && <p className="py-12 text-center text-sm text-muted-foreground">No messages yet.</p>

  return (
    <section aria-label="Conversation timeline" className="flex min-h-0 min-w-0 flex-1 flex-col">
      <WindowHistoryControls window={window} unavailable={unavailable} autoLimited={earlier.limited} />
      <div role="feed" aria-label="Conversation timeline" className="flex min-h-0 min-w-0 flex-1 flex-col">
        <TimelineRowState.Provider value={rowState}>
          <VirtualTimeline key={window.viewKey} entries={entries} scrollerRef={earlier.scrollerRef} onMeasured={earlier.onMeasured}
            renderEntry={(entry) => <WindowEntryView threadId={threadId} entry={entry} activeTurnId={activeTurn?.id} />} empty={empty} />
        </TimelineRowState.Provider>
        {live && !unavailable && <div className={THREAD_READING_AXIS}>
          <ThreadActivityRow turn={activeTurn} status={status} activity={activity} visibleCallIds={visibleCallIds} />
        </div>}
      </div>
    </section>
  )
}
