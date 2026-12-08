import { useInfiniteQuery } from "@tanstack/react-query"
import { createContext, useContext, useEffect } from "react"

import { ApiError } from "@/api/client"

import { CodeOutput } from "@/components/code-output"
import { Markdown } from "@/components/markdown"
import { Alert } from "@/components/ui/alert"
import { Button } from "@/components/ui/button"

import { Spinner } from "@/components/ui/spinner"

import { getTimelineDetails } from "./window-api"

export const TimelineDetailInvalidated = createContext<(() => void) | null>(null)

type DetailFormat = "markdown" | "plain"

export function WindowDetails({ timelinePath, path, format }: { timelinePath: string | null; path: string; format: DetailFormat }) {
  if (!timelinePath) return null
  return <SourceDetails timelinePath={timelinePath} path={path} format={format} />
}

function SourceDetails({ timelinePath, path, format }: { timelinePath: string; path: string; format: DetailFormat }) {
  const details = useInfiniteQuery({
    queryKey: ["timeline-details", timelinePath, path],
    queryFn: ({ pageParam, signal }) => getTimelineDetails(timelinePath, path, pageParam, signal),
    initialPageParam: null as number | null,
    getNextPageParam: (lastPage, _pages, lastOffset) => lastPage.next_offset === lastOffset ? null : lastPage.next_offset,
    refetchOnMount: false,
    refetchOnReconnect: false,
    retry: false,
  })
  const onInvalidated = useContext(TimelineDetailInvalidated)
  const stale = details.error instanceof ApiError && details.error.status === 409
  useEffect(() => { if (stale) onInvalidated?.() }, [stale, onInvalidated])
  const result = details.data?.pages.map((page) => page.result ?? "").join("")
  return (
    <div className="min-w-0 space-y-2 border-s ps-3 py-2 wrap-anywhere">
      {details.isPending && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground"><Spinner aria-hidden="true" className="motion-reduce:animate-none" /> Loading detail…</p>}
      {details.data?.pages.map((page, index) => (
        <div key={String(details.data.pageParams[index] ?? "first")} className="min-w-0 space-y-2">
          {page.rows.map((row) => row.kind === "text" ? <Markdown key={row.key}>{row.text}</Markdown>
            : <p key={row.key} className="break-words">{row.kind === "tool" ? `${row.name ?? row.call_id} · ${row.status}` : "Some detail is unavailable."}</p>)}
        </div>
      ))}
      {details.data && !result && details.data.pages.every((page) => page.rows.length === 0) && <p className="text-sm text-muted-foreground">Detail is unavailable.</p>}
      {result && (format === "markdown" ? <Markdown>{result}</Markdown> : <CodeOutput code={result} />)}
      {details.isError && <Alert variant="destructive" className="wrap-anywhere">Could not load detail. {details.error.message}</Alert>}
      {details.isError && !details.isFetchNextPageError && <Button variant="outline" size="sm" disabled={details.isFetching} onClick={() => void details.refetch()}>Retry detail</Button>}
      {details.hasNextPage && <Button variant="outline" size="sm" disabled={details.isFetching} onClick={() => void details.fetchNextPage()}>
        {(details.isFetchingNextPage ? "Loading detail…" : details.isFetchNextPageError ? "Retry more detail" : "Load more detail")}
      </Button>}
    </div>
  )
}
