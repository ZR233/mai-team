import { useQuery, useQueryClient } from "@tanstack/react-query"
import { Bot, Compass, Hammer, ShieldCheck } from "lucide-react"
import { useEffect, useId, useMemo, useState } from "react"
import { Link } from "react-router-dom"
import { toast } from "sonner"

import { api, jsonBody } from "@/api/client"
import type { AgentConfigResponse, AgentModelPreference, AccountInstance } from "@/api/product-types"
import { selectableTextModels } from "@/api/account-types"
import { accountsQuery, queryKeys } from "@/api/queries"
import { EmptyState, ErrorState, LoadingState } from "@/components/page-state"
import { StatusBadge } from "@/components/status"
import { Alert, AlertDescription } from "@/components/ui/alert"
import { Avatar, AvatarFallback } from "@/components/ui/avatar"
import { Button } from "@/components/ui/button"
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field"
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table"
import { SettingsBody, SettingsHeader, StickyActions } from "@/features/settings/settings-section"
import { cn } from "@/lib/utils"

const roles = [
  { id: "planner", label: "Planner", description: "Decomposes work and coordinates dependencies.", icon: Bot },
  { id: "explorer", label: "Explorer", description: "Explores code, docs, and web context.", icon: Compass },
  { id: "executor", label: "Executor", description: "Writes code, runs commands, and delivers work.", icon: Hammer },
  { id: "reviewer", label: "Reviewer", description: "Reviews changes, tests quality, and reports findings.", icon: ShieldCheck },
] as const

type RoleId = typeof roles[number]["id"]
type RoleForm = Record<RoleId, AgentModelPreference>

export function RolesSection() {
  const queryClient = useQueryClient()
  const accounts = useQuery(accountsQuery())
  const config = useQuery({ queryKey: queryKeys.agentConfig, queryFn: () => api<AgentConfigResponse>("/agent-config") })
  const initial = useMemo(() => buildForm(config.data, accounts.data?.accounts ?? []), [config.data, accounts.data])
  const [form, setForm] = useState<RoleForm | null>(null)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState("")
  useEffect(() => { setForm(initial) }, [initial])

  if (accounts.isLoading || config.isLoading) return <LoadingState rows={7} />
  if (accounts.error) return <ErrorState error={accounts.error} retry={() => void accounts.refetch()} />
  if (config.error) return <ErrorState error={config.error} retry={() => void config.refetch()} />
  const instances = accounts.data?.accounts ?? []
  if (instances.length === 0) return <><SettingsHeader title="Role Models" description="Assign a account and model to each runtime role." /><SettingsBody><EmptyState title="No accounts configured" description="Create a account instance before assigning role routes." action={<Button asChild><Link to="/accounts">Open Accounts</Link></Button>} /></SettingsBody></>
  if (!form) return <LoadingState rows={7} />
  const dirty = JSON.stringify(form) !== JSON.stringify(initial)

  const save = async () => {
    setSaving(true); setError("")
    try {
      await api<AgentConfigResponse>("/agent-config", { method: "PUT", ...jsonBody(form) })
      await queryClient.invalidateQueries({ queryKey: queryKeys.agentConfig })
      toast.success("Role models saved")
    } catch (cause) { setError(cause instanceof Error ? cause.message : String(cause)) } finally { setSaving(false) }
  }

  return <>
    <SettingsHeader title="Role Models" description="Assign model profiles to planner, explorer, executor, and reviewer roles." status={<StatusBadge status={roles.every(({ id }) => form[id].account_id && form[id].model_id) ? "ready" : "incomplete"} />} />
    <SettingsBody>
      <div className="hidden overflow-hidden rounded-lg border md:block"><Table><TableHeader><TableRow><TableHead className="w-[42%]">Role & responsibility</TableHead><TableHead>Model profile</TableHead></TableRow></TableHeader><TableBody>
        {roles.map(({ id, label, description, icon: Icon }) => {
          const account = instances.find((candidate) => candidate.id === form[id].account_id)
          const model = account?.models.find((candidate) => candidate.modelId === form[id].model_id)
          return <TableRow key={id}>
            <TableCell><RoleIdentity label={label} description={description} icon={Icon} account={account} model={model} preference={form[id]} /></TableCell>
            <TableCell><RoleSelects preference={form[id]} instances={instances} onChange={(preference) => setForm({ ...form, [id]: preference })} /></TableCell>
          </TableRow>
        })}
      </TableBody></Table></div>
      <div className="grid gap-3 md:hidden">
        {roles.map(({ id, label, description, icon }) => {
          const account = instances.find((candidate) => candidate.id === form[id].account_id)
          const model = account?.models.find((candidate) => candidate.modelId === form[id].model_id)
          return <section key={id} className="rounded-lg border p-4"><RoleIdentity label={label} description={description} icon={icon} account={account} model={model} preference={form[id]} /><RoleSelects className="mt-4" preference={form[id]} instances={instances} onChange={(preference) => setForm({ ...form, [id]: preference })} /></section>
        })}
      </div>
      {config.data?.validation_error && <Alert variant="destructive" className="mt-3"><AlertDescription>{config.data.validation_error}</AlertDescription></Alert>}
    </SettingsBody>
    <StickyActions dirty={dirty} saving={saving} onReset={() => setForm(initial)} onSave={() => void save()} error={error} />
  </>
}

function RoleIdentity({ label, description, icon: Icon, account, model, preference }: {
  label: string
  description: string
  icon: typeof Bot
  account?: AccountInstance
  model?: AccountInstance["models"][number]
  preference: AgentModelPreference
}) {
  return <div className="flex items-start gap-3"><Avatar className="size-9 rounded-lg"><AvatarFallback className="rounded-lg"><Icon className="size-4" /></AvatarFallback></Avatar><span className="min-w-0"><strong className="text-sm">{label}</strong><small className="mt-1 block text-xs leading-5 text-muted-foreground">{description}</small><span className="mt-1 block truncate font-mono text-[11px] text-muted-foreground">{account?.config.name} · {model?.displayName || preference.model_id} · {preference.effort || reasoningDefault(model) || "default"}</span></span></div>
}

function RoleSelects({ preference, instances, onChange, className }: {
  preference: AgentModelPreference
  instances: AccountInstance[]
  onChange(preference: AgentModelPreference): void
  className?: string
}) {
  const fieldId = useId()
  const account = instances.find((candidate) => candidate.id === preference.account_id)
  const models = selectableTextModels(account?.models ?? [])
  const model = models.find((candidate) => candidate.modelId === preference.model_id)
  const reasoning = reasoningOptions(model)
  const changeAccount = (accountId: string) => {
    const next = instances.find((candidate) => candidate.id === accountId)
    const eligible = selectableTextModels(next?.models ?? [])
    const modelId = eligible.find((candidate) => candidate.modelId === preference.model_id)?.modelId ?? eligible[0]?.modelId ?? ""
    onChange({ account_id: accountId, model_id: modelId, effort: null })
  }
  const changeModel = (modelId: string) => onChange({ ...preference, model_id: modelId, effort: null })
  return <FieldGroup className={cn("gap-3 md:grid md:grid-cols-3", className)}>
    <Field><FieldLabel htmlFor={`${fieldId}-account`}>Account</FieldLabel><Select value={preference.account_id} onValueChange={changeAccount}><SelectTrigger id={`${fieldId}-account`} className="w-full"><SelectValue /></SelectTrigger><SelectContent><SelectGroup>{instances.map((item) => <SelectItem key={item.id} value={item.id}>{item.config.name}</SelectItem>)}</SelectGroup></SelectContent></Select></Field>
    <Field><FieldLabel htmlFor={`${fieldId}-model`}>Model</FieldLabel><Select value={preference.model_id} onValueChange={changeModel}><SelectTrigger id={`${fieldId}-model`} className="w-full"><SelectValue /></SelectTrigger><SelectContent><SelectGroup>{preference.model_id && !model && <SelectItem value={preference.model_id} disabled>{preference.model_id} (unavailable)</SelectItem>}{models.map((item) => <SelectItem key={item.modelId} value={item.modelId}>{item.displayName || item.modelId}</SelectItem>)}</SelectGroup></SelectContent></Select></Field>
    <Field><FieldLabel htmlFor={`${fieldId}-reasoning`}>Reasoning</FieldLabel>{reasoning.length > 0 ? <Select value={preference.effort || "default"} onValueChange={(value: string) => onChange({ ...preference, effort: value === "default" ? null : value })}><SelectTrigger id={`${fieldId}-reasoning`} className="w-full"><SelectValue /></SelectTrigger><SelectContent><SelectGroup><SelectItem value="default">Model default</SelectItem>{reasoning.map((value) => <SelectItem key={value} value={value}>{value}</SelectItem>)}</SelectGroup></SelectContent></Select> : <div className="flex h-8 items-center text-xs text-muted-foreground">Not configurable</div>}</Field>
  </FieldGroup>
}

function buildForm(config: AgentConfigResponse | undefined, accounts: AccountInstance[]): RoleForm | null {
  if (!config && accounts.length === 0) return null
  const fallback = accounts[0]
  const preference = (role: RoleId): AgentModelPreference => config?.[role] ?? {
    account_id: fallback?.id ?? "",
    model_id: selectableTextModels(fallback?.models ?? [])[0]?.modelId ?? "",
    effort: null,
  }
  return { planner: preference("planner"), explorer: preference("explorer"), executor: preference("executor"), reviewer: preference("reviewer") }
}

function reasoningOptions(model?: AccountInstance["models"][number]) {
  return model?.reasoning?.candidates ?? []
}

function reasoningDefault(model?: AccountInstance["models"][number]) {
  return model?.reasoning?.default ?? null
}
