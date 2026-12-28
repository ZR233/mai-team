import { CheckCircle2, CircleAlert, Clock3 } from "lucide-react"

import type { ReviewRunDetail } from "@/api/product-types"
import { Markdown } from "@/components/markdown"
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { Badge } from "@/components/ui/badge"

export function ReviewConclusion({ run }: { run: Pick<ReviewRunDetail, "status" | "outcome" | "review_event" | "error" | "summary"> }) {
  if (run.status === "running" || run.status === "syncing") return null
  if (!run.outcome && !run.error && !run.summary) return null
  const failed = run.outcome === "failed" || Boolean(run.error)
  const decision = decisionLabel(run.outcome === "review_submitted" ? run.review_event : undefined, run.outcome)
  if (failed) return (
    <Alert variant="destructive" className="p-3">
      <CircleAlert />
      <AlertTitle className="flex flex-wrap items-center gap-2">Review conclusion {decision && <Badge variant="destructive">{decision}</Badge>}</AlertTitle>
      <AlertDescription>{run.error ? <p>{run.error}</p> : run.summary ? <Markdown>{run.summary}</Markdown> : null}</AlertDescription>
    </Alert>
  )

  return (
    <section aria-label="Review conclusion" className="flex flex-col gap-2 border-t pt-4">
      <div className="flex flex-wrap items-center gap-2">
        {run.outcome === "ci_evidence_incomplete"
          ? <Clock3 className="size-4 text-amber-600" aria-hidden="true" />
          : <CheckCircle2 className="size-4 text-muted-foreground" aria-hidden="true" />}
        <h4 className="text-sm font-medium">Review conclusion</h4>
        {decision && <Badge variant="secondary">{decision}</Badge>}
      </div>
      {run.summary ? <Markdown>{run.summary}</Markdown> : null}
    </section>
  )
}

function decisionLabel(reviewEvent?: string | null, outcome?: string | null) {
  switch (reviewEvent) {
    case "approve": return "Approved"
    case "request_changes": return "Request changes"
    case "comment": return "Commented"
  }
  switch (outcome) {
    case "review_submitted": return "Submitted"
    case "closed_with_comment": return "Closed with comment"
    case "ci_evidence_incomplete": return "Deferred for CI"
    case "no_eligible_pr": return "No eligible PR"
    case "failed": return "Failed"
    default: return outcome
  }
}
