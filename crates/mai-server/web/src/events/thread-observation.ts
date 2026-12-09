import type { ThreadObservation, ThreadStatus } from "@/events/thread-events.generated"

/**
 * 实时 SDK 状态投影的显式集合。
 *
 * 这里刻意列举而不是“排除 idle/closed/faulted”：`unobserved` 只表示没有实时来源，
 * 既不是 Idle 也不是正在执行。排除法会把它误判成活动轮，从而谎称仍有执行活动。
 */
const liveThreadStatuses = {
  queued: true,
  running: true,
  waitingTool: true,
  waitingInteraction: true,
  cancelling: true,
  closing: true,
} satisfies Record<Exclude<ThreadStatus, "idle" | "closed" | "faulted" | "unobserved">, true>

/** 该状态是否来自仍可观察的实时 SDK 状态投影。 */
export function isLiveThreadStatus(status: ThreadStatus): boolean {
  return Object.hasOwn(liveThreadStatuses, status)
}

/** 只有完整发布且仍可观察的 `live` 来源能表达实时执行事实。 */
export function isLiveObservation(
  observation: ThreadObservation,
): observation is Extract<ThreadObservation, { kind: "live" }> {
  return observation.kind === "live"
}

/**
 * 非实时来源的说明文案；实时来源没有额外说明。
 *
 * 冷态不得显示为 Idle、正在执行或已归档：那三种都是对被观察事实的断言，而这里恰恰没有
 * 实时观察事实。
 */
export function observationNotice(observation: ThreadObservation): string | null {
  switch (observation.kind) {
    case "live":
      return null
    case "uninitialized":
      return "No observation data yet."
    case "durable":
      return "Showing durable history; live state is not connected."
    case "checkpoint":
      return "Showing saved checkpoint; live state is not connected."
  }
}
