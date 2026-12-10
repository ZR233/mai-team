import { useQueryClient } from "@tanstack/react-query"
import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from "react"

import { ApiError } from "@/api/client"

import { getTimelinePage, type TimelineItem, type TimelinePage } from "../api/timeline-api"
import { mergeTimelineItems } from "../lib/merge-items"

const TAIL_THROTTLE_MS = 280

export class EarlierCursorError extends Error {}

export interface TimelineWindowState {
  availability?: TimelinePage["availability"]
  items: TimelineItem[]
  loadedSkills: string[]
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

const EMPTY_WINDOW: TimelineWindowState = {
  items: [],
  loadedSkills: [],
  viewKey: 0,
  nextBefore: null,
  durableThrough: null,
  pending: true,
  loadingOlder: false,
  reloadSuggested: false,
}

function mergeSkills(current: readonly string[], incoming?: readonly string[]) {
  if (!incoming || incoming.length === 0) return current as string[]
  const merged = new Set(current)
  let changed = false
  for (const name of incoming) {
    if (!merged.has(name)) {
      merged.add(name)
      changed = true
    }
  }
  return changed ? [...merged].sort() : (current as string[])
}

function applyTail(current: TimelineWindowState, page: TimelinePage, reset: boolean): TimelineWindowState {
  if (!reset && current.durableThrough !== null && page.consistency === "reload_required") {
    return { ...current, pending: false, tailError: undefined, reloadSuggested: true }
  }
  return {
    ...current,
    pending: false,
    availability: page.availability,
    tailError: undefined,
    viewKey: reset ? current.viewKey + 1 : current.viewKey,
    olderError: reset ? undefined : current.olderError,
    olderResult: reset ? undefined : current.olderResult,
    items: mergeTimelineItems(reset ? [] : current.items, page.items, "tail"),
    loadedSkills: mergeSkills(reset ? [] : current.loadedSkills, page.loaded_skills),
    nextBefore:
      reset || current.durableThrough === null
        ? (page.continuation.kind === "earlier" ? page.continuation.before : null)
        : current.nextBefore,
    durableThrough: page.durable_through,
    reloadSuggested: !reset && (current.reloadSuggested || page.consistency === "reload_required"),
  }
}

export type SubscribeTimeline = (refresh: () => void) => () => void

/** L1 主阅读流数据层：固定切面翻旧页 + 增量刷新游标 + 单飞与切线程取消。 */
export function useTimelineWindow(path: string, subscribe?: SubscribeTimeline, sourceVersion?: string) {
  const queryClient = useQueryClient()
  const windowId = useId()
  const [view, setView] = useState(EMPTY_WINDOW)
  const actions = useRef<{
    tail(reset?: boolean): void
    older(before: string): boolean
    sourceChanged(): void
    invalidate(): void
  } | null>(null)

  useEffect(() => {
    const scope = new AbortController()
    let timer: number | undefined
    let tailRequest: AbortController | undefined
    let tailRunning = false
    let tailQueued = false
    let resetQueued = false
    let resetRunning = false
    let olderRequest: AbortController | undefined
    let currentBefore: string | null = null
    let refreshCursor: string | undefined
    let frozenCut: number | undefined
    let generation = 0
    let blocked = false
    let availability: TimelinePage["availability"] | undefined
    const visited = new Set<string>()

    function invalidate() {
      blocked = true
      tailRequest?.abort()
      olderRequest?.abort()
      olderRequest = undefined
      setView((current) => ({ ...current, loadingOlder: false, reloadSuggested: true }))
    }

    function queueTail(reset = false) {
      if (blocked && !reset) return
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
      const request = new AbortController()
      tailRequest = request
      try {
        const after = reset ? undefined : refreshCursor
        const page = await getTimelinePage(path, request.signal, { kind: "latest", after })
        if (scope.signal.aborted || request.signal.aborted) return
        if (after !== undefined && page.consistency === "reload_required") invalidate()
        else if (reset || after === undefined) blocked = false
        availability = page.availability
        if (after === undefined || page.consistency === "mergeable") refreshCursor = page.refresh_cursor
        if (after === undefined) {
          frozenCut = page.durable_through
          currentBefore = page.continuation.kind === "earlier" ? page.continuation.before : null
          if (reset) {
            generation += 1
            visited.clear()
          }
        }
        setView((current) => applyTail(current, page, reset || after === undefined))
      } catch (error) {
        if (!scope.signal.aborted && !request.signal.aborted) {
          setView((current) => ({ ...current, pending: false, tailError: asError(error) }))
        }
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
          queryKey: ["timeline-earlier-v2", path, windowId, generation, before],
          queryFn: () => getTimelinePage(path, request.signal, { kind: "earlier", before }),
          retry: false,
          staleTime: 0,
          gcTime: 0,
          networkMode: "always",
        })
        if (request.signal.aborted) return
        if (page.durable_through !== frozenCut) {
          throw new EarlierCursorError("历史切面已变化，请刷新时间线")
        }
        const next = page.continuation.kind === "earlier" ? page.continuation.before : null
        if (next !== null && (next === before || visited.has(next))) {
          throw new EarlierCursorError("历史翻页游标未推进")
        }
        visited.add(before)
        currentBefore = next
        setView((current) => {
          const merged = mergeTimelineItems(current.items, page.items, "older")
          return {
            ...current,
            items: merged,
            loadedSkills: mergeSkills(current.loadedSkills, page.loaded_skills),
            nextBefore: next,
            loadingOlder: false,
            olderResult: merged.length > current.items.length ? "loaded" : "empty",
            reloadSuggested: current.reloadSuggested || page.consistency === "reload_required",
          }
        })
      } catch (error) {
        if (!request.signal.aborted && error instanceof ApiError && error.status === 409) invalidate()
        else if (!request.signal.aborted) {
          setView((current) => ({
            ...current,
            loadingOlder: false,
            olderResult: undefined,
            olderError: asError(error),
          }))
        }
      } finally {
        if (olderRequest === request) olderRequest = undefined
      }
    }

    actions.current = {
      tail: queueTail,
      invalidate,
      sourceChanged: () => {
        tailRequest?.abort()
        olderRequest?.abort()
        if (refreshCursor && availability !== "waiting") invalidate()
        else queueTail(true)
      },
      older: (before) => {
        if (blocked || before !== currentBefore || olderRequest || resetQueued || resetRunning) return false
        void readOlder(before)
        return true
      },
    }

    void readTail()

    return () => {
      actions.current = null
      scope.abort()
      tailRequest?.abort()
      olderRequest?.abort()
      window.clearTimeout(timer)
    }
  }, [path, queryClient, windowId])

  useEffect(() => subscribe?.(() => actions.current?.tail()), [subscribe])

  const previousVersion = useRef(sourceVersion)
  useLayoutEffect(() => {
    if (previousVersion.current !== sourceVersion) {
      previousVersion.current = sourceVersion
      actions.current?.sourceChanged()
    }
  }, [sourceVersion])

  const sourceInvalidated = useCallback(() => actions.current?.invalidate(), [])
  const loadEarlier = useCallback(
    () => !view.reloadSuggested && view.nextBefore !== null && (actions.current?.older(view.nextBefore) ?? false),
    [view.nextBefore, view.reloadSuggested],
  )

  return {
    ...view,
    loadEarlier,
    sourceInvalidated,
    retryTail: () => actions.current?.tail(),
    resync: () => actions.current?.tail(true),
  }
}

function asError(error: unknown) {
  return error instanceof Error ? error : new Error(String(error))
}
