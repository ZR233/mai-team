import { useInfiniteQuery } from "@tanstack/react-query"
import {
  AlertCircle,
  BookOpen,
  Code2,
  FileDiff,
  GitBranch,
  Layers,
  LoaderCircle,
  Plug,
  Search,
  Sparkles,
  Terminal,
  Wrench,
  type LucideIcon,
} from "lucide-react"
import { useContext, useEffect } from "react"

import { ApiError } from "@/api/client"
import { Tool, ToolContent, ToolHeader } from "@/components/ai-elements/tool"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Spinner } from "@/components/ui/spinner"
import { cn } from "@/lib/utils"

import {
  getWorkGroupPage,
  type TimelineToolCategory,
  type TimelineToolStatus,
  type TimelineWorkGroupItem,
  type WorkGroupMember,
} from "../api/timeline-api"
import { TimelineSourceInvalidated, useTimelineRowState } from "../hooks/use-timeline-row-state"
import { formatDuration } from "../lib/merge-items"
import { DetailPanel } from "./detail-panel"

const categoryIcons: Record<TimelineToolCategory, LucideIcon> = {
  terminal: Terminal,
  program: Code2,
  patch: FileDiff,
  search: Search,
  git: GitBranch,
  note: BookOpen,
  skill: Sparkles,
  mcp: Plug,
  tool: Wrench,
}

function isProblem(status: TimelineToolStatus) {
  return status === "failed" || status === "cancelled" || status === "interrupted"
}

interface WorkGroupEntryProps {
  timelinePath: string | null
  item: TimelineWorkGroupItem
  active: boolean
}

/**
 * L1 折叠工作组 + L2 成员按需分页。
 *
 * 折叠态仅渲染单行克制导轨（步数 + 工具类别分布 + 耗时 + 失败标识）；
 * 点击展开后按需加载组内成员（每页 32 条），支持「仅看失败」筛选。
 */
export function WorkGroupEntry({ timelinePath, item, active }: WorkGroupEntryProps) {
  const [expanded, setExpanded] = useTimelineRowState<boolean>(`wg:open:${item.key}`, false)
  const [failuresOnly, setFailuresOnly] = useTimelineRowState<boolean>(`wg:fail:${item.key}`, false)

  const duration = formatDuration(item.duration_ms)
  const highlightText = item.highlights
    .map((h) => (h.count > 1 ? `${h.label} ×${h.count}` : h.label))
    .join(" · ")
  const running = item.running_count > 0 && active

  return (
    <div data-timeline-entry="work-group" className="my-0.5 w-full min-w-0">
      <Tool open={expanded} onOpenChange={setExpanded}>
        <ToolHeader
          className={cn(
            "min-h-9 rounded-xl border px-3 py-1.5 text-xs",
            item.failed_count > 0
              ? "border-destructive/30 bg-destructive/[0.03] hover:bg-destructive/[0.06]"
              : running
                ? "border-primary/25 bg-primary/[0.03] hover:bg-primary/[0.06]"
                : "border-border/75 bg-muted/30 hover:bg-muted/60",
          )}
        >
          <span className="flex size-5 shrink-0 items-center justify-center rounded-md bg-background/80 ring-1 ring-border/70">
            {running ? (
              <LoaderCircle className="size-3.5 text-primary motion-safe:animate-spin" aria-hidden="true" />
            ) : item.failed_count > 0 ? (
              <AlertCircle className="size-3.5 text-destructive" aria-hidden="true" />
            ) : (
              <Layers className="size-3.5 text-muted-foreground" aria-hidden="true" />
            )}
          </span>

          <span className="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-0.5">
            <span className="font-medium text-foreground">
              {running ? "正在执行" : `已执行 ${item.step_count} 步`}
            </span>
            {highlightText && (
              <span className="truncate text-muted-foreground">{highlightText}</span>
            )}
            {item.failed_count > 0 && (
              <Badge variant="destructive" className="h-4.5 rounded-full px-1.5 text-[10.5px] font-medium">
                {item.failed_count} 项异常
              </Badge>
            )}
            {item.running_count > 0 && !active && (
              <Badge variant="secondary" className="h-4.5 rounded-full px-1.5 text-[10.5px] font-normal">
                封存时未完成
              </Badge>
            )}
          </span>

          {duration && (
            <span className="shrink-0 font-mono text-[11px] text-muted-foreground tabular-nums">
              {duration}
            </span>
          )}
        </ToolHeader>

        <ToolContent className="ms-3.5 mt-1.5 border-s border-border/80 ps-3 pb-1">
          {expanded && (
            <WorkGroupMembersBody
              timelinePath={timelinePath}
              item={item}
              failuresOnly={failuresOnly}
              onToggleFailuresOnly={() => setFailuresOnly(!failuresOnly)}
            />
          )}
        </ToolContent>
      </Tool>
    </div>
  )
}

function WorkGroupMembersBody({
  timelinePath,
  item,
  failuresOnly,
  onToggleFailuresOnly,
}: {
  timelinePath: string | null
  item: TimelineWorkGroupItem
  failuresOnly: boolean
  onToggleFailuresOnly(): void
}) {
  const onInvalidated = useContext(TimelineSourceInvalidated)
  const query = useInfiniteQuery({
    queryKey: ["timeline-work-group-v2", timelinePath, item.members_url, failuresOnly],
    queryFn: ({ pageParam, signal }) =>
      getWorkGroupPage(timelinePath!, item.members_url, {
        cursor: pageParam,
        limit: 32,
        failuresOnly,
        signal,
      }),
    initialPageParam: 0,
    getNextPageParam: (lastPage) => lastPage.next_cursor ?? undefined,
    enabled: Boolean(timelinePath),
    refetchOnMount: false,
    refetchOnReconnect: false,
    retry: false,
  })

  const stale = query.error instanceof ApiError && query.error.status === 409
  useEffect(() => {
    if (stale) onInvalidated?.()
  }, [stale, onInvalidated])

  const members = query.data?.pages.flatMap((page) => page.members) ?? []

  return (
    <div className="min-w-0 space-y-1">
      {item.failed_count > 0 && (
        <div className="flex items-center justify-between pb-1">
          <Button
            type="button"
            variant={failuresOnly ? "secondary" : "ghost"}
            size="xs"
            aria-pressed={failuresOnly}
            className="h-6 text-[11.5px]"
            onClick={onToggleFailuresOnly}
          >
            {failuresOnly ? "显示全部步骤" : `仅看异常 (${item.failed_count})`}
          </Button>
        </div>
      )}

      {query.isPending && (
        <div role="status" className="flex items-center gap-2 py-2 text-xs text-muted-foreground">
          <Spinner aria-hidden="true" className="size-3.5 motion-reduce:animate-none" />
          <span>正在加载执行步骤…</span>
        </div>
      )}

      {query.isError && (
        <div role="alert" className="flex flex-wrap items-center gap-2 rounded-lg border border-destructive/30 bg-destructive/5 px-2.5 py-1.5 text-xs text-destructive">
          <span className="min-w-0 flex-1 wrap-anywhere">加载执行步骤失败：{query.error.message}</span>
          {!stale && (
            <Button type="button" variant="outline" size="xs" onClick={() => void query.refetch()}>
              重试
            </Button>
          )}
        </div>
      )}

      {members.map((member) => (
        <WorkMemberRow key={member.key} timelinePath={timelinePath} member={member} />
      ))}

      {query.hasNextPage && (
        <div className="pt-1">
          <Button
            type="button"
            variant="ghost"
            size="xs"
            disabled={query.isFetchingNextPage}
            onClick={() => void query.fetchNextPage()}
            className="text-muted-foreground hover:text-foreground"
          >
            {query.isFetchingNextPage ? "正在加载更多步骤…" : "加载更多步骤"}
          </Button>
        </div>
      )}
    </div>
  )
}

function memberHasProblem(member: WorkGroupMember): boolean {
  return isProblem(member.status) || member.children.some(memberHasProblem)
}

function WorkMemberRow({
  timelinePath,
  member,
}: {
  timelinePath: string | null
  member: WorkGroupMember
}) {
  const [open, setOpen] = useTimelineRowState<boolean>(`wg:member:${member.key}`, false)
  const Icon = categoryIcons[member.category] ?? Wrench
  const problem = isProblem(member.status)
  const childProblem = !problem && member.children.some(memberHasProblem)
  const running = member.status === "running"
  const duration = formatDuration(member.duration_ms)
  const expandable = Boolean(member.detail || member.children.length > 0)
  const showSummary = member.summary && member.summary !== member.title

  const rowContent = (
    <>
      <span className="flex size-5 shrink-0 items-center justify-center">
        {running ? (
          <LoaderCircle className="size-3.5 text-primary motion-safe:animate-spin" aria-hidden="true" />
        ) : (
          <Icon
            aria-hidden="true"
            className={cn(
              "size-3.5",
              problem || childProblem ? "text-destructive" : "text-muted-foreground",
            )}
          />
        )}
      </span>

      <span className="flex min-w-0 flex-1 items-center gap-2">
        <span
          className={cn(
            "shrink-0 rounded-md px-1.5 py-0.5 text-[11px] font-medium",
            problem
              ? "bg-destructive/10 text-destructive"
              : "bg-muted/80 text-foreground/85",
          )}
        >
          {member.title}
        </span>
        {showSummary && (
          <span
            className={cn(
              "min-w-0 truncate text-xs",
              member.category === "terminal" || member.category === "patch" || member.category === "program"
                ? "font-mono text-[11.5px] text-foreground/85"
                : "text-muted-foreground",
            )}
            title={member.summary}
          >
            {member.summary}
          </span>
        )}
        {member.children.length > 0 && (
          <span
            className={cn(
              "shrink-0 rounded-full px-1.5 py-0.5 text-[10.5px] tabular-nums",
              childProblem
                ? "bg-destructive/10 font-medium text-destructive"
                : "bg-muted/70 text-muted-foreground",
            )}
          >
            {childProblem ? `${member.children.length} 项子步骤 · 有异常` : `${member.children.length} 项子步骤`}
          </span>
        )}
      </span>

      <span className="flex shrink-0 items-center gap-2 font-mono text-[11px] tabular-nums">
        {member.exit_code !== null && member.exit_code !== 0 && (
          <span className="rounded bg-destructive/10 px-1.5 py-0.5 text-destructive">
            exit {member.exit_code}
          </span>
        )}
        {member.status === "cancelled" && <span className="text-muted-foreground">已取消</span>}
        {member.status === "interrupted" && <span className="text-destructive">已中断</span>}
        {duration && <span className="text-muted-foreground">{duration}</span>}
      </span>
    </>
  )

  if (!expandable) {
    return (
      <div className="flex min-h-8 w-full min-w-0 items-center gap-2 rounded-lg px-2 py-1 text-xs">
        {rowContent}
      </div>
    )
  }

  return (
    <Tool open={open} onOpenChange={setOpen}>
      <ToolHeader className="min-h-8 px-2 py-1 text-xs">{rowContent}</ToolHeader>
      <ToolContent className="ms-3.5 border-s border-border/70 ps-3 pb-1.5">
        {open && (
          <div className="min-w-0 space-y-2">
            {member.detail && <DetailPanel timelinePath={timelinePath} detailUrl={member.detail} />}
            {member.children.length > 0 && (
              <div className="space-y-1 pt-0.5">
                {member.children.map((child) => (
                  <WorkMemberRow key={child.key} timelinePath={timelinePath} member={child} />
                ))}
              </div>
            )}
          </div>
        )}
      </ToolContent>
    </Tool>
  )
}
