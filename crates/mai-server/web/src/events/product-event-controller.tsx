import { type QueryClient, useQueryClient } from "@tanstack/react-query"
import { useEffect } from "react"

import type { AgentSummary, ProductEventEnvelope, ProductResyncRequired, ProjectSummary, TaskSummary } from "@/api/product-types"
import { queryKeys } from "@/api/queries"

const PRODUCT_RESYNC_EVENT = "product_resync_required"
const reconnectDelays = [500, 1_000, 2_000, 4_000, 8_000, 10_000] as const

function replaceEntity<T extends { id: string }>(current: T[] | undefined, entity: T): T[] {
  if (!current) return [entity]
  const exists = current.some((candidate) => candidate.id === entity.id)
  return exists
    ? current.map((candidate) => candidate.id === entity.id ? entity : candidate)
    : [...current, entity]
}

export function ProductEventController() {
  const queryClient = useQueryClient()

  useEffect(() => {
    let current: EventSource | undefined
    let reconnectTimer: number | undefined
    let reconnectAttempt = 0
    let refreshOnOpen = false

    const connect = () => {
      const source = new EventSource("/events/product")
      current = source

      const onEvent = (message: MessageEvent<string>) => {
        if (source !== current) return
        const event = parseProductMessage<ProductEventEnvelope>(message.data)
        if (typeof event?.type !== "string") return
        // `open` 也会出现在拒绝补放的连接上；只有送达产品事件才证明恢复进展。
        reconnectAttempt = 0
        applyProductEvent(queryClient, event)
      }

      for (const name of PRODUCT_EVENT_NAMES) source.addEventListener(name, onEvent as EventListener)
      source.addEventListener("open", () => {
        if (source !== current || !refreshOnOpen) return
        refreshOnOpen = false
        // 无论旧连接是否持有游标，都用产品快照覆盖离线窗口。
        invalidateProductQueries(queryClient)
      })
      source.addEventListener("error", () => {
        if (source !== current) return
        refreshOnOpen = true
        // CONNECTING 由浏览器继续补放；HTTP 错误等终止连接时要自行恢复。
        if (source.readyState === EventSource.CLOSED) reconnect()
      })
      source.addEventListener(PRODUCT_RESYNC_EVENT, ((message: MessageEvent<string>) => {
        if (source !== current) return
        const reason = parseProductMessage<ProductResyncRequired>(message.data)?.reason
        refreshOnOpen = true
        invalidateProductQueries(queryClient)
        if (reason === "historyGap" || reason === "replayFailed") reconnect()
      }) as EventListener)

      function reconnect() {
        // 新实例没有浏览器为旧实例保留的 Last-Event-ID。
        current = undefined
        source.close()
        const delay = reconnectDelays[reconnectAttempt]
        reconnectAttempt = Math.min(reconnectAttempt + 1, reconnectDelays.length - 1)
        reconnectTimer = window.setTimeout(() => {
          reconnectTimer = undefined
          connect()
        }, delay)
      }
    }

    connect()
    return () => {
      window.clearTimeout(reconnectTimer)
      const source = current
      current = undefined
      source?.close()
    }
  }, [queryClient])

  return null
}

function parseProductMessage<T>(data: string): T | undefined {
  try {
    return JSON.parse(data) as T
  } catch {
    return undefined
  }
}

function invalidateProductQueries(queryClient: QueryClient) {
  // 产品事件没有逐条可用的变更范围；Thread 与时间线历史由独立的订阅和查询协调。
  void queryClient.invalidateQueries({
    predicate: ({ queryKey }) => {
      const head = String(queryKey[0] ?? "")
      return head !== "threads" && !head.startsWith("thread-") && !head.startsWith("timeline-")
    },
  })
}

export function applyProductEvent(queryClient: QueryClient, event: ProductEventEnvelope) {
  switch (event.type) {
        case "agent_created":
        case "agent_updated": {
          const agent = event.agent as AgentSummary
          queryClient.setQueryData<AgentSummary[]>(queryKeys.agents, (current) => replaceEntity(current, agent))
          queryClient.invalidateQueries({ queryKey: ["agents", agent.id] })
          if (agent.project_id) queryClient.invalidateQueries({ queryKey: ["projects", agent.project_id] })
          if (agent.task_id) queryClient.invalidateQueries({ queryKey: ["tasks", agent.task_id] })
          break
        }
        case "agent_deleted": {
          const id = String(event.agent_id)
          queryClient.setQueryData<AgentSummary[]>(queryKeys.agents, (current) => current?.filter((agent) => agent.id !== id))
          queryClient.removeQueries({ queryKey: ["agents", id] })
          break
        }
        case "project_created":
        case "project_updated": {
          const project = event.project as ProjectSummary
          queryClient.setQueryData<ProjectSummary[]>(queryKeys.projects, (current) => replaceEntity(current, project))
          queryClient.invalidateQueries({ queryKey: ["projects", project.id], exact: false })
          break
        }
        case "project_deleted": {
          const id = String(event.project_id)
          queryClient.setQueryData<ProjectSummary[]>(queryKeys.projects, (current) => current?.filter((project) => project.id !== id))
          queryClient.removeQueries({ queryKey: ["projects", id] })
          break
        }
        case "task_created":
        case "task_updated": {
          const task = event.task as TaskSummary
          queryClient.setQueryData<TaskSummary[]>(queryKeys.tasks, (current) => replaceEntity(current, task))
          queryClient.invalidateQueries({ queryKey: ["tasks", task.id], exact: false })
          break
        }
        case "task_deleted": {
          const id = String(event.task_id)
          queryClient.setQueryData<TaskSummary[]>(queryKeys.tasks, (current) => current?.filter((task) => task.id !== id))
          queryClient.removeQueries({ queryKey: ["tasks", id] })
          break
        }
        case "plan_updated":
          queryClient.invalidateQueries({ queryKey: ["tasks", String(event.task_id)], exact: false })
          break
        case "project_review_queued":
          queryClient.invalidateQueries({ queryKey: ["projects", String(event.project_id)], exact: false })
          break
        case "project_review_discovery_updated":
          queryClient.invalidateQueries({ queryKey: queryKeys.projectReviewDiscovery(String(event.project_id)) })
          break
        case "mcp_server_status_changed":
          queryClient.invalidateQueries({ queryKey: queryKeys.mcpServers })
          break
        // 参考源码只失效相关查询：项目配置/状态与源清单。草稿在 React 之外按 projectId 拥有，
        // 这些失效不会重建或覆盖用户未保存的编辑。
        case "project_references_changed":
          queryClient.invalidateQueries({ queryKey: queryKeys.projectReferences(String(event.project_id)) })
          break
        case "agent_reference_application_changed":
          queryClient.invalidateQueries({ queryKey: queryKeys.projectReferencesStatus(String(event.project_id)) })
          break
        case "reference_source_changed":
          queryClient.invalidateQueries({ queryKey: queryKeys.referenceSources })
          break
        case "github_webhook_received":
        case "operation_failed":
        case "artifact_created":
          break
        default:
          break
  }
}

export const PRODUCT_EVENT_NAMES = [
  "agent_created", "agent_updated", "agent_deleted", "task_created", "task_updated",
  "task_deleted", "project_created", "project_updated", "project_deleted",
  "github_webhook_received", "project_review_queued", "project_review_discovery_updated", "operation_failed", "plan_updated",
  "artifact_created", "mcp_server_status_changed",
  "project_references_changed", "agent_reference_application_changed", "reference_source_changed",
] as const
