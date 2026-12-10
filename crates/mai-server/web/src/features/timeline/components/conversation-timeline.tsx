import { ArrowDown, History, MessageSquare, RefreshCw, TriangleAlert } from "lucide-react"
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react"
import { Virtuoso, type ContextProp, type VirtuosoHandle } from "react-virtuoso"

import { ApiError } from "@/api/client"
import { Alert } from "@/components/ui/alert"
import { Button } from "@/components/ui/button"
import { Spinner } from "@/components/ui/spinner"
import type { ThreadObservation } from "@/events/thread-events.generated"
import { observationNotice } from "@/events/thread-observation"
import { THREAD_READING_AXIS } from "@/features/thread/thread-reading-axis"

import { timelinePath, type TimelineItem, type TimelineSourceRef } from "../api/timeline-api"
import { useEarlierHistory } from "../hooks/use-earlier-history"
import { TimelineRowState, TimelineSourceInvalidated } from "../hooks/use-timeline-row-state"
import { EarlierCursorError, useTimelineWindow, type SubscribeTimeline } from "../hooks/use-timeline-window"
import { MessageEntry } from "./message-entry"
import { NoticeEntry } from "./notice-entry"
import { WorkGroupEntry } from "./work-group-entry"

const FIRST_INDEX = 1_000_000_000
const INITIAL_POSITION = { index: "LAST", align: "end" } as const

const entryKey = (_index: number, item: TimelineItem) => item.key

interface ListContext {
  empty: ReactNode
  header: ReactNode
}

function EmptyPlaceholder({ context }: ContextProp<ListContext>) {
  return <div className={THREAD_READING_AXIS}>{context?.empty}</div>
}

function ListHeader({ context }: ContextProp<ListContext>) {
  if (!context?.header) return null
  return <div className={THREAD_READING_AXIS}>{context.header}</div>
}

function ListFooter() {
  return <div className="h-3" aria-hidden="true" />
}

const listComponents = {
  EmptyPlaceholder,
  Header: ListHeader,
  Footer: ListFooter,
}

export interface ConversationTimelineProps {
  source: TimelineSourceRef
  subscribe?: SubscribeTimeline
  sourceVersion?: string
  activeTurnId?: string
  activity?: ReactNode
  observation?: ThreadObservation
  /** 紧凑模式（用于 Review 抽屉/内嵌面板）。 */
  compact?: boolean
  /** 将刷新函数暴露给外部顶栏（如会话信息菜单）。 */
  onRegisterRefresh?: (refresh: () => void) => void
  /** 将时间线中已观测到的加载技能回传给会话状态栏。 */
  onLoadedSkillsChange?: (skills: readonly string[]) => void
}

/**
 * 统一会话时间线容器（Chat / Tasks / Projects / Review 共用）：
 * - L1 天然封组主阅读流 + L2 工作组按需分页 + L3 结构化详情；
 * - Virtuoso 唯一虚拟滚动权威，支持零跳动前插与阅读意图锁定；
 * - 无常驻顶部操作条，更早历史无缝融入顶部滚动流，仅在必要时呈现紧凑状态提示。
 */
export function ConversationTimeline({
  source,
  subscribe,
  sourceVersion,
  activeTurnId,
  activity,
  observation,
  compact = false,
  onRegisterRefresh,
  onLoadedSkillsChange,
}: ConversationTimelineProps) {
  const path = timelinePath(source)
  const timeline = useTimelineWindow(path, subscribe, sourceVersion)
  const unavailable = timeline.tailError instanceof ApiError && timeline.tailError.status === 404
  const earlier = useEarlierHistory(timeline, unavailable)
  const observationStatus = observation ? observationNotice(observation) : null
  // 全新未对话会话仅有初始系统上下文替换标记时，归为空态以呈现友好的新会话引导。
  const visibleItems = useMemo(() => {
    if (
      timeline.nextBefore === null
      && timeline.items.length > 0
      && timeline.items.every((item) => item.kind === "notice" && item.reason === "context_changed")
    ) {
      return []
    }
    return timeline.items
  }, [timeline.items, timeline.nextBefore])

  const { retryTail, loadedSkills } = timeline
  useEffect(() => {
    onRegisterRefresh?.(retryTail)
  }, [onRegisterRefresh, retryTail])
  useEffect(() => {
    onLoadedSkillsChange?.(loadedSkills)
  }, [onLoadedSkillsChange, loadedSkills])

  const topHeader = useMemo(() => {
    if (unavailable || timeline.reloadSuggested) return null
    if (timeline.loadingOlder) {
      return (
        <div role="status" className="flex items-center justify-center gap-2 py-3 text-xs text-muted-foreground">
          <Spinner aria-hidden="true" className="size-3.5 motion-reduce:animate-none" />
          <span>正在加载更早的对话…</span>
        </div>
      )
    }
    if (timeline.olderError) {
      return (
        <div role="alert" className="my-2 flex flex-wrap items-center justify-center gap-2 rounded-xl border border-destructive/30 bg-destructive/5 px-3 py-2 text-xs text-destructive">
          <span>
            {timeline.olderError instanceof EarlierCursorError
              ? timeline.olderError.message
              : `加载更早历史失败：${timeline.olderError.message}`}
          </span>
          <Button type="button" variant="outline" size="xs" onClick={timeline.loadEarlier}>
            重试
          </Button>
        </div>
      )
    }
    if (timeline.nextBefore !== null) {
      return (
        <div className="flex justify-center py-2.5">
          <Button
            type="button"
            variant="ghost"
            size="xs"
            className="rounded-full border border-border/70 bg-background px-3 text-xs text-muted-foreground hover:text-foreground"
            onClick={timeline.loadEarlier}
          >
            <History className="size-3.5" aria-hidden="true" />
            {earlier.limited ? "继续加载更早记录" : "加载更早记录"}
          </Button>
        </div>
      )
    }
    if (visibleItems.length > 0 && timeline.durableThrough !== null) {
      return (
        <div className="flex items-center gap-3 py-3 text-[11px] text-muted-foreground/70">
          <div className="h-px flex-1 bg-border/60" />
          <span>已到达会话起点</span>
          <div className="h-px flex-1 bg-border/60" />
        </div>
      )
    }
    return null
  }, [
    unavailable,
    timeline.reloadSuggested,
    timeline.loadingOlder,
    timeline.olderError,
    timeline.nextBefore,
    timeline.loadEarlier,
    visibleItems.length,
    timeline.durableThrough,
    earlier.limited,
  ])

  const empty = useMemo(() => {
    if (timeline.pending) {
      return (
        <div role="status" className="flex flex-col items-center justify-center gap-2.5 py-16 text-sm text-muted-foreground">
          <Spinner aria-hidden="true" className="size-4 motion-reduce:animate-none" />
          <span>正在加载会话记录…</span>
        </div>
      )
    }
    if (activity || timeline.tailError || timeline.reloadSuggested) return null
    if (timeline.durableThrough === null || timeline.nextBefore !== null) return null

    const message =
      observationStatus
      ?? (timeline.availability === "waiting"
        ? "正在等待审查任务启动与输入…"
        : timeline.availability === "unavailable"
          ? "该次运行暂无已提交的活动记录。"
          : "开始一段新对话")

    const subtitle =
      !observationStatus && timeline.availability === "ready"
        ? "在下方输入你的任务或问题，智能体的阶段进展与执行结果将清晰呈现于此。"
        : null

    return (
      <div role="status" className="flex flex-col items-center justify-center gap-2 py-16 text-center">
        <span className="flex size-10 items-center justify-center rounded-2xl border bg-muted/40 text-muted-foreground">
          <MessageSquare className="size-5" aria-hidden="true" />
        </span>
        <p className="text-sm font-medium text-foreground">{message}</p>
        {subtitle && <p className="max-w-sm text-xs leading-5 text-muted-foreground">{subtitle}</p>}
      </div>
    )
  }, [
    timeline.pending,
    timeline.tailError,
    timeline.reloadSuggested,
    timeline.durableThrough,
    timeline.nextBefore,
    timeline.availability,
    activity,
    observationStatus,
  ])

  const listContext = useMemo<ListContext>(() => ({ empty, header: topHeader }), [empty, topHeader])

  return (
    <section aria-label="会话时间线" className="flex min-h-0 min-w-0 flex-1 flex-col">
      {(timeline.tailError || timeline.reloadSuggested) && (
        <div className={`${THREAD_READING_AXIS} shrink-0 pt-2`}>
          {timeline.tailError && (
            <Alert variant="destructive" className="flex flex-wrap items-center gap-x-3 gap-y-1.5 py-2 text-xs">
              <TriangleAlert className="size-4 shrink-0" aria-hidden="true" />
              <div className="min-w-0 flex-1 wrap-anywhere">
                {unavailable
                  ? "会话不存在或已删除。"
                  : timeline.durableThrough !== null
                    ? "刷新最新记录失败。"
                    : "加载会话历史失败。"}
                {!unavailable && timeline.tailError.message && (
                  <p className="mt-0.5 text-[11.5px] opacity-90">{timeline.tailError.message}</p>
                )}
              </div>
              {!unavailable && (
                <Button type="button" variant="outline" size="xs" onClick={timeline.retryTail}>
                  <RefreshCw className="size-3" aria-hidden="true" /> 重试
                </Button>
              )}
            </Alert>
          )}
          {timeline.reloadSuggested && (
            <Alert role="status" className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1.5 bg-muted/40 py-2 text-xs">
              <span className="min-w-0 flex-1 text-foreground">
                会话历史发生了切换或大段更新，请重新同步以查看最新完整记录。
              </span>
              <Button type="button" variant="outline" size="xs" onClick={timeline.resync}>
                <RefreshCw className="size-3" aria-hidden="true" /> 重新加载最新
              </Button>
            </Alert>
          )}
        </div>
      )}

      <div role="feed" aria-label="会话时间线" className="flex min-h-0 min-w-0 flex-1 flex-col">
        <TimelineSourceInvalidated.Provider value={timeline.sourceInvalidated}>
          <VirtualFeed
            key={timeline.viewKey}
            items={visibleItems}
            context={listContext}
            compact={compact}
            scrollerRef={earlier.scrollerRef}
            onMeasured={earlier.onMeasured}
            renderItem={(item) => {
              const detailBase = timeline.reloadSuggested ? null : path
              if (item.kind === "message") {
                return <MessageEntry timelinePath={detailBase} item={item} />
              }
              if (item.kind === "work_group") {
                return (
                  <WorkGroupEntry
                    timelinePath={detailBase}
                    item={item}
                    active={Boolean(activeTurnId && item.turn_id === activeTurnId)}
                  />
                )
              }
              return <NoticeEntry timelinePath={detailBase} item={item} />
            }}
          />
        </TimelineSourceInvalidated.Provider>
        {!unavailable && activity}
      </div>
    </section>
  )
}

function VirtualFeed({
  items,
  context,
  compact,
  scrollerRef,
  onMeasured,
  renderItem,
}: {
  items: TimelineItem[]
  context: ListContext
  compact: boolean
  scrollerRef(node: HTMLElement | Window | null): void
  onMeasured(): void
  renderItem(item: TimelineItem): ReactNode
}) {
  const list = useRef<VirtuosoHandle>(null)
  const rowState = useMemo(() => new Map<string, boolean | number>(), [])
  const [atBottom, setAtBottom] = useState(true)
  const [hasUnreadBelow, setHasUnreadBelow] = useState(false)
  const [jumpFocused, setJumpFocused] = useState(false)
  const firstKey = items[0]?.key
  const lastKey = items[items.length - 1]?.key
  const prevLastKey = useRef(lastKey)
  const [head, setHead] = useState({ key: firstKey, index: FIRST_INDEX })

  let firstItemIndex = head.index
  if (firstKey !== head.key) {
    const prepended = head.key ? items.findIndex((item) => item.key === head.key) : -1
    firstItemIndex = prepended > 0 ? head.index - prepended : head.index
    setHead({ key: firstKey, index: firstItemIndex })
  }

  useEffect(() => {
    if (lastKey && prevLastKey.current && lastKey !== prevLastKey.current && !atBottom) {
      setHasUnreadBelow(true)
    }
    prevLastKey.current = lastKey
  }, [lastKey, atBottom])

  const handleAtBottomChange = (bottom: boolean) => {
    setAtBottom(bottom)
    if (bottom) setHasUnreadBelow(false)
  }

  return (
    <TimelineRowState.Provider value={rowState}>
      <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
        <Virtuoso
          key={items.length ? "entries" : "empty"}
          ref={list}
          scrollerRef={scrollerRef}
          totalListHeightChanged={onMeasured}
          tabIndex={0}
          className="min-h-0 min-w-0 flex-1 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
          components={listComponents}
          context={context}
          data={items}
          firstItemIndex={firstItemIndex}
          initialTopMostItemIndex={items.length ? INITIAL_POSITION : 0}
          computeItemKey={entryKey}
          followOutput={(isAtBottom) => (isAtBottom ? "smooth" : false)}
          atBottomStateChange={handleAtBottomChange}
          atBottomThreshold={48}
          increaseViewportBy={220}
          itemContent={(_index, item) => (
            <div className={`${THREAD_READING_AXIS} flex flex-col ${compact ? "py-2" : "py-3"}`}>
              {renderItem(item)}
            </div>
          )}
        />
        <div className={`${THREAD_READING_AXIS} pointer-events-none relative h-0 shrink-0`}>
          {items.length > 0 && (!atBottom || jumpFocused) && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              aria-disabled={atBottom}
              className="pointer-events-auto absolute end-3 bottom-3 z-10 h-8 rounded-full border-border/90 bg-background/95 px-3 text-xs shadow-sm backdrop-blur-xs hover:bg-muted sm:end-6"
              onFocus={() => setJumpFocused(true)}
              onBlur={() => setJumpFocused(false)}
              onClick={() => {
                if (!atBottom) {
                  setHasUnreadBelow(false)
                  list.current?.scrollToIndex(INITIAL_POSITION)
                }
              }}
            >
              <ArrowDown className="size-3.5" aria-hidden="true" />
              {hasUnreadBelow ? "有新动态 · 回到底部" : "回到底部"}
            </Button>
          )}
        </div>
      </div>
    </TimelineRowState.Provider>
  )
}
