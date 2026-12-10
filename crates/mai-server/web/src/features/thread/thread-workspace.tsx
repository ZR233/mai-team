import { useCallback, useRef } from "react"
import { useStore } from "zustand"
import { useShallow } from "zustand/react/shallow"

import type { AgentDetail } from "@/api/product-types"
import { ConnectionStatus, StatusBadge } from "@/components/status"
import { WorkspaceHeader, type WorkspaceCrumb } from "@/components/workspace-header"
import { useThreadStore } from "@/events/use-thread-events"
import { agentCanRunThread, agentPresentationStatus } from "@/features/agents/agent-lifecycle"
import { AgentModelDialog } from "@/features/agents/agent-model-dialog"

import { ThreadComposer } from "./thread-composer"
import { contextPercent, formatContextSummary, ThreadSessionPopover } from "./thread-session-popover"
import { WorkspaceTimeline } from "./thread-timeline"

const NO_ACTIVE_SKILLS: readonly string[] = []

interface ThreadWorkspaceProps {
  agent: AgentDetail
  onSend(message: string, skillMentions: string[]): Promise<unknown>
  onStop?(turnId: string): Promise<unknown>
  onAgentUpdated?(): Promise<unknown>
  headerActions?: React.ReactNode
  skillsEndpoint?: string
  workspaceCrumbs?: WorkspaceCrumb[]
}

export function ThreadWorkspace(props: ThreadWorkspaceProps) {
  return <ThreadWorkspaceSession key={props.agent.id} {...props} />
}

function ThreadWorkspaceSession({
  agent,
  onSend,
  onStop,
  onAgentUpdated,
  headerActions,
  skillsEndpoint = "/skills",
  workspaceCrumbs,
}: ThreadWorkspaceProps) {
  const threadId = agent.id
  const store = useThreadStore(threadId)
  const refreshTimelineRef = useRef<(() => void) | null>(null)
  const registerRefresh = useCallback((refresh: () => void) => {
    refreshTimelineRef.current = refresh
  }, [])

  const live = useStore(
    store,
    useShallow(({ snapshot, connection, connectionMessage }) => ({
      activeTurnId: snapshot?.activeTurn?.id ?? null,
      activityKind: snapshot?.activity?.kind,
      runtime: snapshot?.runtime,
      threadStatus: snapshot?.thread.status,
      connection,
      connectionMessage,
    })),
  )

  const { activeTurnId } = live
  const canRun = agentCanRunThread(agent, live.threadStatus)
  const activeSkills = live.runtime?.activeSkills ?? NO_ACTIVE_SKILLS
  const presentationStatus = agentPresentationStatus(
    agent,
    live.threadStatus ? { status: live.threadStatus, activityKind: live.activityKind } : undefined,
  )
  const totalTokens = live.runtime?.usage.totalTokens ?? agent.usage.totalTokens
  const modelName = live.runtime?.usage.model || agent.model
  const ctxSummary = formatContextSummary(live.runtime?.usage.latestContextTokens, live.runtime?.usage.contextWindow)
  const ctxPct = contextPercent(live.runtime?.usage.latestContextTokens, live.runtime?.usage.contextWindow)

  const sessionPopover = (
    <ThreadSessionPopover
      connection={live.connection}
      connectionMessage={live.connectionMessage}
      model={modelName}
      totalTokens={totalTokens}
      latestContextTokens={live.runtime?.usage.latestContextTokens}
      contextWindow={live.runtime?.usage.contextWindow}
      activeSkills={activeSkills}
      onRefresh={() => refreshTimelineRef.current?.()}
    />
  )

  const statusHint = (
    <div className="flex min-w-0 items-center gap-2 text-[11.5px] text-muted-foreground">
      {live.connection !== "live" && (
        <ConnectionStatus status={live.connection} message={live.connectionMessage} />
      )}
      {ctxSummary && (
        <span className="hidden font-mono text-[11px] text-muted-foreground/80 tabular-nums sm:inline">
          上下文 {ctxSummary} ({ctxPct}%)
        </span>
      )}
    </div>
  )

  return (
    <section className="flex h-full min-h-0 min-w-0 flex-1 flex-col bg-background">
      {workspaceCrumbs ? (
        <WorkspaceHeader
          crumbs={workspaceCrumbs}
          actions={
            <>
              <StatusBadge status={presentationStatus} />
              {onAgentUpdated && <AgentModelDialog agent={agent} onSaved={onAgentUpdated} />}
              {sessionPopover}
              {headerActions}
            </>
          }
        />
      ) : (
        <header className="flex min-h-14 shrink-0 items-center gap-3 border-b bg-background px-4 md:px-6">
          <div className="flex size-8 items-center justify-center rounded-lg bg-primary text-sm font-semibold text-primary-foreground">
            {agent.name.slice(0, 1).toUpperCase()}
          </div>
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-2">
              <h2 className="truncate text-sm font-semibold">{agent.name}</h2>
              <StatusBadge status={presentationStatus} />
            </div>
            <p className="truncate text-xs text-muted-foreground">
              {agent.role || "agent"} · {agent.provider_name} / {modelName}
            </p>
          </div>
          {onAgentUpdated && <AgentModelDialog agent={agent} onSaved={onAgentUpdated} />}
          {sessionPopover}
          {headerActions}
        </header>
      )}

      <WorkspaceTimeline threadId={threadId} store={store} onRegisterRefresh={registerRefresh} />

      <ThreadComposer
        threadId={threadId}
        skillsEndpoint={skillsEndpoint}
        canSend={canRun}
        onSend={onSend}
        stop={activeTurnId && onStop ? () => onStop(activeTurnId) : undefined}
        statusHint={statusHint}
      />
    </section>
  )
}
