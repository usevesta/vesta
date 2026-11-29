import {
  memo,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
} from 'react'
import { useTranslation } from 'react-i18next'

import type { Widget } from '@/api/generated'
import { DashboardGrid, DashboardGridItem } from '@/components/dashboard/DashboardGrid'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import {
  autoScrollSpeed,
  createLongPress,
  jiggleOf,
  planReorder,
  scrollStepPx,
  type DragMemory,
  type TileSlot,
} from '@/editor/arrange'
import {
  holdsScroll,
  lockScroll,
  prefersReducedMotion,
  rememberScroll,
  restoreScroll,
  returnHeldTile,
  scrollParent,
  takeEnterLayout,
  takeHeldTile,
  trackPointer,
  vibrate,
} from '@/editor/arrange-gesture'
import type { TileDescription } from '@/editor/describe'
import { editDraft } from '@/editor/editor-store'
import type { DraftPage, DraftWidget, MoveBy } from '@/editor/model'
import { cn } from '@/lib/utils'

export interface ArrangeGridProps {
  page: DraftPage
  /** The everyday tile for a widget; shown as it is, but it cannot be used here. */
  renderWidget: (widget: Widget) => ReactNode
  describeEntry: (entry: DraftWidget) => TileDescription
  /** Tile last moved, resized or added. */
  highlightKey: string | null
  disabled: boolean
  /** A tile was tapped (or chosen with the keyboard): show what can be done with it. */
  onOptions: (entry: DraftWidget) => void
  onRemove: (entry: DraftWidget, index: number, name: string) => void
  onAdd: () => void
  /** A tile changed place by dragging or with the arrow keys (to say so out loud). */
  onMoved: (key: string) => void
}

/**
 * Touch: a finger resting this long picks the tile up. Long enough that
 * starting to scroll a page full of tiles is never taken for a pick-up.
 */
const PICK_DELAY_MS = 280
const PICK_SLOP_PX = 8
/** Mouse and pen: the tile comes along once the pointer moved this far. */
const DRAG_START_PX = 6
/** How much a picked tile grows. */
const LIFT = 1.04
const GLIDE_MS = 240
const SETTLE_MS = 200
const EASE = 'cubic-bezier(0.2, 0.8, 0.2, 1)'
/** Room kept under the last tile when the page scrolls by itself. */
const END_ROOM_PX = 24
/** After a drag, a finger lifting over a remove badge removes nothing. */
const BADGE_QUIET_MS = 400
/** After a drag, the tap that may follow is not a request for the tile's options. */
const QUIET_AFTER_DRAG_MS = 350

interface Drag {
  readonly key: string
  /** Its place when it was picked up. */
  readonly fromIndex: number
  x: number
  y: number
  /** Where inside the tile the finger holds it. */
  readonly grabX: number
  readonly grabY: number
  readonly startX: number
  readonly startY: number
  /** Finger position the tile was last placed for. */
  seenX: number
  seenY: number
  /** How far the page was scrolled then. */
  seenTop: number
  /** Time of the last frame, and the part of a pixel not scrolled yet. */
  lastFrame: number
  scrollCarry: number
  /** The press started on the remove badge. */
  readonly fromBadge: boolean
  moved: boolean
  memory: DragMemory | null
  frame: number
  readonly scroller: HTMLElement | null
  /** The scroller's own sideways overflow, put back when the tile is let go. */
  readonly overflowX: string
  readonly stop: () => void
}

/** Stop following the finger (the tile itself is dealt with by the caller). */
function release(state: Drag): void {
  cancelAnimationFrame(state.frame)
  state.stop()
  lockScroll(false)
  if (state.scroller !== null) state.scroller.style.overflowX = state.overflowX
}

/**
 * The everyday tile, to look at only: nothing in the home is switched from
 * here. A draft widget stays the same object until it is resized or
 * renamed, so tiles that only change place are not rendered again.
 */
const TileContent = memo(
  function TileContent({ widget, renderWidget }: { widget: Widget; renderWidget: (widget: Widget) => ReactNode }) {
    return (
      <div inert aria-hidden="true" className="pointer-events-none h-full">
        {renderWidget(widget)}
      </div>
    )
  },
  (before, after) => before.widget === after.widget,
)

function translate(dx: number, dy: number): string {
  return `translate3d(${dx.toFixed(1)}px, ${dy.toFixed(1)}px, 0)`
}

/**
 * A page while it is being arranged: the real tiles, jiggling. Hold a tile
 * and drag it to its new place; the others make room. A tap opens the
 * tile's options (also the way with a keyboard or a screen reader), the
 * badge on its corner removes it.
 *
 * Tiles keep their place in the grid while dragged: the grid lays the page
 * out for real after every change of order, and tiles only glide (with
 * transforms) from where they were to where they are.
 */
export function ArrangeGrid({
  page,
  renderWidget,
  describeEntry,
  highlightKey,
  disabled,
  onOptions,
  onRemove,
  onAdd,
  onMoved,
}: ArrangeGridProps) {
  const { t } = useTranslation()
  const pageId = page.id
  const tiles = useRef(new Map<string, HTMLDivElement>())
  /** Where the grid last put every tile. */
  const places = useRef(new Map<string, { left: number; top: number }>())
  const glides = useRef(new Map<string, Animation>())
  const gridWidth = useRef<number | null>(null)
  const order = useRef<readonly string[]>([])
  const drag = useRef<Drag | null>(null)
  const entered = useRef(false)
  /** A drag just ended: the tap that may follow is not a request for options. */
  const quiet = useRef(false)
  const badgeQuiet = useRef(false)
  /** Tiles settling into their slot after a drop: left alone until they are there. */
  const settling = useRef(new Set<string>())
  /** Tile to give the keyboard to once the one that had it is gone. */
  const focusNext = useRef<string | null>(null)
  const [draggingKey, setDraggingKey] = useState<string | null>(null)

  /** Put the dragged tile under the finger, wherever the grid has its slot now. */
  const place = () => {
    const state = drag.current
    const element = state === null ? undefined : tiles.current.get(state.key)
    const grid = element?.parentElement
    if (state === null || element === undefined || grid == null) return
    const origin = grid.getBoundingClientRect()
    const dx = state.x - origin.left - state.grabX - element.offsetLeft
    const dy = state.y - origin.top - state.grabY - element.offsetTop
    element.style.transform = `${translate(dx, dy)} scale(${String(LIFT)})`
  }

  /** Move the dragged tile to another place on the page when the finger is over one. */
  const reconsider = () => {
    const state = drag.current
    const grid = state === null ? null : tiles.current.get(state.key)?.parentElement
    if (state === null || grid == null) return
    const origin = grid.getBoundingClientRect()
    const slots: TileSlot[] = []
    for (const key of order.current) {
      const element = tiles.current.get(key)
      if (element === undefined) return
      slots.push({
        key,
        rect: { left: element.offsetLeft, top: element.offsetTop, width: element.offsetWidth, height: element.offsetHeight },
      })
    }
    const plan = planReorder({ x: state.x - origin.left, y: state.y - origin.top }, slots, state.key, state.memory)
    state.memory = plan.memory
    if (plan.toIndex !== null) editDraft({ type: 'reorderWidget', pageId, key: state.key, toIndex: plan.toIndex })
  }

  /** Once per frame while a tile is held: scroll near the edges, follow the finger. */
  const tick = (now: number) => {
    const state = drag.current
    if (state === null) return
    const elapsed = state.lastFrame === 0 ? 0 : now - state.lastFrame
    state.lastFrame = now
    let top = 0
    if (state.scroller !== null) {
      const box = state.scroller.getBoundingClientRect()
      const speed = autoScrollSpeed(state.y, box.top, box.bottom)
      let step = speed === 0 ? 0 : scrollStepPx(speed, elapsed) + state.scrollCarry
      if (step > 0) {
        // The tile in the hand reaches past the last tile: the page ends where the tiles end.
        const grid = tiles.current.get(state.key)?.parentElement
        const room = grid == null ? 0 : grid.getBoundingClientRect().bottom + END_ROOM_PX - box.bottom
        step = Math.max(0, Math.min(step, room))
      }
      // Whole pixels now, the rest with the next frame.
      const whole = Math.trunc(step)
      state.scrollCarry = step - whole
      if (whole !== 0) state.scroller.scrollTop += whole
      top = state.scroller.scrollTop
    }
    // Also when the page scrolled without us (a wheel, another finger).
    if (top !== state.seenTop || state.x !== state.seenX || state.y !== state.seenY) {
      state.seenTop = top
      state.seenX = state.x
      state.seenY = state.y
      place()
      reconsider()
    }
    state.frame = requestAnimationFrame(tick)
  }

  const endDrag = () => {
    const state = drag.current
    if (state === null) return
    drag.current = null
    release(state)
    if (state.moved) {
      quiet.current = true
      window.setTimeout(() => {
        quiet.current = false
      }, QUIET_AFTER_DRAG_MS)
    }
    if (state.moved || !state.fromBadge) {
      badgeQuiet.current = true
      window.setTimeout(() => {
        badgeQuiet.current = false
      }, BADGE_QUIET_MS)
    }
    setDraggingKey(null)

    const element = tiles.current.get(state.key)
    if (element !== undefined) {
      const from = element.style.transform
      element.style.transform = ''
      if (from !== '' && !prefersReducedMotion()) {
        // Stay above the neighbours until it has settled into its slot.
        element.style.zIndex = '30'
        const settle = element.animate([{ transform: from }, { transform: 'none' }], { duration: SETTLE_MS, easing: EASE })
        settling.current.add(state.key)
        const settled = () => {
          element.style.zIndex = ''
          settling.current.delete(state.key)
        }
        settle.addEventListener('finish', settled)
        settle.addEventListener('cancel', settled)
        glides.current.set(state.key, settle)
      }
    }
    if (order.current.indexOf(state.key) !== state.fromIndex) onMoved(state.key)
  }

  const beginDrag = (
    key: string,
    pointer: { readonly id: number; readonly x: number; readonly y: number },
    grab: { readonly x: number; readonly y: number } | null,
    source: EventTarget | null,
    /** The pointer already travelled to start this drag (mouse, pen): it is no tap. */
    travelled = false,
  ) => {
    const element = tiles.current.get(key)
    if (element === undefined || drag.current !== null) return
    glides.current.get(key)?.cancel()
    const box = element.getBoundingClientRect()
    const scroller = scrollParent(element)
    // A new press means this drag is over, even if its end never arrived.
    const superseded = (event: PointerEvent) => {
      if (event.isPrimary) endDrag()
    }
    const stopTracking = trackPointer(pointer.id, source, {
      onMove: (event) => {
        if (event.buttons === 0) {
          // Let go where no event told us (outside the window).
          endDrag()
          return
        }
        state.x = event.clientX
        state.y = event.clientY
        if (Math.hypot(state.x - state.startX, state.y - state.startY) > DRAG_START_PX) state.moved = true
      },
      onEnd: endDrag,
    })
    const state: Drag = {
      key,
      fromIndex: order.current.indexOf(key),
      x: pointer.x,
      y: pointer.y,
      grabX: grab === null ? pointer.x - box.left : Math.min(Math.max(grab.x, 0), box.width),
      grabY: grab === null ? pointer.y - box.top : Math.min(Math.max(grab.y, 0), box.height),
      startX: pointer.x,
      startY: pointer.y,
      seenX: Number.NaN,
      seenY: Number.NaN,
      seenTop: Number.NaN,
      lastFrame: 0,
      scrollCarry: 0,
      fromBadge: source instanceof Element && source.closest('[data-arrange-remove]') !== null,
      moved: travelled,
      memory: null,
      frame: 0,
      scroller,
      overflowX: scroller?.style.overflowX ?? '',
      stop: () => {
        stopTracking()
        window.removeEventListener('pointerdown', superseded, true)
      },
    }
    window.addEventListener('pointerdown', superseded, true)
    drag.current = state
    // A tile carried past the side must not make the page scroll sideways.
    if (scroller !== null) scroller.style.overflowX = 'hidden'
    lockScroll(true)
    vibrate()
    setDraggingKey(key)
    place()
    state.frame = requestAnimationFrame(tick)
  }

  /** A press on a tile: it becomes a drag once it is clearly not a tap or a scroll. */
  const onTilePointerDown = (event: ReactPointerEvent<HTMLDivElement>, key: string) => {
    if (disabled || drag.current !== null || !event.isPrimary || event.button !== 0) return
    const source = event.target
    // Only presses on the tile itself (not ones React passes on from a dialog).
    if (!(source instanceof Node) || !event.currentTarget.contains(source)) return
    const { pointerId, pointerType } = event
    const startX = event.clientX
    const startY = event.clientY
    let x = startX
    let y = startY
    const pick = () => {
      stop()
      beginDrag(key, { id: pointerId, x, y }, null, source, hold === null)
    }
    const hold =
      pointerType === 'touch' ? createLongPress({ onLongPress: pick, delayMs: PICK_DELAY_MS, slopPx: PICK_SLOP_PX }) : null
    const stop = trackPointer(pointerId, source, {
      onMove: (moved) => {
        if (moved.buttons === 0) {
          // Let go where no event told us: this press is over.
          hold?.cancel()
          stop()
          return
        }
        x = moved.clientX
        y = moved.clientY
        if (hold !== null) hold.move(x, y)
        else if (Math.hypot(x - startX, y - startY) > DRAG_START_PX) pick()
      },
      onEnd: () => {
        hold?.cancel()
      },
    })
    hold?.start(x, y)
  }

  const onTileKey = (event: KeyboardEvent<HTMLButtonElement>, key: string) => {
    let by: MoveBy
    if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') by = -1
    else if (event.key === 'ArrowRight' || event.key === 'ArrowDown') by = 1
    else return
    event.preventDefault()
    const before = order.current.indexOf(key)
    editDraft({ type: 'moveWidget', pageId, key, by })
    if (before + by >= 0 && before + by < order.current.length) onMoved(key)
  }

  // After every render: let tiles glide from where they were to where the
  // grid has put them now, and keep the dragged tile under the finger.
  useLayoutEffect(() => {
    const first = !entered.current
    entered.current = true
    order.current = page.widgets.map((entry) => entry.key)
    // The everyday screen was scrolled: this one starts at the same place.
    if (first) restoreScroll()
    const before = first ? takeEnterLayout(pageId) : null

    const grid = tiles.current.values().next().value?.parentElement ?? null
    const origin = grid?.getBoundingClientRect()
    const width = grid?.offsetWidth ?? null
    // A grid that changed width (the tablet was turned) lays everything out anew: no glide.
    const comparable = gridWidth.current === null || gridWidth.current === width
    gridWidth.current = width
    const animate = !prefersReducedMotion()

    page.widgets.forEach((entry, index) => {
      const element = tiles.current.get(entry.key)
      if (element === undefined) return
      const now = { left: element.offsetLeft, top: element.offsetTop }
      const was = places.current.get(entry.key)
      places.current.set(entry.key, now)
      if (entry.key === drag.current?.key || settling.current.has(entry.key)) return

      let dx = 0
      let dy = 0
      const enteredFrom = before?.[index]
      if (enteredFrom !== undefined) {
        const box = element.getBoundingClientRect()
        dx = enteredFrom.left - box.left
        dy = enteredFrom.top - box.top
      } else if (was !== undefined && comparable) {
        dx = was.left - now.left
        dy = was.top - now.top
      }
      const running = glides.current.get(entry.key)
      if (running?.playState === 'running' && origin !== undefined) {
        // Still gliding from an earlier move: go on from where it is on the screen.
        const box = element.getBoundingClientRect()
        dx += box.left - origin.left - now.left
        dy += box.top - origin.top - now.top
      }
      if (Math.abs(dx) < 0.5 && Math.abs(dy) < 0.5) return
      running?.cancel()
      if (!animate) return
      glides.current.set(
        entry.key,
        element.animate([{ transform: translate(dx, dy) }, { transform: 'none' }], { duration: GLIDE_MS, easing: EASE }),
      )
    })
    for (const key of places.current.keys()) {
      if (!order.current.includes(key)) {
        places.current.delete(key)
        glides.current.delete(key)
      }
    }

    place()

    const next = focusNext.current
    if (next !== null) {
      focusNext.current = null
      tiles.current.get(next)?.querySelector<HTMLElement>('[data-slot="arrange-tile-button"]')?.focus({ preventScroll: true })
    }
  })

  useEffect(() => {
    // The everyday screen went away with whatever had the focus: the keyboard starts at the first tile.
    if (document.activeElement !== null && document.activeElement !== document.body) return
    const firstKey = order.current[0]
    if (firstKey === undefined) return
    tiles.current.get(firstKey)?.querySelector<HTMLElement>('[data-slot="arrange-tile-button"]')?.focus({ preventScroll: true })
  }, [])

  // Arranging started by holding a tile on the everyday screen, and the
  // finger is still down: go straight on dragging that tile.
  useLayoutEffect(() => {
    const elements = tiles.current
    const held = takeHeldTile(pageId)
    const heldKey = held?.down === true ? order.current[held.index] : undefined
    if (held !== null && heldKey !== undefined) {
      beginDrag(heldKey, { id: held.pointerId, x: held.x, y: held.y }, { x: held.grabX, y: held.grabY }, held.source)
    }
    return () => {
      // The screen that comes next starts where this one was scrolled to.
      rememberScroll()
      // Leaving while a tile is in the hand: let go of it.
      const state = drag.current
      if (state === null) return
      drag.current = null
      release(state)
      setDraggingKey(null)
      const element = elements.get(state.key)
      if (element !== undefined) element.style.transform = ''
      // React mounts twice in development: the second time finds the hold again.
      if (held !== null && state.key === heldKey) returnHeldTile(held)
    }
    // Once, when arranging starts.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const highlighted = page.widgets.find((entry) => entry.key === highlightKey)
  const highlightPlace =
    highlighted === undefined
      ? ''
      : `${String(page.widgets.indexOf(highlighted))}:${String(highlighted.widget.col_span)}x${String(highlighted.widget.row_span)}`
  useEffect(() => {
    // Keep the tile in view after it moved, grew or was added (not while a finger holds one).
    if (highlightKey === null || drag.current !== null) return
    tiles.current.get(highlightKey)?.scrollIntoView({ block: 'nearest', behavior: prefersReducedMotion() ? 'auto' : 'smooth' })
  }, [highlightKey, highlightPlace])

  return (
    <DashboardGrid columns={page.grid_columns} keepOrder className="relative pt-2">
      {page.widgets.map((entry, index) => {
        const { key, widget } = entry
        const { name } = describeEntry(entry)
        const jiggle = jiggleOf(index, widget.col_span)
        const dragging = draggingKey === key
        const motion = {
          '--jiggle-angle': `${String(jiggle.angleDeg)}deg`,
          '--jiggle-duration': `${String(jiggle.durationMs)}ms`,
          '--jiggle-delay': `${String(jiggle.delayMs)}ms`,
        } as CSSProperties
        return (
          <DashboardGridItem
            key={key}
            ref={(element) => {
              if (element === null) return undefined
              tiles.current.set(key, element)
              holdsScroll(element)
              return () => {
                tiles.current.delete(key)
              }
            }}
            colSpan={widget.col_span}
            rowSpan={widget.row_span}
            data-arrange-tile={key}
            data-dragging={dragging || undefined}
            className={cn('arrange-tile relative touch-pan-y', dragging && 'z-30 will-change-transform')}
            onPointerDown={(event) => {
              onTilePointerDown(event, key)
            }}
          >
            <div
              className={cn(
                'arrange-jiggle relative h-full rounded-xl transition-shadow',
                dragging && 'shadow-2xl',
                highlightKey === key && !dragging && 'ring-2 ring-primary/50',
              )}
              style={motion}
            >
              <TileContent widget={widget} renderWidget={renderWidget} />
              <button
                type="button"
                data-slot="arrange-tile-button"
                className={cn(
                  'absolute inset-0 rounded-xl outline-none focus-visible:ring-4 focus-visible:ring-ring',
                  dragging ? 'cursor-grabbing' : 'cursor-grab',
                )}
                aria-label={t('editor.tile.change', { name })}
                disabled={disabled}
                onClick={() => {
                  if (quiet.current) return
                  onOptions(entry)
                }}
                onKeyDown={(event) => {
                  onTileKey(event, key)
                }}
              />
              <button
                type="button"
                data-arrange-remove
                className={cn(
                  // Mostly outside the tile: its title and icon stay a place to grab it by.
                  'group absolute -top-6 -left-6 z-10 flex size-12 items-end justify-end outline-none transition-opacity',
                  draggingKey !== null && 'pointer-events-none opacity-0',
                )}
                aria-label={t('editor.tile.removeLabel', { name })}
                disabled={disabled}
                onClick={(event) => {
                  if (badgeQuiet.current) return
                  // The badge goes away with its tile: the keyboard goes on from the neighbour.
                  if (event.currentTarget === document.activeElement) {
                    focusNext.current = page.widgets[index + 1]?.key ?? page.widgets[index - 1]?.key ?? null
                  }
                  onRemove(entry, index, name)
                }}
              >
                <span className="flex size-8 items-center justify-center rounded-full border border-border bg-foreground text-background shadow-md group-focus-visible:ring-4 group-focus-visible:ring-ring">
                  <Icon name="close" className="size-5" />
                </span>
              </button>
            </div>
          </DashboardGridItem>
        )
      })}
      <DashboardGridItem colSpan={1} rowSpan={1}>
        <Button
          variant="outline"
          className="h-full min-h-36 w-full flex-col gap-2 rounded-xl border-2 border-dashed text-lg"
          disabled={disabled}
          onClick={onAdd}
        >
          <Icon name="add" className="size-8" />
          {t('editor.add')}
        </Button>
      </DashboardGridItem>
    </DashboardGrid>
  )
}
