import { useQuery } from "@tanstack/react-query"
import { AlertCircle, Check, Copy } from "lucide-react"
import { useContext, useEffect, useState } from "react"

import { ApiError } from "@/api/client"
import { CodeOutput } from "@/components/code-output"
import { Markdown } from "@/components/markdown"
import { Button } from "@/components/ui/button"
import { Spinner } from "@/components/ui/spinner"

import { getTimelineDetail, type DetailSection } from "../api/timeline-api"
import { TimelineSourceInvalidated } from "../hooks/use-timeline-row-state"
import { formatBytes } from "../lib/merge-items"
import { UnifiedDiffView } from "./unified-diff"

interface DetailPanelProps {
  timelinePath: string | null
  detailUrl: string
}

/** L3 结构化详情面板：按语义分区展示，并支持单分区 32 KiB 窗口按需续读。 */
export function DetailPanel({ timelinePath, detailUrl }: DetailPanelProps) {
  if (!timelinePath) return null
  return <LoadedDetailPanel timelinePath={timelinePath} detailUrl={detailUrl} />
}

function LoadedDetailPanel({ timelinePath, detailUrl }: { timelinePath: string; detailUrl: string }) {
  const onInvalidated = useContext(TimelineSourceInvalidated)
  const query = useQuery({
    queryKey: ["timeline-detail-v2", timelinePath, detailUrl],
    queryFn: ({ signal }) => getTimelineDetail(timelinePath, detailUrl, { signal }),
    refetchOnMount: false,
    refetchOnReconnect: false,
    retry: false,
  })

  const stale = query.error instanceof ApiError && query.error.status === 409
  useEffect(() => {
    if (stale) onInvalidated?.()
  }, [stale, onInvalidated])

  if (query.isPending) {
    return (
      <div role="status" className="flex items-center gap-2 py-2.5 text-xs text-muted-foreground">
        <Spinner aria-hidden="true" className="size-3.5 motion-reduce:animate-none" />
        <span>正在读取详情…</span>
      </div>
    )
  }

  if (query.isError) {
    return (
      <div role="alert" className="flex flex-wrap items-center gap-2 rounded-lg border border-destructive/30 bg-destructive/5 px-3 py-2 text-xs text-destructive">
        <AlertCircle className="size-3.5 shrink-0" aria-hidden="true" />
        <span className="min-w-0 flex-1 wrap-anywhere">无法读取详情：{query.error.message}</span>
        {!stale && (
          <Button type="button" variant="outline" size="xs" onClick={() => void query.refetch()}>
            重试
          </Button>
        )}
      </div>
    )
  }

  const sections = query.data?.sections ?? []
  if (sections.length === 0) {
    return <p className="py-1.5 text-xs text-muted-foreground">暂无更多详情。</p>
  }

  return (
    <div className="min-w-0 space-y-2.5 pt-1.5">
      {sections.map((section) => (
        <DetailSectionCard
          key={section.id}
          timelinePath={timelinePath}
          detailUrl={detailUrl}
          initial={section}
        />
      ))}
    </div>
  )
}

function DetailSectionCard({
  timelinePath,
  detailUrl,
  initial,
}: {
  timelinePath: string
  detailUrl: string
  initial: DetailSection
}) {
  const onInvalidated = useContext(TimelineSourceInvalidated)
  const [extraChunks, setExtraChunks] = useState<string[]>([])
  const [nextOffset, setNextOffset] = useState<number | null>(initial.next_offset)
  const [loadingMore, setLoadingMore] = useState(false)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [copied, setCopied] = useState(false)

  const combined = (initial.content ?? "") + extraChunks.join("")
  const loadedBytes = new TextEncoder().encode(combined).length

  const loadMore = async () => {
    if (nextOffset === null || loadingMore) return
    setLoadingMore(true)
    setLoadError(null)
    const controller = new AbortController()
    try {
      const page = await getTimelineDetail(timelinePath, detailUrl, {
        section: initial.id,
        offset: nextOffset,
        signal: controller.signal,
      })
      const nextSec = page.sections[0]
      if (nextSec?.content) {
        setExtraChunks((prev) => [...prev, nextSec.content!])
      }
      setNextOffset(nextSec?.next_offset ?? null)
    } catch (error) {
      if (error instanceof ApiError && error.status === 409) {
        onInvalidated?.()
      } else {
        setLoadError(error instanceof Error ? error.message : "继续读取失败")
      }
    } finally {
      setLoadingMore(false)
    }
  }

  const copyText = async () => {
    if (!combined) return
    try {
      await navigator.clipboard.writeText(combined)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1800)
    } catch {
      // ignore
    }
  }

  if (initial.kind === "fields" && initial.fields.length > 0) {
    return (
      <div className="min-w-0 rounded-lg border border-border/80 bg-muted/25 px-3 py-2">
        <div className="mb-1.5 text-[11px] font-medium text-muted-foreground">{initial.label}</div>
        <dl className="grid grid-cols-1 gap-x-4 gap-y-1 text-xs sm:grid-cols-2">
          {initial.fields.map((field) => (
            <div key={field.label} className="flex min-w-0 items-baseline gap-2">
              <dt className="shrink-0 text-muted-foreground">{field.label}</dt>
              <dd className="min-w-0 truncate font-mono text-[11.5px] text-foreground" title={field.value}>
                {field.value}
              </dd>
            </div>
          ))}
        </dl>
      </div>
    )
  }

  return (
    <div className="min-w-0 space-y-1.5">
      {initial.kind === "diff" ? (
        <UnifiedDiffView patch={combined} stats={initial.stats} />
      ) : initial.kind === "markdown" ? (
        <div className="min-w-0 rounded-lg border border-border/80 bg-background px-3.5 py-2.5">
          <Markdown variant="default">{combined}</Markdown>
        </div>
      ) : initial.kind === "code" ? (
        <div className="min-w-0 space-y-1">
          <div className="text-[11px] font-medium text-muted-foreground">{initial.label}</div>
          <div className="max-h-80 overflow-auto rounded-lg border border-border/80">
            <CodeOutput code={combined} language={initial.language ?? "text"} />
          </div>
        </div>
      ) : initial.kind === "error" ? (
        <div className="min-w-0 overflow-hidden rounded-lg border border-destructive/30 bg-destructive/[0.04]">
          <div className="flex items-center justify-between border-b border-destructive/20 px-3 py-1 text-[11px] font-medium text-destructive">
            <span>{initial.label}</span>
            <Button type="button" variant="ghost" size="icon-xs" className="size-6 text-destructive/80" aria-label="复制错误" onClick={() => void copyText()}>
              {copied ? <Check className="size-3" /> : <Copy className="size-3" />}
            </Button>
          </div>
          <pre className="max-h-72 overflow-auto px-3 py-2 font-mono text-[12px] leading-5 whitespace-pre-wrap break-all text-destructive">
            {combined}
          </pre>
        </div>
      ) : (
        <div className="min-w-0 overflow-hidden rounded-lg border border-border/80 bg-muted/20">
          <div className="flex items-center justify-between border-b border-border/70 bg-muted/40 px-3 py-1 text-[11px] font-medium text-muted-foreground">
            <span>{initial.label}</span>
            <Button type="button" variant="ghost" size="icon-xs" className="size-6 text-muted-foreground" aria-label={`复制${initial.label}`} onClick={() => void copyText()}>
              {copied ? <Check className="size-3 text-healthy" /> : <Copy className="size-3" />}
            </Button>
          </div>
          <pre className="max-h-72 overflow-auto px-3 py-2 font-mono text-[12px] leading-5 whitespace-pre-wrap break-all text-foreground">
            {combined}
          </pre>
        </div>
      )}

      {(nextOffset !== null || loadError) && (
        <div className="flex flex-wrap items-center gap-2 text-xs">
          {nextOffset !== null && (
            <Button type="button" variant="outline" size="xs" disabled={loadingMore} onClick={() => void loadMore()}>
              {loadingMore ? "读取中…" : "加载更多内容"}
              {initial.total_bytes && (
                <span className="ms-1 text-muted-foreground tabular-nums">
                  ({formatBytes(loadedBytes)} / {formatBytes(initial.total_bytes)})
                </span>
              )}
            </Button>
          )}
          {loadError && <span className="text-destructive">{loadError}</span>}
        </div>
      )}
    </div>
  )
}
