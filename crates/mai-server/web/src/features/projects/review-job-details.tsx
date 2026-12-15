import { useInfiniteQuery, useQuery, type UseQueryResult } from "@tanstack/react-query"
import { ChevronDown, CircleAlert, ExternalLink, RefreshCw } from "lucide-react"
import { useEffect, useState } from "react"

import type { PullRequestReviewHistoryItem, PullRequestReviewHistoryPage, PullRequestReviewSummary, ReviewInferenceBilling, ReviewJobDetail, ReviewRunSummary } from "@/api/product-types"
import { projectPullRequestReviewHistoryQuery, projectReviewJobQuery, projectReviewRunBillingQuery, projectReviewRunQuery } from "@/api/queries"
import { PagePagination } from "@/components/page-pagination"
import { ErrorState, LoadingState } from "@/components/page-state"
import { StatusBadge } from "@/components/status"
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { Button } from "@/components/ui/button"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible"
import { Drawer, DrawerContent, DrawerFooter, DrawerHeader, DrawerTitle } from "@/components/ui/drawer"
import { Field, FieldLabel } from "@/components/ui/field"
import { ScrollArea } from "@/components/ui/scroll-area"
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select"
import { Sheet, SheetContent, SheetFooter, SheetHeader, SheetTitle } from "@/components/ui/sheet"
import { useIsMobile } from "@/hooks/use-mobile"
import { cn } from "@/lib/utils"

import { ReviewCiDetails } from "./review-ci-details"
import { ReviewConclusion } from "./review-conclusion"
import { ReviewTimeline } from "./review-timeline"
import { formatReviewDate, formatReviewDuration, pullRequestUrl, shortSha } from "./review-formatters"
import { latestReviewAttempt, projectReviewUsage, reviewJobIsActive, reviewSkipReasonLabel } from "./review-job-model"
import { EnvironmentWarningBadge, ReviewOutcome } from "./review-presentation"
import { ReviewAttemptUsage, ReviewUsageSummary } from "./review-usage-summary"

const HISTORY_PAGE_SIZE = 20

interface ReviewJobDetailsProps {
  projectId: string
  repository: string
  review: PullRequestReviewSummary | null
  onClose(): void
  onRereview(pr: number): void
  pending: boolean
}

export function ReviewJobDetails({ projectId, repository, review, onClose, onRereview, pending }: ReviewJobDetailsProps) {
  const mobile = useIsMobile()
  const [historyPage, setHistoryPage] = useState(1)
  const [selectedJobId, setSelectedJobId] = useState<string | null>(null)
  const history = useQuery(projectPullRequestReviewHistoryQuery(projectId, review?.history_count ? review.pr : 0, historyPage, HISTORY_PAGE_SIZE))
  const selectedItem = history.data?.items.find((item) => item.job.id === selectedJobId) ?? null
  const detail = useQuery(projectReviewJobQuery(projectId, selectedItem && selectedItem.job.attempt_count > 0 ? selectedItem.job.id : null))

  useEffect(() => {
    setHistoryPage(1)
    setSelectedJobId(null)
  }, [review?.pr])
  useEffect(() => {
    const items = history.data?.items
    const first = items?.[0]
    if (!first) {
      setSelectedJobId(null)
      return
    }
    if (!items.some((item) => item.job.id === selectedJobId)) setSelectedJobId(first.job.id)
  }, [history.data, selectedJobId])

  const selectHistoryPage = (page: number) => {
    setSelectedJobId(null)
    setHistoryPage(page)
  }
  const lifecycleState = review?.lifecycle_state ?? "open"
  const reviewable = lifecycleState === "open"
  const lifecycleDescription = lifecycleState === "merged"
    ? "This PR is merged. Retained Review history remains unchanged."
    : "This PR is currently closed. Retained Review history remains unchanged."
  const content = <>
    {review?.waiting_ci && <ReviewCiDetails projectId={projectId} repository={repository} pr={review.pr} wait={review.waiting_ci} />}
    {review?.waiting_ci && review.history_count > 0 && <h3 className="mb-3 text-sm font-medium">Earlier review records</h3>}
    {!reviewable && <Alert className="mx-0 mb-4"><CircleAlert /><AlertTitle>Pull request {lifecycleState}</AlertTitle><AlertDescription>{lifecycleDescription}</AlertDescription></Alert>}{review?.history_count ? <ReviewDetailsContent
    projectId={projectId}
    history={history}
    historyPage={historyPage}
    selectedItem={selectedItem}
    selectedJobId={selectedJobId}
    onSelectJob={setSelectedJobId}
    onSelectHistoryPage={selectHistoryPage}
    detail={detail.data}
    detailLoading={detail.isLoading}
    detailError={detail.error}
    retryDetail={() => void detail.refetch()}
  /> : null}</>
  const actions = <ReviewDetailActions pr={review?.pr} repository={repository} reviewable={reviewable && !review?.waiting_ci} onRereview={onRereview} pending={pending} />
  if (mobile) return <Drawer open={Boolean(review)} onOpenChange={(open: boolean) => { if (!open) onClose() }}><DrawerContent aria-describedby={undefined} className="max-h-[92svh]! overflow-hidden"><DrawerHeader className="shrink-0"><DrawerTitle>Pull request review · PR #{review?.pr ?? "—"}</DrawerTitle></DrawerHeader><ScrollArea className="min-h-0 min-w-0 max-w-full flex-1 overflow-hidden px-4 [&_[data-slot=scroll-area-viewport]>div]:!block">{content}</ScrollArea><DrawerFooter className="shrink-0 border-t bg-background">{actions}</DrawerFooter></DrawerContent></Drawer>
  return <Sheet open={Boolean(review)} onOpenChange={(open: boolean) => { if (!open) onClose() }}><SheetContent aria-describedby={undefined} className="w-full! sm:max-w-2xl!"><SheetHeader><SheetTitle>Pull request review · PR #{review?.pr ?? "—"}</SheetTitle></SheetHeader><ScrollArea className="min-h-0 min-w-0 max-w-full flex-1 overflow-hidden px-4 [&_[data-slot=scroll-area-viewport]>div]:!block">{content}</ScrollArea><SheetFooter>{actions}</SheetFooter></SheetContent></Sheet>
}

interface ReviewDetailsContentProps {
  projectId: string
  history: UseQueryResult<PullRequestReviewHistoryPage, Error>
  historyPage: number
  selectedItem: PullRequestReviewHistoryItem | null
  selectedJobId: string | null
  onSelectJob(jobId: string): void
  onSelectHistoryPage(page: number): void
  detail?: ReviewJobDetail
  detailLoading: boolean
  detailError: unknown
  retryDetail(): void
}

function ReviewDetailsContent({ projectId, history, historyPage, selectedItem, selectedJobId, onSelectJob, onSelectHistoryPage, detail, detailLoading, detailError, retryDetail }: ReviewDetailsContentProps) {
  if (history.isLoading) return <LoadingState rows={5} />
  if (history.error) return <ErrorState error={history.error} retry={() => void history.refetch()} />
  if (!history.data?.items.length) return <p className="rounded-lg border p-4 text-sm text-muted-foreground">No retained review history.</p>
  return <div className="flex min-w-0 flex-col gap-4 pb-4">
    <Field>
      <FieldLabel htmlFor="review-history">Review history</FieldLabel>
      <Select value={selectedJobId ?? ""} onValueChange={onSelectJob}>
        <SelectTrigger id="review-history" className="w-full"><SelectValue placeholder="Select a review record" /></SelectTrigger>
        <SelectContent><SelectGroup>{history.data.items.map((item) => <SelectItem key={item.job.id} value={item.job.id}>{historyLabel(item)}</SelectItem>)}</SelectGroup></SelectContent>
      </Select>
      <PagePagination page={historyPage} totalPages={history.data.total_pages} onPageChange={onSelectHistoryPage} disabled={history.isFetching} label="Review history pages" />
    </Field>
    {selectedItem && <ReviewRecordContent
      key={selectedItem.job.id}
      projectId={projectId}
      item={selectedItem}
      detail={detail}
      detailLoading={detailLoading}
      detailError={detailError}
      retryDetail={retryDetail}
    />}
  </div>
}

function historyLabel(item: PullRequestReviewHistoryItem) {
  const attempts = `${item.job.attempt_count} ${item.job.attempt_count === 1 ? "attempt" : "attempts"}`
  return `${formatReviewDate(item.job.created_at)} · ${shortSha(item.job.head_sha)} · ${item.job.status} · ${attempts}`
}

function ReviewRecordContent({ projectId, item, detail, detailLoading, detailError, retryDetail }: { projectId: string; item: PullRequestReviewHistoryItem; detail?: ReviewJobDetail; detailLoading: boolean; detailError: unknown; retryDetail(): void }) {
  const [metadataOpen, setMetadataOpen] = useState(false)
  // 详情和历史来自独立缓存；已交付的 GitHub 回执不随其中一份缺字段而消失。
  const latest = detail && detail.updated_at >= item.job.updated_at ? detail : item.job
  const job = { ...latest, submission_receipt: latest.submission_receipt ?? item.job.submission_receipt ?? detail?.submission_receipt }
  const attempted = job.attempt_count > 0
  const attemptsMissing = Boolean(attempted && detail && (detail.attempts?.length ?? 0) === 0)
  const reviewStartedAt = detail?.attempts?.[0]?.started_at
  const usage = projectReviewUsage(detail?.attempts ?? [])
  return <div className="flex flex-col gap-4">
    <div className="flex flex-wrap items-center gap-2"><StatusBadge status={job.status} /><ReviewOutcome job={job} /><EnvironmentWarningBadge job={job} /></div>
    <dl className="grid grid-cols-2 gap-px overflow-hidden rounded-lg border bg-border sm:grid-cols-4"><Metric label="Attempts" value={`${job.attempt_count}/${job.max_attempts}`} /><Metric label="Created" value={formatReviewDate(job.created_at)} /><Metric label="Duration" value={reviewStartedAt ? formatReviewDuration(reviewStartedAt, job.finished_at) : "—"} /><Metric label="Next attempt" value={job.next_attempt_at ? formatReviewDate(job.next_attempt_at) : "—"} /></dl>
    {attempted && !attemptsMissing && <ReviewUsageSummary usage={usage.total} active={reviewJobIsActive(job)} />}
    {!attempted && !reviewJobIsActive(job) && <Alert><CircleAlert /><AlertTitle>此记录未启动 Agent 会话</AlertTitle><AlertDescription>{job.skip_reason ? reviewSkipReasonLabel(job.skip_reason) : job.reason || "The review ended before an execution attempt was created."}</AlertDescription></Alert>}
    {attemptsMissing && <Alert variant="destructive"><CircleAlert /><AlertTitle>Review history is incomplete</AlertTitle><AlertDescription>This Job recorded {job.attempt_count} {job.attempt_count === 1 ? "attempt" : "attempts"}, but no retained Attempt data was found.</AlertDescription></Alert>}
    {job.failure && <Alert variant="destructive"><CircleAlert /><AlertTitle>{job.status === "retry_waiting" ? "Attempt failed; retry pending" : "Review failed"}</AlertTitle><AlertDescription><span className="block">{job.failure.message}</span><span className="mt-1 block text-xs opacity-80">{job.failure.category}{job.failure.code ? ` · ${job.failure.code}` : ""}{job.failure.http_status ? ` · HTTP ${job.failure.http_status}` : ""}</span></AlertDescription></Alert>}
    {job.environment_warning && <Alert className="border-amber-500/50 bg-amber-500/5 text-amber-950 dark:text-amber-100"><CircleAlert /><AlertTitle>Latest image refresh failed</AlertTitle><AlertDescription><span className="block">{job.environment_warning.message}</span><span className="mt-1 block text-xs opacity-80">{job.environment_warning.image} · cached {shortSha(job.environment_warning.cached_image_id)} · {formatReviewDate(job.environment_warning.observed_at)}</span></AlertDescription></Alert>}
    {job.submission_intent && !job.submission_receipt && <section className="rounded-lg border bg-muted/35 p-3"><h3 className="text-sm font-medium">GitHub submission pending</h3><p className="mt-1 text-xs text-muted-foreground">{job.submission_intent.event.replaceAll("_", " ")} · {shortSha(job.submission_intent.head_sha)} · {job.submission_intent.comment_count} inline comments</p></section>}
    {job.submission_receipt && <section className="rounded-lg border bg-muted/35 p-3"><div className="flex items-center justify-between gap-3"><div><h3 className="text-sm font-medium">GitHub receipt</h3><p className="text-xs text-muted-foreground">Review #{job.submission_receipt.github_review_id} · {formatReviewDate(job.submission_receipt.submitted_at)}</p></div>{job.submission_receipt.html_url && <Button asChild variant="outline" size="sm"><a href={job.submission_receipt.html_url} target="_blank" rel="noreferrer"><ExternalLink data-icon="inline-start" /> Open</a></Button>}</div></section>}
    {attempted && (detailLoading ? <LoadingState rows={4} /> : detailError ? <ErrorState error={detailError} retry={retryDetail} /> : detail && !attemptsMissing ? <Attempts projectId={projectId} attempts={detail.attempts} usageByAttemptId={usage.attempts} /> : null)}
    <Collapsible open={metadataOpen} onOpenChange={setMetadataOpen} className="rounded-lg border"><CollapsibleTrigger asChild><Button variant="ghost" className="w-full justify-between rounded-lg px-3" aria-label={`${metadataOpen ? "Hide" : "Show"} technical details`}>Technical details<ChevronDown className={cn("size-4 transition-transform motion-reduce:transition-none", metadataOpen && "rotate-180")} /></Button></CollapsibleTrigger><CollapsibleContent className="border-t"><dl className="divide-y"><DetailRow label="Job" value={job.id} mono /><DetailRow label="Head SHA" value={job.head_sha} mono /><DetailRow label="Reviewer" value={job.reviewer_agent_id || "—"} mono /><DetailRow label="Source" value={job.source} /></dl></CollapsibleContent></Collapsible>
  </div>
}

function Attempts({ projectId, attempts, usageByAttemptId }: { projectId: string; attempts: ReviewRunSummary[]; usageByAttemptId: Record<string, NonNullable<ReviewRunSummary["usage"]>> }) {
  const [selected, setSelected] = useState<ReviewRunSummary | null>(() => latestReviewAttempt(attempts))
  const selectedAttempt = attempts.find((attempt) => attempt.id === selected?.id) ?? latestReviewAttempt(attempts)
  return (
    <section className="flex flex-col gap-4">
      <h3 className="text-sm font-medium">Attempts</h3>
      {attempts.length === 0
        ? <p className="rounded-lg border p-3 text-sm text-muted-foreground">No attempt has started yet.</p>
        : <div className="flex flex-wrap gap-2" role="group" aria-label="Review attempts">
            {attempts.map((attempt) => (
              <button
                key={attempt.id}
                type="button"
                aria-pressed={selectedAttempt?.id === attempt.id}
                className={cn(
                  "flex min-h-9 min-w-0 items-center gap-2 rounded-lg border px-3 py-2 text-left transition-colors hover:bg-muted/45",
                  selectedAttempt?.id === attempt.id && "border-foreground/20 bg-muted/60",
                )}
                onClick={() => setSelected(attempt)}
              >
                <span className="flex min-w-0 flex-col gap-0.5">
                  <span className="text-xs font-medium">Attempt {attempt.attempt_index || 1}</span>
                  <span className="text-[11px] tabular-nums text-muted-foreground">{formatReviewDuration(attempt.started_at, attempt.finished_at)}</span>
                  <ReviewAttemptUsage usage={usageByAttemptId[attempt.id]} />
                  {attempt.error && <span className="max-w-48 truncate text-xs text-destructive">{attempt.error}</span>}
                </span>
                <StatusBadge status={attempt.status} />
              </button>
            ))}
          </div>}
      <ReviewAttemptActivity key={selectedAttempt?.id} projectId={projectId} attempt={selectedAttempt} />
    </section>
  )
}

function ReviewAttemptActivity({ projectId, attempt }: { projectId: string; attempt: ReviewRunSummary | null }) {
  const detail = useQuery(projectReviewRunQuery(projectId, attempt?.id))
  const reviewerId = detail.data?.reviewer_agent_id ?? attempt?.reviewer_agent_id
  const inputId = detail.data?.input_id ?? attempt?.input_id
  const storedTurnId = detail.data?.turn_id ?? attempt?.turn_id
  // 旧归档可能把 input_id 保存在 turn_id；仅有该旧值时让计费端点按 run 解析。
  const resolvedTurnId = inputId ? storedTurnId : undefined
  const billingEnabled = Boolean(reviewerId && (inputId || storedTurnId || resolvedTurnId))
  const billing = useInfiniteQuery(projectReviewRunBillingQuery(projectId, {
    runId: attempt?.id,
    enabled: billingEnabled,
    active: ["running", "syncing"].includes(detail.data?.status ?? attempt?.status ?? ""),
  }))
  if (!attempt) return null
  if (detail.isLoading) return <LoadingState rows={3} />
  if (detail.error) return <ErrorState error={detail.error} retry={() => void detail.refetch()} />
  const billingRecords = billing.data?.pages.flatMap((page) => page.records.filter((record) => !resolvedTurnId || record.turnId === resolvedTurnId)) ?? []
  return <section aria-label="Attempt activity" className="flex flex-col gap-4 border-t pt-4">
    <h4 className="text-sm font-medium">Attempt activity</h4>
    {detail.data && <>
      {detail.data.history_status === "unavailable"
        ? <p className="text-sm text-muted-foreground">会话历史不可用。审查结果和提交状态以任务记录为准。</p>
        : detail.data.history_status === "not_started"
        ? <p className="text-sm text-muted-foreground">该输入已受理，但尚未启动对应 Turn 就已结束；没有生成执行历史。</p>
        : <ReviewTimeline projectId={projectId} run={detail.data} />}
      <ReviewConclusion run={detail.data} />
    </>}
    {billingEnabled && <ReviewBillingDetails billing={billingRecords} loading={billing.isLoading} error={billing.error}
      hasNext={Boolean(billing.hasNextPage)} loadNext={() => void billing.fetchNextPage()} loadingNext={billing.isFetchingNextPage} />}
  </section>
}

function ReviewBillingDetails({ billing, loading, error, hasNext, loadNext, loadingNext }: { billing: ReviewInferenceBilling[]; loading: boolean; error: Error | null; hasNext: boolean; loadNext(): void; loadingNext: boolean }) {
  if (!billing.length && !loading && !error && !hasNext) return null
  return <section aria-label="Model call diagnostics" className="rounded-lg border bg-muted/20 p-3"><div className="flex items-center justify-between gap-3"><h4 className="text-sm font-medium">Model call diagnostics</h4>{hasNext && <Button type="button" variant="outline" size="sm" onClick={loadNext} disabled={loadingNext}>{loadingNext ? "Loading…" : "Load older"}</Button>}</div>
    <ModelTiming records={billing} partial={hasNext} />
    {loading && <p className="mt-3 text-xs text-muted-foreground">Loading model calls…</p>}{error && <p className="mt-3 text-xs text-destructive">Unable to load model call diagnostics: {error.message}</p>}{billing.length > 0 && <div className="mt-3 flex flex-col gap-2">{billing.map((record) => <BillingRow key={`${record.effectSequence}-${record.attemptId}`} record={record} />)}</div>}</section>
}

function ModelTiming({ records, partial }: { records: ReviewInferenceBilling[]; partial: boolean }) {
  const timings = records.flatMap(({ billing }) => billing.timing ? [billing.timing] : [])
  if (!timings.length) return null
  function sum(field: "ttftMillis" | "decodeMillis" | "totalMillis") {
    if (timings.some((value) => value[field] == null)) return "—"
    return (timings.reduce((total, value) => total + (value[field] ?? 0), 0) / 1000).toFixed(1) + " s"
  }
  return <div className="mt-3">
    <p className="text-xs text-muted-foreground">{partial ? "已加载记录" : "本轮记录"}中 {timings.length} / {records.length} 次模型调用有计时，按调用累计</p>
    <dl className="mt-2 grid grid-cols-3 gap-px overflow-hidden rounded-md bg-border">
      <Metric label="模型响应" value={sum("totalMillis")} />
      <Metric label="等待首字" value={sum("ttftMillis")} />
      <Metric label="生成内容" value={sum("decodeMillis")} />
    </dl>
  </div>
}

function BillingRow({ record }: { record: ReviewInferenceBilling }) {
  const usage = record.billing.accounting.usage
  const input = usage.inputTokens
  const cached = usage.cacheReadTokens
  const miss = input != null && cached != null ? Math.max(0, input - cached) : null
  const cacheLabel = input != null && input > 0 && cached != null ? `${new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 }).format(cached / input * 100)}% cache` : "cache —"
  return <div className="rounded-md border bg-background px-3 py-2 text-xs"><div className="flex flex-wrap items-center justify-between gap-2"><span className="font-medium">{record.billing.provider} · {record.billing.model}</span><span className="text-muted-foreground">{record.status} · {cacheLabel}</span></div><dl className="mt-1 grid grid-cols-2 gap-x-4 gap-y-1 text-muted-foreground sm:grid-cols-4"><span><dt className="inline">Input </dt><dd className="inline font-medium text-foreground">{formatBillingNumber(input)}</dd></span><span><dt className="inline">Cached </dt><dd className="inline font-medium text-foreground">{formatBillingNumber(cached)}</dd></span><span><dt className="inline">Miss </dt><dd className="inline font-medium text-foreground">{formatBillingNumber(miss)}</dd></span><span><dt className="inline">Generation </dt><dd className="inline font-medium text-foreground">{record.billing.promptGeneration ?? "—"}</dd></span></dl>{(record.billing.promptCachePolicy || record.billing.prefixChangedReason) && <p className="mt-1 text-muted-foreground">{record.billing.promptCachePolicy ? `Policy: ${record.billing.promptCachePolicy}` : ""}{record.billing.prefixChangedReason ? ` · Prefix: ${record.billing.prefixChangedReason}` : ""}</p>}</div>
}

function formatBillingNumber(value: number | null | undefined) {
  return value == null ? "—" : new Intl.NumberFormat().format(value)
}

function ReviewDetailActions({ pr, repository, reviewable, onRereview, pending }: { pr?: number; repository: string; reviewable: boolean; onRereview(pr: number): void; pending: boolean }) {
  const url = pullRequestUrl(repository, pr)
  return <div className={cn("grid gap-2", reviewable && "grid-cols-2")}>{url ? <Button asChild variant="outline"><a href={url} target="_blank" rel="noreferrer"><ExternalLink data-icon="inline-start" /> Open pull request</a></Button> : <Button variant="outline" disabled>Open pull request</Button>}{reviewable && <Button disabled={!pr || pending} onClick={() => { if (pr) onRereview(pr) }}><RefreshCw data-icon="inline-start" /> Re-review</Button>}</div>
}

function DetailRow({ label, value, mono = false }: { label: string; value: string; mono?: boolean }) {
  return <div className="grid gap-1 px-3 py-2.5 sm:grid-cols-[7rem_1fr]"><dt className="text-xs text-muted-foreground">{label}</dt><dd className={mono ? "break-all font-mono text-xs" : "text-sm"}>{value}</dd></div>
}

function Metric({ label, value }: { label: string; value: string }) {
  return <div className="min-w-0 bg-card p-3"><dt className="text-[11px] text-muted-foreground">{label}</dt><dd className="mt-1 break-words text-sm font-medium tabular-nums">{value}</dd></div>
}
