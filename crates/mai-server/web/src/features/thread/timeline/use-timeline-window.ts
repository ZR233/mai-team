import { useQueryClient } from "@tanstack/react-query"
import { useCallback, useEffect, useId, useRef, useState } from "react"

import type { ThreadStore, ThreadStoreState } from "@/events/thread-store"

import { getTimelinePage, type TimelinePage, type TimelineRow } from "./window-api"
import { mergeWindowRows } from "./window-entries"

const TAIL_THROTTLE_MS = 300

export class EarlierCursorError extends Error {}

interface WindowState {
  rows: TimelineRow[]
  viewKey: number
  nextBefore: string | null
  durableThrough: number | null
  pending: boolean
  loadingOlder: boolean
  olderResult?: "loaded" | "empty"
  tailError?: Error
  olderError?: Error
  reloadSuggested: boolean
}

const EMPTY_WINDOW: WindowState = {
  rows: [], viewKey: 0, nextBefore: null, durableThrough: null, pending: true, loadingOlder: false, reloadSuggested: false,
}

function applyTail(current: WindowState, page: TimelinePage, reset: boolean): WindowState {
  const previousCut = current.durableThrough
  if (!reset && previousCut !== null && page.durable_through < previousCut) {
    return { ...current, pending: false, tailError: undefined, reloadSuggested: true }
  }
  const first = page.rows[0]
  const disjoint = !reset && previousCut !== null
    && ((page.coverage.scanned_from ?? previousCut) > previousCut + 1
      || (page.coverage.scanned_from === previousCut + 1 && first?.source_sequence === previousCut + 1
        && first.source_position > 1 && page.next_before !== null))
  return {
    ...current,
    pending: false,
    tailError: undefined,
    viewKey: reset ? current.viewKey + 1 : current.viewKey,
    olderError: reset ? undefined : current.olderError,
    olderResult: reset ? undefined : current.olderResult,
    rows: mergeWindowRows(reset ? [] : current.rows, page.rows, "tail"),
    nextBefore: reset || previousCut === null ? page.next_before : current.nextBefore,
    durableThrough: page.durable_through,
    reloadSuggested: (!reset && current.reloadSuggested) || disjoint || page.coverage.may_require_reload,
  }
}

function refreshSignal(next: ThreadStoreState, previous: ThreadStoreState) {
  const before = previous.snapshot
  const after = next.snapshot
  if (!after) return false
  return !before || (next.connection === "live" && previous.connection !== "live")
    || next.archiveThrough !== previous.archiveThrough
    || next.durableCursor !== previous.durableCursor
    || before.activeTurn?.id !== after.activeTurn?.id
    || before.activeTurn?.revision !== after.activeTurn?.revision
    || before.thread.status !== after.thread.status
    || before.activity?.tools?.latestStarted?.callId !== after.activity?.tools?.latestStarted?.callId
}

/** 最新页与冻结游标分开读取。事件合并节流，无轮询，读取结果不反过来触发请求。 */
export function useTimelineWindow(threadId: string, store: ThreadStore) {
  const queryClient = useQueryClient()
  const windowId = useId()
  const [view, setView] = useState(EMPTY_WINDOW)
  const actions = useRef<{ tail(reset?: boolean): void; older(before: string): boolean } | null>(null)

  useEffect(() => {
    const scope = new AbortController()
    let timer: number | undefined
    let tailRunning = false
    let tailQueued = false
    let resetQueued = false
    let resetRunning = false
    let olderRequest: AbortController | undefined
    let currentBefore: string | null = null
    let hasTail = false
    let generation = 0
    const visited = new Set<string>()

    function queueTail(reset = false) {
      tailQueued = true
      resetQueued ||= reset
      if (tailRunning || timer !== undefined) return
      timer = window.setTimeout(() => {
        timer = undefined
        void readTail()
      }, TAIL_THROTTLE_MS)
    }

    async function readTail() {
      const reset = resetQueued
      tailQueued = resetQueued = false
      tailRunning = true
      resetRunning = reset
      if (reset) {
        olderRequest?.abort()
        olderRequest = undefined
        setView((current) => ({ ...current, loadingOlder: false }))
      }
      try {
        const page = await getTimelinePage(threadId, scope.signal)
        if (scope.signal.aborted) return
        if (reset || !hasTail) {
          currentBefore = page.next_before
          hasTail = true
          if (reset) {
            generation += 1
            visited.clear()
          }
        }
        setView((current) => applyTail(current, page, reset))
      } catch (error) {
        if (!scope.signal.aborted) setView((current) => ({ ...current, pending: false, tailError: asError(error) }))
      } finally {
        tailRunning = false
        resetRunning = false
        if (!scope.signal.aborted && tailQueued) queueTail()
      }
    }

    async function readOlder(before: string) {
      const request = new AbortController()
      olderRequest = request
      setView((current) => ({ ...current, loadingOlder: true, olderError: undefined }))
      try {
        const page = await queryClient.fetchQuery({
          queryKey: ["thread-timeline-earlier", threadId, windowId, generation, before],
          queryFn: () => getTimelinePage(threadId, request.signal, before),
          retry: false,
          staleTime: 0,
          gcTime: 0,
          // 离线时直接让请求失败，保留就地重试，不把自动翻页挂起到重新连网。
          networkMode: "always",
        })
        if (request.signal.aborted) return
        if (page.next_before !== null && (page.next_before === before || visited.has(page.next_before))) {
          throw new EarlierCursorError("The earlier history cursor did not advance")
        }
        visited.add(before)
        currentBefore = page.next_before
        setView((current) => ({
          ...current,
          rows: mergeWindowRows(current.rows, page.rows, "older"),
          nextBefore: page.next_before,
          loadingOlder: false,
          olderResult: page.rows.some((row) => !current.rows.some((existing) => existing.source_sequence === row.source_sequence && existing.source_position === row.source_position)) ? "loaded" : "empty",
          reloadSuggested: current.reloadSuggested || page.coverage.may_require_reload,
        }))
      } catch (error) {
        if (!request.signal.aborted) setView((current) => ({ ...current, loadingOlder: false, olderResult: undefined, olderError: asError(error) }))
      } finally {
        if (olderRequest === request) olderRequest = undefined
      }
    }

    actions.current = {
      tail: queueTail,
      older: (before) => {
        if (before !== currentBefore || olderRequest || resetQueued || resetRunning) return false
        void readOlder(before)
        return true
      },
    }
    const unsubscribe = store.subscribe((next, previous) => {
      if (refreshSignal(next, previous)) queueTail()
    })
    // 先发初始请求；首帧或请求期间到达的已提交信号最多再合并成一次 tail 读取。
    void readTail()

    return () => {
      actions.current = null
      unsubscribe()
      scope.abort()
      olderRequest?.abort()
      window.clearTimeout(timer)
    }
  }, [threadId, store, queryClient, windowId])

  const loadEarlier = useCallback(() => view.nextBefore !== null
    && (actions.current?.older(view.nextBefore) ?? false), [view.nextBefore])

  return {
    ...view,
    loadEarlier,
    retryTail: () => actions.current?.tail(),
    resync: () => actions.current?.tail(true),
  }
}

function asError(error: unknown) {
  return error instanceof Error ? error : new Error(String(error))
}
