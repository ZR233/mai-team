import { useCallback } from "react"
import { useStore } from "zustand"

import { isLiveThreadStatus } from "@/events/thread-observation"
import type { ThreadStore, ThreadStoreState } from "@/events/thread-store"
import { ConversationTimeline } from "@/features/timeline/components/conversation-timeline"
import { LiveActivityDock } from "@/features/timeline/components/live-activity-dock"

function refreshSignal(next: ThreadStoreState, previous: ThreadStoreState) {
  const before = previous.snapshot
  const after = next.snapshot
  if (!after) return false
  return (
    !before
    || (next.connection === "live" && previous.connection !== "live")
    || next.archiveThrough !== previous.archiveThrough
    || next.durableCursor !== previous.durableCursor
    || before.activeTurn?.id !== after.activeTurn?.id
    || before.activeTurn?.revision !== after.activeTurn?.revision
    || before.thread.status !== after.thread.status
    || before.activity?.tools?.latestStarted?.callId !== after.activity?.tools?.latestStarted?.callId
  )
}

export function WorkspaceTimeline({
  threadId,
  store,
  onRegisterRefresh,
  onLoadedSkillsChange,
}: {
  threadId: string
  store: ThreadStore
  onRegisterRefresh?: (refresh: () => void) => void
  onLoadedSkillsChange?: (skills: readonly string[]) => void
}) {
  const snapshot = useStore(store, (state) => state.snapshot)
  const subscribe = useCallback(
    (refresh: () => void) =>
      store.subscribe((next, previous) => {
        if (refreshSignal(next, previous)) refresh()
      }),
    [store],
  )
  const turn = snapshot?.activeTurn
  const activeTurn = turn?.state.kind === "queued" || turn?.state.kind === "running" ? turn : undefined
  const activity = activeTurn && snapshot?.activity?.turnId === activeTurn.id ? snapshot.activity : undefined
  const status = snapshot?.thread.status
  const live = Boolean(activeTurn || (status && isLiveThreadStatus(status)))

  return (
    <ConversationTimeline
      key={threadId}
      source={{ kind: "thread", threadId }}
      subscribe={subscribe}
      activeTurnId={activeTurn?.id}
      observation={snapshot?.observation}
      onRegisterRefresh={onRegisterRefresh}
      onLoadedSkillsChange={onLoadedSkillsChange}
      activity={live ? <LiveActivityDock turn={activeTurn} status={status} activity={activity} /> : undefined}
    />
  )
}
