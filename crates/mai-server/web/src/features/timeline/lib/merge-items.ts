import type { TimelineItem, TimelineWorkGroupItem } from "../api/timeline-api"

function itemOrder(item: TimelineItem): [number, number] {
  if (item.kind === "work_group") return [item.from_sequence, 0]
  return [item.source_sequence, item.source_position]
}

function compareItems(a: TimelineItem, b: TimelineItem) {
  const [seqA, posA] = itemOrder(a)
  const [seqB, posB] = itemOrder(b)
  if (seqA !== seqB) return seqA - seqB
  if (posA !== posB) return posA - posB
  if (a.kind === "work_group" && b.kind === "work_group") {
    return a.to_sequence - b.to_sequence
  }
  return a.key.localeCompare(b.key)
}

function groupsOverlap(a: TimelineWorkGroupItem, b: TimelineWorkGroupItem) {
  return a.from_sequence <= b.to_sequence && b.from_sequence <= a.to_sequence
}

/**
 * 合并 L1 时间线条目（tail 刷新或 older 历史前插）。
 *
 * - Message / Notice 按 `(source_sequence, source_position)` 唯一去重；
 * - WorkGroup 若区间重叠（例如开放工作组在 tail 刷新中增长），以新快照原地替换并继承稳定 key。
 */
export function mergeTimelineItems(
  current: readonly TimelineItem[],
  incoming: readonly TimelineItem[],
  source: "tail" | "older",
): TimelineItem[] {
  if (current.length === 0) return [...incoming].sort(compareItems)
  if (incoming.length === 0) return [...current]

  const result: TimelineItem[] = [...current]

  for (const item of incoming) {
    if (item.kind === "work_group") {
      const overlapIndex = result.findIndex(
        (existing) => existing.kind === "work_group" && groupsOverlap(existing, item),
      )
      if (overlapIndex >= 0) {
        const existing = result[overlapIndex] as TimelineWorkGroupItem
        if (source === "tail" || item.to_sequence >= existing.to_sequence) {
          result[overlapIndex] = { ...item, key: existing.key }
        }
      } else {
        result.push(item)
      }
      continue
    }

    const matchIndex = result.findIndex(
      (existing) =>
        existing.kind !== "work_group"
        && existing.source_sequence === item.source_sequence
        && existing.source_position === item.source_position,
    )
    if (matchIndex >= 0) {
      const existing = result[matchIndex]
      if (source === "tail" || (existing.kind === "notice" && item.kind !== "notice")) {
        result[matchIndex] = { ...item, key: existing.key }
      }
    } else {
      result.push(item)
    }
  }

  return result.sort(compareItems)
}

/** 格式化毫秒耗时为紧凑中文可读文本。 */
export function formatDuration(ms?: number | null): string | null {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || ms <= 0) return null
  if (ms < 1000) return `${Math.round(ms)}ms`
  const totalSec = Math.round(ms / 1000)
  if (totalSec < 60) return `${totalSec}s`
  const mins = Math.floor(totalSec / 60)
  const secs = totalSec % 60
  if (mins < 60) return secs > 0 ? `${mins}m ${secs}s` : `${mins}m`
  const hours = Math.floor(mins / 60)
  const remMins = mins % 60
  return remMins > 0 ? `${hours}h ${remMins}m` : `${hours}h`
}

/** 格式化秒级时间戳为本地紧凑时分（跨天时含月日）。 */
export function formatTimestamp(epochSec?: number | null): string | null {
  if (!epochSec || !Number.isFinite(epochSec)) return null
  const date = new Date(epochSec * 1000)
  if (Number.isNaN(date.getTime())) return null
  const now = new Date()
  const sameDay = date.getFullYear() === now.getFullYear()
    && date.getMonth() === now.getMonth()
    && date.getDate() === now.getDate()
  return sameDay
    ? date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })
    : date.toLocaleString([], { month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" })
}

/** 格式化字节数。 */
export function formatBytes(bytes?: number | null): string | null {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes)) return null
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
}
