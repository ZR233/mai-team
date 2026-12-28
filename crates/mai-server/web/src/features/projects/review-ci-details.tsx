import { useQuery } from "@tanstack/react-query"
import { Clock3, ExternalLink } from "lucide-react"

import { api } from "@/api/client"
import type { ReviewCiWait } from "@/api/product-types"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"

import { checkTime, formatReviewDate, shortSha } from "./review-formatters"

interface PendingCheck {
  name: string
  status: string
}

export function ReviewCiDetails({ projectId, repository, pr, wait }: {
  projectId: string
  repository: string
  pr: number
  wait: ReviewCiWait
}) {
  const checks = useQuery({
    queryKey: ["projects", projectId, "pending-checks", pr, wait.head_sha],
    queryFn: () => api<PendingCheck[]>(`/projects/${projectId}/pull-request-reviews/${pr}/checks/${wait.head_sha}`),
    refetchInterval: 60_000,
    staleTime: 30_000,
    retry: false,
  })
  return <section aria-label="Pending checks" className="mb-5 space-y-3 rounded-lg border p-4 text-sm">
    <h3 className="flex items-center gap-2 font-medium"><Clock3 className="size-4 text-amber-600" /> Waiting for CI · <code>{shortSha(wait.head_sha)}</code></h3>
    <p className="text-xs text-muted-foreground">Waiting since {formatReviewDate(wait.since)} · {checkTime(wait.next_check_at)}</p>
    {wait.reason === "evidence_incomplete"
      ? <p>The last review lacked CI evidence. A new check result for this commit will trigger another review once checks finish.</p>
      : <p>Review eligibility is checked again when CI finishes. No review slot is reserved.</p>}
    {checks.isLoading && <p role="status">Loading checks…</p>}
    {checks.error && <div>Could not load checks. <Button size="sm" variant="outline" onClick={() => void checks.refetch()}>Retry</Button></div>}
    {checks.data && (checks.data.length ? <>
      <h4 className="font-medium">{checks.data.length} pending {checks.data.length === 1 ? "check" : "checks"}</h4>
      <ul className="max-h-64 divide-y overflow-auto">{checks.data.map((check, index) =>
        <li key={index} className="flex items-start justify-between gap-2 py-2 text-xs">
          <span className="min-w-0 wrap-anywhere">{check.name || "Unnamed check"}</span>
          <Badge variant="secondary" className="capitalize">{check.status.replaceAll("_", " ")}</Badge>
        </li>)}</ul>
    </> : wait.reason === "checks_pending" && <p>Checks finished or the commit changed. Awaiting queue refresh.</p>)}
    {repository && <a className="inline-flex items-center gap-1 text-xs underline underline-offset-4" href={`https://github.com/${repository}/pull/${pr}/checks?sha=${wait.head_sha}`} target="_blank" rel="noreferrer">View checks on GitHub <ExternalLink className="size-3" /></a>}
  </section>
}
