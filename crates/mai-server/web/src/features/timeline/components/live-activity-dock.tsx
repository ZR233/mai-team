import {
  ChevronRight,
  CirclePause,
  LoaderCircle,
  PenLine,
  Sparkles,
  Terminal,
  TriangleAlert,
} from "lucide-react"
import { useEffect, useState } from "react"

import { Shimmer } from "@/components/ai-elements/shimmer"
import { Markdown } from "@/components/markdown"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible"
import type { ThreadActivity, ThreadStatus, Turn, TurnPhase } from "@/events/thread-events.generated"
import { THREAD_READING_AXIS } from "@/features/thread/thread-reading-axis"
import { cn } from "@/lib/utils"

import { formatDuration } from "../lib/merge-items"

const phaseLabels: Record<ThreadActivity["kind"] | TurnPhase, string> = {
  preparing: "正在准备上下文",
  thinking: "思考中",
  responding: "正在生成回复",
  planning: "正在规划步骤",
  runningTool: "正在执行工具",
  persisting: "正在保存状态",
  waitingApi: "等待模型响应",
  awaitingApproval: "等待工具审批",
  awaitingInput: "等待你的答复",
  stopping: "正在停止",
}

const GENERIC_SUMMARIES = new Set([
  "正在思考",
  "思考中",
  "等待模型响应",
  "正在准备",
  "正在准备上下文",
  "正在停止",
  "等待用户答复",
  "正在回复",
])

interface LiveActivityDockProps {
  status?: ThreadStatus
  activity?: ThreadActivity
  turn?: Turn
}

/**
 * Anywork 风格底部互斥实时活动舱：
 * 严格与主 Timeline 冻结历史解耦，只渲染当前活跃相位：
 * 1) 流式正文输出（优先直出正在书写的阶段性/最终文本）
 * 2) 思考 / 工具执行工作组（可展开查看进行中工具）
 * 3) 等待审批 / 用户输入 / 停止中
 */
export function LiveActivityDock({ status, activity, turn }: LiveActivityDockProps) {
  const [expanded, setExpanded] = useState(false)
  const startedAtSec = turn?.state.kind === "running" ? turn.state.data.startedAt : undefined
  const elapsed = useElapsedTimer(startedAtSec)

  if (status === "closed" || status === "faulted") return null

  const phase = turn?.state.kind === "running" ? turn.state.data.phase : undefined
  const matchesStatus =
    status === "waitingInteraction"
      ? activity?.kind === "awaitingInput"
      : status === "waitingTool"
        ? activity?.kind !== "awaitingInput"
        : status !== "idle" || Boolean(phase)
  const current = matchesStatus ? activity : undefined
  const kind = current?.kind

  const explicit =
    status === "waitingInteraction"
      ? phaseLabels.awaitingInput
      : status === "cancelling" || status === "closing"
        ? phaseLabels.stopping
        : status === "queued"
          ? "已排队等待执行"
          : undefined

  const label =
    explicit
    ?? (kind
      ? phaseLabels[kind]
      : phase
        ? phaseLabels[phase]
        : status === "running"
          ? phaseLabels.thinking
          : status === "waitingTool"
            ? phaseLabels.runningTool
            : undefined)

  if (!label) return null

  const isStopping = label === phaseLabels.stopping
  const isPaused = label === phaseLabels.awaitingInput || label === phaseLabels.awaitingApproval
  const streamedText = !explicit && kind === "responding" ? current?.streamedText?.trim() : undefined
  const activeTools =
    (kind === "runningTool" || kind === "awaitingApproval" || status === "waitingTool")
      ? (current?.tools?.active ?? []).filter((tool) => tool.state !== "finished")
      : []

  // 流式正文优先展示：让用户实时看到正在书写的阶段性文本输出或最终结论。
  if (streamedText) {
    return (
      <div className="shrink-0 pb-2 pt-1" role="status" data-thread-activity="streaming">
        <div className={THREAD_READING_AXIS}>
          <div className="rounded-2xl border border-primary/20 bg-primary/[0.025] px-4 py-3">
            <div className="mb-2 flex items-center justify-between gap-2 text-xs">
              <span className="inline-flex items-center gap-1.5 text-primary">
                <PenLine className="size-3.5 motion-safe:animate-pulse" aria-hidden="true" />
                <Shimmer className="text-xs font-medium">正在撰写回复…</Shimmer>
              </span>
              {elapsed && (
                <span className="font-mono text-[11px] text-muted-foreground tabular-nums">{elapsed}</span>
              )}
            </div>
            <div className="max-h-56 overflow-y-auto pe-1">
              <Markdown variant="commentary" streaming>
                {streamedText}
              </Markdown>
            </div>
          </div>
        </div>
      </div>
    )
  }

  const headline =
    !explicit && activeTools.length > 0
      ? activeTools[activeTools.length - 1].summary || activeTools[activeTools.length - 1].name
      : !explicit && current?.summary && current.summary !== label && !GENERIC_SUMMARIES.has(current.summary)
        ? current.summary
        : null

  const hasExpandableTools = activeTools.length > 0 && !isStopping

  return (
    <div className="shrink-0 pb-2 pt-1" role="status" data-thread-activity="working">
      <div className={THREAD_READING_AXIS}>
        <Collapsible open={expanded && hasExpandableTools} onOpenChange={setExpanded}>
          <div
            className={cn(
              "rounded-xl border px-3 py-2 text-xs transition-colors",
              isPaused
                ? "border-amber-300/80 bg-amber-50/70 text-amber-950"
                : isStopping
                  ? "border-destructive/30 bg-destructive/[0.04] text-destructive"
                  : "border-border/80 bg-muted/40 text-foreground",
            )}
          >
            <div className="flex min-w-0 items-center gap-2">
              <span className="flex size-5 shrink-0 items-center justify-center">
                {isPaused ? (
                  <CirclePause className="size-3.5 text-amber-700" aria-hidden="true" />
                ) : isStopping ? (
                  <TriangleAlert className="size-3.5 text-destructive" aria-hidden="true" />
                ) : activeTools.length > 0 ? (
                  <LoaderCircle className="size-3.5 text-primary motion-safe:animate-spin" aria-hidden="true" />
                ) : (
                  <Sparkles className="size-3.5 text-primary motion-safe:animate-pulse" aria-hidden="true" />
                )}
              </span>

              {hasExpandableTools ? (
                <CollapsibleTrigger className="group/live flex min-w-0 flex-1 items-center gap-2 text-start focus-visible:outline-2 focus-visible:outline-ring">
                  <span className="shrink-0 font-medium">{label}</span>
                  {headline && (
                    <span className="min-w-0 flex-1 truncate font-mono text-[11.5px] text-muted-foreground">
                      {headline}
                    </span>
                  )}
                  {activeTools.length > 1 && (
                    <span className="shrink-0 rounded-full bg-background px-1.5 py-0.5 text-[10.5px] text-muted-foreground ring-1 ring-border/70">
                      {activeTools.length} 项进行中
                    </span>
                  )}
                  <ChevronRight
                    aria-hidden="true"
                    className="size-3.5 shrink-0 text-muted-foreground motion-safe:transition-transform group-data-[state=open]/live:rotate-90"
                  />
                </CollapsibleTrigger>
              ) : (
                <div className="flex min-w-0 flex-1 items-center gap-2">
                  {isPaused || isStopping ? (
                    <span className="font-medium">{label}</span>
                  ) : (
                    <Shimmer className="text-xs font-medium">{label}</Shimmer>
                  )}
                  {headline && (
                    <span className="min-w-0 flex-1 truncate text-muted-foreground">{headline}</span>
                  )}
                </div>
              )}

              {elapsed && (
                <span className="shrink-0 font-mono text-[11px] text-muted-foreground tabular-nums">
                  {elapsed}
                </span>
              )}
            </div>

            {hasExpandableTools && (
              <CollapsibleContent className="mt-2 space-y-1 border-t border-border/60 pt-2">
                {activeTools.map((tool) => (
                  <div key={tool.callId} className="flex min-w-0 items-center gap-2 px-1 py-0.5 text-[11.5px]">
                    {tool.state === "awaitingApproval" ? (
                      <CirclePause className="size-3 shrink-0 text-amber-700" aria-hidden="true" />
                    ) : (
                      <Terminal className="size-3 shrink-0 text-primary" aria-hidden="true" />
                    )}
                    <span className="shrink-0 font-medium text-foreground">{tool.name}</span>
                    {tool.summary && tool.summary !== tool.name && (
                      <span className="min-w-0 flex-1 truncate font-mono text-[11px] text-muted-foreground">
                        {tool.summary}
                      </span>
                    )}
                    <span className="shrink-0 text-[10.5px] text-muted-foreground">
                      {tool.state === "awaitingApproval"
                        ? "等待审批"
                        : tool.state === "cancelling"
                          ? "停止中"
                          : "执行中"}
                    </span>
                  </div>
                ))}
              </CollapsibleContent>
            )}
          </div>
        </Collapsible>
      </div>
    </div>
  )
}

function useElapsedTimer(startedAtSec?: number) {
  const [nowMs, setNowMs] = useState(() => Date.now())
  useEffect(() => {
    if (!startedAtSec) return
    setNowMs(Date.now())
    const timer = window.setInterval(() => setNowMs(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [startedAtSec])

  if (!startedAtSec) return null
  const deltaMs = Math.max(0, nowMs - startedAtSec * 1000)
  return formatDuration(deltaMs)
}
