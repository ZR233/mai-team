import { CircleDot, type LucideIcon } from "lucide-react"
import { useState } from "react"

import { Tool, ToolContent, ToolHeader, ToolStatusBadge } from "@/components/ai-elements/tool"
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
    <span className="min-w-0 font-medium text-foreground wrap-anywhere">{label}</span>
    {summary && <span className="min-w-0 text-muted-foreground wrap-anywhere">{summary}</span>}
    {status && <ToolStatusBadge state={failed ? "failed" : active ? "running" : "completed"}>{status}</ToolStatusBadge>}
    {!status && failed && <ToolStatusBadge state="failed">Failed</ToolStatusBadge>}
    {meta && <span className="font-mono tabular-nums text-muted-foreground wrap-anywhere">{meta}</span>}
  </>
  if (!details) return <div data-work-member className="flex min-h-8 min-w-0 flex-wrap items-center gap-2 px-2 py-1 text-xs">{content}</div>
  return <Tool data-work-member open={open} onOpenChange={(next: boolean) => setChoice({ open: next, follow })}>
    <ToolHeader>{content}</ToolHeader>
    <ToolContent>{open && details()}</ToolContent>
  </Tool>
}

export function WorkDetails({ children }: { children: React.ReactNode }) {
  return <div className="my-1 ms-3 flex min-w-0 flex-col gap-3 border-s ps-3 py-2">{children}</div>
}
