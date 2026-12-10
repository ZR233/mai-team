import { Info, RefreshCw } from "lucide-react"
import { useState } from "react"

import { ConnectionStatus } from "@/components/status"
import { Button } from "@/components/ui/button"
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover"
import { Progress } from "@/components/ui/progress"
import type { ThreadConnectionState } from "@/events/thread-store"

import { ActiveSkillsStatus } from "./active-skills-status"

interface ThreadSessionPopoverProps {
  connection: ThreadConnectionState
  connectionMessage: string | null
  model: string
  totalTokens: number
  latestContextTokens?: number
  contextWindow?: number
  activeSkills: readonly string[]
  onRefresh?: () => void
}

export function formatContextSummary(tokens?: number, window?: number) {
  if (!tokens && !window) return null
  const compact = (value?: number) =>
    value ? (value >= 1000 ? `${(value / 1000).toFixed(1)}K` : String(value)) : "—"
  return `${compact(tokens)} / ${compact(window)}`
}

export function contextPercent(tokens?: number, window?: number) {
  if (!tokens || !window) return 0
  return Math.min(100, Math.round((tokens / window) * 100))
}

/** 顶栏紧凑会话详情弹窗：收纳连接态、Token、上下文占比、已加载技能与手动刷新。 */
export function ThreadSessionPopover({
  connection,
  connectionMessage,
  model,
  totalTokens,
  latestContextTokens,
  contextWindow,
  activeSkills,
  onRefresh,
}: ThreadSessionPopoverProps) {
  const [open, setOpen] = useState(false)
  const percent = contextPercent(latestContextTokens, contextWindow)
  const ctxText = formatContextSummary(latestContextTokens, contextWindow) ?? "—"

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          aria-label="会话详情"
          title="会话详情"
          className="text-muted-foreground hover:text-foreground"
        >
          <Info className="size-4" aria-hidden="true" />
        </Button>
      </PopoverTrigger>
      <PopoverContent align="end" className="w-80 space-y-3 text-xs">
        <div className="flex items-center justify-between border-b pb-2">
          <span className="font-semibold text-foreground">会话详情</span>
          <ConnectionStatus status={connection} message={connectionMessage} />
        </div>

        <dl className="space-y-2">
          <div className="flex items-baseline justify-between gap-3">
            <dt className="text-muted-foreground">当前模型</dt>
            <dd className="min-w-0 truncate font-medium text-foreground" title={model}>{model}</dd>
          </div>
          <div className="flex items-baseline justify-between gap-3">
            <dt className="text-muted-foreground">累计 Token</dt>
            <dd className="font-mono font-medium text-foreground tabular-nums">{totalTokens.toLocaleString()}</dd>
          </div>
          <div className="space-y-1.5">
            <div className="flex items-baseline justify-between gap-3">
              <dt className="text-muted-foreground">上下文窗口</dt>
              <dd className="font-mono font-medium text-foreground tabular-nums">
                {ctxText}
                {contextWindow ? <span className="ms-1 text-muted-foreground">({percent}%)</span> : null}
              </dd>
            </div>
            <Progress aria-label="上下文占用" className="h-1.5" value={percent} />
          </div>
        </dl>

        <div className="flex items-center justify-between gap-2 border-t pt-2.5">
          <ActiveSkillsStatus skills={activeSkills} />
          {onRefresh && (
            <Button
              type="button"
              variant="outline"
              size="xs"
              onClick={() => {
                setOpen(false)
                onRefresh()
              }}
            >
              <RefreshCw className="size-3" aria-hidden="true" /> 刷新时间线
            </Button>
          )}
        </div>
      </PopoverContent>
    </Popover>
  )
}
