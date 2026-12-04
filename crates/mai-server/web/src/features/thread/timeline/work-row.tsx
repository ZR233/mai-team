import { ChevronDown, CircleDot, type LucideIcon } from "lucide-react"
import { useState } from "react"

import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible"
import { cn } from "@/lib/utils"

interface RowProps {
  icon: LucideIcon
  label: string
  summary?: string
  status?: string
  meta?: string
  active?: boolean
  failed?: boolean
  follow?: boolean
  details?: () => React.ReactNode
}

export function CompactWorkRow({ icon: Icon, label, summary, status, meta, active, failed, follow, details }: RowProps) {
  const [choice, setChoice] = useState<{ open: boolean; follow?: boolean }>()
  const open = choice?.follow === follow ? choice?.open ?? Boolean(follow) : Boolean(follow)
  const StatusIcon = active ? CircleDot : Icon
  const content = <>
    <StatusIcon className={cn("size-3.5 shrink-0 text-muted-foreground", active && "animate-pulse text-primary motion-reduce:animate-none", failed && "text-destructive")} aria-hidden="true" />
    <span className="max-w-[38%] shrink-0 truncate rounded-sm bg-muted px-1.5 font-medium text-foreground">{label}</span>
    <span className="min-w-0 flex-1 truncate text-muted-foreground">{summary}</span>
    {status && <span className="sr-only">{status}</span>}
    {meta && <span className="shrink-0 font-mono tabular-nums text-muted-foreground">{meta}</span>}
    {details && <ChevronDown className={cn("size-3.5 shrink-0 text-muted-foreground", open && "rotate-180")} aria-hidden="true" />}
  </>
  const geometry = "flex min-h-8 w-full min-w-0 items-center gap-2 rounded-md px-2 text-left text-xs whitespace-nowrap"
  if (!details) return <div data-work-member className={geometry}>{content}</div>
  return <Collapsible data-work-member open={open} onOpenChange={(next: boolean) => setChoice({ open: next, follow })} className="min-w-0">
    <CollapsibleTrigger className={cn(geometry, "hover:bg-muted/55 focus-visible:outline-2 focus-visible:outline-primary")}>{content}</CollapsibleTrigger>
    <CollapsibleContent className="min-w-0">{open && details()}</CollapsibleContent>
  </Collapsible>
}

export function WorkDetails({ children }: { children: React.ReactNode }) {
  return <div className="my-1 ml-3 flex min-w-0 flex-col gap-3 rounded-md border bg-muted/25 p-2.5">{children}</div>
}
