import { createStore, type StoreApi } from "zustand/vanilla"

import type { ThreadNotificationEnvelope, ThreadSnapshot, ThreadTurnHistory } from "@/events/thread-events.generated"
import { applyThreadNotification, ThreadProjectionError, validateEventSeq, validateLiveTurn, validateThreadSnapshot } from "@/events/thread-reducer"

export type ThreadConnectionState = "idle" | "connecting" | "live" | "resyncing" | "error" | "closed"

export interface ThreadStoreState {
  threadId: string
  generation: number
  connection: ThreadConnectionState
  connectionMessage: string | null
  /** 权威首帧；历史 Turn/items 不在这里，由 `/threads/{id}/turns` 单独读取。 */
  snapshot: ThreadSnapshot | null
  /** 首帧即确定原生 epoch 与事件水位。 */
  liveTurn: ThreadTurnHistory | null
  epoch: string | null
  lastEventSeq: number | null
  /** 历史发生变化或收到权威首帧时递增，用于回读 History。 */
  historyVersion: number
  begin(): number
  replace(generation: number, snapshot: ThreadSnapshot, epoch: string, lastEventSeq: number, liveTurn?: ThreadTurnHistory | null): void
  apply(generation: number, notification: ThreadNotificationEnvelope): void
  setConnection(generation: number, connection: ThreadConnectionState, message?: string): void
  invalidate(generation: number, message: string): number
}

export type ThreadStore = StoreApi<ThreadStoreState>

export class ThreadStoreRegistry {
  private readonly stores = new Map<string, ThreadStore>()

  get(threadId: string): ThreadStore {
    const current = this.stores.get(threadId)
    if (current) return current
    const created = createThreadStore(threadId)
    this.stores.set(threadId, created)
    return created
  }

  delete(threadId: string) {
    this.stores.delete(threadId)
  }

  clear() {
    this.stores.clear()
  }
}

export const threadStores = new ThreadStoreRegistry()

function createThreadStore(threadId: string): ThreadStore {
  return createStore<ThreadStoreState>((set, get) => ({
    threadId,
    generation: 0,
    connection: "idle",
    connectionMessage: null,
    snapshot: null,
    liveTurn: null,
    epoch: null,
    lastEventSeq: null,
    historyVersion: 0,
    begin() {
      const generation = get().generation + 1
      set({ generation, connection: "connecting", connectionMessage: null, snapshot: null, liveTurn: null, epoch: null, lastEventSeq: null })
      return generation
    },
    replace(generation, snapshot, epoch, lastEventSeq, liveTurn) {
      if (generation !== get().generation) return
      if (get().epoch !== null) throw new ThreadProjectionError("Duplicate authoritative Thread snapshot")
      if (typeof epoch !== "string" || !epoch) throw new ThreadProjectionError("Thread epoch is missing")
      validateEventSeq(lastEventSeq)
      set({ snapshot: validateThreadSnapshot(threadId, snapshot), liveTurn: validateLiveTurn(snapshot, liveTurn), epoch, lastEventSeq,
        historyVersion: get().historyVersion + 1, connection: "live", connectionMessage: null })
    },
    apply(generation, notification) {
      if (generation !== get().generation) return
      const { snapshot, epoch, lastEventSeq, historyVersion } = get()
      if (!snapshot || epoch === null || lastEventSeq === null) {
        throw new ThreadProjectionError("Thread notification arrived before authoritative snapshot")
      }
      const next = applyThreadNotification(snapshot, epoch, lastEventSeq, notification)
      set({ snapshot: next, liveTurn: validateLiveTurn(next, notification.notification.type === "snapshotUpdated" ? notification.notification.liveTurn : null), lastEventSeq: notification.eventSeq,
        historyVersion: historyVersion + (notification.notification.type === "snapshotUpdated" && notification.notification.historyChanged ? 1 : 0) })
    },
    setConnection(generation, connection, message) {
      if (generation !== get().generation) return
      set({ connection, connectionMessage: message ?? null })
    },
    invalidate(generation, message) {
      if (generation !== get().generation) return get().generation
      const next = generation + 1
      set({ generation: next, connection: "resyncing", connectionMessage: message, snapshot: null, liveTurn: null, epoch: null, lastEventSeq: null })
      return next
    },
  }))
}
