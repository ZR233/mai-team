/*
 * 改编自 Vercel AI Elements 的 Tool / ToolHeader / ToolContent / getStatusBadge。
 * https://github.com/vercel/ai-elements/blob/ca8be600bfd01b3131f9bf6134b51602a71f4374/packages/elements/src/tool.tsx
 * Copyright Vercel, Inc.；Apache-2.0，许可见同目录 LICENSE。
 * 允许 Mai 提供业务摘要和状态，不依赖 AI SDK 的工具状态及命名。
 */
import { CheckCircle2, ChevronDown, Clock, XCircle, type LucideIcon } from "lucide-react"
import type { ComponentProps } from "react"

import { Badge } from "@/components/ui/badge"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible"
import { cn } from "@/lib/utils"

export function Tool({ className, ...props }: ComponentProps<typeof Collapsible>) {
  return <Collapsible className={cn("w-full min-w-0", className)} {...props} />
}

export function ToolHeader({ className, children, icon: Icon, ...props }: ComponentProps<typeof CollapsibleTrigger> & { icon?: LucideIcon }) {
  return <CollapsibleTrigger className={cn(
    "group/tool flex min-h-9 w-full min-w-0 items-center justify-between gap-2 rounded-md px-2 py-1 text-start text-xs hover:bg-muted/60 focus-visible:outline-2 focus-visible:outline-ring",
    className,
  )} {...props}>
    {Icon && <Icon aria-hidden="true" className="size-3.5 shrink-0 text-muted-foreground" />}
    <span className="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-1">{children}</span>
    <ChevronDown aria-hidden="true" className="size-3.5 shrink-0 text-muted-foreground motion-safe:transition-transform group-data-[state=open]/tool:rotate-180" />
  </CollapsibleTrigger>
}

export function ToolContent({ className, ...props }: ComponentProps<typeof CollapsibleContent>) {
  return <CollapsibleContent className={cn("min-w-0", className)} {...props} />
}

export function ToolStatusBadge({ state, children }: { state: "running" | "completed" | "failed"; children: string }) {
  const Icon = { running: Clock, completed: CheckCircle2, failed: XCircle }[state]
  return <Badge className="gap-1.5 rounded-full" variant={state === "failed" ? "destructive" : "secondary"}>
    <Icon aria-hidden="true" />
    {children}
  </Badge>
}
