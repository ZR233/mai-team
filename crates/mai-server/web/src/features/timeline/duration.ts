/**
 * 时间轴条目的时长格式化。
 *
 * 供工具分组行（"Used 4 tools · 18s"）与思考行（"Thought for 18s"）
 * 共用；输入为 PL 协议的秒级时间戳，输出短时长文案。
 */

export function formatDuration(startedAt?: number, endedAt?: number): string | null {
  if (startedAt === undefined || endedAt === undefined) return null
  const durationSeconds = endedAt - startedAt
  if (!Number.isFinite(durationSeconds) || durationSeconds < 0) return null
  if (durationSeconds < 1) return "<1s"

  const totalSeconds = Math.floor(durationSeconds)
  if (totalSeconds < 60) return `${totalSeconds}s`
  const minutes = Math.floor(totalSeconds / 60)
  const seconds = totalSeconds % 60
  if (minutes < 60) return seconds === 0 ? `${minutes}m` : `${minutes}m ${seconds}s`
  const hours = Math.floor(minutes / 60)
  const days = Math.floor(hours / 24)
  return (days ? [`${days}d`, hours % 24 ? `${hours % 24}h` : ""] : [`${hours}h`, minutes % 60 ? `${minutes % 60}m` : ""]).filter(Boolean).join(" ")
}
