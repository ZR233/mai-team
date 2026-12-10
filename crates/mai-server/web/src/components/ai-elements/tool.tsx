/*
 * 改编自 Vercel AI Elements 的 Tool / ToolHeader / ToolContent。
 * https://github.com/vercel/ai-elements/blob/ca8be600bfd01b3131f9bf6134b51602a71f4374/packages/elements/src/tool.tsx
 * Copyright Vercel, Inc.；Apache-2.0，许可见同目录 LICENSE。
 */
import { ChevronRight } from "lucide-react"
import type { ComponentProps } from "react"

import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible"
import { cn } from "@/lib/utils"

export function Tool({ className, ...props }: ComponentProps<typeof Collapsible>) {
  return <Collapsible className={cn("w-full min-w-0", className)} {...props} />
}

export function ToolHeader({ className, children, hideChevron = false, ...props }: ComponentProps<typeof CollapsibleTrigger> & { hideChevron?: boolean }) {
  return (
    <CollapsibleTrigger
      className={cn(
        "group/tool flex w-full min-w-0 items-center gap-2 rounded-lg text-start transition-colors hover:bg-muted/70 focus-visible:outline-2 focus-visible:outline-ring",
        className,
      )}
      {...props}
    >
      <span className="flex min-w-0 flex-1 items-center gap-2">{children}</span>
      {!hideChevron && (
        <ChevronRight
          aria-hidden="true"
          className="size-3.5 shrink-0 text-muted-foreground/80 motion-safe:transition-transform motion-safe:duration-150 group-data-[state=open]/tool:rotate-90"
        />
      )}
    </CollapsibleTrigger>
  )
}

export function ToolContent({ className, ...props }: ComponentProps<typeof CollapsibleContent>) {
  return <CollapsibleContent className={cn("min-w-0", className)} {...props} />
}
