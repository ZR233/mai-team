import { Bot, Brain, CircleDot, FileText, MessageSquare, Package, Sparkles, Wrench } from "lucide-react"
import { memo, useState } from "react"

import { Markdown } from "@/components/markdown"
import { Tool, ToolContent, ToolHeader, ToolStatusBadge } from "@/components/ai-elements/tool"

import { formatDuration } from "./duration"
import { reasoningPreview, type WorkGroup, type WorkMember } from "./timeline-entries"
import { inlinePreview } from "./tool-json"
import { ToolActivityRow } from "./tool-activity-view"
import { ToolSectionView } from "./tool-section-view"
import { CompactWorkRow, WorkDetails } from "./work-row"

export function WorkGroupView({ group }: { group: WorkGroup }) {
  const [open, setOpen] = useState<boolean>()
  const expanded = open ?? group.reasoningActive
  const Icon = group.active ? CircleDot : Wrench
  return <Tool open={expanded} onOpenChange={setOpen} data-work-group>
    <ToolHeader icon={Icon}>
      <span className="font-medium">{group.count} {group.count === 1 ? "work item" : "work items"}</span>
      {group.failedCount > 0 && <ToolStatusBadge state="failed">{`${group.failedCount} failed`}</ToolStatusBadge>}
      {group.active && <ToolStatusBadge state="running">In progress</ToolStatusBadge>}
      {!group.active && group.failedCount === 0 && <ToolStatusBadge state="completed">Completed</ToolStatusBadge>}
      {group.duration && <span className="font-mono tabular-nums text-muted-foreground">{group.duration}</span>}
    </ToolHeader>
    <ToolContent className="ms-3 border-s ps-2">
      {expanded && group.members.map((member) => <WorkMemberView key={member.item.id} member={member} />)}
    </ToolContent>
  </Tool>
}

export const WorkMemberView = memo(function WorkMemberView({ member }: { member: WorkMember }) {
  const { item, tool, children } = member
  if (tool) return <ToolActivityRow activity={tool}>{children.length > 0 ? children.map((child) => <WorkMemberView key={child.item.id} member={child} />) : null}</ToolActivityRow>
  const state = item.state
  if (state?.data) switch (state.kind) {
    case "thinking": {
      const streaming = state.data.lifecycle?.kind === "streaming"
      const parts = [...(Array.isArray(state.data.summary) ? state.data.summary : []), ...(Array.isArray(state.data.content) ? state.data.content : [])].filter((part) => typeof part === "string" && part.trim())
      return <CompactWorkRow icon={Brain} label="Reasoning" summary={reasoningPreview({ ...item, state })} active={streaming} follow={streaming}
        failed={state.data.lifecycle?.kind === "failed"} meta={streaming ? undefined : formatDuration(item.createdAt, item.updatedAt) ?? undefined}
        details={parts.length ? () => <WorkDetails><Markdown variant="auxiliary" streaming={streaming}>{parts.join("\n\n")}</Markdown></WorkDetails> : undefined} />
    }
    case "skill": {
      const skill = state.data.activation
      if (!skill) break
      return <CompactWorkRow icon={Sparkles} label="Skill loaded" summary={skill.name}
        details={skill.source ? () => <WorkDetails><ToolSectionView section={{ kind: "text", title: "Source", text: skill.source }} /></WorkDetails> : undefined} />
    }
    case "agent": {
      const agent = state.data.identity
      const execution = state.data.state
      if (!agent || !execution) break
      const active = execution.kind === "running" || execution.kind === "queued"
      const detail = execution.data && ("summary" in execution.data ? execution.data.summary : "error" in execution.data ? execution.data.error : execution.data.reason)
      return <CompactWorkRow icon={Bot} label={agent.role || "Agent"} summary={agent.task} status={execution.kind} active={active} failed={execution.kind === "failed"}
        meta={active ? undefined : formatDuration(item.createdAt, item.updatedAt) ?? undefined}
        details={detail ? () => <WorkDetails><Markdown variant="auxiliary">{detail}</Markdown></WorkDetails> : undefined} />
    }
    case "text": {
      const text = state.data.text
      if (typeof text !== "string") break
      return <CompactWorkRow icon={MessageSquare} label="Update" summary={inlinePreview(text)}
        active={state.data.lifecycle?.kind === "streaming"} details={text ? () => <WorkDetails><Markdown streaming={state.data.lifecycle?.kind === "streaming"}>{text}</Markdown></WorkDetails> : undefined} />
    }
    case "contextCompaction": {
      const { beforeTokens, afterTokens } = state.data
      return <CompactWorkRow icon={Package} label="Context compacted" meta={beforeTokens != null && afterTokens != null ? `${beforeTokens} → ${afterTokens}` : undefined} />
    }
    case "file":
      return <CompactWorkRow icon={FileText} label="File" summary={state.data.path} />
  }
  return <CompactWorkRow icon={FileText} label="Timeline record" summary={typeof state?.kind === "string" ? state.kind : undefined}
    details={() => <WorkDetails><ToolSectionView section={{ kind: "code", title: "Original record", text: JSON.stringify(item, null, 2) }} /></WorkDetails>} />
})
