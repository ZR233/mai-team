import { Bot, User } from "lucide-react"
import { memo, useMemo } from "react"

import { Markdown } from "@/components/markdown"
import { Badge } from "@/components/ui/badge"
import type { ThreadActivity, ThreadItem, ThreadSnapshot, ThreadStatus, Turn } from "@/events/thread-events.generated"

import { ThreadActivityRow } from "./thread-activity-row"
import { buildTimelineEntries, type TimelineEntry } from "./timeline-entries"
import { buildToolActivity } from "./tool-activity"
import { WorkGroupView, WorkMemberView } from "./work-group"

export function ThreadTimeline({ snapshot, items }: { snapshot: ThreadSnapshot | null; items: ThreadItem[] }) {
  return <TimelineEntriesView items={items} activeTurn={snapshot?.activeTurn} progress={snapshot?.runtime?.progress}
    status={snapshot?.thread.status} activity={snapshot?.activity} />
}

interface LiveProps {
  activeTurn?: Turn
  progress?: string
  status?: ThreadStatus
  activity?: ThreadActivity
}

export function TimelineEntriesView({ items, ...live }: LiveProps & { items: ThreadItem[] }) {
  const entries = useMemo(() => buildTimelineEntries(items), [items])
  return <TimelineProjectionView entries={entries} {...live} />
}

export function TimelineProjectionView({ entries, activeTurn, progress, status, activity }: LiveProps & { entries: TimelineEntry[] }) {
  const visibleCallIds = useMemo(() => {
    const ids = new Set<string>()
    for (const entry of entries) {
      if (entry.kind === "item") {
        const state = entry.item.state
        if (state?.kind === "tool") {
          if (state.data?.invocation?.toolCallId) ids.add(state.data.invocation.toolCallId)
          if (state.data?.invocation?.callId) ids.add(state.data.invocation.callId)
        }
      } else {
        const pending = [...entry.group.members]
        while (pending.length) {
          const member = pending.pop()!
          for (const id of member.tool?.callIds ?? []) ids.add(id)
          for (const child of member.children) pending.push(child)
        }
      }
    }
    return ids
  }, [entries])
  const live = Boolean(activity || activeTurn?.state.kind === "running" || (status && !["idle", "closed", "faulted"].includes(status)))
  if (!entries.length && !live) return <p className="py-12 text-center text-sm text-muted-foreground">No Thread activity yet.</p>
  return <div role="feed" aria-label="Conversation timeline" className="mx-auto flex w-full min-w-0 max-w-4xl flex-col gap-3 py-5">
    <TimelineHistory entries={entries} />
    {live && <ThreadActivityRow turn={activeTurn} progress={progress} status={status} activity={activity} visibleCallIds={visibleCallIds} />}
  </div>
}

const TimelineHistory = memo(function TimelineHistory({ entries }: { entries: TimelineEntry[] }) {
  return entries.map((entry) => entry.kind === "workGroup"
    ? <WorkGroupView key={entry.key} group={entry.group} />
    : <ThreadItemCard key={entry.key} item={entry.item} />)
})

function ThreadItemCard({ item }: { item: ThreadItem }) {
  const state = item.state
  if (state?.kind === "text" && typeof state.data?.text === "string") {
    const user = state.data.channel === "user"
    const final = state.data.channel === "final"
    return <TimelineMessage icon={user ? User : Bot} label={user ? "You" : final ? "Mai Team · Final" : "Mai Team · Commentary"}
      ariaLabel={user ? "You message" : final ? "Mai Team response" : "Mai Team update"}
      status={state.data.lifecycle?.kind ?? "completed"} variant={user ? "user" : "response"}>
      <Markdown variant={user ? undefined : "response"}>{state.data.text}</Markdown>
    </TimelineMessage>
  }
  if (state?.kind === "contextCompaction" && state.data) {
    const { beforeTokens, afterTokens } = state.data
    return <div className="flex items-center justify-between gap-2 border-y px-2 py-1.5 text-xs text-muted-foreground">
      <span>Context compacted</span>
      {beforeTokens != null && afterTokens != null && <span className="font-mono">{beforeTokens} → {afterTokens}</span>}
    </div>
  }
  return <WorkMemberView member={{ item, tool: state?.kind === "tool" ? buildToolActivity({ ...item, state }) : undefined, children: [] }} />
}

function TimelineMessage({ icon: Icon, label, ariaLabel, status, variant, children }: { icon: typeof Bot; label: string; ariaLabel: string; status: string; variant: "user" | "response"; children: React.ReactNode }) {
  const user = variant === "user"
  return (
    <article
      aria-label={ariaLabel}
      data-timeline-entry="message"
      data-priority={user ? "normal" : "primary"}
      className={user ? "max-w-[85%] min-w-0 self-end rounded-lg bg-muted/55 px-4 py-3" : "min-w-0 px-1 py-3 sm:py-4"}
    >
      <header className="mb-2 flex items-center gap-2 text-xs text-muted-foreground">
        <Icon className="size-3.5 shrink-0" aria-hidden="true" />
        <span className="font-medium text-foreground">{label}</span>
        {status !== "completed" && <Badge variant="secondary">{status}</Badge>}
      </header>
      {children}
    </article>
  )
}

/** 有界归档正文复用主线消息布局；阶段文本单独显示，不折叠进工具组。 */
export function ArchivedTimelineMessage({ channel, text }: { channel: "user" | "commentary" | "final"; text: string }) {
  const user = channel === "user"
  if (channel === "commentary") return <article aria-label="Mai Team update" data-timeline-entry="message" data-priority="secondary" className="min-w-0 border-s-2 border-border py-1 ps-3">
    <header className="mb-1 text-xs font-medium text-muted-foreground">Progress update</header>
    <Markdown variant="auxiliary">{text}</Markdown>
  </article>
  if (!user) return <article aria-label="Mai Team response" data-timeline-entry="message" data-priority="primary" className="min-w-0 py-3 sm:py-4">
    <Markdown variant="response">{text}</Markdown>
  </article>
  return <TimelineMessage icon={user ? User : Bot} label={user ? "You" : "Mai Team"}
    ariaLabel={user ? "You message" : "Mai Team response"} status="completed" variant={user ? "user" : "response"}>
    <Markdown variant={user ? undefined : "response"}>{text}</Markdown>
  </TimelineMessage>
}
