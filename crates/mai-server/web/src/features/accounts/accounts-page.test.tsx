import { QueryClient, QueryClientProvider } from "@tanstack/react-query"
import { render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, describe, expect, it, vi } from "vitest"

import { SidebarProvider } from "@/components/ui/sidebar"
import AccountsPage from "@/features/accounts/accounts-page"

const catalog = {
  schemaVersion: 19,
  revision: "future-revision",
  templates: [{
    id: "future-account",
    displayName: "Future Cloud",
    description: "An account unknown to this UI build",
    baseUrl: "https://future.invalid/v1",
    suggestedModelId: "future-model",
    modelCatalogId: "future-catalog",
    iconKey: "unknown-future-icon",
    protocol: "open_ai_compatible",
    defaultBillingKind: "unknown",
    credential: { label: "Future token", envVar: "FUTURE_TOKEN" },
    serviceCapabilities: {
      webSearch: { hostedResponses: false, hostedDialect: "", standalone: null },
      promptCacheDialect: "",
      responsesProgrammaticToolCalling: false,
    },
  }],
  modelCatalogs: {
    "future-catalog": {
      id: "future-catalog",
      models: [{
        modelId: "future-model",
        displayName: "Future Model",
        transport: {
          protocol: "responses",
          connectionModes: [{ id: "http", displayName: "HTTP" }],
          defaultConnectionMode: "http",
        },
        reasoning: {
          parameter: "effort",
          label: "Reasoning effort",
          default: "balanced",
          candidates: ["eco", "balanced", "max"],
        },
      }],
    },
  },
}

afterEach(() => vi.unstubAllGlobals())

describe("account catalog driven editor", () => {
  it("renders a configured PL model from the account descriptor", async () => {
    const account = {
      id: "future-account",
      config: { name: "Future Cloud", base_url: "https://future.invalid/v1" },
      has_api_key: true,
      has_http_headers: false,
      models: [{
        modelId: "future-model",
        displayName: "Future Model",
        enabled: true,
        typeSupport: [{ modelType: "text", exclusions: [] }],
        transport: {
          protocol: "responses",
          connectionModes: [{ id: "web_socket", displayName: "WebSocket" }],
          defaultConnectionMode: "web_socket",
        },
        contextWindow: 1000000,
        maxOutputTokens: 128000,
        capabilities: {
          input: [{ modality: "text" }, { modality: "image" }],
          output: ["text"],
          streaming: true,
          temperature: false,
          reasoning: true,
          webSearch: true,
          functionCalling: true,
        },
        pricing: { kind: "unknown" },
      }],
    }
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => new Response(
      JSON.stringify(String(input).endsWith("/account-catalog") ? catalog : { accounts: [account] }),
      { status: 200, headers: { "content-type": "application/json" } },
    )))
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    render(<QueryClientProvider client={client}><SidebarProvider><AccountsPage /></SidebarProvider></QueryClientProvider>)

    expect((await screen.findAllByText("Future Cloud"))[0]).toBeVisible()
    expect(screen.getAllByText("responses")[0]).toBeVisible()
    expect(screen.getAllByText("web_socket")[0]).toBeVisible()
    expect(screen.getAllByText("future-model")[0]).toBeVisible()
    await userEvent.click(screen.getAllByRole("button", { name: "View Future Cloud models" })[0])
    expect(screen.getByText("Future Model")).toBeVisible()
    expect(screen.getByText("1,000,000")).toBeVisible()
    expect(screen.getByText(/Input: text, image/)).toBeVisible()
  })

  it("submits a future template as instance overrides without rebuilding PL semantics", async () => {
    let saved: unknown
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const path = String(input)
      if (init?.method === "PUT") saved = JSON.parse(String(init.body)) as unknown
      return new Response(JSON.stringify(path.endsWith("/account-catalog") ? catalog : { accounts: [] }), {
        status: 200,
        headers: { "content-type": "application/json" },
      })
    }))
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    render(<QueryClientProvider client={client}><SidebarProvider><AccountsPage /></SidebarProvider></QueryClientProvider>)

    const addButtons = await screen.findAllByRole("button", { name: /add account/i })
    await userEvent.click(addButtons[0])

    expect(await screen.findByText("Future Cloud")).toBeInTheDocument()
    expect(screen.getByLabelText("Account ID")).toHaveValue("future-account")
    expect(screen.getByLabelText("Display name")).toHaveValue("Future Cloud")
    expect(screen.getByLabelText("Base URL override")).toHaveValue("https://future.invalid/v1")
    expect(screen.getByLabelText("Credential environment")).toHaveValue("")
    expect(screen.getByPlaceholderText("FUTURE_TOKEN")).toBeVisible()
    expect(screen.queryByText("Connection mode")).not.toBeInTheDocument()
    await userEvent.type(screen.getByLabelText("Credential environment"), "FUTURE_TOKEN")

    await userEvent.click(screen.getByRole("button", { name: "Save account" }))

    expect(saved).toEqual({
      accounts: [{
        id: "future-account",
        source: "template",
        template_id: "future-account",
        name: "Future Cloud",
        base_url: "https://future.invalid/v1",
        credentials: { bearer_token_env: { action: "set", value: "FUTURE_TOKEN" } },
      }],
    })
  })
})
