/*
 * 改编自 Vercel AI Elements 的 Message / MessageContent / MessageActions / MessageResponse。
 * https://github.com/vercel/ai-elements/blob/ca8be600bfd01b3131f9bf6134b51602a71f4374/packages/elements/src/message.tsx
 * Copyright Vercel, Inc.；Apache-2.0，许可见同目录 LICENSE。
 * 使用本地角色类型、语义化 article、悬停复制操作与 Mai 的 Markdown 安全边界。
 */
import { Check, Copy } from "lucide-react"
import { useState, type ComponentProps } from "react"

import { Markdown } from "@/components/markdown"
import { Button } from "@/components/ui/button"
import { cn } from "@/lib/utils"

export function Message({ className, from, ...props }: ComponentProps<"article"> & { from: "user" | "assistant" }) {
  return (
    <article
      className={cn(
        "group/message flex w-full min-w-0 flex-col gap-1.5",
        from === "user" ? "is-user ms-auto max-w-[88%] items-end sm:max-w-[78%]" : "is-assistant items-start",
        className,
      )}
      {...props}
    />
  )
}

export function MessageContent({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      className={cn(
        "flex min-w-0 max-w-full flex-col gap-2 text-sm",
        "group-[.is-user]/message:ms-auto group-[.is-user]/message:w-fit group-[.is-user]/message:rounded-2xl group-[.is-user]/message:border group-[.is-user]/message:border-border/80 group-[.is-user]/message:bg-secondary/90 group-[.is-user]/message:px-4 group-[.is-user]/message:py-2.5 group-[.is-user]/message:text-secondary-foreground",
        "group-[.is-assistant]/message:w-full group-[.is-assistant]/message:text-foreground",
        className,
      )}
      {...props}
    />
  )
}

export function MessageActions({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      className={cn(
        "flex items-center gap-1 text-muted-foreground opacity-0 transition-opacity duration-150 group-hover/message:opacity-100 focus-within:opacity-100",
        className,
      )}
      {...props}
    />
  )
}

export function MessageCopyButton({ text, label = "复制内容", className }: { text: string; label?: string; className?: string }) {
  const [copied, setCopied] = useState(false)
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1800)
    } catch {
      // 无剪贴板权限时静默忽略，不打断阅读流。
    }
  }
  return (
    <Button
      type="button"
      variant="ghost"
      size="icon-xs"
      aria-label={copied ? "已复制" : label}
      title={copied ? "已复制" : label}
      className={cn("size-7 rounded-md text-muted-foreground hover:text-foreground", className)}
      onClick={() => void copy()}
    >
      {copied ? <Check className="size-3.5 text-healthy" aria-hidden="true" /> : <Copy className="size-3.5" aria-hidden="true" />}
    </Button>
  )
}

export const MessageResponse = Markdown
