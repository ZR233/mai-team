import type { AgentSummary } from "@/api/product-types"

import type { ThreadActivityKind, ThreadStatus } from "@/events/thread-events.generated"

export function agentCanRunThread(agent: AgentSummary, liveStatus?: ThreadStatus): boolean {
  if (agent.resource.state !== "ready") return false
  switch (liveStatus ?? agent.runtime?.thread.status) {
    case "idle":
    case "queued":
    case "running":
    case "waitingTool":
    case "waitingInteraction":
      return true
    case "cancelling":
    case "closing":
    case "closed":
    case "faulted":
    case undefined:
      return false
  }
}

export function agentPresentationStatus(agent: AgentSummary, live?: { status: ThreadStatus; activityKind?: ThreadActivityKind }): string {
  if (agent.resource.state !== "ready") return agent.resource.state
  const status = live?.status ?? agent.runtime?.thread.status
  const activityKind = live ? live.activityKind : agent.runtime?.activity?.kind
  if (status === "waitingTool" && activityKind === "awaitingApproval") return "awaitingApproval"
  return status ?? "unavailable"
}
