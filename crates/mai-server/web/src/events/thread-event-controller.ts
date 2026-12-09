import type { ThreadSubscriptionUpdate } from "@/events/thread-events.generated"
import type { ThreadStore } from "@/events/thread-store"

const reconnectDelays = [500, 1_000, 2_000, 4_000, 8_000, 10_000] as const

/**
 * 一条 Thread 的 SSE 订阅控制器。
 *
 * 权威首帧（`snapshot` 事件）替换整个产品状态；其后每一帧（`notification` 事件）是一笔
 * 真实 SDK 提交导出的 typed 批次，整批原子拼接到快照上。任何投影错误（来源换代、切点不
 * 连续、批次内非法变化）都不进入 reducer，而是让当前 generation 失效并重新订阅，回到
 * 权威首帧。
 */
export class ThreadEventController {
  private source: EventSource | null = null
  private reconnectTimer: number | null = null
  private reconnectAttempt = 0
  private historyCursor: string | null = null

  constructor(private readonly store: ThreadStore) {}

  connect() {
    this.disconnect()
    const state = this.store.getState()
    const generation = state.begin()
    const suffix = this.historyCursor === null ? "" : `?after=${this.historyCursor}`
    const source = new EventSource(`/threads/${encodeURIComponent(state.threadId)}/events${suffix}`)
    this.source = source

    const consume = (message: MessageEvent<string>) => {
      if (this.source !== source || generation !== this.store.getState().generation) return
      try {
        const cursor = parseHistoryCursor(message.lastEventId)
        this.consume(generation, parseThreadSubscriptionUpdate(JSON.parse(message.data)), cursor)
        if (cursor !== undefined) this.historyCursor = cursor
      } catch (error) {
        this.resubscribe(generation, error instanceof Error ? error.message : "Invalid Thread update")
      }
    }
    source.addEventListener("snapshot", consume as EventListener)
    source.addEventListener("notification", consume as EventListener)
    source.addEventListener("historyAdvanced", consume as EventListener)
    source.onerror = () => {
      if (this.source !== source || generation !== this.store.getState().generation) return
      const closed = source.readyState === EventSource.CLOSED
      if (closed) {
        this.resubscribe(generation, "Thread stream disconnected")
        return
      }
      this.store.getState().setConnection(
        generation,
        "connecting",
        "Reconnecting…",
      )
    }
  }

  disconnect() {
    this.source?.close()
    this.source = null
    if (this.reconnectTimer !== null) window.clearTimeout(this.reconnectTimer)
    this.reconnectTimer = null
  }

  dispose() {
    this.disconnect()
    const state = this.store.getState()
    state.setConnection(state.generation, "closed")
  }

  private consume(generation: number, update: ThreadSubscriptionUpdate, cursor?: string) {
    switch (update.type) {
      case "snapshot":
        this.store.getState().replace(generation, update.snapshot, cursor)
        this.reconnectAttempt = 0
        return
      case "notification":
        this.store.getState().apply(generation, update.notification, cursor)
        return
      case "historyAdvanced":
        this.store.getState().advanceArchive(generation, update.threadId, update.durableThrough, cursor)
    }
  }

  private resubscribe(generation: number, message: string) {
    if (generation !== this.store.getState().generation) return
    const nextGeneration = this.store.getState().invalidate(generation, message)
    this.disconnect()
    if (this.reconnectAttempt >= reconnectDelays.length) {
      this.store.getState().setConnection(
        nextGeneration,
        "error",
        "Thread stream unavailable after repeated reconnect attempts",
      )
      return
    }
    const delay = reconnectDelays[this.reconnectAttempt]
    this.reconnectAttempt += 1
    this.reconnectTimer = window.setTimeout(() => {
      this.reconnectTimer = null
      this.connect()
    }, delay)
  }
}

function parseThreadSubscriptionUpdate(value: unknown): ThreadSubscriptionUpdate {
  if (!isRecord(value)) throw new Error("Thread update must be an object")
  switch (value.type) {
    case "snapshot":
      if (!isRecord(value.snapshot)) throw new Error("Thread snapshot payload is missing")
      return value as unknown as ThreadSubscriptionUpdate
    case "notification":
      if (!isRecord(value.notification)) throw new Error("Thread notification envelope is missing")
      if (!Array.isArray(value.notification.changes)) {
        throw new Error("Thread notification batch must carry a changes array")
      }
      return value as unknown as ThreadSubscriptionUpdate
    case "historyAdvanced": {
      const { threadId, durableThrough } = value
      if (typeof threadId !== "string" || typeof durableThrough !== "number"
        || !Number.isSafeInteger(durableThrough) || durableThrough <= 0) {
        throw new Error("Invalid Thread archive advance")
      }
      return { type: "historyAdvanced", threadId, durableThrough }
    }
    default:
      throw new Error("Unknown Thread subscription update")
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

/**
 * 只接受规范的 `history:<正数>` 持久断点。
 *
 * 空字符串表示该帧没有持久断点（C0 首帧或纯瞬态快照），这不是错误；非空但不是规范断点
 * （裸数字、`history:0`、其他前缀）是协议错误，不能静默当成“无断点”再重新订阅。
 */
function parseHistoryCursor(lastEventId: string): string | undefined {
  if (lastEventId === "") return undefined
  const match = /^history:([1-9]\d*)$/.exec(lastEventId)
  if (!match) throw new Error(`Invalid Thread resume cursor: ${lastEventId}`)
  return match[1]
}
