import { CircleAlert } from "lucide-react"

import type { PullRequestReviewSummary, ReviewJobSummary } from "@/api/product-types"
import { Badge } from "@/components/ui/badge"

import { reviewSkipReasonLabel } from "./review-job-model"

export function ReviewOutcome({ job, lifecycleState = "open" }: { job: ReviewJobSummary; lifecycleState?: PullRequestReviewSummary["lifecycle_state"] }) {
  if (lifecycleState === "merged") return <Badge variant="secondary">Merged</Badge>
  if (lifecycleState === "closed") return <Badge variant="outline">Closed</Badge>
  const event = job.submission_receipt?.event
  if (event === "approve") return <Badge variant="secondary">Approved</Badge>
  if (event === "request_changes") return <Badge variant="destructive">Request changes</Badge>
  if (event === "comment") return <Badge variant="outline">Commented</Badge>
  if (job.status === "skipped") return <Badge variant="outline">{reviewSkipReasonLabel(job.skip_reason)}</Badge>
  return null
}

export function EnvironmentWarningBadge({ job }: { job: ReviewJobSummary }) {
  if (!job.environment_warning) return null
  return <Badge variant="outline" className="border-amber-500/60 text-amber-700 dark:text-amber-300"><CircleAlert /> Image update failed</Badge>
}
