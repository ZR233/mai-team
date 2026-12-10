import { ChevronDown, ChevronUp, CornerDownRight, Sparkles } from "lucide-react"

import {
  Message,
  MessageActions,
  MessageContent,
  MessageCopyButton,
  MessageResponse,
} from "@/components/ai-elements/message"
import { Button } from "@/components/ui/button"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible"
import { cn } from "@/lib/utils"

import type { TimelineMessageItem } from "../api/timeline-api"
import { useTimelineRowState } from "../hooks/use-timeline-row-state"
import { formatTimestamp } from "../lib/merge-items"
import { DetailPanel } from "./detail-panel"

const LONG_USER_CHAR_THRESHOLD = 460
const LONG_USER_LINE_THRESHOLD = 8

interface MessageEntryProps {
  timelinePath: string | null
  item: TimelineMessageItem
}

/**
 * 主阅读流正文条目：
 * - `final`（最终回复）：最高视觉权重，开放文档级排版 + 底部直达复制操作；
 * - `commentary`（阶段性文本输出）：一等公民高可读正文 + 柔和钴蓝阶段叙事轴，一眼把握阶段成果；
 * - `user`（用户输入）：右对齐浅蓝灰气泡，超长输入默认智能折叠并支持一键展开与复制。
 */
export function MessageEntry({ timelinePath, item }: MessageEntryProps) {
  const timestamp = formatTimestamp(item.committed_at)

  if (item.channel === "user") {
    return <UserMessageView timelinePath={timelinePath} item={item} timestamp={timestamp} />
  }
  if (item.channel === "commentary") {
    return <CommentaryMessageView timelinePath={timelinePath} item={item} timestamp={timestamp} />
  }
  return <FinalMessageView timelinePath={timelinePath} item={item} timestamp={timestamp} />
}

function UserMessageView({
  timelinePath,
  item,
  timestamp,
}: {
  timelinePath: string | null
  item: TimelineMessageItem
  timestamp: string | null
}) {
  const isLong = item.text.length > LONG_USER_CHAR_THRESHOLD || item.text.split("\n").length > LONG_USER_LINE_THRESHOLD
  const [expanded, setExpanded] = useTimelineRowState<boolean>(`msg:user-expand:${item.key}`, false)
  const [fullOpen, setFullOpen] = useTimelineRowState<boolean>(`msg:detail:${item.key}`, false)

  return (
    <Message from="user" data-timeline-entry="message" data-channel="user" aria-label="用户消息">
      <MessageContent className="relative">
        <div className={cn("min-w-0", isLong && !expanded && "max-h-44 overflow-hidden [mask-image:linear-gradient(180deg,black_68%,transparent_100%)]")}>
          <MessageResponse variant="default">{item.text}</MessageResponse>
        </div>
        {isLong && (
          <Button
            type="button"
            variant="ghost"
            size="xs"
            className="mt-1 self-end text-xs text-muted-foreground hover:text-foreground"
            onClick={() => setExpanded(!expanded)}
          >
            {expanded ? <><ChevronUp className="size-3.5" /> 收起</> : <><ChevronDown className="size-3.5" /> 展开全文</>}
          </Button>
        )}
      </MessageContent>

      {item.truncated && timelinePath && item.detail && (!isLong || expanded || fullOpen) && (
        <TruncatedDetailBlock
          timelinePath={timelinePath}
          detailUrl={item.detail}
          open={fullOpen}
          onOpenChange={setFullOpen}
          alignEnd
        />
      )}

      <div className="flex items-center justify-end gap-1.5 pe-1">
        {timestamp && <span className="text-[11px] text-muted-foreground/75 tabular-nums">{timestamp}</span>}
        <MessageActions>
          <MessageCopyButton text={item.text} label="复制消息" />
        </MessageActions>
      </div>
    </Message>
  )
}

function CommentaryMessageView({
  timelinePath,
  item,
  timestamp,
}: {
  timelinePath: string | null
  item: TimelineMessageItem
  timestamp: string | null
}) {
  const [fullOpen, setFullOpen] = useTimelineRowState<boolean>(`msg:detail:${item.key}`, false)

  return (
    <Message
      from="assistant"
      data-timeline-entry="message"
      data-channel="commentary"
      aria-label="阶段性输出"
      className="relative ps-3.5 before:absolute before:inset-y-1 before:start-0 before:w-[2.5px] before:rounded-full before:bg-primary/45"
    >
      <div className="flex w-full items-center justify-between gap-2">
        <div className="inline-flex items-center gap-1.5 text-xs">
          <CornerDownRight className="size-3.5 text-primary/75" aria-hidden="true" />
          <span className="font-medium text-primary/90">阶段进展</span>
          {timestamp && (
            <span className="text-[11px] text-muted-foreground/75 tabular-nums">{timestamp}</span>
          )}
        </div>
        <MessageActions>
          <MessageCopyButton text={item.text} label="复制阶段进展" />
        </MessageActions>
      </div>

      <MessageContent>
        <MessageResponse variant="commentary">{item.text}</MessageResponse>
      </MessageContent>

      {item.truncated && timelinePath && item.detail && (
        <TruncatedDetailBlock
          timelinePath={timelinePath}
          detailUrl={item.detail}
          open={fullOpen}
          onOpenChange={setFullOpen}
        />
      )}
    </Message>
  )
}

function FinalMessageView({
  timelinePath,
  item,
  timestamp,
}: {
  timelinePath: string | null
  item: TimelineMessageItem
  timestamp: string | null
}) {
  const [fullOpen, setFullOpen] = useTimelineRowState<boolean>(`msg:detail:${item.key}`, false)

  return (
    <Message
      from="assistant"
      data-timeline-entry="message"
      data-channel="final"
      aria-label="助手回复"
      className="pt-1"
    >
      <header className="flex w-full items-center gap-2 text-xs">
        <span className="flex size-5 items-center justify-center rounded-md bg-primary/10 text-primary">
          <Sparkles className="size-3" aria-hidden="true" />
        </span>
        <span className="font-semibold text-foreground">Mai Team</span>
        {timestamp && (
          <span className="text-[11px] text-muted-foreground/75 tabular-nums">{timestamp}</span>
        )}
      </header>

      <MessageContent className="pt-0.5">
        <MessageResponse variant="response">{item.text}</MessageResponse>
      </MessageContent>

      {item.truncated && timelinePath && item.detail && (
        <TruncatedDetailBlock
          timelinePath={timelinePath}
          detailUrl={item.detail}
          open={fullOpen}
          onOpenChange={setFullOpen}
        />
      )}

      <div className="flex items-center gap-1 pt-0.5">
        <MessageCopyButton text={item.text} label="复制回复" className="opacity-70 hover:opacity-100" />
      </div>
    </Message>
  )
}

function TruncatedDetailBlock({
  timelinePath,
  detailUrl,
  open,
  onOpenChange,
  alignEnd = false,
}: {
  timelinePath: string
  detailUrl: string
  open: boolean
  onOpenChange(open: boolean): void
  alignEnd?: boolean
}) {
  return (
    <Collapsible open={open} onOpenChange={onOpenChange} className={cn("w-full min-w-0", alignEnd && "text-end")}>
      <CollapsibleTrigger asChild>
        <Button type="button" variant="outline" size="xs" className="mt-1">
          {open ? "收起完整内容" : "正文较长，查看完整内容"}
        </Button>
      </CollapsibleTrigger>
      <CollapsibleContent className="mt-2 min-w-0 text-start">
        {open && <DetailPanel timelinePath={timelinePath} detailUrl={detailUrl} />}
      </CollapsibleContent>
    </Collapsible>
  )
}
