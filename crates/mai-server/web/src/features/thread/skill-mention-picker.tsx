import { useQuery } from "@tanstack/react-query"
import { Command } from "cmdk"
import { Check, Search, Sparkles, X } from "lucide-react"
import { useState } from "react"

import { api } from "@/api/client"
import type { SkillSummary, SkillsResponse } from "@/api/product-types"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover"
import { cn } from "@/lib/utils"

interface SkillMentionPickerProps {
  endpoint: string
  selected: string[]
  onChange(next: string[]): void
}

/** 基于 cmdk + Radix Popover 的技能选择命令面板，支持关键词检索与键盘导航。 */
export function SkillMentionPicker({ endpoint, selected, onChange }: SkillMentionPickerProps) {
  const [open, setOpen] = useState(false)
  const query = useQuery({
    queryKey: ["composer-skills", endpoint],
    queryFn: () => api<SkillsResponse>(endpoint),
    staleTime: 30_000,
  })
  const enabledSkills = (query.data?.skills ?? []).filter((skill) => skill.enabled)

  const toggle = (skill: SkillSummary) => {
    const value = skill.name
    onChange(selected.includes(value) ? selected.filter((item) => item !== value) : [...selected, value])
  }

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="xs"
          className="h-7 shrink-0 gap-1.5 rounded-lg px-2 text-xs text-muted-foreground hover:text-foreground"
          aria-label="选择技能"
        >
          <Sparkles className="size-3.5" aria-hidden="true" />
          <span>技能</span>
          {selected.length > 0 && (
            <Badge variant="secondary" className="h-4 rounded-full px-1.5 text-[10px]">
              {selected.length}
            </Badge>
          )}
        </Button>
      </PopoverTrigger>
      <PopoverContent align="start" side="top" className="w-80 p-0">
        <Command className="flex flex-col overflow-hidden rounded-xl bg-popover text-popover-foreground">
          <div className="flex items-center gap-2 border-b px-3 py-2">
            <Search className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
            <Command.Input
              placeholder="搜索可用技能…"
              className="w-full bg-transparent text-xs outline-none placeholder:text-muted-foreground"
            />
          </div>
          <Command.List className="max-h-64 overflow-y-auto p-1.5">
            {query.isLoading && (
              <div className="py-6 text-center text-xs text-muted-foreground">正在加载技能列表…</div>
            )}
            {query.error && (
              <div className="px-2 py-4 text-xs text-destructive">{query.error.message}</div>
            )}
            {!query.isLoading && !query.error && (
              <Command.Empty className="py-6 text-center text-xs text-muted-foreground">
                未找到匹配的技能
              </Command.Empty>
            )}
            {enabledSkills.map((skill) => {
              const checked = selected.includes(skill.name)
              return (
                <Command.Item
                  key={skill.name}
                  value={`${skill.name} ${skill.description || ""}`}
                  onSelect={() => toggle(skill)}
                  className="flex cursor-pointer items-start gap-2 rounded-lg px-2 py-1.5 text-xs outline-none aria-selected:bg-accent"
                >
                  <span
                    className={cn(
                      "mt-0.5 flex size-4 shrink-0 items-center justify-center rounded border",
                      checked ? "border-primary bg-primary text-primary-foreground" : "border-border bg-background",
                    )}
                  >
                    {checked && <Check className="size-3" aria-hidden="true" />}
                  </span>
                  <span className="min-w-0 flex-1">
                    <strong className="block truncate font-medium text-foreground">{skill.name}</strong>
                    {(skill.description || skill.path) && (
                      <small className="block truncate text-[11px] text-muted-foreground">
                        {skill.description || skill.path}
                      </small>
                    )}
                  </span>
                </Command.Item>
              )
            })}
          </Command.List>
        </Command>
      </PopoverContent>
    </Popover>
  )
}

export function SelectedSkillChips({
  selected,
  onRemove,
}: {
  selected: string[]
  onRemove(name: string): void
}) {
  if (selected.length === 0) return null
  return (
    <div className="flex flex-wrap items-center gap-1.5 border-b border-border/60 px-3.5 py-2">
      {selected.map((name) => (
        <Badge key={name} variant="secondary" className="gap-1 rounded-full py-0.5 pe-1.5 ps-2.5 text-[11.5px] font-medium">
          <Sparkles className="size-3 text-primary" aria-hidden="true" />
          <span>{name}</span>
          <button
            type="button"
            aria-label={`移除技能 ${name}`}
            className="rounded-full p-0.5 text-muted-foreground hover:bg-muted-foreground/15 hover:text-foreground"
            onClick={() => onRemove(name)}
          >
            <X className="size-3" aria-hidden="true" />
          </button>
        </Badge>
      ))}
    </div>
  )
}
