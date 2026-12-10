import { AlertTriangle, Cpu, Database, Plug, Radio, Sparkles } from "lucide-react"
import { useMemo } from "react"

import { Badge } from "@/components/ui/badge"
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover"
import { Progress } from "@/components/ui/progress"
import type {
  ThreadObservation,
  ThreadRuntimeSnapshot,
  ThreadStorageState,
} from "@/events/thread-events.generated"
import type { ThreadConnectionState } from "@/events/thread-store"
import { cn } from "@/lib/utils"

import { contextPercent, formatCompactTokens, formatContextSummary } from "./thread-session-popover"

const MAX_INLINE_SKILLS = 3

interface ThreadStatusStripProps {
  connection: ThreadConnectionState
  connectionMessage: string | null
  observation?: ThreadObservation
  runtime?: ThreadRuntimeSnapshot
  activeSkills: readonly string[]
  storage?: ThreadStorageState
  fallbackTotalTokens: number
}

/**
 * 会话实时运行态元信息条：
 * 一眼展示已加载技能、已连接 MCP、观察/连接状态、上下文占用进度条、累计 Token、缓存命中率与调用次数。
 */
export function ThreadStatusStrip({
  connection,
  connectionMessage,
  observation,
  runtime,
  activeSkills,
  storage,
  fallbackTotalTokens,
}: ThreadStatusStripProps) {
  const skills = useMemo(() => [...new Set(activeSkills)], [activeSkills])
  const mcpServers = useMemo(() => [...new Set(runtime?.activeMcpServers ?? [])], [runtime?.activeMcpServers])
  const usage = runtime?.usage
  const totalTokens = usage?.totalTokens ?? fallbackTotalTokens
  const ctxSummary = formatContextSummary(usage?.latestContextTokens, usage?.contextWindow)
  const ctxPct = contextPercent(usage?.latestContextTokens, usage?.contextWindow)
  const cacheHitPct =
    usage?.cacheUsage?.hitRate !== undefined && usage.cacheUsage.hitRate !== null
      ? Math.round(usage.cacheUsage.hitRate * 100)
      : null
  const inferenceCount = usage?.inferenceCount ?? 0

  const visibleSkills = skills.slice(0, MAX_INLINE_SKILLS)
  const overflowSkills = skills.length - visibleSkills.length

  const obsBadge = observationLabel(observation, connection)

  return (
    <div
      aria-label="会话运行状态"
      className="flex min-h-9 shrink-0 flex-wrap items-center justify-between gap-x-3 gap-y-1.5 border-b bg-muted/25 px-3 py-1.5 text-[11.5px] text-muted-foreground md:px-4"
    >
      {/* 左侧：能力与连接状态（技能 / MCP / 观察来源 / 存储告警） */}
      <div className="flex min-w-0 flex-wrap items-center gap-1.5">
        {obsBadge && (
          <span
            title={connectionMessage ?? undefined}
            className={cn(
              "inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium",
              obsBadge.tone === "live" && "bg-healthy/10 text-healthy",
              obsBadge.tone === "warn" && "bg-amber-500/12 text-amber-800",
              obsBadge.tone === "error" && "bg-destructive/10 text-destructive",
              obsBadge.tone === "muted" && "bg-muted text-muted-foreground",
            )}
          >
            <Radio className="size-3 shrink-0" aria-hidden="true" />
            <span>{obsBadge.label}</span>
          </span>
        )}

        {storage?.fault && (
          <span className="inline-flex items-center gap-1 rounded-full bg-destructive/10 px-2 py-0.5 text-[11px] font-medium text-destructive">
            <AlertTriangle className="size-3 shrink-0" aria-hidden="true" />
            <span>存储异常 · {storage.fault}</span>
          </span>
        )}

        {/* 已加载技能直出胶囊 */}
        <Popover>
          <PopoverTrigger asChild>
            <button
              type="button"
              aria-label={skills.length > 0 ? `已加载 ${skills.length} 个技能` : "未加载技能"}
              className={cn(
                "inline-flex max-w-full items-center gap-1 rounded-full px-2 py-0.5 text-[11px] transition-colors focus-visible:outline-2 focus-visible:outline-ring",
                skills.length > 0
                  ? "bg-primary/10 text-primary hover:bg-primary/15"
                  : "bg-background/70 text-muted-foreground ring-1 ring-border/70 hover:text-foreground",
              )}
            >
              <Sparkles className="size-3 shrink-0" aria-hidden="true" />
              {skills.length === 0 ? (
                <span>未加载技能</span>
              ) : (
                <span className="flex min-w-0 items-center gap-1">
                  <span className="font-medium">技能</span>
                  {visibleSkills.map((name) => (
                    <span
                      key={name}
                      className="max-w-36 truncate rounded bg-background/85 px-1.5 py-px font-mono text-[10.5px] text-foreground ring-1 ring-primary/20"
                    >
                      {name}
                    </span>
                  ))}
                  {overflowSkills > 0 && (
                    <span className="font-mono text-[10.5px] font-medium">+{overflowSkills}</span>
                  )}
                </span>
              )}
            </button>
          </PopoverTrigger>
          <PopoverContent align="start" className="w-72 space-y-2 text-xs">
            <div className="flex items-center justify-between border-b pb-1.5">
              <span className="font-semibold text-foreground">已加载技能</span>
              <Badge variant="secondary">{skills.length}</Badge>
            </div>
            {skills.length === 0 ? (
              <p className="py-1 text-muted-foreground">当前会话尚未激活任何技能。</p>
            ) : (
              <ul className="space-y-1">
                {skills.map((name) => (
                  <li key={name} className="flex items-center gap-1.5 rounded-md bg-muted/45 px-2 py-1 font-mono text-[11.5px] text-foreground">
                    <Sparkles className="size-3 shrink-0 text-primary" aria-hidden="true" />
                    <span className="truncate">{name}</span>
                  </li>
                ))}
              </ul>
            )}
          </PopoverContent>
        </Popover>

        {/* 已连接 MCP 服务器 */}
        {mcpServers.length > 0 && (
          <Popover>
            <PopoverTrigger asChild>
              <button
                type="button"
                aria-label={`已连接 ${mcpServers.length} 个 MCP 服务`}
                className="inline-flex items-center gap-1 rounded-full bg-background/80 px-2 py-0.5 text-[11px] text-foreground/85 ring-1 ring-border/75 transition-colors hover:bg-muted focus-visible:outline-2 focus-visible:outline-ring"
              >
                <Plug className="size-3 shrink-0 text-healthy" aria-hidden="true" />
                <span>MCP</span>
                <span className="font-mono text-[10.5px] text-muted-foreground tabular-nums">{mcpServers.length}</span>
              </button>
            </PopoverTrigger>
            <PopoverContent align="start" className="w-64 space-y-2 text-xs">
              <div className="flex items-center justify-between border-b pb-1.5">
                <span className="font-semibold text-foreground">已连接 MCP 服务</span>
                <Badge variant="secondary">{mcpServers.length}</Badge>
              </div>
              <ul className="space-y-1">
                {mcpServers.map((server) => (
                  <li key={server} className="flex items-center gap-1.5 rounded-md bg-muted/45 px-2 py-1 font-mono text-[11.5px] text-foreground">
                    <Plug className="size-3 shrink-0 text-healthy" aria-hidden="true" />
                    <span className="truncate">{server}</span>
                  </li>
                ))}
              </ul>
            </PopoverContent>
          </Popover>
        )}
      </div>

      {/* 右侧：上下文进度 + Token / 缓存命中 / 调用次数 */}
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[11px] tabular-nums">
        {ctxSummary && (
          <span className="inline-flex items-center gap-1.5" title="当前上下文窗口占用">
            <span className="font-sans text-muted-foreground">上下文</span>
            <span className={cn("font-medium", ctxPct >= 80 ? "text-amber-700" : "text-foreground")}>
              {ctxSummary}
            </span>
            <Progress aria-label="上下文占用" className="hidden h-1.5 w-12 sm:block" value={ctxPct} />
            <span className="text-muted-foreground">({ctxPct}%)</span>
          </span>
        )}

        {totalTokens > 0 && (
          <span className="hidden items-center gap-1 md:inline-flex" title={`累计消耗 ${totalTokens.toLocaleString()} Tokens`}>
            <Cpu className="size-3 text-muted-foreground/80" aria-hidden="true" />
            <span className="text-foreground">{formatCompactTokens(totalTokens)}</span>
          </span>
        )}

        {cacheHitPct !== null && (
          <span className="hidden items-center gap-1 text-healthy lg:inline-flex" title="Prompt 缓存命中率">
            <Database className="size-3" aria-hidden="true" />
            <span className="font-sans">缓存</span>
            <span className="font-medium">{cacheHitPct}%</span>
          </span>
        )}

        {inferenceCount > 0 && (
          <span className="hidden text-muted-foreground xl:inline" title="模型调用总次数">
            {inferenceCount} 次调用
          </span>
        )}
      </div>
    </div>
  )
}

function observationLabel(
  observation: ThreadObservation | undefined,
  connection: ThreadConnectionState,
): { label: string; tone: "live" | "warn" | "error" | "muted" } | null {
  if (connection === "error") return { label: "连接中断", tone: "error" }
  if (connection === "connecting" || connection === "resyncing") return { label: "同步中", tone: "warn" }
  if (!observation) return null
  switch (observation.kind) {
    case "live":
      return { label: "实时在线", tone: "live" }
    case "durable":
      return { label: "持久历史", tone: "muted" }
    case "checkpoint":
      return { label: "休眠检查点", tone: "muted" }
    case "uninitialized":
      return { label: "待启动", tone: "muted" }
  }
}
