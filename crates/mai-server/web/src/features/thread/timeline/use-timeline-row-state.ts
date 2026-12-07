import { createContext, useContext, useState } from "react"

/** 只在虚拟时间线内保存用户已修改的行状态；行离开视口卸载后仍能恢复。 */
export const TimelineRowState = createContext<Map<string, boolean | number> | null>(null)

export function useTimelineRowState<T extends boolean | number>(key: string, fallback: T | undefined) {
  const store = useContext(TimelineRowState)
  const [value, setValue] = useState(() => (store?.get(key) as T | undefined) ?? fallback)
  const update = (next: T) => {
    store?.set(key, next)
    setValue(next)
  }
  return [value, update] as const
}
