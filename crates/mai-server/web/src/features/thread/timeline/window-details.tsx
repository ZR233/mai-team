import { useInfiniteQuery } from "@tanstack/react-query"

import { Markdown } from "@/components/markdown"
import { Button } from "@/components/ui/button"

import { getTimelineDetails } from "./window-api"

export function WindowDetails({ threadId, path, format }: { threadId: string; path: string; format: "markdown" | "plain" }) {
  const details = useInfiniteQuery({
    queryKey: ["thread-timeline-details", threadId, path],
    queryFn: ({ pageParam, signal }) => getTimelineDetails(threadId, path, pageParam, signal),
    initialPageParam: null as number | null,
    getNextPageParam: (lastPage, _pages, lastOffset) => lastPage.next_offset === lastOffset ? null : lastPage.next_offset,
    refetchOnMount: false,
    refetchOnReconnect: false,
    retry: false,
  })
  const result = details.data?.pages.map((page) => page.result ?? "").join("")
  return (
    <div className="min-w-0 space-y-2 rounded-md border border-border p-3">
      {details.isPending && <p role="status">Loading detail…</p>}
      {details.data?.pages.map((page, index) => (
        <div key={String(details.data.pageParams[index] ?? "first")} className="min-w-0 space-y-2">
          {page.rows.map((row) => row.kind === "text" ? <Markdown key={row.key}>{row.text}</Markdown>
            : <p key={row.key} className="break-words">{row.kind === "tool" ? `${row.name ?? row.call_id} · ${row.status}` : "Some detail is unavailable."}</p>)}
        </div>
      ))}
      {result && (format === "markdown" ? <Markdown>{result}</Markdown> : <pre className="max-w-full overflow-x-auto whitespace-pre-wrap text-xs [overflow-wrap:anywhere]">{result}</pre>)}
      {details.isError && <p role="alert" className="text-sm text-destructive [overflow-wrap:anywhere]">Could not load detail. {details.error.message}</p>}
      {details.isError && !details.isFetchNextPageError && <Button variant="outline" size="sm" disabled={details.isFetching} onClick={() => void details.refetch()}>Retry detail</Button>}
      {details.hasNextPage && <Button variant="outline" size="sm" disabled={details.isFetching} onClick={() => void details.fetchNextPage()}>
        {(details.isFetchingNextPage ? "Loading detail…" : details.isFetchNextPageError ? "Retry more detail" : "Load more detail")}
      </Button>}
    </div>
  )
}
