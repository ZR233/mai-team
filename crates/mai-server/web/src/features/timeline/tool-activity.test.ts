import { describe, expect, it } from "vitest"

import type { ThreadToolInvocation, ThreadToolOutput, ThreadToolState } from "@/events/thread-events.generated"

import { buildToolActivity, type ToolCallItem } from "./tool-activity"

function toolCallItem(state: ThreadToolState = succeeded(), invocation: Partial<ThreadToolInvocation> = {}): ToolCallItem {
  return {
    id: "item-1",
    threadId: "thread-1",
    turnId: "turn-1",
    ordinal: 1,
    revision: 1,
    createdAt: 0,
    updatedAt: 1,
    state: { kind: "tool", data: { invocation: { toolCallId: "call", name: "exec", ...invocation }, state } },
  }
}

function succeeded(output: Partial<ThreadToolOutput> = {}): ThreadToolState {
  return { kind: "succeeded", data: { completedAt: 1, output: { result: "", exitCode: 0, ...output } } }
}

describe("buildToolActivity 原生状态映射", () => {
  it("穷尽映射进行态与终态", () => {
    const active: ThreadToolState[] = [
      { kind: "queued", data: null },
      { kind: "cancelling", data: { streamedOutput: "" } },
      { kind: "started", data: null },
      { kind: "streaming", data: null },
      { kind: "awaitingApproval", data: null },
      { kind: "approved", data: null },
      { kind: "running", data: {} },
    ]
    for (const state of active) expect(buildToolActivity(toolCallItem(state)).outcome).toBe("active")

    expect(buildToolActivity(toolCallItem(succeeded())).outcome).toBe("completed")
    expect(buildToolActivity(toolCallItem({ kind: "failed", data: { failedAt: 1, failure: { kind: "execution", message: "boom" } } })).outcome).toBe("failed")
    expect(buildToolActivity(toolCallItem({ kind: "failed", data: { failedAt: 1, failure: { kind: "timedOut", message: "timeout" } } })).outcome).toBe("timedOut")
    expect(buildToolActivity(toolCallItem({ kind: "denied", data: { deniedAt: 1, reason: "not allowed" } })).outcome).toBe("denied")
    expect(buildToolActivity(toolCallItem({ kind: "cancelled", data: { cancelledAt: 1, reason: "stop" } })).outcome).toBe("interrupted")
    expect(buildToolActivity(toolCallItem({ kind: "interrupted", data: { interruptedAt: 1, reason: "runtime restart" } })).outcome).toBe("interrupted")
  })

  it("非零退出码判定为失败", () => {
    expect(buildToolActivity(toolCallItem(succeeded({ exitCode: 2 }))).outcome).toBe("failed")
    expect(buildToolActivity(toolCallItem(succeeded({ result: JSON.stringify({ exitCode: 1 }), exitCode: undefined }))).outcome).toBe("failed")
  })

  it("已知工具使用专属标题与参数摘要", () => {
    const activity = buildToolActivity(toolCallItem(succeeded(), { name: "exec_command", arguments: JSON.stringify({ command: "cargo test" }) }))

    expect(activity.title).toBe("Run command")
    expect(activity.summary).toBe("cargo test")
  })

  it("结构化参数和结果构建分区与原始数据", () => {
    const result = JSON.stringify({ status: "exit", exitCode: 0, stdout: "test passed", stderr: "" })
    const activity = buildToolActivity(toolCallItem(
      succeeded({ result }),
      { arguments: JSON.stringify({ command: "cargo test" }) },
    ))

    expect(activity.sections).toEqual([
      { kind: "code", title: "Command", text: "cargo test" },
      { kind: "code", title: "stdout", text: "test passed" },
    ])
    expect(activity.rawResult).toBe(result)
  })

  it("失败、拒绝与输出产物来自 typed Tool state", () => {
    const failed = buildToolActivity(toolCallItem({ kind: "failed", data: { failedAt: 1, failure: { kind: "execution", message: "connection lost" } } }))
    const denied = buildToolActivity(toolCallItem({ kind: "denied", data: { deniedAt: 1, reason: "outside workspace" } }))
    const output = buildToolActivity(toolCallItem(succeeded({ outputArtifacts: [{ id: "artifact-1", filename: "report.md" }] })))

    expect(failed.sections.at(-1)).toEqual({ kind: "text", title: "Error", text: "connection lost" })
    expect(denied.sections.at(-1)).toEqual({ kind: "text", title: "Denied", text: "outside workspace" })
    expect(output.artifacts).toEqual([{ id: "artifact-1", label: "report.md" }])
  })
})

describe("工具呈现契约", () => {
  it("结果省略空附件数组时仍展示命令输出", () => {
    const activity = buildToolActivity(toolCallItem(succeeded({ result: '{"stdout":"done"}' })))
    expect(activity.artifacts).toEqual([])
    expect(activity.sections).toEqual([{ kind: "code", title: "stdout", text: "done" }])
  })

  it("优先使用显式契约及后端单行摘要，按需拆出 Lua 与返回值", () => {
    const activity = buildToolActivity(toolCallItem(
      succeeded({ result: '{"returnValue":{"ok":true}}' }),
      { name: "legacy_alias", presentationContract: "builtin.run_code@3", summary: " Inspect\n files ", arguments: '{"code":"local x = 1\\nreturn x"}' },
    ))
    expect({ title: activity.title, summary: activity.summary, sections: activity.sections }).toEqual({
      title: "Run program", summary: "Inspect files", sections: [
        { kind: "code", title: "Lua 5.4", text: "local x = 1\nreturn x" },
        { kind: "code", title: "Return value", text: '{\n  "ok": true\n}' },
      ],
    })
  })

  it("分开 stdout/stderr，保留完整命令且退出码不重复", () => {
    const activity = buildToolActivity(toolCallItem(
      succeeded({ exitCode: 1, result: '{"stdout":"plain\\n","stderr":"failed\\n","execution":{"domain":"host","cwd":"/tmp"}}' }),
      { name: "shell", presentationContract: "builtin.exec@3", arguments: '{"command":"echo 1\\necho 2"}' },
    ))
    expect(activity.exitCode).toBe(1)
    expect(activity.sections).toEqual([
      { kind: "code", title: "Command", text: "echo 1\necho 2" },
      { kind: "fields", title: "Execution", items: [{ label: "Domain", value: "host" }, { label: "Working directory", value: "/tmp" }] },
      { kind: "code", title: "stdout", text: "plain\n" },
      { kind: "code", title: "stderr", text: "failed\n" },
    ])
  })

  it("不将流式原文中的 JSON 字样解释为执行协议", () => {
    const activity = buildToolActivity(toolCallItem({ kind: "running", data: { streamedOutput: '{"stderr":"plain"}' } }))
    expect(activity.sections).toEqual([{ kind: "code", title: "Output", text: '{"stderr":"plain"}' }])
  })

  it("补丁差异与路由域分开；MCP 使用独立参数和结果分区", () => {
    const patch = "*** Begin Patch\n*** Domain: workspace\n*** Update File: hi.txt\n@@\n-old\n+new\n*** End Patch"
    const diff = buildToolActivity(toolCallItem(succeeded({ result: '{"changedFiles":["hi.txt"]}' }),
      { name: "patch", presentationContract: "builtin.apply_patch@1", arguments: patch }))
    expect(diff.sections).toEqual([
      { kind: "fields", title: "Target", items: [{ label: "Requested domain", value: "workspace" }] },
      { kind: "diff", title: "Patch", text: patch.replace("*** Domain: workspace\n", "") },
      { kind: "list", title: "Changed files", items: ["hi.txt"] },
    ])
    const mcp = buildToolActivity(toolCallItem(succeeded({ result: "plain payload" }),
      { name: "mcp-tool", presentationContract: "mcp.call@1", arguments: '{"tool":"example","arguments":{}}' }))
    expect(mcp.sections.map(({ title }) => title)).toEqual(["MCP arguments", "MCP arguments body", "MCP result"])
  })

  it("未知版本不按旧名字猜测格式，保留原始参数和损坏结果", () => {
    const unknown = buildToolActivity(toolCallItem(succeeded({ result: "  {incomplete\n" }),
      { name: "exec", presentationContract: "builtin.exec@999", arguments: '{"command":"opaque"}' }))
    expect(unknown.contract).toBe("generic@1")
    expect(unknown.sections.map(({ title }) => title)).toEqual(["Arguments", "Result"])
    expect(unknown.rawResult).toBe("  {incomplete\n")
  })
})
