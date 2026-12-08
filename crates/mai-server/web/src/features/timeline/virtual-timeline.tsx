import { ArrowDown } from "lucide-react"
import { useRef, useState, type ReactNode } from "react"
import { Virtuoso, type ContextProp, type VirtuosoHandle } from "react-virtuoso"

import { Button } from "@/components/ui/button"

import { THREAD_READING_AXIS } from "../thread/thread-reading-axis"

const FIRST_INDEX = 1_000_000_000
const INITIAL_POSITION = { index: "LAST", align: "end" } as const

const entryKey = (_index: number, entry: { key: string }) => entry.key

function EmptyTimeline({ context }: ContextProp<ReactNode>) {
  return <div className={THREAD_READING_AXIS}>{context}</div>
}

const listComponents = { EmptyPlaceholder: EmptyTimeline }

/** Thread 工作区有自己的滚动区域；嵌在 Sheet/Drawer 里的时间线继续使用父级滚动。 */
export function VirtualTimeline<Entry extends { key: string }>({ entries, renderEntry, empty, scrollerRef, onMeasured }: {
  entries: Entry[]
  renderEntry(entry: Entry): ReactNode
  empty: ReactNode
  scrollerRef(node: HTMLElement | Window | null): void
  onMeasured(): void
}) {
  const list = useRef<VirtuosoHandle>(null)
  const [atBottom, setAtBottom] = useState(true)
  const [jumpFocused, setJumpFocused] = useState(false)
  const firstKey = entries[0]?.key
  const [head, setHead] = useState({ key: firstKey, index: FIRST_INDEX })

  let firstItemIndex = head.index
  if (firstKey !== head.key) {
    // Virtuoso 要求前插的索引变化与 data 同一次提交；按投影后的条目而非原始 item 计数。
    const prepended = head.key ? entries.findIndex((entry) => entry.key === head.key) : -1
    firstItemIndex = prepended > 0 ? head.index - prepended : head.index
    setHead({ key: firstKey, index: firstItemIndex })
  }

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <Virtuoso
        key={entries.length ? "entries" : "empty"}
        ref={list}
        scrollerRef={scrollerRef}
        totalListHeightChanged={onMeasured}
        tabIndex={0}
        className="min-h-0 min-w-0 flex-1 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
        components={listComponents}
        context={empty}
        data={entries}
        firstItemIndex={firstItemIndex}
        initialTopMostItemIndex={entries.length ? INITIAL_POSITION : 0}
        computeItemKey={entryKey}
        followOutput
        atBottomStateChange={setAtBottom}
        increaseViewportBy={160}
        itemContent={(_index, entry) => <div className={`${THREAD_READING_AXIS} flex flex-col gap-1 py-2.5`}>{renderEntry(entry)}</div>}
      />
      <div className={`${THREAD_READING_AXIS} pointer-events-none relative h-0 shrink-0`}>
        {entries.length > 0 && (!atBottom || jumpFocused) && (
          <Button type="button" variant="outline" size="sm" aria-disabled={atBottom}
            className="pointer-events-auto absolute end-3 bottom-3 z-10 rounded-full bg-background shadow-sm sm:end-6"
            onFocus={() => setJumpFocused(true)} onBlur={() => setJumpFocused(false)}
            onClick={() => { if (!atBottom) list.current?.scrollToIndex(INITIAL_POSITION) }}>
            <ArrowDown data-icon="inline-start" aria-hidden="true" />
            Jump to latest
          </Button>
        )}
      </div>
    </div>
  )
}
