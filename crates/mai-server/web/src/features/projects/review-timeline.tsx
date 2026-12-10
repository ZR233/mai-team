import { useCallback } from "react"

import type { ReviewRunDetail } from "@/api/product-types"
import { ConversationTimeline } from "@/features/timeline/components/conversation-timeline"

export function ReviewTimeline({ projectId, run }: { projectId: string; run: ReviewRunDetail }) {
  const signalThreadId = run.timeline.kind === "live" ? run.timeline.signal_thread_id : undefined
  const subscribe = useCallback(
    (refresh: () => void) => {
      if (!signalThreadId) return () => {}
      // Reviewer 的事件订阅是 Thread 级的。只使用提交通知，不读取其快照或活动内容。
      const source = new EventSource(`/threads/${encodeURIComponent(signalThreadId)}/events`)
      source.onopen = refresh
      source.addEventListener("historyAdvanced", refresh)
      return () => source.close()
    },
    [signalThreadId],
  )

  return (
    <div className="flex h-[min(34rem,58dvh)] min-h-64 min-w-0 flex-col overflow-hidden rounded-xl border border-border/90 bg-background">
      <ConversationTimeline
        key={`${projectId}:${run.id}`}
        source={{ kind: "review", projectId, runId: run.id }}
        sourceVersion={JSON.stringify([run.timeline.kind, signalThreadId, run.input_id])}
        subscribe={subscribe}
        compact
      />
    </div>
  )
}
