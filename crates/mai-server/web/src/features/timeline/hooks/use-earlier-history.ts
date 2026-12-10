import { useCallback, useEffect, useRef, useState } from "react"

import type { useTimelineWindow } from "./use-timeline-window"

const TOP_THRESHOLD_PX = 96
const MAX_AUTO_PAGES = 3
const WHEEL_GESTURE_GAP_MS = 180
const TOUCH_SLOP_PX = 12

/**
 * 借鉴 Anywork 满屏补载语义：只观察 Virtuoso 滚动轴；
 * 视口未填满或用户主动接近顶部时按有限预算自动续页，超预算后等待明确向上意图或按钮触发。
 */
export function useEarlierHistory(
  { nextBefore, loadEarlier, loadingOlder, olderError, viewKey }: ReturnType<typeof useTimelineWindow>,
  unavailable: boolean,
) {
  const [scroller, setScroller] = useState<HTMLElement | null>(null)
  const [nearTop, setNearTop] = useState(false)
  const [measurement, setMeasurement] = useState(0)
  const [limited, setLimited] = useState(false)
  const burst = useRef({ viewKey, used: 0, lastCursor: null as string | null, canContinue: false })

  const scrollerRef = useCallback((node: HTMLElement | Window | null) => {
    setScroller(node instanceof HTMLElement ? node : null)
  }, [])
  const onMeasured = useCallback(() => setMeasurement((previous) => previous + 1), [])

  useEffect(() => {
    if (!scroller) return
    let previousTop = scroller.scrollTop
    const onScroll = () => {
      const top = scroller.scrollTop
      if (top > TOP_THRESHOLD_PX) {
        if (burst.current.used < MAX_AUTO_PAGES) burst.current.used = 0
        setNearTop(false)
      } else if (top < previousTop) {
        setNearTop(true)
      }
      previousTop = top
    }
    scroller.addEventListener("scroll", onScroll, { passive: true })
    const stopObservingIntent = observeEarlierIntent(scroller, () => {
      const current = burst.current
      if (!current.canContinue || scroller.scrollTop > TOP_THRESHOLD_PX) return false
      current.canContinue = false
      current.used = 0
      setLimited(false)
      setNearTop(true)
      onMeasured()
      return true
    })
    const observer = new ResizeObserver(onMeasured)
    observer.observe(scroller)
    return () => {
      scroller.removeEventListener("scroll", onScroll)
      stopObservingIntent()
      observer.disconnect()
    }
  }, [scroller, onMeasured])

  useEffect(() => {
    burst.current.canContinue = false
    if (burst.current.viewKey !== viewKey) {
      burst.current = { viewKey, used: 0, lastCursor: null, canContinue: false }
      setNearTop(false)
      setLimited(false)
      return
    }
    if (!scroller || nextBefore === null || loadingOlder || olderError || unavailable) return
    const frame = requestAnimationFrame(() => {
      if (!scroller.isConnected || scroller.clientHeight === 0) return
      const { scrollTop, scrollHeight, clientHeight } = scroller
      const fitsViewport = scrollHeight <= clientHeight + 1
      const current = burst.current
      if (current.used >= MAX_AUTO_PAGES) {
        current.canContinue = true
        setLimited(true)
        return
      }
      if (!fitsViewport && !(nearTop && scrollTop <= TOP_THRESHOLD_PX)) return
      if (current.lastCursor === nextBefore || !loadEarlier()) return
      current.lastCursor = nextBefore
      current.used += 1
    })
    return () => cancelAnimationFrame(frame)
  }, [scroller, nextBefore, loadEarlier, loadingOlder, olderError, viewKey, nearTop, measurement, unavailable])

  return { scrollerRef, onMeasured, limited }
}

function observeEarlierIntent(scroller: HTMLElement, continueEarlier: () => boolean) {
  let lastWheel = -Infinity
  let wheelUsed = false
  let touchStart: Touch | undefined

  const onWheel = (event: WheelEvent) => {
    if (!event.isTrusted || event.defaultPrevented || event.ctrlKey || event.shiftKey || event.metaKey) return
    if (event.deltaY >= 0 || -event.deltaY <= Math.abs(event.deltaX)) return
    if (event.timeStamp - lastWheel > WHEEL_GESTURE_GAP_MS) wheelUsed = false
    lastWheel = event.timeStamp
    if (!wheelUsed && continueEarlier()) wheelUsed = true
  }
  const onTouchStart = (event: TouchEvent) => {
    touchStart = event.isTrusted && event.touches.length === 1 ? event.touches[0] : undefined
  }
  const onTouchMove = (event: TouchEvent) => {
    if (!touchStart || !event.isTrusted || event.defaultPrevented) return
    if (event.touches.length !== 1 || event.touches[0].identifier !== touchStart.identifier) {
      touchStart = undefined
      return
    }
    const touch = event.touches[0]
    const dy = touch.clientY - touchStart.clientY
    if (dy >= TOUCH_SLOP_PX && dy > Math.abs(touch.clientX - touchStart.clientX) && continueEarlier()) {
      touchStart = undefined
    }
  }
  const endTouch = () => { touchStart = undefined }
  const onKeyDown = (event: KeyboardEvent) => {
    if (!event.isTrusted || event.defaultPrevented || event.target !== scroller || event.repeat || event.isComposing) return
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
    if (event.key === "ArrowUp" || event.key === "PageUp" || event.key === "Home") continueEarlier()
  }

  scroller.addEventListener("wheel", onWheel, { passive: true })
  scroller.addEventListener("touchstart", onTouchStart, { passive: true })
  scroller.addEventListener("touchmove", onTouchMove, { passive: true })
  scroller.addEventListener("touchend", endTouch, { passive: true })
  scroller.addEventListener("touchcancel", endTouch, { passive: true })
  scroller.addEventListener("keydown", onKeyDown, { passive: true })
  return () => {
    scroller.removeEventListener("wheel", onWheel)
    scroller.removeEventListener("touchstart", onTouchStart)
    scroller.removeEventListener("touchmove", onTouchMove)
    scroller.removeEventListener("touchend", endTouch)
    scroller.removeEventListener("touchcancel", endTouch)
    scroller.removeEventListener("keydown", onKeyDown)
  }
}
