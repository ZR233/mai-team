import { createContext, useCallback, useContext, useState } from "react"

export const TimelineRowState = createContext<Map<string, boolean | number> | null>(null)
export const TimelineSourceInvalidated = createContext<(() => void) | null>(null)

/** 在虚拟列表行回收后保留展开/筛选状态，并随时间线 viewKey 重建自动清理。 */
export function useTimelineRowState<Value extends boolean | number>(key: string, initial: Value) {
  const store = useContext(TimelineRowState)
  const [local, setLocal] = useState<Value>(() => (store?.get(key) as Value | undefined) ?? initial)
  const value = (store?.get(key) as Value | undefined) ?? local
  const setValue = useCallback(
    (next: Value) => {
      store?.set(key, next)
      setLocal(next)
    },
    [store, key],
  )
  return [value, setValue] as const
}
