/*
 * 改编自 Vercel AI Elements 的 Shimmer 动效原语（Apache-2.0，许可见同目录 LICENSE）。
 * 使用纯 CSS 渐变位移动画并遵循 prefers-reduced-motion。
 */
import type { ComponentProps } from "react"

import { cn } from "@/lib/utils"

export function Shimmer({ className, children, ...props }: ComponentProps<"span">) {
  return (
    <span className={cn("mai-shimmer-text inline-block font-medium", className)} {...props}>
      {children}
    </span>
  )
}
