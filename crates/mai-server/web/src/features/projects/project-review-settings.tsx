import { Save } from "lucide-react"
import { useMemo, useState } from "react"
import { toast } from "sonner"

import { api, jsonBody } from "@/api/client"
import type { ProjectDetail } from "@/api/product-types"
import { Alert, AlertDescription } from "@/components/ui/alert"
import { Button } from "@/components/ui/button"
import { Field, FieldContent, FieldDescription, FieldGroup, FieldLabel, FieldTitle } from "@/components/ui/field"
import { Input } from "@/components/ui/input"
import { Switch } from "@/components/ui/switch"
import { Textarea } from "@/components/ui/textarea"

import { useProjectDraft } from "./use-project-draft"

/** 项目 Review 并发数下限：调度器同时执行的 Job 数至少为 1。 */
export const MIN_CONCURRENT_REVIEWS = 1
/** 项目 Review 并发数上限：更高会同时占用大量模型、Docker 与 GitHub 资源。 */
export const MAX_CONCURRENT_REVIEWS = 16

/** Review 设置的草稿形状；并发数保留原始输入文本，有效性在提交前校验。 */
export interface ReviewSettingsDraft {
  autoReview: boolean
  concurrency: string
  reviewerPrompt: string
}

/** 解析并发数输入；空、负数、小数、非数字以及 1–16 之外的整数都视为无效。 */
export function parseConcurrentReviews(text: string): number | null {
  const trimmed = text.trim()
  if (!/^\d+$/.test(trimmed)) return null
  const value = Number(trimmed)
  return value >= MIN_CONCURRENT_REVIEWS && value <= MAX_CONCURRENT_REVIEWS ? value : null
}

/** 判断草稿是否与已保存值不同；并发数按解析后的整数比较，等价写法不算修改。 */
export function isReviewSettingsDirty(draft: ReviewSettingsDraft, remote: ReviewSettingsDraft): boolean {
  return draft.autoReview !== remote.autoReview
    || parseConcurrentReviews(draft.concurrency) !== parseConcurrentReviews(remote.concurrency)
    || draft.reviewerPrompt !== remote.reviewerPrompt
}

/**
 * 项目 Review 设置区域：自动 Review 开关、并发数与 Reviewer 提示词统一保存。
 *
 * 交互约定：草稿未修改或并发校验未通过时禁用保存；保存中禁止重复提交；关闭自动
 * Review 时仍可保存配置；失败时保留草稿并展示错误；同一项目的 SSE 刷新不覆盖编辑
 * 中的值，切换项目后草稿重新初始化。
 */
export function ProjectReviewSettings({ project, refresh }: {
  project: ProjectDetail
  refresh(): Promise<unknown>
}) {
  const remote = useMemo(() => ({
    autoReview: project.auto_review_enabled,
    concurrency: String(project.max_concurrent_reviews),
    reviewerPrompt: project.reviewer_extra_prompt ?? "",
  }), [project.auto_review_enabled, project.max_concurrent_reviews, project.reviewer_extra_prompt])
  const [draft, setDraft] = useProjectDraft(project.id, remote, isReviewSettingsDirty)
  const [saving, setSaving] = useState(false)
  const [saveError, setSaveError] = useState<string | null>(null)

  const concurrency = parseConcurrentReviews(draft.concurrency)
  const dirty = isReviewSettingsDirty(draft, remote)

  const save = async () => {
    if (concurrency === null || saving) return
    setSaving(true)
    setSaveError(null)
    try {
      await api(`/projects/${project.id}`, { method: "PATCH", ...jsonBody({
        auto_review_enabled: draft.autoReview,
        max_concurrent_reviews: concurrency,
        // 清空提示词必须发送空字符串：PATCH 里 null 被后端 Option<String> 当缺省（不修改），无法清空。
        reviewer_extra_prompt: draft.reviewerPrompt.trim(),
      }) })
      await refresh()
      toast.success("Review settings saved")
    } catch (error) {
      // 保存失败保留草稿并给出可读错误，便于修正后重试。
      const message = error instanceof Error ? error.message : String(error)
      setSaveError(message)
      toast.error(message)
    } finally {
      setSaving(false)
    }
  }

  return (
    <section aria-label="Review settings" className="flex flex-col gap-4 rounded-lg border p-5">
      <div>
        <h2 className="text-sm font-semibold">Review settings</h2>
        <p className="text-xs text-muted-foreground">
          Automatic review scheduling for this project. Saving applies the new limit immediately and wakes the scheduler; no restart is needed.
        </p>
      </div>
      <FieldGroup>
        <Field orientation="horizontal" className="flex-col items-start gap-3 rounded-lg border p-3 sm:flex-row sm:items-center">
          <FieldContent>
            <FieldTitle>Automatic review</FieldTitle>
            <FieldDescription>Scan open pull requests and queue reviews on schedule. Configuration can still be saved while this is off.</FieldDescription>
          </FieldContent>
          <Switch id="review-auto-enabled" aria-label="Enable automatic review" checked={draft.autoReview} onCheckedChange={(autoReview: boolean) => setDraft({ ...draft, autoReview })} />
        </Field>
        <Field>
          <FieldLabel htmlFor="review-concurrency">Max concurrent reviews</FieldLabel>
          <Input
            id="review-concurrency"
            className="sm:max-w-40"
            inputMode="numeric"
            value={draft.concurrency}
            aria-invalid={concurrency === null}
            aria-describedby={concurrency === null ? "review-concurrency-hint review-concurrency-error" : "review-concurrency-hint"}
            onChange={(event) => setDraft({ ...draft, concurrency: event.target.value })}
          />
          <FieldDescription id="review-concurrency-hint">
            Simultaneous review jobs, {MIN_CONCURRENT_REVIEWS}–{MAX_CONCURRENT_REVIEWS}. Raising the limit lets queued jobs start right away; lowering it never cancels running reviews — in-flight jobs finish and the rest wait. Higher limits occupy more model, Docker and GitHub resources.
          </FieldDescription>
          {/* 并发校验失败的可见错误；aria-invalid/aria-describedby 同步供辅助技术朗读。 */}
          {concurrency === null && <p id="review-concurrency-error" className="text-xs text-destructive">{`Enter a whole number from ${MIN_CONCURRENT_REVIEWS} to ${MAX_CONCURRENT_REVIEWS}.`}</p>}
        </Field>
        <Field>
          <FieldLabel htmlFor="review-instructions">Reviewer instructions</FieldLabel>
          <Textarea id="review-instructions" className="min-h-24" value={draft.reviewerPrompt} onChange={(event) => setDraft({ ...draft, reviewerPrompt: event.target.value })} />
          <FieldDescription>Extra guidance appended to every reviewer prompt. Leave blank for none.</FieldDescription>
        </Field>
      </FieldGroup>
      {saveError && <Alert variant="destructive"><AlertDescription>Save failed: {saveError}. Your edits are kept.</AlertDescription></Alert>}
      {/* 未保存状态小字与保存按钮同排展示，保存成功并刷新后随 dirty 归零消失。 */}
      <div className="flex items-center justify-between gap-2">
        <p className="text-xs text-muted-foreground" aria-live="polite">{dirty ? "Unsaved changes" : ""}</p>
        <Button disabled={!dirty || concurrency === null || saving} onClick={() => void save()}><Save data-icon="inline-start" /> {saving ? "Saving…" : "Save review settings"}</Button>
      </div>
    </section>
  )
}
