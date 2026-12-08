import { Message, MessageContent, MessageResponse } from "@/components/ai-elements/message"
import { Badge } from "@/components/ui/badge"
import type { ThreadTextChannel } from "@/events/thread-events.generated"

export function TimelineMessage({ channel, text, status = "completed", archived = false }: {
  channel: ThreadTextChannel
  text: string
  status?: string
  archived?: boolean
}) {
  const user = channel === "user"
  const update = !user && channel !== "final"
  const secondary = archived && update
  return <Message from={user ? "user" : "assistant"} data-timeline-entry="message"
    aria-label={user ? "You message" : update ? "Mai Team update" : "Mai Team response"}
    data-priority={user ? "normal" : secondary ? "secondary" : "primary"}
    className={secondary ? "border-s-2 ps-3" : undefined}>
    <MessageContent>
      <header className="flex flex-wrap items-center gap-2 text-xs font-medium text-muted-foreground">
        {user ? "You" : update ? "Progress update" : "Mai Team"}
        {status !== "completed" && <Badge variant={status === "failed" ? "destructive" : "secondary"}>{status}</Badge>}
      </header>
      <MessageResponse variant={secondary ? "auxiliary" : user ? "default" : "response"} streaming={status === "streaming"}>{text}</MessageResponse>
    </MessageContent>
  </Message>
}
