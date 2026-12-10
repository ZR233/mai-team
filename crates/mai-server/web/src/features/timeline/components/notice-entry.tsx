import { Button } from "@/components/ui/button"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible"

import type { TimelineNoticeItem } from "../api/timeline-api"
import { useTimelineRowState } from "../hooks/use-timeline-row-state"
import { DetailPanel } from "./detail-panel"

interface NoticeEntryProps {
  timelinePath: string | null
  item: TimelineNoticeItem
}

export function NoticeEntry({ timelinePath, item }: NoticeEntryProps) {
  const [open, setOpen] = useTimelineRowState<boolean>(`notice:detail:${item.key}`, false)
  const label = item.reason === "deferred_effect" ? "超大记录已延后加载" : "会话上下文已更新"

  return (
    <div data-timeline-entry="notice" className="w-full min-w-0 py-1.5">
      <div className="flex items-center gap-3">
        <div className="h-px flex-1 bg-border/80" />
        <span className="shrink-0 text-[11.5px] text-muted-foreground">{label}</span>
        <div className="h-px flex-1 bg-border/80" />
      </div>
      {item.detail && timelinePath && (
        <Collapsible open={open} onOpenChange={setOpen} className="mt-1.5 flex flex-col items-center">
          <CollapsibleTrigger asChild>
            <Button type="button" variant="ghost" size="xs" className="text-muted-foreground">
              {open ? "收起记录详情" : "按需加载详情"}
            </Button>
          </CollapsibleTrigger>
          <CollapsibleContent className="mt-2 w-full min-w-0">
            {open && <DetailPanel timelinePath={timelinePath} detailUrl={item.detail} />}
          </CollapsibleContent>
        </Collapsible>
      )}
    </div>
  )
}
