import { History, Loader2, RefreshCw } from "lucide-react"

import { Button } from "@/components/ui/button"

import { THREAD_READING_AXIS } from "../thread-reading-axis"
import { EarlierCursorError, type useTimelineWindow } from "./use-timeline-window"

export function WindowHistoryControls({ window, unavailable, autoLimited }: {
  window: ReturnType<typeof useTimelineWindow>
  unavailable: boolean
  autoLimited: boolean
}) {
  const loaded = window.durableThrough !== null
  return (
    <div className={THREAD_READING_AXIS}>
      {window.pending && <p role="status" className="flex items-center gap-2 py-3 text-sm text-muted-foreground">
        <Loader2 aria-hidden className="size-3.5 motion-safe:animate-spin" /> Loading conversation…
      </p>}
      {window.tailError && <div className="flex flex-wrap items-center gap-x-3 gap-y-1 py-2">
        <div role="alert" className="min-w-0 flex-1 text-sm text-destructive">
          {(unavailable ? "This conversation is no longer available." : loaded ? "Could not refresh the latest messages." : "Could not load this conversation.")}
          {!unavailable && window.tailError.message && <p className="text-xs [overflow-wrap:anywhere]">{window.tailError.message}</p>}
        </div>
        <Button variant="outline" size="sm" onClick={window.retryTail}>Retry latest</Button>
      </div>}
      {loaded && <div className="flex flex-wrap items-center gap-x-2 py-1">
        {!unavailable && window.nextBefore !== null && <Button variant="ghost" size="sm" aria-disabled={window.loadingOlder} onClick={window.loadEarlier}>
          <History data-icon="inline-start" aria-hidden="true" />
          {(window.loadingOlder ? "Loading earlier history…" : window.olderError ? "Retry earlier history" : autoLimited ? "Continue loading earlier history" : "Load earlier history")}
        </Button>}
        {!window.tailError && <Button variant="ghost" size="icon-sm" className="ms-auto text-muted-foreground"
          aria-label="Refresh latest" title="Refresh latest" onClick={window.retryTail}>
          <RefreshCw aria-hidden="true" />
        </Button>}
        {window.loadingOlder && <span className="sr-only" role="status">Loading earlier history…</span>}
        {window.olderResult && !window.olderError && <p role="status" aria-live="polite" className="w-full py-1 text-sm text-muted-foreground">
          {window.olderResult === "loaded"
            ? "Earlier history loaded."
            : "No displayable entries in this section. Continue scrolling up for earlier history."}
        </p>}
        {window.olderError && !unavailable && <p role="alert" className="w-full py-1 text-sm text-destructive [overflow-wrap:anywhere]">
          {window.olderError instanceof EarlierCursorError
            ? "Earlier history did not advance. Try again."
            : <>Could not load earlier history. {window.olderError.message}</>}
        </p>}
      </div>}
      {window.reloadSuggested && <div className="flex flex-wrap items-center gap-x-3 gap-y-1 py-2 text-sm text-muted-foreground">
        <span role="status" className="min-w-0 flex-1">Some timeline history may be missing.</span>
        <Button variant="outline" size="sm" onClick={window.resync}>Reload latest</Button>
      </div>}
    </div>
  )
}
