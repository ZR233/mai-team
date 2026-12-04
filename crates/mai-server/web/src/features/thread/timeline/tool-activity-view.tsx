import { Braces, Download, FileOutput, FileSearch, FileText, GitPullRequest, NotebookPen, SquareTerminal, Wrench } from "lucide-react"

import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible"

import { CompactWorkRow, WorkDetails } from "./work-row"
import { isFailedOutcome, type ToolActivity } from "./tool-activity"
import { ToolSectionView } from "./tool-section-view"

const icons = { terminal: SquareTerminal, program: Braces, file: FileText, search: FileSearch, git: GitPullRequest, note: NotebookPen }

export function ToolActivityRow({ activity, children }: { activity: ToolActivity; children?: React.ReactNode }) {
  const icon = activity.icon && Object.hasOwn(icons, activity.icon) ? icons[activity.icon as keyof typeof icons] : Wrench
  return <CompactWorkRow icon={icon} label={activity.title} summary={activity.summary}
    status={activity.statusLabel} active={activity.outcome === "active" && activity.statusLabel !== "Waiting for tool approval"} failed={isFailedOutcome(activity.outcome)}
    meta={[activity.exitCode !== undefined ? `exit ${activity.exitCode}` : "", activity.duration].filter(Boolean).join(" · ")}
    details={activity.rawArguments !== null || activity.rawResult !== null || activity.artifacts.length > 0 || activity.outcome !== "completed" || Boolean(children)
      ? () => <WorkDetails>
        {activity.sections.map((section, index) => <ToolSectionView key={index} section={section} />)}
        {children && <section aria-label="Nested calls" className="border-l pl-2"><h5 className="px-2 text-xs font-medium text-muted-foreground">Nested calls</h5>{children}</section>}
        {activity.artifacts.length > 0 && <ArtifactList artifacts={activity.artifacts} />}
        {activity.contract !== "generic@1" && (activity.rawArguments || activity.rawResult) && <RawToolData rawArguments={activity.rawArguments} rawResult={activity.rawResult} />}
      </WorkDetails> : undefined} />
}

function ArtifactList({ artifacts }: { artifacts: { id?: string; label: string }[] }) {
  return (
    <section className="flex flex-col gap-1.5">
      <h5 className="text-xs font-medium text-muted-foreground">Artifacts</h5>
      <ul className="flex flex-col gap-1">
        {artifacts.map((artifact, index) => (
          <li key={index}>
            {artifact.id
              ? <a className="flex items-center gap-1.5 rounded-md border px-2 py-1.5 text-xs hover:bg-muted/45" href={`/artifacts/${encodeURIComponent(artifact.id)}/download`} download>
                  <FileOutput className="size-3.5 text-muted-foreground" aria-hidden="true" />
                  {artifact.label}
                  <Download className="ml-auto size-3 text-muted-foreground" aria-hidden="true" />
                </a>
              : <div className="flex items-center gap-1.5 rounded-md border px-2 py-1.5 text-xs text-muted-foreground">
                  <FileOutput className="size-3.5" aria-hidden="true" />
                  {artifact.label}
                </div>}
          </li>
        ))}
      </ul>
    </section>
  )
}

function RawToolData({ rawArguments, rawResult }: { rawArguments: string | null; rawResult: string | null }) {
  return (
    <Collapsible className="rounded-md border border-dashed">
      <CollapsibleTrigger className="px-3 py-2 text-xs font-medium text-muted-foreground hover:text-foreground">
        Original data
      </CollapsibleTrigger>
      <CollapsibleContent>
        <div className="flex flex-col gap-2 border-t p-2">
          {rawArguments && <RawDataBlock label="Arguments" value={rawArguments} />}
          {rawResult && <RawDataBlock label="Result" value={rawResult} />}
        </div>
      </CollapsibleContent>
    </Collapsible>
  )
}

function RawDataBlock({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex flex-col gap-1">
      <p className="text-xs text-muted-foreground">{label}</p>
      <div className="max-h-48 overflow-auto rounded-md border bg-background">
        <pre className="p-2.5 font-mono text-xs whitespace-pre">{value}</pre>
      </div>
    </div>
  )
}
