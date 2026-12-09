import { useEffect, useRef, useState } from "react"
import type { Dispatch, SetStateAction } from "react"

/**
 * 项目设置草稿状态。
 *
 * 初始值取自远端数据；同一项目的远端刷新（例如 SSE 失效后的重取）到达时，草稿仍停留
 * 在上一次远端快照（用户未编辑）就跟随最新远端，编辑过的草稿保持不变，不会被无故覆盖。
 * 项目标识变化时草稿整体重新初始化，保证不同项目的草稿不会串用。
 *
 * `isDirty(draft, remote)` 的第二个参数是草稿形成时依据的远端快照，用于判断草稿是否
 * 偏离了用户见过的已保存值。
 */
export function useProjectDraft<D>(projectId: string, remote: D, isDirty: (draft: D, remote: D) => boolean): [D, Dispatch<SetStateAction<D>>] {
  const [draft, setDraft] = useState(remote)
  const draftProjectRef = useRef(projectId)
  const draftBasisRef = useRef(remote)
  const isDirtyRef = useRef(isDirty)
  isDirtyRef.current = isDirty
  useEffect(() => {
    if (draftProjectRef.current !== projectId) {
      // 切换项目：整体重置为新项目的远端值，绝不携带上一个项目的编辑内容。
      draftProjectRef.current = projectId
      draftBasisRef.current = remote
      setDraft(remote)
      return
    }
    const basis = draftBasisRef.current
    if (basis === remote) return
    draftBasisRef.current = remote
    setDraft((current) => (isDirtyRef.current(current, basis) ? current : remote))
  }, [projectId, remote])
  return [draft, setDraft]
}
