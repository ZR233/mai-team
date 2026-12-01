import type { ThreadNotificationEnvelope, ThreadSnapshot, ThreadSubscriptionUpdate, Turn } from "@/events/thread-events.generated"

export function snapshot(threadId = "thread-a", overrides: Partial<ThreadSnapshot> = {}): ThreadSnapshot {
  return {
    schemaVersion: 14, revision: 0,
    thread: { id: threadId, projectId: "", title: threadId, mode: "mode.simple", workspaceMode: "local",
      workspacePath: "", rootThreadId: threadId, role: "planner", agentPath: "root", status: "idle",
      createdAt: 1, updatedAt: 1, archived: false },
    interactions: [], ...overrides,
  }
}

export function turn(threadId = "thread-a", id = `${threadId}:turn`): Turn {
  return { id, threadId, revision: 0, state: { kind: "queued", data: { queuedAt: 2 } }, updatedAt: 2 }
}

export function initial(threadId = "thread-a", epoch = "epoch-a", lastEventSeq = 0): ThreadSubscriptionUpdate {
  return { type: "snapshot", snapshot: snapshot(threadId), epoch, lastEventSeq }
}

export function envelope(overrides: Partial<ThreadNotificationEnvelope> = {}): ThreadNotificationEnvelope {
  return { threadId: "thread-a", epoch: "epoch-a", baseEventSeq: 0, eventSeq: 1,
    notification: { type: "snapshotUpdated", snapshot: snapshot(), historyChanged: true }, ...overrides }
}
