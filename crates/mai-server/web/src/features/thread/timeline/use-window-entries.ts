import { useMemo, useState } from "react"

import type { TimelineRow } from "./window-api"
import { buildWindowEntries, retainWindowEntryKeys } from "./window-entries"

export function useWindowEntries(rows: TimelineRow[]) {
  const projected = useMemo(() => buildWindowEntries(rows), [rows])
  const [view, setView] = useState(() => ({ projected, entries: projected }))
  if (view.projected === projected) return view.entries
  const entries = retainWindowEntryKeys(projected, view.entries)
  setView({ projected, entries })
  return entries
}
