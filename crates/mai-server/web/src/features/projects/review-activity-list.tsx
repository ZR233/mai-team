import { CheckCircle2, CircleAlert } from "lucide-react"
import { useMemo, useState } from "react"

import { Markdown } from "@/components/markdown"
import { PagePagination } from "@/components/page-pagination"
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { Badge } from "@/components/ui/badge"
import { useThreadEvents } from "@/events/use-thread-events"
import { buildTimelineEntries, TimelineProjectionView, type TimelineEntry } from "@/features/thread/timeline"

import type { ReviewActivity, ReviewConclusionView } from "./review-activity"

const ACTIVITY_PAGE_SIZE = 40

export function ReviewActivityList({ activity }: { activity: ReviewActivity }) {
  const [selectedPage, setSelectedPage] = useState<number | null>(null)
  const active = activity.status === "syncing" || activity.status === "running"
  const entries = useMemo(() => buildTimelineEntries(activity.items), [activity.items])
  const totalPages = Math.max(1, Math.ceil(entries.length / ACTIVITY_PAGE_SIZE))
  const page = Math.min(selectedPage ?? totalPages, totalPages)
  const visibleEntries = entries.slice((page - 1) * ACTIVITY_PAGE_SIZE, page * ACTIVITY_PAGE_SIZE)
  return <div className="flex flex-col gap-4">
    {active && page === totalPages && activity.threadId && activity.turnId
      ? <LiveReviewTimeline activity={activity} threadId={activity.threadId} turnId={activity.turnId} entries={visibleEntries} />
      : entries.length === 0 && !active
      ? <p className="rounded-lg border border-dashed p-4 text-sm text-muted-foreground">{activity.historyStatus === "not_started" ? "该输入已受理，但尚未启动对应 Turn 就已结束；没有生成执行历史。" : "No committed PL turn activity is available for this attempt."}</p>
      : <TimelineProjectionView entries={visibleEntries} activeTurn={active && page === totalPages ? activity.turn : undefined} />}
    {totalPages > 1 && <PagePagination page={page} totalPages={totalPages} onPageChange={(next) => setSelectedPage(next === totalPages ? null : next)} label="Review activity pages" />}
    {!active && <ReviewConclusion item={activity.conclusion} />}
  </div>
}

function LiveReviewTimeline({ threadId, turnId, activity, entries }: {
  threadId: string; turnId: string; activity: ReviewActivity; entries: TimelineEntry[]
}) {
  const { snapshot } = useThreadEvents(threadId)
  const turn = snapshot?.activeTurn?.id === turnId ? snapshot.activeTurn : undefined
  const live = snapshot?.activity?.turnId === turnId ? snapshot.activity : undefined
  return <TimelineProjectionView entries={entries} activeTurn={turn ?? (!snapshot ? activity.turn : undefined)}
    activity={live} status={turn || live ? snapshot?.thread.status : undefined} />
}

function ReviewConclusion({ item }: { item: ReviewConclusionView }) {
  if (!item.outcome && !item.error && !item.summary) return null
  const failed = item.outcome === "failed" || Boolean(item.error)
  const decision = decisionLabel(item.outcome === "review_submitted" ? item.reviewEvent : undefined, item.outcome)
  if (failed) return (
    <Alert variant="destructive" className="p-3">
      <CircleAlert />
      <AlertTitle className="flex flex-wrap items-center gap-2">Review conclusion {decision && <Badge variant="destructive">{decision}</Badge>}</AlertTitle>
      <AlertDescription>{item.error ? <p>{item.error}</p> : item.summary ? <Markdown>{item.summary}</Markdown> : null}</AlertDescription>
    </Alert>
  )

  return (
    <section aria-label="Review conclusion" className="flex flex-col gap-2 border-t pt-4">
      <div className="flex flex-wrap items-center gap-2">
        <CheckCircle2 className="size-4 text-muted-foreground" aria-hidden="true" />
        <h4 className="text-sm font-medium">Review conclusion</h4>
        {decision && <Badge variant="secondary">{decision}</Badge>}
      </div>
      {item.summary ? <Markdown>{item.summary}</Markdown> : null}
    </section>
  )
}

function decisionLabel(reviewEvent?: string, outcome?: string) {
  switch (reviewEvent) {
    case "approve": return "Approved"
    case "request_changes": return "Request changes"
    case "comment": return "Commented"
  }
  switch (outcome) {
    case "review_submitted": return "Submitted"
    case "no_eligible_pr": return "No eligible PR"
    case "failed": return "Failed"
    default: return outcome
  }
}
