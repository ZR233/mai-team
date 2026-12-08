import { useMemo, type ReactNode } from "react"

import { ApiError } from "@/api/client"

import { useEarlierHistory } from "./use-earlier-history"
import { TimelineRowState } from "./use-timeline-row-state"
import { useTimelineWindow, type SubscribeTimeline } from "./use-timeline-window"
import { useWindowEntries } from "./use-window-entries"
import { VirtualTimeline } from "./virtual-timeline"
import { TimelineDetailInvalidated } from "./window-details"
import { WindowEntryView } from "./window-entry-view"
import { WindowHistoryControls } from "./window-history-controls"
import { timelinePath, type TimelineSourceRef, type TimelineRow } from "./window-api"

export function TimelineWindow({ source, subscribe, sourceVersion, activeTurnId, activity }: {
  source: TimelineSourceRef
  subscribe?: SubscribeTimeline
  sourceVersion?: string
  activeTurnId?: string
  activity?: (rows: TimelineRow[]) => ReactNode
}) {
  const path = timelinePath(source)
  const window = useTimelineWindow(path, subscribe, sourceVersion)
  const rowState = useMemo(() => new Map<string, boolean | number>(), [window.viewKey])
  const entries = useWindowEntries(window.rows)
  // 该端点的 404 同时表示 Agent 不存在或 Thread 已删除，不从错误字符串猜测原因。
  const unavailable = window.tailError instanceof ApiError && window.tailError.status === 404
  const earlier = useEarlierHistory(window, unavailable)
  const empty = !activity && !window.tailError && window.durableThrough !== null && window.nextBefore === null && !window.reloadSuggested
    && <p className="py-12 text-center text-sm text-muted-foreground" role="status">
      {window.availability === "waiting" ? "Waiting for review input…" :
        window.availability === "unavailable" ? "No committed PL turn activity is available for this attempt." : "No messages yet."}
    </p>

  return (
    <section aria-label="Conversation timeline" className="flex min-h-0 min-w-0 flex-1 flex-col">
      <WindowHistoryControls window={window} unavailable={unavailable} autoLimited={earlier.limited} />
      <div role="feed" aria-label="Conversation timeline" className="flex min-h-0 min-w-0 flex-1 flex-col">
        <TimelineDetailInvalidated.Provider value={window.sourceInvalidated}>
          <TimelineRowState.Provider value={rowState}>
            <VirtualTimeline key={window.viewKey} entries={entries} scrollerRef={earlier.scrollerRef} onMeasured={earlier.onMeasured}
              renderEntry={(entry) => <WindowEntryView timelinePath={window.reloadSuggested ? null : path} entry={entry} activeTurnId={activeTurnId} />} empty={empty} />
          </TimelineRowState.Provider>
        </TimelineDetailInvalidated.Provider>
        {!unavailable && activity?.(window.rows)}
      </div>
    </section>
  )
}
