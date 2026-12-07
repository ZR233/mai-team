import { ChevronRight } from "lucide-react"
import type { ReactNode } from "react"

import { cn } from "@/lib/utils"

export function TimelineDisclosure({ open, onToggle, children }: {
  open: boolean
  onToggle(): void
  children: ReactNode
}) {
  return (
    <button type="button" data-timeline-toggle aria-expanded={open} onClick={onToggle}
      className="flex min-h-8 min-w-0 flex-1 items-center gap-2 rounded-md px-2 py-1 text-start text-sm hover:bg-muted/60 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset">
      <ChevronRight className={cn("size-3.5 shrink-0 text-muted-foreground motion-safe:transition-transform", open && "rotate-90")} aria-hidden="true" />
      <span className="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-2 gap-y-0.5">{children}</span>
    </button>
  )
}
