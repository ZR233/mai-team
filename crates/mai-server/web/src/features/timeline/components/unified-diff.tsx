import { Check, Copy, FileCode2 } from "lucide-react"
import { useMemo, useState } from "react"

import type { DiffStats } from "../api/timeline-api"
import { Button } from "@/components/ui/button"
import { cn } from "@/lib/utils"

interface DiffLine {
  kind: "meta" | "hunk" | "add" | "del" | "context"
  text: string
  oldNum?: number
  newNum?: number
}

function parseDiffLines(patch: string): DiffLine[] {
  const lines = patch.split(/\r?\n/)
  const out: DiffLine[] = []
  let oldLine = 0
  let newLine = 0

  for (const line of lines) {
    if (
      line.startsWith("*** Begin Patch")
      || line.startsWith("*** End Patch")
      || line.startsWith("*** Update File:")
      || line.startsWith("*** Add File:")
      || line.startsWith("*** Delete File:")
      || line.startsWith("diff --git ")
      || line.startsWith("--- ")
      || line.startsWith("+++ ")
      || line.startsWith("index ")
    ) {
      out.push({ kind: "meta", text: line })
      continue
    }
    const hunkMatch = /^@@\s+-(\d+)(?:,\d+)?\s+\+(\d+)(?:,\d+)?\s+@@/.exec(line)
    if (hunkMatch) {
      oldLine = Number(hunkMatch[1])
      newLine = Number(hunkMatch[2])
      out.push({ kind: "hunk", text: line })
      continue
    }
    if (line.startsWith("@@")) {
      out.push({ kind: "hunk", text: line })
      continue
    }
    if (line.startsWith("+")) {
      out.push({ kind: "add", text: line, newNum: newLine > 0 ? newLine++ : undefined })
    } else if (line.startsWith("-")) {
      out.push({ kind: "del", text: line, oldNum: oldLine > 0 ? oldLine++ : undefined })
    } else {
      out.push({
        kind: "context",
        text: line,
        oldNum: oldLine > 0 ? oldLine++ : undefined,
        newNum: newLine > 0 ? newLine++ : undefined,
      })
    }
  }
  return out
}

export function UnifiedDiffView({ patch, stats }: { patch: string; stats?: DiffStats | null }) {
  const [copied, setCopied] = useState(false)
  const lines = useMemo(() => parseDiffLines(patch), [patch])

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(patch)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1800)
    } catch {
      // ignore clipboard errors
    }
  }

  return (
    <div className="min-w-0 overflow-hidden rounded-lg border border-border/90 bg-background">
      <div className="flex items-center justify-between gap-2 border-b bg-muted/45 px-3 py-1.5 text-xs">
        <span className="flex min-w-0 items-center gap-1.5 font-medium text-foreground">
          <FileCode2 className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
          <span>变更差异</span>
          {stats && (
            <span className="inline-flex items-center gap-1.5 font-mono text-[11px] tabular-nums">
              {stats.files > 0 && <span className="text-muted-foreground">{stats.files} 文件</span>}
              {stats.additions > 0 && <span className="font-medium text-emerald-700">+{stats.additions}</span>}
              {stats.deletions > 0 && <span className="font-medium text-rose-700">-{stats.deletions}</span>}
            </span>
          )}
        </span>
        <Button type="button" variant="ghost" size="icon-xs" className="size-6 text-muted-foreground" aria-label="复制补丁" onClick={() => void copy()}>
          {copied ? <Check className="size-3 text-healthy" /> : <Copy className="size-3" />}
        </Button>
      </div>
      <div className="max-h-96 overflow-auto font-mono text-[12px] leading-5">
        <table className="w-full border-collapse">
          <tbody>
            {lines.map((line, idx) => (
              <tr
                key={idx}
                className={cn(
                  line.kind === "add" && "bg-emerald-50/90 text-emerald-950",
                  line.kind === "del" && "bg-rose-50/90 text-rose-950",
                  line.kind === "hunk" && "bg-sky-50/75 text-sky-900",
                  line.kind === "meta" && "bg-muted/50 font-semibold text-muted-foreground",
                )}
              >
                <td className="w-9 select-none border-e border-border/50 px-1.5 text-end text-[11px] text-muted-foreground/70 tabular-nums">
                  {line.oldNum ?? ""}
                </td>
                <td className="w-9 select-none border-e border-border/50 px-1.5 text-end text-[11px] text-muted-foreground/70 tabular-nums">
                  {line.newNum ?? ""}
                </td>
                <td className="px-2.5 whitespace-pre-wrap break-all">{line.text || " "}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  )
}
