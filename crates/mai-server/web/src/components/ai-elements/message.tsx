/*
 * 改编自 Vercel AI Elements 的 Message / MessageContent / MessageResponse。
 * https://github.com/vercel/ai-elements/blob/ca8be600bfd01b3131f9bf6134b51602a71f4374/packages/elements/src/message.tsx
 * Copyright Vercel, Inc.；Apache-2.0，许可见同目录 LICENSE。
 * 使用本地角色类型、语义化 article 和 Mai 的 Markdown 安全边界。
 */
import type { ComponentProps } from "react"

import { Markdown } from "@/components/markdown"
import { cn } from "@/lib/utils"

export function Message({ className, from, ...props }: ComponentProps<"article"> & { from: "user" | "assistant" }) {
  return <article className={cn("group flex w-full min-w-0 flex-col gap-2",
    from === "user" ? "is-user ms-auto max-w-[92%] justify-end sm:max-w-[82%]" : "is-assistant",
    className)} {...props} />
}

export function MessageContent({ className, ...props }: ComponentProps<"div">) {
  return <div className={cn(
    "flex min-w-0 max-w-full flex-col gap-2 text-sm",
    "group-[.is-user]:ms-auto group-[.is-user]:w-fit group-[.is-user]:rounded-xl group-[.is-user]:bg-secondary group-[.is-user]:px-4 group-[.is-user]:py-2.5 group-[.is-user]:text-secondary-foreground",
    "group-[.is-assistant]:text-foreground",
    className,
  )} {...props} />
}

export const MessageResponse = Markdown
