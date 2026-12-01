import { describe, expect, it } from "vitest"

import { applyThreadNotification, ThreadProjectionError, validateLiveTurn, validateThreadSnapshot } from "@/events/thread-reducer"
import { envelope, snapshot, turn } from "@/events/thread-test-fixtures"

describe("Thread 原生事件投影", () => {
  it("实时预览必须属于同一 Thread 的当前 Turn", () => {
    const current = snapshot("thread-a", { activeTurn: turn() })
    const live = { turn: turn(), items: [], contextDisposition: "active" as const }
    expect(validateLiveTurn(current, live)).toEqual(live)
    expect(() => validateLiveTurn(snapshot(), live)).toThrow(/active Turn ownership/)
    expect(() => validateLiveTurn(current, { ...live, turn: turn("thread-b") })).toThrow(/ownership/)
  })

  it("拒绝跨 Thread、stale epoch、重复事件与事件缺口", () => {
    for (const invalid of [
      envelope({ threadId: "thread-b" }), envelope({ epoch: "stale" }),
      envelope({ baseEventSeq: 1, eventSeq: 2 }), envelope({ eventSeq: 2 }),
      envelope({ eventSeq: 0 }), envelope({ eventSeq: Number.MAX_SAFE_INTEGER + 1 }),
    ]) expect(() => applyThreadNotification(snapshot(), "epoch-a", 0, invalid)).toThrow(ThreadProjectionError)
  })

  it("事件水位与 commit revision 独立，同一 commit 的实时批次也更新产品快照", () => {
    const next = snapshot("thread-a", { activeTurn: turn(), revision: 0 })
    expect(applyThreadNotification(snapshot(), "epoch-a", 0, envelope({
      notification: { type: "snapshotUpdated", snapshot: next, historyChanged: false },
    }))).toEqual(next)
  })

  it("完整替换会清除已结束的 Turn 和已移除的 interaction", () => {
    const before = snapshot("thread-a", { activeTurn: turn() })
    expect(applyThreadNotification(before, "epoch-a", 0, envelope())).toEqual(snapshot())
  })

  it("完整产品快照不接纳跨 Thread 的 Turn、runtime 与 interaction", () => {
    expect(() => validateThreadSnapshot("thread-a", snapshot("thread-b"))).toThrow(/snapshot mismatch/)
    expect(() => validateThreadSnapshot("thread-a", snapshot("thread-a", { activeTurn: turn("thread-b") }))).toThrow(/Active Turn belongs/)
    const runtime = { threadId: "thread-b" } as NonNullable<ReturnType<typeof snapshot>["runtime"]>
    expect(() => validateThreadSnapshot("thread-a", snapshot("thread-a", { runtime }))).toThrow(/Runtime snapshot belongs/)
    const interaction = { interactionId: "i", scope: { threadId: "thread-b" } } as ReturnType<typeof snapshot>["interactions"][number]
    expect(() => validateThreadSnapshot("thread-a", snapshot("thread-a", { interactions: [interaction] }))).toThrow(/Interaction i belongs/)
    expect(() => applyThreadNotification(snapshot(), "epoch-a", 0, envelope({
      notification: { type: "snapshotUpdated", snapshot: snapshot("thread-b"), historyChanged: true },
    }))).toThrow(/snapshot mismatch/)
  })

  it("Lagged 必须重新订阅", () => {
    expect(() => applyThreadNotification(snapshot(), "epoch-a", 0, envelope({
      notification: { type: "lagged", dropped: 4 },
    }))).toThrow(/lagged by 4/)
  })
})
