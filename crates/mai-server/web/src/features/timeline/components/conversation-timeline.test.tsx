import { QueryClient, QueryClientProvider } from "@tanstack/react-query"
import { render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, describe, expect, it, vi } from "vitest"

import type { TimelineDetail, TimelineWorkGroupItem, TimelineWorkGroupPage } from "../api/timeline-api"
import { LiveActivityDock } from "./live-activity-dock"
import { MessageEntry } from "./message-entry"
import { WorkGroupEntry } from "./work-group-entry"

afterEach(() => {
  vi.unstubAllGlobals()
  vi.clearAllMocks()
})

function wrap(ui: React.ReactNode) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } })
  return render(<QueryClientProvider client={client}>{ui}</QueryClientProvider>)
}

describe("会话时间线核心视觉与 L1/L2/L3 按需展开", () => {
  it("以一等公民层级展示阶段性文本输出与最终回复", () => {
    wrap(
      <>
        <MessageEntry
          timelinePath="/threads/t1/timeline"
          item={{
            kind: "message",
            key: "1.1",
            source_sequence: 1,
            source_position: 1,
            item_id: "m1",
            turn_id: "turn-1",
            committed_at: 1700000000,
            channel: "commentary",
            text: "已完成根因定位，正在应用补丁并运行回归测试。",
            truncated: false,
            detail: null,
          }}
        />
        <MessageEntry
          timelinePath="/threads/t1/timeline"
          item={{
            kind: "message",
            key: "2.1",
            source_sequence: 2,
            source_position: 1,
            item_id: "m2",
            turn_id: "turn-1",
            committed_at: 1700000010,
            channel: "final",
            text: "全部修复已通过测试。",
            truncated: false,
            detail: null,
          }}
        />
      </>,
    )

    expect(screen.getByRole("article", { name: "阶段性输出" })).toHaveTextContent(
      "已完成根因定位，正在应用补丁并运行回归测试。",
    )
    expect(screen.queryByText("阶段进展")).not.toBeInTheDocument()
    expect(screen.getByRole("article", { name: "助手回复" })).toHaveTextContent("全部修复已通过测试。")
    expect(screen.queryByText("Mai Team")).not.toBeInTheDocument()
  })

  it("工作组默认折叠零请求，点击后按需拉取 L2 成员并展开 L3 结构化详情", async () => {
    const requested: string[] = []
    const groupItem: TimelineWorkGroupItem = {
      kind: "work_group",
      key: "wg:2.0",
      from_sequence: 2,
      to_sequence: 4,
      turn_id: "turn-1",
      identity_scope: "epoch-1",
      started_at: 100,
      finished_at: 105,
      duration_ms: 5000,
      step_count: 2,
      running_count: 0,
      failed_count: 1,
      highlights: [
        { category: "terminal", label: "运行命令", count: 1 },
        { category: "patch", label: "修改文件", count: 1 },
      ],
      preview: "cargo test -p mai-runtime",
      members_url: "/threads/t1/timeline/groups/v2.t1.4.2.0.4.0",
    }

    const groupPage: TimelineWorkGroupPage = {
      total_count: 2,
      failed_count: 1,
      next_cursor: null,
      members: [
        {
          key: "2.1",
          call_id: "c1",
          tool_id: "exec",
          title: "运行命令",
          category: "terminal",
          summary: "cargo test -p mai-runtime",
          status: "failed",
          parent_call_id: null,
          exit_code: 101,
          started_at: 100,
          finished_at: 104,
          duration_ms: 4000,
          detail: "/threads/t1/timeline/details/v2.t1.tool.2.1.3.1",
          children: [],
        },
      ],
    }

    const detail: TimelineDetail = {
      title: "运行命令",
      sections: [
        {
          id: "command",
          kind: "code",
          label: "执行命令",
          language: "bash",
          content: "cargo test -p mai-runtime",
          fields: [],
          stats: null,
          truncated: false,
          next_offset: null,
          total_bytes: 25,
        },
        {
          id: "stderr",
          kind: "error",
          label: "标准错误",
          language: null,
          content: "assertion failed at line 42",
          fields: [],
          stats: null,
          truncated: false,
          next_offset: null,
          total_bytes: 27,
        },
      ],
    }

    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input)
        requested.push(url)
        if (url.includes("/timeline/groups/")) {
          return new Response(JSON.stringify(groupPage), { status: 200, headers: { "content-type": "application/json" } })
        }
        if (url.includes("/timeline/details/")) {
          return new Response(JSON.stringify(detail), { status: 200, headers: { "content-type": "application/json" } })
        }
        return new Response("not found", { status: 404 })
      }),
    )

    wrap(<WorkGroupEntry timelinePath="/threads/t1/timeline" item={groupItem} active={false} />)
    expect(requested).toEqual([])
    expect(screen.getByText("已执行 2 步")).toBeVisible()
    expect(screen.getByText("1 项异常")).toBeVisible()

    await userEvent.click(screen.getByRole("button", { name: /已执行 2 步/ }))
    expect(await screen.findByText("cargo test -p mai-runtime")).toBeVisible()
    expect(screen.getByText("exit 101")).toBeVisible()

    await userEvent.click(screen.getByRole("button", { name: /cargo test -p mai-runtime/ }))
    expect(await screen.findByText("assertion failed at line 42")).toBeVisible()
  })

  it("实时活动舱优先流式展示正在生成的正文", () => {
    wrap(
      <LiveActivityDock
        status="running"
        activity={{
          threadId: "t1",
          identity: "activity:turn-1:a1:Responding",
          revision: 3,
          turnId: "turn-1",
          kind: "responding",
          summary: "正在输出阶段分析",
          summaryTruncated: false,
          streamedText: "### 阶段进展\n\n我已经验证了三个核心边界条件。",
          tools: { count: 0, background: 0, active: [] },
        }}
      />,
    )

    expect(screen.getByText("正在撰写回复…")).toBeVisible()
    expect(screen.getByText("我已经验证了三个核心边界条件。")).toBeVisible()
  })
})
