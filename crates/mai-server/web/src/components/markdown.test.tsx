import { render, screen } from "@testing-library/react"
import { expect, it } from "vitest"

import { Markdown } from "./markdown"

it("保留站内文件链接与 GFM 表格，不允许不安全 URL 或原始 HTML 事件", () => {
  const base = document.createElement("base")
  base.href = new URL("/chat/thread-a", document.baseURI).href
  document.head.prepend(base)
  try {
    const { container } = render(<Markdown>{[
      "[Download report](/artifacts/report/download) · [Rust source](./src/runtime.rs)",
      "",
      "| Check | Result |",
      "| --- | --- |",
      "| Format | Pass |",
      "",
      "[Unsafe link](javascript:alert%281%29)",
      '<img src="/preview.png" onerror="alert(1)" />',
    ].join("\n")}</Markdown>)
    expect(screen.getByRole("link", { name: "Download report" })).toHaveAttribute("href", "/artifacts/report/download")
    expect((screen.getByRole("link", { name: "Rust source" }) as HTMLAnchorElement).href).toBe(new URL("./src/runtime.rs", document.baseURI).href)
    expect(screen.getByRole("cell", { name: "Pass" })).toBeVisible()
    expect(container.querySelector('[href^="javascript:"], [onerror]')).not.toBeInTheDocument()
  } finally {
    base.remove()
  }
})

it("流式 Markdown 对未闭合的强调保持结构", () => {
  const { rerender } = render(<Markdown streaming>{"Inspecting **history"}</Markdown>)
  expect(screen.getByText("history", { selector: "strong" })).toBeVisible()
  rerender(<Markdown>{"Inspecting **history**."}</Markdown>)
  expect(screen.getByText("history", { selector: "strong" })).toBeVisible()
})
