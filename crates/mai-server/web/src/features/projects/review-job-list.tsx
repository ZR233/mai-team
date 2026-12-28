import { Clock3, ExternalLink, Eye, MoreHorizontal, RefreshCw } from "lucide-react"

import type { PullRequestReviewSummary } from "@/api/product-types"
import { StatusBadge } from "@/components/status"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuGroup, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table"

import { checkTime, formatReviewDate, pullRequestUrl, shortSha } from "./review-formatters"
import { EnvironmentWarningBadge, ReviewOutcome } from "./review-presentation"

interface ReviewListProps {
  reviews: PullRequestReviewSummary[]
  repository: string
  onDetails(review: PullRequestReviewSummary): void
  onRereview(pr: number): void
  pending: boolean
}

export function ReviewJobList(props: ReviewListProps) {
  return <>
    <ReviewTable {...props} />
    <ReviewMobileList {...props} />
  </>
}

function ReviewTable({ reviews, repository, onDetails, onRereview, pending }: ReviewListProps) {
  return <div className="hidden overflow-hidden rounded-lg border lg:block">
    <Table>
      <TableHeader><TableRow>
        <TableHead>Pull request</TableHead><TableHead>Status</TableHead><TableHead>Progress / result</TableHead>
        <TableHead>Since</TableHead><TableHead>Next action</TableHead><TableHead className="text-right">Actions</TableHead>
      </TableRow></TableHeader>
      <TableBody>{reviews.map((review) => {
        const { latest_job: job, waiting_ci: wait } = review
        return <TableRow key={review.pr} className="cursor-pointer" onClick={() => onDetails(review)}>
          <TableCell><button type="button" className="text-left" onClick={(event) => { event.stopPropagation(); onDetails(review) }}>
            <span className="block font-medium">PR #{review.pr}</span>
            <code className="text-xs text-muted-foreground">{shortSha(wait ? wait.head_sha : job.head_sha)}</code>
          </button></TableCell>
          <TableCell><ProgressBadge review={review} /></TableCell>
          <TableCell><ProgressInfo review={review} /></TableCell>
          <TableCell className="text-xs text-muted-foreground">{formatReviewDate(wait ? wait.since : job.created_at)}</TableCell>
          <TableCell className="text-xs text-muted-foreground">{wait ? checkTime(wait.next_check_at) : job.next_attempt_at ? formatReviewDate(job.next_attempt_at) : "—"}</TableCell>
          <TableCell onClick={(event) => event.stopPropagation()}><ReviewActions review={review} repository={repository} onDetails={onDetails} onRereview={onRereview} pending={pending} /></TableCell>
        </TableRow>
      })}</TableBody>
    </Table>
  </div>
}

function ReviewMobileList({ reviews, repository, onDetails, onRereview, pending }: ReviewListProps) {
  return <div className="divide-y rounded-lg border lg:hidden">{reviews.map((review) => {
    const wait = review.waiting_ci
    return <div key={review.pr} className="flex items-start gap-1 p-3">
      <button type="button" className="min-w-0 flex-1 space-y-1.5 text-left" onClick={() => onDetails(review)}>
        <span className="flex flex-wrap items-center gap-2"><span className="font-medium">PR #{review.pr}</span><ProgressBadge review={review} /></span>
        <span className="block text-xs text-muted-foreground"><code>{shortSha(wait ? wait.head_sha : review.latest_job.head_sha)}</code> · {wait ? checkTime(wait.next_check_at) : formatReviewDate(review.latest_job.created_at)}</span>
        <ProgressInfo review={review} />
      </button>
      <ReviewActions review={review} repository={repository} onDetails={onDetails} onRereview={onRereview} pending={pending} />
    </div>
  })}</div>
}

function ProgressBadge({ review }: { review: PullRequestReviewSummary }) {
  if (review.waiting_ci) return <Badge variant="outline" className="border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-300"><Clock3 />Waiting for CI</Badge>
  return <StatusBadge status={review.latest_job.status} />
}

function ProgressInfo({ review }: { review: PullRequestReviewSummary }) {
  if (review.waiting_ci) return <span className="block text-xs text-muted-foreground">{review.waiting_ci.reason === "evidence_incomplete" ? "Awaiting new CI evidence" : "Checks pending · Not queued"}</span>
  const job = review.latest_job
  return <span className="flex min-w-0 flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
    <ReviewOutcome job={job} lifecycleState={review.lifecycle_state} />
    <EnvironmentWarningBadge job={job} />
    {job.attempt_count > 0 && <span>Attempt {job.attempt_count}/{job.max_attempts}</span>}
    {job.status === "queued" && "Waiting for a slot"}
    {job.status === "preparing" && "Setting up workspace"}
    {job.status === "superseded" && "Newer commit received"}
    {job.failure && <span className="max-w-48 truncate text-destructive" title={job.failure.message}>{job.failure.message}</span>}
  </span>
}

function ReviewActions({ review, repository, onDetails, onRereview, pending }: Omit<ReviewListProps, "reviews"> & { review: PullRequestReviewSummary }) {
  const url = pullRequestUrl(repository, review.pr)
  return <div className="flex justify-end gap-1">{url && <Button asChild variant="ghost" size="icon" aria-label={`Open PR #${review.pr}`}><a href={url} target="_blank" rel="noreferrer"><ExternalLink data-icon="inline-start" /></a></Button>}<DropdownMenu><DropdownMenuTrigger asChild><Button variant="ghost" size="icon" aria-label={`Actions for PR #${review.pr}`}><MoreHorizontal data-icon="inline-start" /></Button></DropdownMenuTrigger><DropdownMenuContent align="end"><DropdownMenuGroup><DropdownMenuItem onSelect={() => onDetails(review)}><Eye /> View details</DropdownMenuItem>{review.lifecycle_state === "open" && !review.waiting_ci && <DropdownMenuItem disabled={pending} onSelect={() => onRereview(review.pr)}><RefreshCw /> Re-review</DropdownMenuItem>}</DropdownMenuGroup></DropdownMenuContent></DropdownMenu></div>
}
