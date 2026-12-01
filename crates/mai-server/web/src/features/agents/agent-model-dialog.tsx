import { useQuery } from "@tanstack/react-query"
import { Check, Pencil } from "lucide-react"
import { useEffect, useState } from "react"
import { toast } from "sonner"

import { selectableTextModels } from "@/api/account-types"
import { api, jsonBody } from "@/api/client"
import type { AgentConfigResponse, AgentDetail } from "@/api/product-types"
import { accountsQuery, queryKeys } from "@/api/queries"
import { ErrorState } from "@/components/page-state"
import { Alert, AlertDescription } from "@/components/ui/alert"
import { Button } from "@/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from "@/components/ui/dialog"
import { Field, FieldLabel } from "@/components/ui/field"
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select"
import { Spinner } from "@/components/ui/spinner"

export function AgentModelDialog({ agent, onSaved }: { agent: AgentDetail; onSaved(): Promise<unknown> }) {
  const [open, setOpen] = useState(false)
  const [reasoning, setReasoning] = useState("default")
  const [saving, setSaving] = useState(false)
  const accounts = useQuery({ ...accountsQuery(), enabled: open })
  const config = useQuery({ queryKey: queryKeys.agentConfig, queryFn: () => api<AgentConfigResponse>("/agent-config"), enabled: open })
  const role = agent.role === "planner" || agent.role === "explorer" || agent.role === "reviewer" ? agent.role : "executor"
  const route = config.data?.[role]
  const account = accounts.data?.accounts.find((item) => item.id === route?.account_id)
  const model = selectableTextModels(account?.models ?? []).find((item) => item.modelId === route?.model_id)
  const sameRoute = route?.account_id === agent.provider_id && route?.model_id === agent.model
  const candidates = model?.reasoning?.candidates ?? []
  const selectedReasoning = candidates.includes(reasoning) ? reasoning : "default"

  useEffect(() => {
    if (open) setReasoning(sameRoute ? agent.reasoning_effort ?? "default" : "default")
  }, [agent.reasoning_effort, open, sameRoute])

  const save = async () => {
    if (!model || !account) return
    setSaving(true)
    try {
      await api(`/agents/${agent.id}`, {
        method: "PATCH",
        ...jsonBody({ account_id: account.id, model: model.modelId, reasoning_effort: selectedReasoning === "default" ? null : selectedReasoning }),
      })
      await onSaved()
      setOpen(false)
      toast.success("Agent model selection saved")
    } catch (error) {
      toast.error(error instanceof Error ? error.message : String(error))
    } finally {
      setSaving(false)
    }
  }

  return <Dialog open={open} onOpenChange={setOpen}>
    <DialogTrigger asChild><Button variant="ghost" size="icon-sm" aria-label={`Edit model for ${agent.name}`}><Pencil data-icon="inline-start" /></Button></DialogTrigger>
    <DialogContent className="sm:max-w-lg">
      <DialogHeader><DialogTitle>Agent model</DialogTitle><DialogDescription>Save the model assigned to the {role} role for the next thread assembly.</DialogDescription></DialogHeader>
      {(accounts.isLoading || config.isLoading) && <div className="flex items-center gap-2"><Spinner /> Loading model…</div>}
      {accounts.error && <ErrorState error={accounts.error} retry={() => void accounts.refetch()} />}
      {config.error && <ErrorState error={config.error} retry={() => void config.refetch()} />}
      {account && model && <>
        <div className="text-sm">{account.config.name} · {model.displayName || model.modelId}</div>
        {candidates.length > 0 && <Field><FieldLabel>Reasoning</FieldLabel><Select value={selectedReasoning} onValueChange={setReasoning}><SelectTrigger className="w-full"><SelectValue /></SelectTrigger><SelectContent><SelectGroup><SelectItem value="default">Role default</SelectItem>{candidates.map((id) => <SelectItem key={id} value={id}>{id}</SelectItem>)}</SelectGroup></SelectContent></Select></Field>}
      </>}
      {accounts.data && config.data && !model && <Alert variant="destructive"><AlertDescription>{account?.catalog_error ?? "The role's model route is unavailable. Update the route in Settings."}</AlertDescription></Alert>}
      <DialogFooter><Button variant="outline" onClick={() => setOpen(false)}>Cancel</Button><Button disabled={saving || !model} onClick={() => void save()}>{saving ? <Spinner data-icon="inline-start" /> : <Check data-icon="inline-start" />}{saving ? "Saving…" : "Save"}</Button></DialogFooter>
    </DialogContent>
  </Dialog>
}
