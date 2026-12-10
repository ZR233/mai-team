import { Info, Plug, RefreshCw, Sparkles } from "lucide-react"
import { useState } from "react"

import { ConnectionStatus } from "@/components/status"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover"
import { Progress } from "@/components/ui/progress"
import type { ThreadRuntimeUsage } from "@/events/thread-events.generated"
import type { ThreadConnectionState } from "@/events/thread-store"

import { ActiveSkillsStatus } from "./active-skills-status"

interface ThreadSessionPopoverProps {
  connection: ThreadConnectionState
  connectionMessage: string | null
  model: string
  totalTokens: number
  usage?: ThreadRuntimeUsage
  activeSkills: readonly string[]
  activeMcpServers: readonly string[]
  onRefresh?: () => void
}

export function formatCompactTokens(value: number) {
  if (value >= 1_000_000) return `${(value / 1_000_000).toFixed(2)}M`
  if (value >= 1_000) return `${(value / 1_000).toFixed(1)}K`
  return String(value)
}

export function formatContextSummary(tokens?: number, window?: number) {
  if (!tokens && !window) return null
  const compact = (value?: number) => (value ? formatCompactTokens(value) : "—")
  return `${compact(tokens)} / ${compact(window)}`
}

export function contextPercent(tokens?: number, window?: number) {
  if (!tokens || !window) return 0
  return Math.min(100, Math.round((tokens / window) * 100))
}

/** 顶栏会话详情弹窗：呈现完整连接态、模型用量拆解、缓存命中率、已加载技能、MCP 与手动刷新。 */
export function ThreadSessionPopover({
  connection,
  connectionMessage,
  model,
  totalTokens,
  usage,
  activeSkills,
  activeMcpServers,
  onRefresh,
}: ThreadSessionPopoverProps) {
  const [open, setOpen] = useState(false)
  const percent = contextPercent(usage?.latestContextTokens, usage?.contextWindow)
  const ctxText = formatContextSummary(usage?.latestContextTokens, usage?.contextWindow) ?? "—"
  const cacheHit =
    usage?.cacheUsage?.hitRate !== undefined && usage.cacheUsage.hitRate !== null
      ? `${(usage.cacheUsage.hitRate * 100).toFixed(1)}%`
      : null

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
          {usage && usage.inferenceCount > 0 && (
            <div className="grid grid-cols-2 gap-x-3 gap-y-1 rounded-lg bg-muted/40 px-2.5 py-1.5 font-mono text-[11px] tabular-nums">
              <span className="text-muted-foreground">输入 {formatCompactTokens(usage.promptTokens)}</span>
              <span className="text-end text-muted-foreground">输出 {formatCompactTokens(usage.completionTokens)}</span>
              <span className="text-muted-foreground">推理 {formatCompactTokens(usage.reasoningTokens)}</span>
              <span className="text-end text-healthy">{cacheHit ? `缓存 ${cacheHit}` : `${usage.inferenceCount} 次调用`}</span>
            </div>
          )}
          <div className="space-y-1.5">
            <div className="flex items-baseline justify-between gap-3">
              <dt className="text-muted-foreground">上下文窗口</dt>
              <dd className="font-mono font-medium text-foreground tabular-nums">
                {ctxText}
                {usage?.contextWindow ? <span className="ms-1 text-muted-foreground">({percent}%)</span> : null}
              </dd>
            </div>
            <Progress aria-label="上下文占用" className="h-1.5" value={percent} />
          </div>
        </dl>

        {(activeSkills.length > 0 || activeMcpServers.length > 0) && (
          <div className="space-y-2 border-t pt-2.5">
            {activeSkills.length > 0 && (
              <div className="space-y-1">
                <div className="flex items-center gap-1 text-[11px] font-medium text-muted-foreground">
                  <Sparkles className="size-3 text-primary" aria-hidden="true" />
                  <span>已加载技能 ({activeSkills.length})</span>
                </div>
                <div className="flex flex-wrap gap-1">
                  {activeSkills.map((skill) => (
                    <Badge key={skill} variant="secondary" className="font-mono text-[10.5px]">
                      {skill}
                    </Badge>
                  ))}
                </div>
              </div>
            )}
            {activeMcpServers.length > 0 && (
              <div className="space-y-1">
                <div className="flex items-center gap-1 text-[11px] font-medium text-muted-foreground">
                  <Plug className="size-3 text-healthy" aria-hidden="true" />
                  <span>已连接 MCP ({activeMcpServers.length})</span>
                </div>
                <div className="flex flex-wrap gap-1">
                  {activeMcpServers.map((server) => (
                    <Badge key={server} variant="outline" className="font-mono text-[10.5px]">
                      {server}
                    </Badge>
                  ))}
                </div>
              </div>
            )}
          </div>
        )}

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
