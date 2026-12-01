import type { TokenUsage } from "./product-types"

export interface AccountModel {
  modelId: string
  enabled: boolean
  displayName: string
  description?: string | null
  contextWindow?: number | null
  maxContextWindow?: number | null
  maxOutputTokens?: number | null
  typeSupport: Array<{ modelType: string; exclusions: string[] }>
  transport: {
    protocol: string
    connectionModes: Array<{ id: string; displayName: string }>
    defaultConnectionMode: string
  }
  capabilities: {
    input: Array<{ modality: string }>
    output: string[]
    reasoning: boolean
    webSearch: boolean
    functionCalling: boolean
  }
  reasoning: { parameter: string; label: string; default: string | null; candidates: string[] } | null
}

export function selectableTextModels(models: AccountModel[]): AccountModel[] {
  return models.filter((model) => model.enabled && model.typeSupport.some(
    (support) => support.modelType === "text" && support.exclusions.length === 0,
  ))
}

export interface PlAccountConfig {
  template?: string | null
  name: string
  base_url: string
  protocol: string
  capabilities: Record<string, unknown>
  catalog: Record<string, unknown>
  [key: string]: unknown
}

export interface AccountInstance {
  id: string
  config: PlAccountConfig
  models: AccountModel[]
  catalog_error: string | null
  has_api_key: boolean
  has_bearer_token_env: boolean
  has_http_headers: boolean
}

export interface AccountTemplate {
  id: string
  displayName: string
  description?: string | null
  baseUrl: string
  suggestedModelId: string
  modelCatalogId: string
  credential: { label: string; envVar?: string | null }
}

export interface AccountCatalog {
  schemaVersion: number
  revision: string
  templates: AccountTemplate[]
  modelCatalogs: Record<string, { id: string; models: AccountModel[] }>
}

export interface AccountsResponse {
  accounts: AccountInstance[]
}

type CredentialChange<T> = { action: "clear" } | { action: "set"; value: T }

export interface AccountCredentialChanges {
  bearer_token?: CredentialChange<string>
  bearer_token_env?: CredentialChange<string>
  http_headers?: CredentialChange<Record<string, string>>
  model_headers?: Record<string, CredentialChange<Record<string, string>>>
}

export type AccountRequest = {
  id: string
  credentials?: AccountCredentialChanges
  connection_modes?: Record<string, string>
} & (
  | { source: "template"; template_id: string; name: string; base_url: string }
  | { source: "custom"; config: PlAccountConfig }
)

export interface AccountTestResponse {
  ok: boolean
  account_id: string
  account_name: string
  transport: { protocol: string; supported_connection_modes: string[]; default_connection_mode: string }
  model: string
  base_url: string
  latency_ms: number
  output_preview: string
  usage?: TokenUsage | null
  error?: string | null
}
