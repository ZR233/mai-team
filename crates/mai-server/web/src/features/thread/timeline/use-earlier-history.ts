import { useCallback, useEffect, useRef, useState } from "react"

import type { useTimelineWindow } from "./use-timeline-window"

const TOP_THRESHOLD_PX = 96
const MAX_AUTO_PAGES = 3
const WHEEL_GESTURE_GAP_MS = 180
const TOUCH_SLOP_PX = 12

/** 只观察 Virtuoso 自有滚动轴。一次接近顶部最多补少量页，空页也计入预算。 */
export function useEarlierHistory({
  nextBefore, loadEarlier, loadingOlder, olderError, viewKey,
}: ReturnType<typeof useTimelineWindow>, unavailable: boolean) {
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
        // 普通滚动（包括 Virtuoso 调整锚点）不能重开已经用完的批次。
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
        // 即使短列表完全滚不动，也允许真实的向上意图在顶部继续。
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

/** 在同一滚动容器监听边界处不产生 scroll 的输入，不拦截浏览器默认滚动。 */
function observeEarlierIntent(scroller: HTMLElement, continueEarlier: () => boolean) {
  let lastWheel = -Infinity
  let wheelUsed = false
  let touchStart: Touch | undefined

  const onWheel = (event: WheelEvent) => {
    if (!event.isTrusted || event.defaultPrevented || event.ctrlKey || event.shiftKey || event.metaKey) return
    if (event.deltaY >= 0 || -event.deltaY <= Math.abs(event.deltaX)) return
    if (event.timeStamp - lastWheel > WHEEL_GESTURE_GAP_MS) wheelUsed = false
    lastWheel = event.timeStamp
    // 同一串滚轮事件（包括触控板惯性）最多重开一次。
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
    // 手指向下拖动，内容向更早的位置滚动。
    const dy = touch.clientY - touchStart.clientY
    if (dy >= TOUCH_SLOP_PX && dy > Math.abs(touch.clientX - touchStart.clientX) && continueEarlier()) touchStart = undefined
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
