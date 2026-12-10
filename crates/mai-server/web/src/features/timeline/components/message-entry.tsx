import { ChevronDown, ChevronUp } from "lucide-react"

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
 * 主阅读流正文条目（无冗余角色/阶段标签，时间收纳至悬停微操栏）：
 * - `final`（最终回复）：开放文档级排版，最高视觉权重，底部保留轻量复制按钮，悬停淡入时间；
 * - `commentary`（阶段性文本输出）：主前景色高可读正文 + 左侧柔和细竖轨区分层次，操作与时间悬停显现；
 * - `user`（用户输入）：右对齐紧凑气泡，超长输入自动折叠，悬停于右下角淡入时间与复制。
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
    <Message from="user" data-timeline-entry="message" data-channel="user" aria-label="用户消息" className="gap-1">
      <MessageContent className="relative">
        <div
          className={cn(
            "min-w-0",
            isLong && !expanded && "max-h-40 overflow-hidden [mask-image:linear-gradient(180deg,black_68%,transparent_100%)]",
          )}
        >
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

      <MessageActions className="h-5 justify-end gap-1.5 pe-1">
        {timestamp && (
          <time className="text-[11px] text-muted-foreground/80 tabular-nums">{timestamp}</time>
        )}
        <MessageCopyButton text={item.text} label="复制消息" className="size-6" />
      </MessageActions>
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
      className="relative gap-1 ps-3.5 before:absolute before:inset-y-0.5 before:start-0 before:w-[2px] before:rounded-full before:bg-primary/35"
    >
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

      <MessageActions className="h-5 gap-1.5">
        <MessageCopyButton text={item.text} label="复制内容" className="size-6" />
        {timestamp && (
          <time className="text-[11px] text-muted-foreground/80 tabular-nums">{timestamp}</time>
        )}
      </MessageActions>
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
      className="gap-1.5"
    >
      <MessageContent>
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

      <div className="flex h-6 items-center gap-2">
        <MessageCopyButton text={item.text} label="复制回复" className="size-6 opacity-60 hover:opacity-100" />
        {timestamp && (
          <time className="text-[11px] text-muted-foreground/80 tabular-nums opacity-0 transition-opacity duration-150 group-hover/message:opacity-100 group-focus-within/message:opacity-100">
            {timestamp}
          </time>
        )}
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
