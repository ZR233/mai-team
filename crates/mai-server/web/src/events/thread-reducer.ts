import {
  THREAD_SCHEMA_VERSION,
  type InteractionRequest,
  type ThreadNotificationEnvelope,
  type ThreadObservation,
  type ThreadSnapshot,
  type ThreadStatus,
} from "@/events/thread-events.generated"
import { isLiveObservation } from "@/events/thread-observation"

/**
 * Thread 投影错误：权威首帧或 typed 通知无法拼成连续视图。
 *
 * 任何不一致（Thread 身份、水位缺口、跨 Thread 载荷）都直接抛出而不是降级拼接，
 * 由事件控制器重新订阅并回到权威首帧。
 */
export class ThreadProjectionError extends Error {}

/**
 * 校验权威首帧属于目标 Thread，并逐项校验它携带的 typed 载荷所有权。
 *
 * 首帧是唯一的权威状态来源：历史 Turn/items 不在这里，由 `/threads/{id}/turns`
 * 的 typed page 单独读取。
 */
export function validateThreadSnapshot(threadId: string, snapshot: ThreadSnapshot): ThreadSnapshot {
  if (snapshot.schemaVersion !== THREAD_SCHEMA_VERSION) {
    throw new ThreadProjectionError(
      `Thread snapshot schema ${snapshot.schemaVersion} is not supported; expected ${THREAD_SCHEMA_VERSION}`,
    )
  }
  validateThreadObservation(snapshot.observation)
  if (snapshot.thread.id !== threadId) {
    throw new ThreadProjectionError(`Thread snapshot mismatch: expected ${threadId}, got ${snapshot.thread.id}`)
  }
  if (!Object.hasOwn(threadStatuses, snapshot.thread.status)) throw new ThreadProjectionError("Invalid Thread status")
  if (snapshot.activeTurn && snapshot.activeTurn.threadId !== threadId) {
    throw new ThreadProjectionError(`Active Turn belongs to Thread ${snapshot.activeTurn.threadId}, expected ${threadId}`)
  }
  if (snapshot.runtime && snapshot.runtime.threadId !== threadId) {
    throw new ThreadProjectionError(`Runtime snapshot belongs to Thread ${snapshot.runtime.threadId}, expected ${threadId}`)
  }
  if (snapshot.activity) validateActivityOwner(threadId, snapshot.activity.threadId)
  if (!Array.isArray(snapshot.interactions)) throw new ThreadProjectionError("Invalid Thread interactions")
  for (const interaction of snapshot.interactions) validateInteractionOwner(threadId, interaction)
  return snapshot
}

/**
 * 把一条 typed 通知拼接到当前权威快照上。
 *
 * 通知只维护 Thread 级状态：Turn 生命周期、interaction、runtime、activity 与 storage。
 * 它不携带历史 Turn/items，因此这里既不伪造也不追加历史条目。
 *
 * `envelope.baseRevision` 必须等于当前水位、`envelope.revision` 必须恰好 +1；任何缺口都
 * 说明视图有洞，直接失败让调用方重同步。
 */
export function applyThreadNotification(
  current: ThreadSnapshot,
  envelope: ThreadNotificationEnvelope,
): ThreadSnapshot {
  const threadId = current.thread.id
  if (envelope.threadId !== threadId) {
    throw new ThreadProjectionError(`Thread notification mismatch: expected ${threadId}, got ${envelope.threadId}`)
  }

  const notification = envelope.notification
  if (notification.type === "lagged") {
    throw new ThreadProjectionError(`Thread subscription lagged by ${notification.dropped} notifications`)
  }

  // 通知只描述“同一个实时观察来源”的增量。来源或 epoch 变化必须整帧重基：即使 revision
  // 与本地水位相同，也不能把新来源的增量拼到旧来源的帧上，否则会把两代 owner 的事实混成
  // 一段并未真实发生的连续历史。
  const observation = current.observation
  if (!isLiveObservation(observation)) {
    throw new ThreadProjectionError(
      `Thread notification requires a live observation source, got ${observation.kind}`,
    )
  }
  if (observation.epoch !== envelope.epoch) {
    throw new ThreadProjectionError(
      `Thread observation epoch changed from ${observation.epoch} to ${envelope.epoch}; full rebase required`,
    )
  }
  if (envelope.baseRevision !== current.revision) {
    throw new ThreadProjectionError(`Thread revision gap: expected base ${current.revision}, got ${envelope.baseRevision}`)
  }
  const expected = current.revision + 1
  if (envelope.revision !== expected) {
    throw new ThreadProjectionError(`Thread revision must advance by one: expected ${expected}, got ${envelope.revision}`)
  }

  const next: ThreadSnapshot = { ...current, revision: envelope.revision }
  switch (notification.type) {
    case "threadStatusChanged":
      if (!Object.hasOwn(threadStatuses, notification.status)) throw new ThreadProjectionError("Invalid Thread status")
      return { ...next, thread: { ...next.thread, status: notification.status } }
    case "turnStarted":
    case "turnUpdated":
      validateTurnOwner(threadId, notification.turn.threadId)
      return { ...next, activeTurn: notification.turn }
    case "turnCompleted":
      validateTurnOwner(threadId, notification.turn.threadId)
      return next.activeTurn?.id === notification.turn.id ? { ...next, activeTurn: undefined } : next
    case "interactionChanged":
      validateInteractionOwner(threadId, notification.interaction)
      return { ...next, interactions: upsertInteraction(next.interactions, notification.interaction) }
    case "threadRuntimeUpdated":
      if (notification.runtime.threadId !== threadId) {
        throw new ThreadProjectionError(`Runtime snapshot belongs to Thread ${notification.runtime.threadId}, expected ${threadId}`)
      }
      return { ...next, runtime: notification.runtime }
    case "activityChanged":
      if (notification.activity) validateActivityOwner(threadId, notification.activity.threadId)
      return { ...next, activity: notification.activity ?? undefined }
    case "storageChanged":
      return { ...next, storage: notification.storage ?? undefined }
  }
  throw new ThreadProjectionError("Unknown Thread notification")
}

function upsertInteraction(interactions: InteractionRequest[], incoming: InteractionRequest): InteractionRequest[] {
  const index = interactions.findIndex((entry) => entry.interactionId === incoming.interactionId)
  if (index < 0) return [...interactions, incoming]
  const current = interactions[index]
  if (incoming.revision < current.revision) {
    throw new ThreadProjectionError(`Interaction ${incoming.interactionId} revision regressed from ${current.revision} to ${incoming.revision}`)
  }
  const updated = [...interactions]
  updated[index] = incoming
  return updated
}

function validateInteractionOwner(threadId: string, interaction: InteractionRequest) {
  if (interaction.scope.threadId !== threadId) {
    throw new ThreadProjectionError(`Interaction ${interaction.interactionId} belongs to Thread ${interaction.scope.threadId}, expected ${threadId}`)
  }
}

function validateTurnOwner(threadId: string, actual: string) {
  if (actual !== threadId) throw new ThreadProjectionError(`Turn belongs to Thread ${actual}, expected ${threadId}`)
}

function validateActivityOwner(threadId: string, actual: string) {
  if (actual !== threadId) throw new ThreadProjectionError(`Activity belongs to Thread ${actual}, expected ${threadId}`)
}

/**
 * 校验观察来源的形状。
 *
 * 四种来源里只有 `live` 携带可用的 SDK 运行代；`uninitialized` 必须完全没有 epoch 与持久
 * 水位，否则就是在没有观察事实时伪造了水位。epoch 一律是运行代 UUID 字符串，不接受数字
 * 或其他有损表示。
 */
function validateThreadObservation(observation: ThreadObservation) {
  if (!Object.hasOwn(observationKinds, observation.kind)) {
    throw new ThreadProjectionError("Invalid Thread observation source")
  }
  if (observation.kind === "uninitialized") {
    if ("epoch" in observation || "durableThrough" in observation) {
      throw new ThreadProjectionError("Uninitialized observation must not carry an epoch or durable watermark")
    }
    return
  }
  if (typeof observation.epoch !== "string" || observation.epoch.length === 0) {
    throw new ThreadProjectionError("Thread observation epoch must be the SDK runtime epoch string")
  }
  if (!Number.isSafeInteger(observation.durableThrough) || observation.durableThrough < 0) {
    throw new ThreadProjectionError("Thread observation durable watermark must be a non-negative safe integer")
  }
}

// JSON 来自运行时，生成类型不能替代对状态判别值的校验。
const threadStatuses = {
  idle: true, queued: true, running: true, waitingTool: true, waitingInteraction: true,
  cancelling: true, closing: true, closed: true, faulted: true, unobserved: true,
} satisfies Record<ThreadStatus, true>

// 观察来源同样来自运行时 JSON，判别值必须逐个校验。
const observationKinds = {
  live: true, durable: true, checkpoint: true, uninitialized: true,
} satisfies Record<ThreadObservation["kind"], true>
