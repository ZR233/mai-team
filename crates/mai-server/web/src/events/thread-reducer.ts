import type {
  InteractionRequest,
  ThreadNotificationEnvelope,
  ThreadSnapshot,
  ThreadTurnHistory,
} from "@/events/thread-events.generated"

/** 订阅不能构成连续视图时，让控制器重新订阅并回读历史。 */
export class ThreadProjectionError extends Error {}

/** 完整产品快照仍须逐项验证 Thread 所有权。 */
export function validateThreadSnapshot(threadId: string, snapshot: ThreadSnapshot): ThreadSnapshot {
  if (snapshot.thread.id !== threadId) {
    throw new ThreadProjectionError(`Thread snapshot mismatch: expected ${threadId}, got ${snapshot.thread.id}`)
  }
  if (snapshot.activeTurn && snapshot.activeTurn.threadId !== threadId) {
    throw new ThreadProjectionError(`Active Turn belongs to Thread ${snapshot.activeTurn.threadId}, expected ${threadId}`)
  }
  if (snapshot.runtime && snapshot.runtime.threadId !== threadId) {
    throw new ThreadProjectionError(`Runtime snapshot belongs to Thread ${snapshot.runtime.threadId}, expected ${threadId}`)
  }
  for (const interaction of snapshot.interactions) validateInteractionOwner(threadId, interaction)
  return snapshot
}

/** 水位属于原生广播，与持久化 commit revision 各自独立。 */
export function applyThreadNotification(
  current: ThreadSnapshot,
  epoch: string,
  lastEventSeq: number,
  envelope: ThreadNotificationEnvelope,
): ThreadSnapshot {
  const threadId = current.thread.id
  if (envelope.threadId !== threadId) {
    throw new ThreadProjectionError(`Thread notification mismatch: expected ${threadId}, got ${envelope.threadId}`)
  }
  if (envelope.epoch !== epoch) {
    throw new ThreadProjectionError(`Thread broadcast epoch changed from ${epoch} to ${envelope.epoch}`)
  }
  validateEventSeq(envelope.baseEventSeq)
  validateEventSeq(envelope.eventSeq)
  if (envelope.notification.type === "lagged") {
    throw new ThreadProjectionError(`Thread subscription lagged by ${envelope.notification.dropped} notifications`)
  }
  if (envelope.baseEventSeq !== lastEventSeq || envelope.eventSeq !== lastEventSeq + 1) {
    throw new ThreadProjectionError(`Thread event sequence gap after ${lastEventSeq}: ${envelope.baseEventSeq} -> ${envelope.eventSeq}`)
  }
  return validateThreadSnapshot(threadId, envelope.notification.snapshot)
}

export function validateEventSeq(sequence: number) {
  if (!Number.isSafeInteger(sequence) || sequence < 0) {
    throw new ThreadProjectionError("Thread event sequence must be a nonnegative safe integer")
  }
}

function validateInteractionOwner(threadId: string, interaction: InteractionRequest) {
  if (interaction.scope.threadId !== threadId) {
    throw new ThreadProjectionError(`Interaction ${interaction.interactionId} belongs to Thread ${interaction.scope.threadId}, expected ${threadId}`)
  }
}

/** 实时预览只能属于同一快照的活动 Turn。 */
export function validateLiveTurn(snapshot: ThreadSnapshot, live: ThreadTurnHistory | null | undefined): ThreadTurnHistory | null {
  if (!live) return null
  if (live.turn.threadId !== snapshot.thread.id || live.turn.id !== snapshot.activeTurn?.id) {
    throw new ThreadProjectionError("Live preview crossed Thread or active Turn ownership")
  }
  for (const item of live.items) {
    if (item.threadId !== snapshot.thread.id || item.turnId !== live.turn.id) {
      throw new ThreadProjectionError("Live item crossed Thread or Turn ownership")
    }
  }
  return live
}
