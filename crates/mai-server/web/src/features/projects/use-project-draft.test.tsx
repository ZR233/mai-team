import { act, renderHook } from "@testing-library/react"
import { describe, expect, it } from "vitest"

import { useProjectDraft } from "./use-project-draft"

const dirty = (draft: string, remote: string) => draft !== remote

describe("useProjectDraft", () => {
  it("未修改的草稿跟随远端刷新", () => {
    const { rerender, result } = renderHook(({ remote }: { remote: string }) => useProjectDraft("project-1", remote, dirty), { initialProps: { remote: "a" } })
    rerender({ remote: "b" })
    expect(result.current[0]).toBe("b")
  })

  it("修改中的草稿不被同一项目的远端刷新覆盖", () => {
    const { rerender, result } = renderHook(({ remote }: { remote: string }) => useProjectDraft("project-1", remote, dirty), { initialProps: { remote: "a" } })
    act(() => result.current[1]("edited"))
    rerender({ remote: "b" })
    expect(result.current[0]).toBe("edited")
  })

  it("切换项目时草稿重置为新项目的远端值，不串用上一个项目的编辑", () => {
    const { rerender, result } = renderHook(({ id, remote }: { id: string; remote: string }) => useProjectDraft(id, remote, dirty), { initialProps: { id: "project-1", remote: "a" } })
    act(() => result.current[1]("draft for one"))
    rerender({ id: "project-2", remote: "z" })
    expect(result.current[0]).toBe("z")
  })
})
