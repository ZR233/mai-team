import { CircleStop, Send, Sparkles } from "lucide-react"
import { useEffect, useRef, useState, type ReactNode } from "react"

import { Button } from "@/components/ui/button"
import { InputGroup, InputGroupAddon, InputGroupTextarea } from "@/components/ui/input-group"

import { SkillMentionPicker } from "./skill-mention-picker"
import { THREAD_READING_AXIS } from "./thread-reading-axis"

interface ThreadComposerProps {
  threadId: string
  skillsEndpoint: string
  canSend: boolean
  onSend(message: string, skillMentions: string[]): Promise<unknown>
  stop?: () => Promise<unknown>
  diagnostics: ReactNode
}

interface ComposerDraft {
  draft: string
  selectedSkills: string[]
}

const draftsByThread = new Map<string, ComposerDraft>()

/** 输入状态归属于当前 Thread；失败原地恢复草稿，不覆盖用户在请求期间的新输入。 */
export function ThreadComposer({ threadId, skillsEndpoint, canSend, onSend, stop, diagnostics }: ThreadComposerProps) {
  const [draft, setDraft] = useState(() => draftsByThread.get(threadId)?.draft ?? "")
  const [selectedSkills, setSelectedSkills] = useState(() => draftsByThread.get(threadId)?.selectedSkills ?? [])
  const [sending, setSending] = useState(false)
  const [stopping, setStopping] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const operation = useRef<"send" | "stop" | null>(null)
  useEffect(() => {
    draftsByThread.set(threadId, { draft, selectedSkills })
  }, [threadId, draft, selectedSkills])

  const submit = async () => {
    const originalDraft = draft
    const message = originalDraft.trim()
    const submittedSkills = selectedSkills
    if (!canSend || !message || operation.current) return
    operation.current = "send"
    setSending(true)
    setError(null)
    try {
      await onSend(message, submittedSkills)
      setDraft((current) => current === originalDraft ? "" : current)
      setSelectedSkills((current) => current === submittedSkills ? [] : current)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Message not sent. Your draft is still here.")
    } finally {
      operation.current = null
      setSending(false)
    }
  }
  const stopTurn = async () => {
    if (!stop || operation.current) return
    operation.current = "stop"
    setStopping(true)
    setError(null)
    try {
      await stop()
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Could not stop the current turn.")
    } finally {
      operation.current = null
      setStopping(false)
    }
  }

  return <div className="shrink-0 border-t bg-background py-3">
    <div className={THREAD_READING_AXIS}>
      {error && <p role="alert" className="mb-2 text-sm text-destructive [overflow-wrap:anywhere]">{error}</p>}
      <InputGroup className="h-auto flex-col items-stretch rounded-2xl">
        <InputGroupTextarea aria-label="Message" aria-keyshortcuts="Enter Shift+Enter" value={draft}
          onChange={(event) => setDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing && event.keyCode !== 229) {
              event.preventDefault()
              void submit()
            }
          }}
          placeholder="Write a message…" className="max-h-56 min-h-24 resize-none px-4 py-3 text-base" />
        <InputGroupAddon align="block-end" className="flex-wrap justify-between gap-2 px-3 pb-3">
          <SkillMentionPicker endpoint={skillsEndpoint} selected={selectedSkills} onChange={setSelectedSkills} />
          <span className="ms-auto flex items-center gap-2">
            {stop && <Button variant="outline" disabled={stopping} className="text-destructive" onClick={() => void stopTurn()}>
              <CircleStop data-icon="inline-start" /> {stopping ? "Stopping…" : "Stop"}
            </Button>}
            <Button disabled={!canSend || !draft.trim() || sending} onClick={() => void submit()}>
              {sending ? <Sparkles data-icon="inline-start" className="motion-safe:animate-pulse" /> : <Send data-icon="inline-start" />}
              {sending ? "Sending…" : "Send"}
            </Button>
          </span>
        </InputGroupAddon>
      </InputGroup>
      {diagnostics}
    </div>
  </div>
}
