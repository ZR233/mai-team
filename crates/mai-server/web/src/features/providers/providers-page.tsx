import { useQuery, useQueryClient } from "@tanstack/react-query"
import { Check, Info, LoaderCircle, Pencil, Plus, TestTube2, Trash2 } from "lucide-react"
import { useMemo, useState } from "react"
import { toast } from "sonner"

import { api, jsonBody } from "@/api/client"
import type { CustomProviderModel, ProviderCatalog, ProviderInstance, ProvidersResponse, ProviderTestResponse } from "@/api/product-types"
import { providerCatalogQuery, providersQuery, queryKeys } from "@/api/queries"
import { EmptyState, ErrorState, LoadingState } from "@/components/page-state"
import { Alert, AlertDescription } from "@/components/ui/alert"
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "@/components/ui/alert-dialog"
import { Avatar, AvatarFallback } from "@/components/ui/avatar"
import { Button } from "@/components/ui/button"
import { Checkbox } from "@/components/ui/checkbox"
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field"
import { Input } from "@/components/ui/input"
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select"
import { Sheet, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "@/components/ui/sheet"
import { Spinner } from "@/components/ui/spinner"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table"
import { Textarea } from "@/components/ui/textarea"
import { WorkspaceHeader } from "@/components/workspace-header"

type CredentialChange<T> = { op: "keep" | "clear" } | { op: "set"; value: T }
type HeaderValues = Record<string, string>
type CredentialChanges = {
  bearer_token?: CredentialChange<string>
  bearer_token_env?: CredentialChange<string>
  http_headers?: CredentialChange<HeaderValues>
  model_headers?: Record<string, CredentialChange<HeaderValues>>
}
type ProviderRequestPayload = { id: string; credentials?: CredentialChanges } & (
  | { source: "preset"; preset_id: string; name: string; base_url: string }
  | { source: "custom"; config: { name: string; base_url: string; protocol: string; catalog?: { models: CustomProviderModel[] } } }
)

export default function ProvidersPage() {
  const queryClient = useQueryClient()
  const catalog = useQuery(providerCatalogQuery())
  const providers = useQuery(providersQuery())
  const [editing, setEditing] = useState<number | "new" | null>(null)
  const [inspectingId, setInspectingId] = useState<string | null>(null)
  const [testingId, setTestingId] = useState<string | null>(null)

  if (catalog.isLoading || providers.isLoading) return <ProvidersFrame><LoadingState rows={6} /></ProvidersFrame>
  if (catalog.error) return <ProvidersFrame><ErrorState error={catalog.error} retry={() => void catalog.refetch()} /></ProvidersFrame>
  if (providers.error) return <ProvidersFrame><ErrorState error={providers.error} retry={() => void providers.refetch()} /></ProvidersFrame>
  if (!catalog.data || !providers.data) return null

  const saveAll = async (nextProviders: ProviderRequestPayload[]) => {
    await api<ProvidersResponse>("/providers", { method: "PUT", ...jsonBody({ providers: nextProviders }) })
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: queryKeys.providers }),
      queryClient.invalidateQueries({ queryKey: queryKeys.agentConfig }),
    ])
  }
  const remove = async (index: number) => {
    const next = providers.data.providers.filter((_, candidate) => candidate !== index).map(providerRequest)
    try {
      await saveAll(next)
      toast.success("Provider removed")
    } catch (error) {
      toast.error(error instanceof Error ? error.message : String(error))
    }
  }
  const testProvider = async (provider: ProviderInstance) => {
    setTestingId(provider.id)
    try {
      const result = await api<ProviderTestResponse>(`/providers/${encodeURIComponent(provider.id)}/test`, {
        method: "POST",
        ...jsonBody({ model: null, reasoning_effort: null, deep: true }),
      })
      if (!result.ok) throw new Error(result.error || "Provider test failed")
      toast.success(`${provider.config.name} connected in ${result.latency_ms} ms`, {
        description: result.output_preview || `${result.transport.protocol} · ${result.model}`,
      })
    } catch (error) {
      toast.error(`${provider.config.name} connection failed`, {
        description: error instanceof Error ? error.message : String(error),
      })
    } finally {
      setTestingId(null)
    }
  }

  return <div className="flex h-full min-h-0 flex-col bg-background">
    <WorkspaceHeader crumbs={[{ label: "Providers" }]} actions={<Button onClick={() => setEditing("new")}><Plus data-icon="inline-start" /> Add provider</Button>} />
    <div className="min-h-0 flex-1 overflow-auto"><div className="mx-auto flex max-w-6xl flex-col gap-5 p-4 md:p-6">
      <div><h2 className="text-base font-semibold">Provider instances</h2><p className="text-sm text-muted-foreground">Manage account endpoints, credentials, and catalogs.</p></div>
      {providers.data.providers.length === 0
        ? <EmptyState title="No providers configured" description="Create an account from a preset or define your own models." action={<Button onClick={() => setEditing("new")}><Plus data-icon="inline-start" /> Add provider</Button>} />
        : <>
        <div className="divide-y rounded-lg border md:hidden">{providers.data.providers.map((provider, index) => <div key={provider.id} className="space-y-2 p-3">
          <div className="flex items-center gap-3"><Avatar className="size-9 rounded-lg"><AvatarFallback className="rounded-lg">{provider.config.name.slice(0, 1).toUpperCase()}</AvatarFallback></Avatar><div className="min-w-0"><div className="text-sm font-medium">{provider.config.name}</div><div className="truncate text-xs text-muted-foreground">{provider.id} · {provider.config.base_url}</div></div></div>
          <div className="flex items-center justify-between gap-2"><span className="min-w-0 truncate text-xs text-muted-foreground">{provider.models.length} models · {provider.models[0]?.transport.protocol ?? "—"}</span><ProviderActions provider={provider} testing={testingId === provider.id} onInspect={() => setInspectingId(provider.id)} onTest={() => void testProvider(provider)} onEdit={() => setEditing(index)} onRemove={() => void remove(index)} /></div>
        </div>)}</div>
        <div className="hidden overflow-hidden rounded-lg border md:block"><Table><TableHeader><TableRow><TableHead>Provider</TableHead><TableHead>Transport</TableHead><TableHead className="hidden lg:table-cell">Models</TableHead><TableHead className="w-40 text-right">Actions</TableHead></TableRow></TableHeader><TableBody>{providers.data.providers.map((provider, index) => {
          const primaryModel = provider.models[0]
          return <TableRow key={provider.id}>
            <TableCell><div className="flex items-center gap-3"><Avatar className="size-9 rounded-lg"><AvatarFallback className="rounded-lg">{provider.config.name.slice(0, 1).toUpperCase()}</AvatarFallback></Avatar><div className="min-w-0"><span className="font-medium">{provider.config.name}</span><div className="max-w-72 truncate text-xs text-muted-foreground">{provider.id} · {provider.config.base_url}</div></div></div></TableCell>
            <TableCell><span className="text-sm">{primaryModel?.transport.protocol ?? "—"}</span><span className="block text-xs text-muted-foreground">{primaryModel?.transport.default_connection_mode ?? "—"}</span></TableCell>
            <TableCell className="hidden lg:table-cell"><span className="font-medium">{primaryModel?.id ?? "—"}</span>{provider.models.length > 1 && <span className="ml-1 text-xs text-muted-foreground">+{provider.models.length - 1}</span>}</TableCell>
            <TableCell><ProviderActions provider={provider} testing={testingId === provider.id} onInspect={() => setInspectingId(provider.id)} onTest={() => void testProvider(provider)} onEdit={() => setEditing(index)} onRemove={() => void remove(index)} /></TableCell>
          </TableRow>
        })}</TableBody></Table></div></>}
    </div></div>
    {editing !== null && <ProviderEditor catalog={catalog.data} response={providers.data} index={editing} onClose={() => setEditing(null)} onSave={async (provider) => {
      const next = providers.data.providers.map(providerRequest)
      if (editing === "new") next.push(provider)
      else next[editing] = provider
      await saveAll(next)
      setEditing(null)
      toast.success("Provider saved")
    }} />}
    {inspectingId && <ProviderModels provider={providers.data.providers.find((provider) => provider.id === inspectingId) ?? null} onClose={() => setInspectingId(null)} />}
  </div>
}

function ProviderActions({ provider, testing, onInspect, onTest, onEdit, onRemove }: { provider: ProviderInstance; testing: boolean; onInspect(): void; onTest(): void; onEdit(): void; onRemove(): void }) {
  return <div className="flex shrink-0 justify-end gap-1"><Button variant="ghost" size="icon" onClick={onInspect} aria-label={`View ${provider.config.name} models`}><Info data-icon="inline-start" /></Button><Button variant="ghost" size="icon" disabled={testing || provider.models.length === 0} onClick={onTest} aria-label={`Test ${provider.config.name}`}>{testing ? <LoaderCircle data-icon="inline-start" className="animate-spin" /> : <TestTube2 data-icon="inline-start" />}</Button><Button variant="ghost" size="icon" onClick={onEdit} aria-label={`Edit ${provider.config.name}`}><Pencil data-icon="inline-start" /></Button><AlertDialog><AlertDialogTrigger asChild><Button variant="ghost" size="icon" aria-label={`Delete ${provider.config.name}`}><Trash2 data-icon="inline-start" /></Button></AlertDialogTrigger><AlertDialogContent><AlertDialogHeader><AlertDialogTitle>Delete {provider.config.name}?</AlertDialogTitle><AlertDialogDescription>Roles using this provider must be reassigned before it can be removed.</AlertDialogDescription></AlertDialogHeader><AlertDialogFooter><AlertDialogCancel>Cancel</AlertDialogCancel><AlertDialogAction variant="destructive" onClick={onRemove}>Delete provider</AlertDialogAction></AlertDialogFooter></AlertDialogContent></AlertDialog></div>
}

function ProviderModels({ provider, onClose }: { provider: ProviderInstance | null; onClose(): void }) {
  if (!provider) return null
  return <Sheet open onOpenChange={(open: boolean) => { if (!open) onClose() }}>
    <SheetContent className="w-full gap-0 sm:max-w-2xl">
      <SheetHeader><SheetTitle>{provider.config.name} models</SheetTitle><SheetDescription>Resolved model profiles and capabilities. {provider.models.length} models available.</SheetDescription></SheetHeader>
      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto px-4 pb-5">
        {provider.models.length === 0 && <EmptyState title="No models available" description="Check the account catalog or custom model declarations." />}
        {provider.models.map((model) => <section key={model.id} className="space-y-3 rounded-lg border p-4">
          <div><h3 className="text-sm font-semibold">{model.display_name}</h3><p className="font-mono text-xs text-muted-foreground">{model.id}</p>{model.description && <p className="mt-1 text-xs text-muted-foreground">{model.description}</p>}</div>
          <dl className="grid grid-cols-2 gap-3 text-xs sm:grid-cols-4">
            <ModelFact label="API" value={model.transport.protocol} />
            <ModelFact label="Connection" value={model.transport.default_connection_mode} />
            <ModelFact label="Context" value={model.context_window?.toLocaleString() ?? "—"} />
            <ModelFact label="Max output" value={model.max_output_tokens?.toLocaleString() ?? "—"} />
          </dl>
          <div className="flex flex-wrap gap-1.5 text-xs text-muted-foreground">
            <span>Input: {model.capabilities.input.join(", ") || "—"}</span>
            <span>· Output: {model.capabilities.output.join(", ") || "—"}</span>
            {model.capabilities.reasoning && <span>· Reasoning</span>}
            {model.capabilities.web_search && <span>· Web search</span>}
            {model.capabilities.function_calling && <span>· Tools</span>}
          </div>
        </section>)}
      </div>
    </SheetContent>
  </Sheet>
}

function ModelFact({ label, value }: { label: string; value: string }) {
  return <div><dt className="text-muted-foreground">{label}</dt><dd className="mt-0.5 break-all font-medium">{value}</dd></div>
}

function ProvidersFrame({ children }: { children: React.ReactNode }) {
  return <div className="flex h-full min-h-0 flex-col"><WorkspaceHeader crumbs={[{ label: "Providers" }]} /><div className="min-h-0 flex-1 overflow-auto">{children}</div></div>
}

interface ProviderForm {
  source: "preset" | "custom"
  id: string
  presetId: string
  name: string
  baseUrl: string
  bearerToken: string
  clearBearerToken: boolean
  bearerTokenEnv: string
  clearEnv: boolean
  headersText: string
  clearHeaders: boolean
  protocol: string
  customModels: string
  modelHeadersText: string
}

function ProviderEditor({ catalog, response, index, onClose, onSave }: {
  catalog: ProviderCatalog
  response: ProvidersResponse
  index: number | "new"
  onClose(): void
  onSave(provider: ProviderRequestPayload): Promise<void>
}) {
  const existing = index === "new" ? null : response.providers[index]
  const initial = useMemo(() => formFromProvider(catalog, response, existing, index), [catalog, existing, index, response])
  const [form, setForm] = useState(initial)
  const [error, setError] = useState("")
  const [saving, setSaving] = useState(false)
  const preset = catalog.presets.find((candidate) => candidate.id === form.presetId)
  const update = (fields: Partial<ProviderForm>) => setForm((current) => ({ ...current, ...fields }))

  const chooseSource = (value: string) => {
    const next = catalog.presets.find((candidate) => candidate.id === value)
    update({ ...emptyCredentialFields, source: next ? "preset" : "custom", presetId: next?.id ?? "", customModels: "",
      id: existing?.id ?? uniqueProviderId(next?.id ?? "custom", response.providers, index),
      name: next?.display_name ?? "Custom provider", baseUrl: next?.base_url ?? form.baseUrl,
      protocol: next?.protocol ?? form.protocol, bearerTokenEnv: next?.credential.env_var ?? "" })
  }

  const submit = async () => {
    setError("")
    if (!form.id.trim() || !form.name.trim() || !form.baseUrl.trim()) return setError("ID, display name, and base URL are required.")
    setSaving(true)
    try {
      const headers = form.headersText.trim() && !form.clearHeaders ? parseHeaders(JSON.parse(form.headersText)) : undefined
      const modelHeaders = form.modelHeadersText.trim() ? parseModelHeaderChanges(JSON.parse(form.modelHeadersText)) : undefined
      const credentials: CredentialChanges = {
        bearer_token: credentialChange(form.clearBearerToken, form.bearerToken || undefined),
        bearer_token_env: credentialChange(form.clearEnv, form.bearerTokenEnv.trim() || undefined),
        http_headers: credentialChange(form.clearHeaders, headers),
        model_headers: modelHeaders,
      }
      const shared = { id: form.id.trim(), credentials }
      const name = form.name.trim()
      const base_url = form.baseUrl.trim()
      if (form.source === "preset") {
        await onSave({ ...shared, source: "preset", preset_id: form.presetId, name, base_url })
      } else {
        if (!form.protocol.trim()) throw new Error("Protocol is required.")
        const models = form.customModels.trim() ? parseModels(JSON.parse(form.customModels)) : undefined
        if (!existing && !models?.length) throw new Error("Declare at least one custom model.")
        await onSave({ ...shared, source: "custom", config: { name, base_url, protocol: form.protocol.trim(), ...(models && { catalog: { models } }) } })
      }
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setSaving(false)
    }
  }

  return <Sheet open onOpenChange={(open: boolean) => { if (!open) onClose() }}>
    <SheetContent className="w-full gap-0 sm:max-w-2xl">
      <SheetHeader><SheetTitle>{existing ? `Edit ${existing.config.name}` : "Add provider"}</SheetTitle><SheetDescription>Configure the account endpoint and credentials.</SheetDescription></SheetHeader>
      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-2"><FieldGroup className="grid sm:grid-cols-2">
        <Field><FieldLabel>Source</FieldLabel><Select value={form.source === "preset" ? form.presetId : "custom"} onValueChange={chooseSource}><SelectTrigger className="w-full"><SelectValue /></SelectTrigger><SelectContent><SelectGroup>{form.presetId && !preset && <SelectItem value={form.presetId}>{form.presetId}</SelectItem>}{catalog.presets.map((item) => <SelectItem key={item.id} value={item.id}>{item.display_name}</SelectItem>)}<SelectItem value="custom">Custom account</SelectItem></SelectGroup></SelectContent></Select></Field>
        <Field><FieldLabel htmlFor="provider-id">Provider ID</FieldLabel><Input id="provider-id" value={form.id} disabled={existing !== null} onChange={(event) => update({ id: event.target.value })} /></Field>
        <Field><FieldLabel htmlFor="provider-name">Display name</FieldLabel><Input id="provider-name" value={form.name} onChange={(event) => update({ name: event.target.value })} /></Field>
        <Field><FieldLabel htmlFor="provider-url">Base URL override</FieldLabel><Input id="provider-url" value={form.baseUrl} onChange={(event) => update({ baseUrl: event.target.value, ...(!existing && preset && form.bearerTokenEnv === preset.credential.env_var && event.target.value !== preset.base_url && { bearerTokenEnv: "" }) })} /></Field>
        {form.source === "custom" && <>
          <Field className="sm:col-span-2"><FieldLabel htmlFor="provider-protocol">Protocol</FieldLabel><Input id="provider-protocol" list="provider-protocols" value={form.protocol} onChange={(event) => update({ protocol: event.target.value })} /><datalist id="provider-protocols">{[...new Set(catalog.presets.map((item) => item.protocol))].map((protocol) => <option key={protocol} value={protocol} />)}</datalist></Field>
          <Field className="sm:col-span-2"><FieldLabel htmlFor="provider-custom-models">Custom model declarations (JSON)</FieldLabel><Textarea id="provider-custom-models" className="min-h-28 font-mono text-xs" placeholder={'[{"id":"my-model"}]'} value={form.customModels} onChange={(event) => update({ customModels: event.target.value })} /><FieldDescription>Submit the full custom model list to replace it. Leave blank to keep existing declarations. Models accept optional metadata and options objects.</FieldDescription></Field>
        </>}
        <Field><FieldLabel htmlFor="provider-api-key">{preset?.credential.label || "API key"}</FieldLabel><Input id="provider-api-key" type="password" value={form.bearerToken} disabled={form.clearBearerToken} onChange={(event) => update({ bearerToken: event.target.value })} placeholder={existing?.has_api_key ? "Credential available" : undefined} /></Field>
        <Field><FieldLabel htmlFor="provider-api-env">Credential environment</FieldLabel><Input id="provider-api-env" value={form.bearerTokenEnv} disabled={form.clearEnv} onChange={(event) => update({ bearerTokenEnv: event.target.value })} placeholder={existing?.has_bearer_token_env ? "Reference saved" : undefined} /></Field>
        <Field orientation="horizontal"><Checkbox id="clear-token" checked={form.clearBearerToken} onCheckedChange={(checked: boolean | "indeterminate") => update({ clearBearerToken: checked === true })} /><FieldLabel htmlFor="clear-token">Clear saved API key</FieldLabel></Field>
        <Field orientation="horizontal"><Checkbox id="clear-env" checked={form.clearEnv} onCheckedChange={(checked: boolean | "indeterminate") => update({ clearEnv: checked === true })} /><FieldLabel htmlFor="clear-env">Clear saved environment reference</FieldLabel></Field>
        <Field className="sm:col-span-2"><FieldLabel htmlFor="provider-headers">HTTP headers (write-only JSON)</FieldLabel><Textarea id="provider-headers" className="min-h-24 font-mono text-xs" value={form.headersText} disabled={form.clearHeaders} onChange={(event) => update({ headersText: event.target.value })} placeholder={existing?.has_http_headers ? "Headers saved" : '{"x-provider-feature":"value"}'} /></Field>
        <Field className="sm:col-span-2" orientation="horizontal"><Checkbox id="clear-headers" checked={form.clearHeaders} onCheckedChange={(checked: boolean | "indeterminate") => update({ clearHeaders: checked === true })} /><FieldLabel htmlFor="clear-headers">Clear saved headers</FieldLabel></Field>
        <Field className="sm:col-span-2"><FieldLabel htmlFor="model-headers">Model header changes (write-only JSON)</FieldLabel><Textarea id="model-headers" className="min-h-24 font-mono text-xs" value={form.modelHeadersText} onChange={(event) => update({ modelHeadersText: event.target.value })} placeholder={'{"my-model":{"op":"clear"}}'} /><FieldDescription>{existing?.models_with_headers?.length ? `Headers saved for ${existing.models_with_headers.join(", ")}. ` : ""}Use set or clear operations for manually declared models.</FieldDescription></Field>
      </FieldGroup>{error && <Alert variant="destructive" className="mt-4"><AlertDescription>{error}</AlertDescription></Alert>}</div>
      <SheetFooter className="border-t"><Button variant="outline" onClick={onClose}>Cancel</Button><Button disabled={saving} onClick={() => void submit()}>{saving ? <Spinner data-icon="inline-start" /> : existing ? <Check data-icon="inline-start" /> : <Plus data-icon="inline-start" />}{saving ? "Saving…" : "Save provider"}</Button></SheetFooter>
    </SheetContent>
  </Sheet>
}

const emptyCredentialFields = {
  bearerToken: "", clearBearerToken: false, bearerTokenEnv: "", clearEnv: false,
  headersText: "", clearHeaders: false, modelHeadersText: "",
}

function formFromProvider(catalog: ProviderCatalog, response: ProvidersResponse, provider: ProviderInstance | null, index: number | "new"): ProviderForm {
  const preset = provider ? undefined : catalog.presets[0]
  const presetId = provider?.config.preset ?? preset?.id ?? ""
  return {
    ...emptyCredentialFields,
    source: presetId ? "preset" : "custom",
    id: provider?.id ?? uniqueProviderId(presetId || "custom", response.providers, index),
    presetId,
    name: provider?.config.name ?? preset?.display_name ?? "Custom provider",
    baseUrl: provider?.config.base_url ?? preset?.base_url ?? "",
    bearerTokenEnv: preset?.credential.env_var ?? "",
    protocol: provider?.config.protocol ?? preset?.protocol ?? "open_ai_compatible",
    customModels: "",
  }
}

function providerRequest({ id, config }: ProviderInstance): ProviderRequestPayload {
  const { name, base_url, preset, protocol } = config
  return preset ? { id, source: "preset", preset_id: preset, name, base_url } : { id, source: "custom", config: { name, base_url, protocol } }
}

function credentialChange<T>(clear: boolean, value?: T): CredentialChange<T> | undefined {
  if (clear) return { op: "clear" }
  if (value !== undefined) return { op: "set", value }
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function parseHeaders(value: unknown): HeaderValues {
  if (!isObject(value) || !Object.keys(value).length || Object.values(value).some((header) => typeof header !== "string")) {
    throw new Error("Headers must be a non-empty JSON object with string values.")
  }
  return value as HeaderValues
}

function parseModelHeaderChanges(value: unknown): Record<string, CredentialChange<HeaderValues>> {
  if (!isObject(value)) throw new Error("Enter a JSON object keyed by model ID.")
  return Object.fromEntries(Object.entries(value).map(([id, change]) => {
    if (isObject(change) && change.op === "set") return [id, { op: "set", value: parseHeaders(change.value) }]
    if (isObject(change) && change.op === "clear") return [id, { op: "clear" }]
    throw new Error("Each model header change must use a set or clear operation.")
  }))
}

function parseModels(value: unknown): CustomProviderModel[] {
  if (!Array.isArray(value) || value.some((model) => !isObject(model) || typeof model.id !== "string" || !model.id.trim())) {
    throw new Error("Enter a JSON array of models with an ID for each entry.")
  }
  return value as CustomProviderModel[]
}

function uniqueProviderId(base: string, providers: ProviderInstance[], editing: number | "new") {
  const reserved = new Set(providers.filter((_, index) => index !== editing).map((provider) => provider.id))
  if (!reserved.has(base)) return base
  let suffix = 2
  while (reserved.has(`${base}-${suffix}`)) suffix += 1
  return `${base}-${suffix}`
}
