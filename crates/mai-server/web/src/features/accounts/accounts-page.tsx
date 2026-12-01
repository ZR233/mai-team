import { useQuery, useQueryClient } from "@tanstack/react-query"
import { Check, Info, LoaderCircle, Pencil, Plus, TestTube2, Trash2 } from "lucide-react"
import { useMemo, useState } from "react"
import { toast } from "sonner"

import { api, jsonBody } from "@/api/client"
import type { AccountCredentialChanges, AccountRequest, PlAccountConfig, AccountCatalog, AccountInstance, AccountsResponse, AccountTestResponse } from "@/api/product-types"
import { selectableTextModels } from "@/api/account-types"
import { accountCatalogQuery, accountsQuery, queryKeys } from "@/api/queries"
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

export default function AccountsPage() {
  const queryClient = useQueryClient()
  const catalog = useQuery(accountCatalogQuery())
  const accounts = useQuery(accountsQuery())
  const [editing, setEditing] = useState<number | "new" | null>(null)
  const [inspectingId, setInspectingId] = useState<string | null>(null)
  const [testingId, setTestingId] = useState<string | null>(null)

  if (catalog.isLoading || accounts.isLoading) return <AccountsFrame><LoadingState rows={6} /></AccountsFrame>
  if (catalog.error) return <AccountsFrame><ErrorState error={catalog.error} retry={() => void catalog.refetch()} /></AccountsFrame>
  if (accounts.error) return <AccountsFrame><ErrorState error={accounts.error} retry={() => void accounts.refetch()} /></AccountsFrame>
  if (!catalog.data || !accounts.data) return null

  const saveAll = async (nextAccounts: AccountRequest[]) => {
    await api<AccountsResponse>("/accounts", { method: "PUT", ...jsonBody({ accounts: nextAccounts }) })
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: queryKeys.accounts }),
      queryClient.invalidateQueries({ queryKey: queryKeys.agentConfig }),
      queryClient.invalidateQueries({ queryKey: queryKeys.webSearch }),
    ])
  }
  const remove = async (index: number) => {
    const next = accounts.data.accounts.filter((_, candidate) => candidate !== index).map(accountRequest)
    try {
      await saveAll(next)
      toast.success("Account removed")
    } catch (error) {
      toast.error(error instanceof Error ? error.message : String(error))
    }
  }
  const testAccount = async (account: AccountInstance) => {
    setTestingId(account.id)
    try {
      const result = await api<AccountTestResponse>(`/accounts/${encodeURIComponent(account.id)}/test`, {
        method: "POST",
        ...jsonBody({ model: null, reasoning_effort: null, deep: true }),
      })
      if (!result.ok) throw new Error(result.error || "Account test failed")
      toast.success(`${account.config.name} connected in ${result.latency_ms} ms`, {
        description: result.output_preview || `${result.transport.protocol} · ${result.model}`,
      })
    } catch (error) {
      toast.error(`${account.config.name} connection failed`, {
        description: error instanceof Error ? error.message : String(error),
      })
    } finally {
      setTestingId(null)
    }
  }

  return <div className="flex h-full min-h-0 flex-col bg-background">
    <WorkspaceHeader crumbs={[{ label: "Accounts" }]} actions={<Button onClick={() => setEditing("new")}><Plus data-icon="inline-start" /> Add account</Button>} />
    <div className="min-h-0 flex-1 overflow-auto"><div className="mx-auto flex max-w-6xl flex-col gap-5 p-4 md:p-6">

      {accounts.data.accounts.length === 0
        ? <EmptyState title="No accounts configured" description="Create an instance from the PL catalog or provide a complete custom PL configuration." action={<Button onClick={() => setEditing("new")}><Plus data-icon="inline-start" /> Add account</Button>} />
        : <>
        <div className="divide-y rounded-lg border md:hidden">{accounts.data.accounts.map((account, index) => <div key={account.id} className="space-y-2 p-3">
          <div className="flex items-center gap-3"><Avatar className="size-9 rounded-lg"><AvatarFallback className="rounded-lg">{account.config.name.slice(0, 1).toUpperCase()}</AvatarFallback></Avatar><div className="min-w-0"><div className="text-sm font-medium">{account.config.name}</div><div className="truncate text-xs text-muted-foreground">{account.id} · {account.config.base_url}</div></div></div>
          <div className="flex items-center justify-between gap-2"><span className="min-w-0 truncate text-xs text-muted-foreground">{account.models.length} models · {account.models[0]?.transport.protocol ?? "—"}</span><AccountActions account={account} testing={testingId === account.id} onInspect={() => setInspectingId(account.id)} onTest={() => void testAccount(account)} onEdit={() => setEditing(index)} onRemove={() => void remove(index)} /></div>
        </div>)}</div>
        <div className="hidden overflow-hidden rounded-lg border md:block"><Table><TableHeader><TableRow><TableHead>Account</TableHead><TableHead>Transport</TableHead><TableHead className="hidden lg:table-cell">Models</TableHead><TableHead className="w-40 text-right">Actions</TableHead></TableRow></TableHeader><TableBody>{accounts.data.accounts.map((account, index) => {
          const primaryModel = account.models[0]
          return <TableRow key={account.id}>
            <TableCell><div className="flex items-center gap-3"><Avatar className="size-9 rounded-lg"><AvatarFallback className="rounded-lg">{account.config.name.slice(0, 1).toUpperCase()}</AvatarFallback></Avatar><div className="min-w-0"><span className="font-medium">{account.config.name}</span><div className="max-w-72 truncate text-xs text-muted-foreground">{account.id} · {account.config.base_url}</div></div></div></TableCell>
            <TableCell><span className="text-sm">{primaryModel?.transport.protocol ?? "—"}</span><span className="block text-xs text-muted-foreground">{primaryModel?.transport.defaultConnectionMode ?? "—"}</span></TableCell>
            <TableCell className="hidden lg:table-cell"><span className="font-medium">{primaryModel?.modelId ?? "—"}</span>{account.models.length > 1 && <span className="ml-1 text-xs text-muted-foreground">+{account.models.length - 1}</span>}</TableCell>
            <TableCell><AccountActions account={account} testing={testingId === account.id} onInspect={() => setInspectingId(account.id)} onTest={() => void testAccount(account)} onEdit={() => setEditing(index)} onRemove={() => void remove(index)} /></TableCell>
          </TableRow>
        })}</TableBody></Table></div></>}
    </div></div>
    {editing !== null && <AccountEditor catalog={catalog.data} response={accounts.data} index={editing} onClose={() => setEditing(null)} onSave={async (account) => {
      const next = accounts.data.accounts.map(accountRequest)
      if (editing === "new") next.push(account)
      else next[editing] = account
      await saveAll(next)
      setEditing(null)
      toast.success("Account saved")
    }} />}
    {inspectingId && <AccountModels onRetry={() => void accounts.refetch()} account={accounts.data.accounts.find((account) => account.id === inspectingId) ?? null} onClose={() => setInspectingId(null)} />}
  </div>
}

function AccountActions({ account, testing, onInspect, onTest, onEdit, onRemove }: { account: AccountInstance; testing: boolean; onInspect(): void; onTest(): void; onEdit(): void; onRemove(): void }) {
  return <div className="flex shrink-0 justify-end gap-1"><Button variant="ghost" size="icon" onClick={onInspect} aria-label={`View ${account.config.name} models`}><Info data-icon="inline-start" /></Button><Button variant="ghost" size="icon" disabled={testing || selectableTextModels(account.models).length === 0} onClick={onTest} aria-label={`Test ${account.config.name}`}>{testing ? <LoaderCircle data-icon="inline-start" className="animate-spin" /> : <TestTube2 data-icon="inline-start" />}</Button><Button variant="ghost" size="icon" onClick={onEdit} aria-label={`Edit ${account.config.name}`}><Pencil data-icon="inline-start" /></Button><AlertDialog><AlertDialogTrigger asChild><Button variant="ghost" size="icon" aria-label={`Delete ${account.config.name}`}><Trash2 data-icon="inline-start" /></Button></AlertDialogTrigger><AlertDialogContent><AlertDialogHeader><AlertDialogTitle>Delete {account.config.name}?</AlertDialogTitle><AlertDialogDescription>Roles using this account must be reassigned before it can be removed.</AlertDialogDescription></AlertDialogHeader><AlertDialogFooter><AlertDialogCancel>Cancel</AlertDialogCancel><AlertDialogAction variant="destructive" onClick={onRemove}>Delete account</AlertDialogAction></AlertDialogFooter></AlertDialogContent></AlertDialog></div>
}

function AccountModels({ account, onClose, onRetry }: { account: AccountInstance | null; onClose(): void; onRetry(): void }) {
  if (!account) return null
  return <Sheet open onOpenChange={(open: boolean) => { if (!open) onClose() }}>
    <SheetContent className="w-full gap-0 sm:max-w-2xl">
      <SheetHeader><SheetTitle>{account.config.name} models</SheetTitle><SheetDescription>Effective model profiles and capabilities supplied by PL. {account.models.length} models available.</SheetDescription></SheetHeader>
      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto px-4 pb-5">
        {account.catalog_error && <ErrorState error={new Error(account.catalog_error)} retry={onRetry} />}
        {!account.catalog_error && account.models.length === 0 && <EmptyState title="No models available" description="Check the PL account catalog or custom model configuration." />}
        {account.models.map((model) => <section key={model.modelId} className="space-y-3 rounded-lg border p-4">
          <div><h3 className="text-sm font-semibold">{model.displayName || model.modelId}{!model.enabled && " (disabled)"}</h3><p className="font-mono text-xs text-muted-foreground">{model.modelId}</p>{model.description && <p className="mt-1 text-xs text-muted-foreground">{model.description}</p>}</div>
          <dl className="grid grid-cols-2 gap-3 text-xs sm:grid-cols-4">
            <ModelFact label="API" value={model.transport.protocol} />
            <ModelFact label="Connection" value={model.transport.defaultConnectionMode} />
            <ModelFact label="Context" value={model.contextWindow?.toLocaleString() ?? "—"} />
            <ModelFact label="Max output" value={model.maxOutputTokens?.toLocaleString() ?? "—"} />
          </dl>
          <div className="flex flex-wrap gap-1.5 text-xs text-muted-foreground">
            <span>Input: {model.capabilities.input.map((input) => input.modality).join(", ") || "—"}</span>
            <span>· Output: {model.capabilities.output.join(", ") || "—"}</span>
            {model.capabilities.reasoning && <span>· Reasoning</span>}
            {model.capabilities.webSearch && <span>· Web search</span>}
            {model.capabilities.functionCalling && <span>· Tools</span>}
          </div>
        </section>)}
      </div>
    </SheetContent>
  </Sheet>
}

function ModelFact({ label, value }: { label: string; value: string }) {
  return <div><dt className="text-muted-foreground">{label}</dt><dd className="mt-0.5 break-all font-medium">{value}</dd></div>
}

function AccountsFrame({ children }: { children: React.ReactNode }) {
  return <div className="flex h-full min-h-0 flex-col"><WorkspaceHeader crumbs={[{ label: "Accounts" }]} /><div className="min-h-0 flex-1 overflow-auto">{children}</div></div>
}

interface AccountForm {
  source: "template" | "custom"
  id: string
  templateId: string
  name: string
  baseUrl: string
  bearerToken: string
  clearBearerToken: boolean
  clearBearerTokenEnv: boolean
  bearerTokenEnv: string
  headersText: string
  clearHeaders: boolean
  modelHeaders: string
  connectionModes: Record<string, string>
  customConfig: string
}

function AccountEditor({ catalog, response, index, onClose, onSave }: {
  catalog: AccountCatalog
  response: AccountsResponse
  index: number | "new"
  onClose(): void
  onSave(account: AccountRequest): Promise<void>
}) {
  const existing = index === "new" ? null : response.accounts[index]
  const initial = useMemo(() => formFromAccount(catalog, response, existing, index), [catalog, existing, index, response])
  const [form, setForm] = useState(initial)
  const [error, setError] = useState("")
  const [saving, setSaving] = useState(false)
  const template = catalog.templates.find((candidate) => candidate.id === form.templateId)
  const connectionModels = existing?.config.template === form.templateId
    ? existing?.models.filter((model) => model.transport.connectionModes.length > 1) ?? []
    : []

  const chooseSource = (value: string) => {
    if (value === "custom") {
      setForm((current) => {
        const sameTemplate = existing?.config.template === current.templateId
        const customConfig = sameTemplate && existing
          ? JSON.stringify({ ...existing.config, name: current.name, base_url: current.baseUrl }, null, 2)
          : customTemplate(current)
        return {
          ...current,
          source: "custom",
          templateId: "",
          customConfig,
          bearerToken: "",
          clearBearerToken: false,
          bearerTokenEnv: "",
          clearBearerTokenEnv: false,
          headersText: "",
          clearHeaders: false,
          modelHeaders: "",
          connectionModes: {},
        }
      })
      return
    }
    const next = catalog.templates.find((candidate) => candidate.id === value)
    if (!next) return
    setForm((current) => ({
      ...current,
      source: "template",
      id: existing?.id ?? uniqueAccountId(next.id, response.accounts, index),
      templateId: next.id,
      name: next.displayName,
      baseUrl: next.baseUrl,
      bearerTokenEnv: "",
      bearerToken: "",
      clearBearerToken: false,
      clearBearerTokenEnv: false,
      headersText: "",
      clearHeaders: false,
      modelHeaders: "",
      connectionModes: {},
    }))
  }

  const submit = async () => {
    setError("")
    if (!form.id.trim()) return setError("Account ID is required.")
    const headers = parseHeaders(form.headersText)
    if (headers.error) return setError(headers.error)
    const modelHeaders = parseModelHeaders(form.modelHeaders)
    if (modelHeaders.error) return setError(modelHeaders.error)
    const credentials: AccountCredentialChanges = {
      ...(form.clearBearerToken ? { bearer_token: { action: "clear" } } : form.bearerToken ? { bearer_token: { action: "set", value: form.bearerToken } } : {}),
      ...(form.clearBearerTokenEnv ? { bearer_token_env: { action: "clear" } } : form.bearerTokenEnv.trim() ? { bearer_token_env: { action: "set", value: form.bearerTokenEnv.trim() } } : {}),
      ...(form.clearHeaders ? { http_headers: { action: "clear" } } : headers.value ? { http_headers: { action: "set", value: headers.value } } : {}),
      ...(modelHeaders.value ? { model_headers: modelHeaders.value } : {}),
    }
    let account: AccountRequest
    if (form.source === "template") {
      if (!form.templateId || !form.name.trim() || !form.baseUrl.trim()) return setError("Template, name, and base URL are required.")
      account = {
        id: form.id.trim(),
        source: "template",
        template_id: form.templateId,
        name: form.name.trim(),
        base_url: form.baseUrl.trim(),
        credentials,
        ...(Object.keys(form.connectionModes).length ? { connection_modes: form.connectionModes } : {}),
      }
    } else {
      const config = parseAccountConfig(form.customConfig)
      if (config.error) return setError(config.error)
      account = { id: form.id.trim(), source: "custom", config: config.value as PlAccountConfig, credentials }
    }
    setSaving(true)
    try {
      await onSave(account)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setSaving(false)
    }
  }

  return <Sheet open onOpenChange={(open: boolean) => { if (!open) onClose() }}>
    <SheetContent className="w-full gap-0 sm:max-w-2xl">
      <SheetHeader><SheetTitle>{existing ? `Edit ${existing.config.name}` : "Add account"}</SheetTitle><SheetDescription>Template semantics are immutable PL catalog values. Custom accounts use a complete PL AccountConfig document.</SheetDescription></SheetHeader>
      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-2"><FieldGroup className="grid sm:grid-cols-2">
        <Field><FieldLabel>Source</FieldLabel><Select value={form.source === "template" ? form.templateId : "custom"} onValueChange={chooseSource}><SelectTrigger className="w-full"><SelectValue /></SelectTrigger><SelectContent><SelectGroup>{catalog.templates.map((item) => <SelectItem key={item.id} value={item.id}>{item.displayName}</SelectItem>)}<SelectItem value="custom">Custom PL configuration</SelectItem></SelectGroup></SelectContent></Select></Field>
        <Field><FieldLabel htmlFor="account-id">Account ID</FieldLabel><Input id="account-id" disabled={Boolean(existing)} value={form.id} onChange={(event) => setForm({ ...form, id: event.target.value })} /></Field>
        {form.source === "template" ? <>
          <Field><FieldLabel htmlFor="account-name">Display name</FieldLabel><Input id="account-name" value={form.name} onChange={(event) => setForm({ ...form, name: event.target.value })} /></Field>
          <Field><FieldLabel htmlFor="account-url">Base URL override</FieldLabel><Input id="account-url" value={form.baseUrl} onChange={(event) => setForm({ ...form, baseUrl: event.target.value })} /></Field>
          {connectionModels.map((model) => <Field key={model.modelId} className="sm:col-span-2">
            <FieldLabel htmlFor={`connection-${model.modelId}`}>{model.displayName || model.modelId} connection</FieldLabel>
            <Select value={form.connectionModes[model.modelId] ?? model.transport.defaultConnectionMode} onValueChange={(mode: string) => setForm({
              ...form, connectionModes: { ...form.connectionModes, [model.modelId]: mode },
            })}>
              <SelectTrigger id={`connection-${model.modelId}`} className="w-full"><SelectValue /></SelectTrigger>
              <SelectContent><SelectGroup>{model.transport.connectionModes.map((mode) => <SelectItem key={mode.id} value={mode.id}>{mode.displayName}</SelectItem>)}</SelectGroup></SelectContent>
            </Select>
          </Field>)}
        </> : <Field className="sm:col-span-2"><FieldLabel htmlFor="custom-account-config">PL AccountConfig JSON</FieldLabel><Textarea id="custom-account-config" className="min-h-96 font-mono text-xs" value={form.customConfig} onChange={(event) => setForm({ ...form, customConfig: event.target.value })} /><FieldDescription>The server passes this object directly to PL validation. Enter credentials in the fields below.</FieldDescription></Field>}
          <Field><FieldLabel htmlFor="account-api-key">{template?.credential?.label || "API key"}</FieldLabel><Input id="account-api-key" type="password" value={form.bearerToken} disabled={form.clearBearerToken} onChange={(event) => setForm({ ...form, bearerToken: event.target.value })} placeholder={existing?.has_api_key ? "Leave blank to keep existing" : "Optional when env is set"} /><FieldDescription>Write-only; blank keeps the saved token.</FieldDescription></Field>
          <Field><FieldLabel htmlFor="account-api-env">Credential environment</FieldLabel><Input id="account-api-env" value={form.bearerTokenEnv} disabled={form.clearBearerTokenEnv} placeholder={existing?.has_bearer_token_env ? "Leave blank to keep existing" : template?.credential?.envVar ?? undefined} onChange={(event) => setForm({ ...form, bearerTokenEnv: event.target.value })} /></Field>
          <Field className="sm:col-span-2" orientation="horizontal"><Checkbox id="clear-token" checked={form.clearBearerToken} onCheckedChange={(checked: boolean | "indeterminate") => setForm({ ...form, clearBearerToken: checked === true, bearerToken: checked === true ? "" : form.bearerToken })} /><FieldLabel htmlFor="clear-token">Clear saved API key</FieldLabel></Field>
          <Field className="sm:col-span-2"><FieldLabel htmlFor="account-headers">HTTP headers (write-only JSON)</FieldLabel><Textarea id="account-headers" className="min-h-24 font-mono text-xs" value={form.headersText} disabled={form.clearHeaders} onChange={(event) => setForm({ ...form, headersText: event.target.value })} placeholder={existing?.has_http_headers ? "Leave blank to keep existing headers" : '{"x-account-feature":"value"}'} /></Field>
          <Field className="sm:col-span-2" orientation="horizontal"><Checkbox id="clear-headers" checked={form.clearHeaders} onCheckedChange={(checked: boolean | "indeterminate") => setForm({ ...form, clearHeaders: checked === true, headersText: checked === true ? "" : form.headersText })} /><FieldLabel htmlFor="clear-headers">Clear saved headers</FieldLabel></Field>
          <Field className="sm:col-span-2" orientation="horizontal"><Checkbox id="clear-env" checked={form.clearBearerTokenEnv} onCheckedChange={(checked: boolean | "indeterminate") => setForm({ ...form, clearBearerTokenEnv: checked === true, bearerTokenEnv: checked === true ? "" : form.bearerTokenEnv })} /><FieldLabel htmlFor="clear-env">Clear saved credential environment</FieldLabel></Field>
          {form.source === "custom" && <Field className="sm:col-span-2">
            <FieldLabel htmlFor="model-headers">Model HTTP headers (write-only JSON)</FieldLabel>
            <Textarea id="model-headers" className="min-h-24 font-mono text-xs" value={form.modelHeaders} onChange={(event) => setForm({ ...form, modelHeaders: event.target.value })} placeholder={'{"model-id":{"action":"clear"}}'} />
            <FieldDescription>Key each change by model ID. Use <code>set</code> with a header object or use <code>clear</code>.</FieldDescription>
          </Field>}
      </FieldGroup>{error && <Alert variant="destructive" className="mt-4"><AlertDescription>{error}</AlertDescription></Alert>}</div>
      <SheetFooter className="border-t"><Button variant="outline" onClick={onClose}>Cancel</Button><Button disabled={saving} onClick={() => void submit()}>{saving ? <Spinner data-icon="inline-start" /> : existing ? <Check data-icon="inline-start" /> : <Plus data-icon="inline-start" />}{saving ? "Saving…" : "Save account"}</Button></SheetFooter>
    </SheetContent>
  </Sheet>
}

function formFromAccount(catalog: AccountCatalog, response: AccountsResponse, account: AccountInstance | null, index: number | "new"): AccountForm {
  if (!account) {
    const template = catalog.templates[0]
    return {
      source: template ? "template" : "custom",
      id: template ? uniqueAccountId(template.id, response.accounts, index) : "custom",
      templateId: template?.id || "",
      name: template?.displayName || "Custom Account",
      baseUrl: template?.baseUrl || "",
      bearerToken: "",
      clearBearerToken: false,
      clearBearerTokenEnv: false,
      bearerTokenEnv: "",
      headersText: "",
      clearHeaders: false,
      modelHeaders: "",
      connectionModes: {},
      customConfig: "{}",
    }
  }
  const templateId = account.config.template || ""
  return {
    source: templateId ? "template" : "custom",
    id: account.id,
    templateId,
    name: account.config.name,
    baseUrl: account.config.base_url,
    bearerToken: "",
    clearBearerToken: false,
    clearBearerTokenEnv: false,
    bearerTokenEnv: "",
    headersText: "",
    clearHeaders: false,
    modelHeaders: "",
    connectionModes: {},
    customConfig: JSON.stringify(account.config, null, 2),
  }
}

function accountRequest(account: AccountInstance): AccountRequest {
  if (account.config.template) {
    return {
      id: account.id,
      source: "template",
      template_id: account.config.template,
      name: account.config.name,
      base_url: account.config.base_url,
    }
  }
  return { id: account.id, source: "custom", config: account.config }
}

function customTemplate(form: AccountForm) {
  return JSON.stringify({ protocol: "open_ai_compatible", name: form.name || "Custom Account", base_url: form.baseUrl, capabilities: { source: "template_defaults" }, catalog: { source: "explicit", models: [] } }, null, 2)
}

function parseAccountConfig(value: string): { value?: PlAccountConfig; error?: string } {
  try {
    const parsed = JSON.parse(value) as unknown
    if (!parsed || Array.isArray(parsed) || typeof parsed !== "object") return { error: "PL AccountConfig JSON must be an object." }
    return { value: parsed as PlAccountConfig }
  } catch {
    return { error: "Invalid PL AccountConfig JSON." }
  }
}

function parseHeaders(value: string): { value?: Record<string, string>; error?: string } {
  if (!value.trim()) return {}
  try {
    const parsed = JSON.parse(value) as unknown
    if (!parsed || Array.isArray(parsed) || typeof parsed !== "object") return { error: "HTTP headers JSON must be an object." }
    const entries = Object.entries(parsed)
    if (entries.some(([name, header]) => !name.trim() || typeof header !== "string")) return { error: "HTTP header names must be non-empty and values must be strings." }
    return { value: Object.fromEntries(entries) as Record<string, string> }
  } catch {
    return { error: "Invalid HTTP headers JSON." }
  }
}

function parseModelHeaders(value: string): { value?: AccountCredentialChanges["model_headers"]; error?: string } {
  if (!value.trim()) return {}
  const invalid = { error: "Enter a set or clear header change for each declared model ID." }
  try {
    const parsed = JSON.parse(value) as unknown
    if (!parsed || Array.isArray(parsed) || typeof parsed !== "object") return invalid
    const entries: Array<[string, NonNullable<AccountCredentialChanges["model_headers"]>[string]]> = []
    for (const [id, change] of Object.entries(parsed)) {
      if (!id.trim() || !change || Array.isArray(change) || typeof change !== "object") return invalid
      if (change.action === "clear" && Object.keys(change).length === 1) {
        entries.push([id, { action: "clear" }])
      } else if (change.action === "set" && Object.keys(change).length === 2) {
        const headers = parseHeaders(JSON.stringify(change.value) ?? "")
        if (!headers.value || Object.keys(headers.value).length === 0) return invalid
        entries.push([id, { action: "set", value: headers.value }])
      } else {
        return invalid
      }
    }
    return { value: Object.fromEntries(entries) }
  } catch {
    return invalid
  }
}

function uniqueAccountId(base: string, accounts: AccountInstance[], editing: number | "new") {
  const reserved = new Set(accounts.filter((_, index) => index !== editing).map((account) => account.id))
  if (!reserved.has(base)) return base
  let suffix = 2
  while (reserved.has(`${base}-${suffix}`)) suffix += 1
  return `${base}-${suffix}`
}
