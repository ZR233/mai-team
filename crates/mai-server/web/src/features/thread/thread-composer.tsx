import { ArrowUp, Square } from "lucide-react"
import { useEffect, useRef, useState, type ReactNode } from "react"

import { Button } from "@/components/ui/button"
import { Spinner } from "@/components/ui/spinner"

import { SelectedSkillChips, SkillMentionPicker } from "./skill-mention-picker"
import { THREAD_READING_AXIS } from "./thread-reading-axis"

interface ThreadComposerProps {
  threadId: string
  skillsEndpoint: string
  canSend: boolean
  onSend(message: string, skillMentions: string[]): Promise<unknown>
  stop?: () => Promise<unknown>
  statusHint?: ReactNode
}

interface ComposerDraft {
  draft: string
  selectedSkills: string[]
}

const draftsByThread = new Map<string, ComposerDraft>()

/** 输入舱状态归属于当前 Thread；失败原地保留草稿，不覆盖请求期间的新输入。 */
export function ThreadComposer({
  threadId,
  skillsEndpoint,
  canSend,
  onSend,
  stop,
  statusHint,
}: ThreadComposerProps) {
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
      setDraft((current) => (current === originalDraft ? "" : current))
      setSelectedSkills((current) => (current === submittedSkills ? [] : current))
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "发送失败，你的草稿已保留。")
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
      setError(cause instanceof Error ? cause.message : "无法停止当前执行轮次。")
    } finally {
      operation.current = null
      setStopping(false)
    }
  }

  return (
    <div className="shrink-0 bg-background pb-3 pt-1.5">
      <div className={THREAD_READING_AXIS}>
        {error && (
          <p role="alert" className="mb-2 rounded-lg border border-destructive/30 bg-destructive/5 px-3 py-1.5 text-xs text-destructive wrap-anywhere">
            {error}
          </p>
        )}

        <div className="overflow-hidden rounded-2xl border border-border/90 bg-background shadow-[0_1px_2px_rgba(15,23,42,0.04)] transition-[border-color,box-shadow] focus-within:border-primary/45 focus-within:ring-2 focus-within:ring-primary/12">
          <SelectedSkillChips
            selected={selectedSkills}
            onRemove={(name) => setSelectedSkills((prev) => prev.filter((item) => item !== name))}
          />

          <textarea
            aria-label="输入消息"
            aria-keyshortcuts="Enter Shift+Enter"
            rows={2}
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing && event.keyCode !== 229) {
                event.preventDefault()
                void submit()
              }
            }}
            placeholder={canSend ? "输入任务或问题…（Enter 发送，Shift+Enter 换行）" : "当前会话暂不可发送消息"}
            className="block max-h-52 min-h-[4.5rem] w-full resize-none bg-transparent px-4 pt-3 pb-2 text-[14.5px] leading-6 text-foreground outline-none placeholder:text-muted-foreground/80"
          />

          <div className="flex flex-wrap items-center justify-between gap-2 px-2.5 pb-2.5 pt-1">
            <div className="flex min-w-0 items-center gap-2">
              <SkillMentionPicker endpoint={skillsEndpoint} selected={selectedSkills} onChange={setSelectedSkills} />
              {statusHint}
            </div>

            <div className="ms-auto flex items-center gap-1.5">
              {stop && (
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={stopping}
                  className="h-8 rounded-full border-destructive/35 px-3 text-xs text-destructive hover:bg-destructive/10 hover:text-destructive"
                  onClick={() => void stopTurn()}
                >
                  <Square className="size-3 fill-current" aria-hidden="true" />
                  {stopping ? "停止中…" : "停止"}
                </Button>
              )}
              <Button
                type="button"
                size="sm"
                disabled={!canSend || !draft.trim() || sending}
                className="h-8 rounded-full px-3.5 text-xs font-medium"
                onClick={() => void submit()}
              >
                {sending ? (
                  <Spinner className="size-3.5" aria-hidden="true" />
                ) : (
                  <ArrowUp className="size-3.5" aria-hidden="true" />
                )}
                <span>{sending ? "发送中…" : "发送"}</span>
              </Button>
            </div>
          </div>
        </div>
      </div>
    </div>
  )
}
