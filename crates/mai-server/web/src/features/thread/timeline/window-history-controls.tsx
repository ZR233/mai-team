import { History, Loader2, RefreshCw } from "lucide-react"

import { Button } from "@/components/ui/button"

import { THREAD_READING_AXIS } from "../thread-reading-axis"
import { EarlierCursorError, type useTimelineWindow } from "./use-timeline-window"
import { getTimelineHistoryCopy } from "./history-copy"

export function WindowHistoryControls({ window, unavailable, autoLimited }: {
  window: ReturnType<typeof useTimelineWindow>
  unavailable: boolean
  autoLimited: boolean
}) {
  const text = getTimelineHistoryCopy()
  const loaded = window.durableThrough !== null
  return (
    <div className={THREAD_READING_AXIS}>
      {window.pending && <p role="status" className="flex items-center gap-2 py-3 text-sm text-muted-foreground">
        <Loader2 aria-hidden className="size-3.5 motion-safe:animate-spin" /> {text.loadingHistory}
      </p>}
      {window.tailError && <div className="flex flex-wrap items-center gap-x-3 gap-y-1 py-2">
        <div role="alert" className="min-w-0 flex-1 text-sm text-destructive">
          {(unavailable ? text.unavailable : loaded ? text.refreshError : text.loadHistoryError)}
          {!unavailable && window.tailError.message && <p className="text-xs [overflow-wrap:anywhere]">{window.tailError.message}</p>}
        </div>
        <Button variant="outline" size="sm" onClick={window.retryTail}>{text.retryLatest}</Button>
      </div>}
      {loaded && <div className="flex flex-wrap items-center gap-x-2 py-1">
        {!unavailable && window.nextBefore !== null && <Button variant="ghost" size="sm" aria-disabled={window.loadingOlder} onClick={window.loadEarlier}>
          <History data-icon="inline-start" aria-hidden="true" />
          {(window.loadingOlder ? text.loadingEarlier : window.olderError ? text.retryEarlier : autoLimited ? text.continueEarlier : text.loadEarlier)}
        </Button>}
        {!window.tailError && <Button variant="ghost" size="icon-sm" className="ms-auto text-muted-foreground"
          aria-label={text.refreshLatest} title={text.refreshLatest} onClick={window.retryTail}>
          <RefreshCw aria-hidden="true" />
        </Button>}
        {window.loadingOlder && <span className="sr-only" role="status">{text.loadingEarlier}</span>}
        {window.olderResult && !window.olderError && <p role="status" aria-live="polite" className="w-full py-1 text-sm text-muted-foreground">
          {window.olderResult === "loaded"
            ? text.earlierLoaded
            : text.earlierEmpty}
        </p>}
        {window.olderError && !unavailable && <p role="alert" className="w-full py-1 text-sm text-destructive [overflow-wrap:anywhere]">
          {window.olderError instanceof EarlierCursorError
            ? text.earlierCursorError
            : <>{text.earlierError} {window.olderError.message}</>}
        </p>}
      </div>}
      {window.reloadSuggested && <div className="flex flex-wrap items-center gap-x-3 gap-y-1 py-2 text-sm text-muted-foreground">
        <span role="status" className="min-w-0 flex-1">{text.historyGap}</span>
        <Button variant="outline" size="sm" onClick={window.resync}>{text.reloadLatest}</Button>
      </div>}
    </div>
  )
}
