import {
  THREAD_SCHEMA_VERSION,
  type InteractionRequest,
  type ThreadNotification,
  type ThreadNotificationEnvelope,
  type ThreadObservation,
  type ThreadSnapshot,
  type ThreadStatus,
} from "@/events/thread-events.generated"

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
export function applyThreadNotificationBatch(
  current: ThreadSnapshot,
  envelope: ThreadNotificationEnvelope,
): ThreadSnapshot {
  const threadId = current.thread.id
  if (envelope.threadId !== threadId) {
    throw new ThreadProjectionError(`Thread notification mismatch: expected ${threadId}, got ${envelope.threadId}`)
  }
  if (!Array.isArray(envelope.changes)) {
    throw new ThreadProjectionError("Thread notification batch must carry a changes array")
  }

  // 通知只描述“同一个观察来源”段内的增量。来源键是完整的 observation kind 与 SDK epoch：
  // 任何一种来源或 epoch 变化都必须整帧重基，即使 revision 与本地水位相同，也不能把新来源
  // 的增量拼到旧来源的帧上，否则会把两代 owner 的事实混成一段并未真实发生的连续历史。
  const baseline = notificationBaseline(current.observation)
  if (baseline.epoch !== envelope.epoch) {
    throw new ThreadProjectionError(
      `Thread observation epoch changed from ${baseline.epoch} to ${envelope.epoch}; full rebase required`,
    )
  }
  // 冷回放只推进真实历史：非 live 段不允许写成当前状态变更，也不允许把活动轮或 MCP 连接
  // 伪造成已知。非法批次是协议错误，不静默忽略、也不降级成默认值。
  if (baseline.kind === "durable") {
    for (const change of envelope.changes) assertDurableNotification(change)
  }
  // revision 是真实 SDK 提交切点：同一连续增量段内严格连续，不是逐 change 自增。
  if (envelope.baseRevision !== current.revision) {
    throw new ThreadProjectionError(`Thread revision gap: expected base ${current.revision}, got ${envelope.baseRevision}`)
  }
  const expected = current.revision + 1
  if (envelope.revision !== expected) {
    throw new ThreadProjectionError(`Thread revision must advance by one commit: expected ${expected}, got ${envelope.revision}`)
  }
  // 先整批校验，再一次性应用：任一 change 非法都不能让半批生效。
  for (const change of envelope.changes) validateChange(threadId, change)

  // durable 段的通知 revision 就是该条真实 archive cursor，因此它同时是已投影的持久水位；
  // live 段的 revision 只是提交切点，不能反推持久进度，仍由真实持久通知/切面推进。
  let next: ThreadSnapshot = baseline.kind === "durable"
    ? {
      ...current,
      revision: envelope.revision,
      observation: advanceDurableWatermark(current.observation, envelope.revision),
    }
    : { ...current, revision: envelope.revision }
  // 空 `changes` 是合法真实提交：只推进切点/水位，不伪造任何视图变化。
  for (const change of envelope.changes) next = applyChange(next, change, baseline.kind)
  return next
}

/** 单个 change 的身份与取值校验；不修改状态。 */
function validateChange(threadId: string, change: ThreadNotification) {
  switch (change.type) {
    case "threadStatusChanged":
      if (!Object.hasOwn(threadStatuses, change.status)) throw new ThreadProjectionError("Invalid Thread status")
      return
    case "turnStarted":
    case "turnUpdated":
    case "turnCompleted":
      validateTurnOwner(threadId, change.turn.threadId)
      return
    case "interactionChanged":
      validateInteractionOwner(threadId, change.interaction)
      return
    case "threadRuntimeUpdated":
      if (change.runtime.threadId !== threadId) {
        throw new ThreadProjectionError(`Runtime snapshot belongs to Thread ${change.runtime.threadId}, expected ${threadId}`)
      }
      return
    case "activityChanged":
      if (change.activity) validateActivityOwner(threadId, change.activity.threadId)
      return
    case "storageChanged":
      return
  }
}

/** 把已校验的单个 change 应用到快照；`live` 段才允许改动当前执行视图。 */
function applyChange(
  current: ThreadSnapshot,
  change: ThreadNotification,
  baseline: "live" | "durable",
): ThreadSnapshot {
  switch (change.type) {
    case "threadStatusChanged":
      return { ...current, thread: { ...current.thread, status: change.status } }
    case "turnStarted":
    case "turnUpdated":
      return { ...current, activeTurn: change.turn }
    case "turnCompleted":
      // 历史终态只结束对应的历史轮；非实时来源下不动“当前活动轮”这一未知字段。
      if (baseline !== "live") return current
      return current.activeTurn?.id === change.turn.id ? { ...current, activeTurn: undefined } : current
    case "interactionChanged":
      return { ...current, interactions: upsertInteraction(current.interactions, change.interaction) }
    case "threadRuntimeUpdated":
      return { ...current, runtime: change.runtime }
    case "activityChanged":
      return { ...current, activity: change.activity ?? undefined }
    case "storageChanged":
      return { ...current, storage: change.storage ?? undefined }
  }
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
  // checkpoint 只用于水位为 0 且确有 Current 的暂停投影：水位大于零仍找不到已提交切面是
  // 错误，不能降级成 checkpoint 或 uninitialized。
  if (observation.kind === "checkpoint" && observation.durableThrough !== 0) {
    throw new ThreadProjectionError("Checkpoint observation must not claim a committed archive watermark")
  }
  // durable 是已提交的历史切面，必然对应真实 cursor；水位为 0 的 durable 不是在描述历史。
  if (observation.kind === "durable" && observation.durableThrough === 0) {
    throw new ThreadProjectionError("Durable observation must carry a committed archive watermark")
  }
}

/**
 * 通知只能接在实时或持久历史基线上。
 *
 * `checkpoint` 与 `uninitialized` 都不是可直接接入提交增量的来源：首次持久提交必须由服务端
 * 先发完整 Snapshot，把基线重基到 `durable` 或 `live`，之后才有连续增量可言。
 */
function notificationBaseline(observation: ThreadObservation): { kind: "live" | "durable"; epoch: string } {
  switch (observation.kind) {
    case "live":
    case "durable":
      return { kind: observation.kind, epoch: observation.epoch }
    case "checkpoint":
    case "uninitialized":
      throw new ThreadProjectionError(
        `Thread notification cannot extend a ${observation.kind} source; a full snapshot rebase to a live or durable baseline is required`,
      )
  }
}

/**
 * durable 段只承载真实历史事实。
 *
 * 服务端的来源感知投影在非 live 段把当前 status/activity/storage/active_turn 恒置为未知，
 * 所以这些当前状态变更不可能合法出现；收到即协议错误，不静默忽略也不降级成默认值。
 */
function assertDurableNotification(notification: ThreadNotification) {
  if (!Object.hasOwn(durableNotificationTypes, notification.type)) {
    throw new ThreadProjectionError(
      `Durable history segment cannot carry a current-state change: ${notification.type}`,
    )
  }
}

/**
 * durable 段的通知 revision 就是该条真实 archive cursor，可作为已投影持久水位推进。
 *
 * 它不允许回退；`live` 段的 revision 是广播水位，不参与这里，避免用实时序号冒充已持久进度。
 */
function advanceDurableWatermark(observation: ThreadObservation, revision: number): ThreadObservation {
  if (observation.kind !== "durable") {
    throw new ThreadProjectionError("Durable watermark can only advance on a durable observation source")
  }
  if (revision < observation.durableThrough) {
    throw new ThreadProjectionError(
      `Durable watermark cannot regress from ${observation.durableThrough} to ${revision}`,
    )
  }
  return { ...observation, durableThrough: revision }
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

// durable 段允许的 typed 增量：真实历史终态、持久 interaction、持久 usage/skills 切面。
const durableNotificationTypes = {
  turnCompleted: true, interactionChanged: true, threadRuntimeUpdated: true,
} satisfies Record<"turnCompleted" | "interactionChanged" | "threadRuntimeUpdated", true>
