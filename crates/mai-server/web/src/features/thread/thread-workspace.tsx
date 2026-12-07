import { useStore } from "zustand"
import { useShallow } from "zustand/react/shallow"

import type { AgentDetail } from "@/api/product-types"
import { ConnectionStatus, StatusBadge } from "@/components/status"
import { Progress } from "@/components/ui/progress"
import { WorkspaceHeader, type WorkspaceCrumb } from "@/components/workspace-header"
import { useThreadStore } from "@/events/use-thread-events"
import { agentCanRunThread, agentPresentationStatus } from "@/features/agents/agent-lifecycle"
import { AgentModelDialog } from "@/features/agents/agent-model-dialog"
import { ActiveSkillsStatus } from "@/features/thread/active-skills-status"

import { ThreadComposer } from "./thread-composer"
import { WorkspaceTimeline } from "./timeline/workspace-timeline"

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

function ThreadWorkspaceSession({ agent, onSend, onStop, onAgentUpdated, headerActions, skillsEndpoint = "/skills", workspaceCrumbs }: ThreadWorkspaceProps) {
  // 产品 Thread 的身份就是 Agent 身份：`/threads/{id}/*` 以 agent id 作为 thread id。
  const threadId = agent.id
  const store = useThreadStore(threadId)
  const live = useStore(store, useShallow(({ snapshot, connection, connectionMessage }) => ({
    activeTurnId: snapshot?.activeTurn?.id ?? null,
    activityKind: snapshot?.activity?.kind,
    runtime: snapshot?.runtime,
    threadStatus: snapshot?.thread.status,
    connection,
    connectionMessage,
  })))
  const { activeTurnId } = live
  const canRun = agentCanRunThread(agent, live.threadStatus)
  const activeSkills = live.runtime?.activeSkills ?? NO_ACTIVE_SKILLS
  const presentationStatus = agentPresentationStatus(agent, live.threadStatus ? { status: live.threadStatus, activityKind: live.activityKind } : undefined)
  const totalTokens = live.runtime?.usage.totalTokens ?? agent.usage.totalTokens

  return <section className="flex h-full min-h-0 min-w-0 flex-1 flex-col bg-background">
    {workspaceCrumbs ? <WorkspaceHeader crumbs={workspaceCrumbs} actions={<><StatusBadge status={presentationStatus} />{onAgentUpdated && <AgentModelDialog agent={agent} onSaved={onAgentUpdated} />}{headerActions}</>} /> : <header className="flex min-h-14 shrink-0 items-center gap-3 border-b px-4 md:px-6"><div className="flex size-8 items-center justify-center rounded-lg bg-primary font-semibold text-primary-foreground">{agent.name.slice(0, 1).toUpperCase()}</div><div className="min-w-0 flex-1"><div className="flex items-center gap-2"><h2 className="truncate text-sm font-semibold">{agent.name}</h2><StatusBadge status={presentationStatus} /></div><p className="truncate text-xs text-muted-foreground">{agent.role || "agent"} · {agent.provider_name} / {agent.model}</p></div>{onAgentUpdated && <AgentModelDialog agent={agent} onSaved={onAgentUpdated} />}{headerActions}</header>}
    <WorkspaceTimeline threadId={threadId} store={store} />
    <ThreadComposer threadId={threadId} skillsEndpoint={skillsEndpoint} canSend={canRun} onSend={onSend}
      stop={activeTurnId && onStop ? () => onStop(activeTurnId) : undefined}
      diagnostics={<div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1 pt-2 text-xs text-muted-foreground">
        {live.connection !== "live" && <ConnectionStatus status={live.connection} message={live.connectionMessage} />}
        <details className="ms-auto min-w-0">
          <summary className="cursor-pointer rounded-sm py-1 focus-visible:ring-2 focus-visible:ring-ring">Session details</summary>
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1 py-1 [overflow-wrap:anywhere]">
            {live.connection === "live" && <ConnectionStatus status={live.connection} message={live.connectionMessage} />}
            <ActiveSkillsStatus skills={activeSkills} />
            <span>Model <strong className="font-medium text-foreground">{live.runtime?.usage.model || agent.model}</strong></span>
            <span>Tokens <strong className="font-medium text-foreground">{totalTokens.toLocaleString()}</strong></span>
            <span className="flex items-center gap-1.5">Context <strong className="font-medium text-foreground">{contextLabel(live.runtime?.usage.latestContextTokens, live.runtime?.usage.contextWindow)}</strong>
              <Progress aria-label="Context" className="w-12" value={contextPercent(live.runtime?.usage.latestContextTokens, live.runtime?.usage.contextWindow)} /></span>
          </div>
        </details>
      </div>} />
  </section>
}

function contextLabel(tokens?: number, window?: number) {
  if (!tokens && !window) return "—"
  const compact = (value?: number) => value ? value >= 1000 ? `${(value / 1000).toFixed(1)}K` : String(value) : "—"
  return `${compact(tokens)} / ${compact(window)}`
}

function contextPercent(tokens?: number, window?: number) {
  if (!tokens || !window) return 0
  return Math.min(100, Math.round((tokens / window) * 100))
}
