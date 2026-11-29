/**
 * Arranging tiles by hand, the pure parts: recognising "press and hold",
 * and deciding where a dragged tile goes. No DOM and no React, so both can
 * be tested; `arrange-gesture.ts` and `ArrangeGrid.tsx` wire them to
 * pointer events.
 */

// ---------------------------------------------------------------------------
// Press and hold
// ---------------------------------------------------------------------------

/** How long a finger rests on a tile before the screen can be arranged. */
export const LONG_PRESS_MS = 500
/** A finger that travels further than this is scrolling, not holding. */
export const LONG_PRESS_SLOP_PX = 10

export interface LongPressOptions {
  readonly onLongPress: () => void
  readonly delayMs?: number
  readonly slopPx?: number
}

export interface LongPress {
  /** The finger went down at this point. */
  start: (x: number, y: number) => void
  /** The finger is now here; too far from where it went down cancels the hold. */
  move: (x: number, y: number) => void
  /** The finger left, the page scrolled, or something else took over. */
  cancel: () => void
  /** The hold completed (stays true until the next `start`). */
  readonly fired: boolean
  /** Waiting for the hold to complete. */
  readonly pending: boolean
}

export function createLongPress({
  onLongPress,
  delayMs = LONG_PRESS_MS,
  slopPx = LONG_PRESS_SLOP_PX,
}: LongPressOptions): LongPress {
  let timer: ReturnType<typeof setTimeout> | null = null
  let fired = false
  let startX = 0
  let startY = 0

  const cancel = () => {
    if (timer !== null) clearTimeout(timer)
    timer = null
  }

  return {
    start(x, y) {
      cancel()
      fired = false
      startX = x
      startY = y
      timer = setTimeout(() => {
        timer = null
        fired = true
        onLongPress()
      }, delayMs)
    },
    move(x, y) {
      if (timer !== null && Math.hypot(x - startX, y - startY) > slopPx) cancel()
    },
    cancel,
    get fired() {
      return fired
    },
    get pending() {
      return timer !== null
    },
  }
}

/**
 * Controls that are themselves dragged or typed into: a hold on them never
 * arranges the screen (dimming a light must stay a slow, careful drag).
 */
export const NO_LONG_PRESS_SELECTOR =
  '[role="slider"], [data-slot^="slider"], input, textarea, select, [contenteditable="true"], [data-no-arrange]'

/** The one method of `Element` this needs (so tests need no DOM). */
export interface ClosestTarget {
  closest: (selector: string) => unknown
}

/** A hold that starts on `target` may arrange the screen. */
export function allowsLongPress(target: ClosestTarget | null): boolean {
  return target !== null && target.closest(NO_LONG_PRESS_SELECTOR) === null
}

// ---------------------------------------------------------------------------
// Where a dragged tile goes
// ---------------------------------------------------------------------------

export interface Point {
  readonly x: number
  readonly y: number
}

/** A tile's box where the grid laid it out (not where an animation shows it). */
export interface Rect {
  readonly left: number
  readonly top: number
  readonly width: number
  readonly height: number
}

export interface TileSlot {
  readonly key: string
  readonly rect: Rect
}

/**
 * What the last move left behind, to keep tiles from flickering: where the
 * finger was, and the tile that just made room (it now sits under or next
 * to the finger and must not trade places straight back).
 */
export interface DragMemory {
  readonly x: number
  readonly y: number
  readonly avoidKey: string | null
}

export interface ReorderPlan {
  /** New place of the dragged tile on the page; null: stay. */
  readonly toIndex: number | null
  readonly memory: DragMemory | null
}

/** The finger travels at least this far between two moves of the same drag. */
export const REORDER_TRAVEL_PX = 12
/** A tile makes room once the finger is inside this middle part of it (per side). */
export const REORDER_CORE_INSET = 0.22

function contains(rect: Rect, point: Point, inset = 0): boolean {
  const dx = rect.width * inset
  const dy = rect.height * inset
  return (
    point.x >= rect.left + dx &&
    point.x <= rect.left + rect.width - dx &&
    point.y >= rect.top + dy &&
    point.y <= rect.top + rect.height - dy
  )
}

/**
 * Decide whether the dragged tile changes place. `tiles` are all tiles of
 * the page in page order (the dragged one included, at the place it holds
 * now), `point` is the finger, both in the same coordinates.
 *
 * The dragged tile takes the place of the tile whose middle the finger is
 * over; past the last tile it goes to the end. Tiles have different sizes,
 * so after a move another tile may end up under the finger: `memory` keeps
 * the layout calm until the finger has really moved on.
 */
export function planReorder(
  point: Point,
  tiles: readonly TileSlot[],
  draggedKey: string,
  memory: DragMemory | null,
): ReorderPlan {
  const from = tiles.findIndex((tile) => tile.key === draggedKey)
  if (from < 0) return { toIndex: null, memory }

  let next = memory
  if (next?.avoidKey != null) {
    const avoided = tiles.find((tile) => tile.key === next?.avoidKey)
    // The finger left the tile that made room: it may be passed again.
    if (avoided === undefined || !contains(avoided.rect, point)) next = { ...next, avoidKey: null }
  }
  if (next !== null && Math.hypot(point.x - next.x, point.y - next.y) < REORDER_TRAVEL_PX) {
    return { toIndex: null, memory: next }
  }

  let to = tiles.findIndex((tile) => tile.key !== draggedKey && contains(tile.rect, point, REORDER_CORE_INSET))
  if (to < 0) {
    const last = tiles[tiles.length - 1]
    const own = tiles[from]
    if (last === undefined || own === undefined || last.key === draggedKey || contains(own.rect, point)) {
      return { toIndex: null, memory: next }
    }
    const below = point.y > last.rect.top + last.rect.height
    const after = point.y >= last.rect.top && point.x > last.rect.left + last.rect.width
    if (!below && !after) return { toIndex: null, memory: next }
    to = tiles.length - 1
  }

  const target = tiles[to]
  if (target === undefined || target.key === next?.avoidKey) return { toIndex: null, memory: next }
  return { toIndex: to, memory: { x: point.x, y: point.y, avoidKey: target.key } }
}

/**
 * How fast to scroll (px per 1/60 s, negative: up) while a tile is held near
 * the top or bottom edge of the scrolling area; 0 away from the edges.
 */
export function autoScrollSpeed(y: number, top: number, bottom: number, edge = 72, max = 16): number {
  if (bottom - top < edge * 2) return 0
  if (y < top + edge) return -Math.ceil(max * Math.min(1, (top + edge - y) / edge))
  if (y > bottom - edge) return Math.ceil(max * Math.min(1, (y - (bottom - edge)) / edge))
  return 0
}

/**
 * How far to scroll after `elapsedMs` at `speed` (px per 1/60 s): the same
 * distance per second whatever the screen's refresh rate, and no leap after
 * a long frame.
 */
export function scrollStepPx(speed: number, elapsedMs: number): number {
  if (!Number.isFinite(elapsedMs) || elapsedMs <= 0) return 0
  return (speed * Math.min(elapsedMs, 50)) / (1000 / 60)
}

/**
 * Jiggle of the tile at `index`: big tiles turn less (their corners travel
 * further), and neighbours are out of step so the page does not sway as one.
 */
export function jiggleOf(index: number, colSpan: number): { angleDeg: number; durationMs: number; delayMs: number } {
  const span = Number.isFinite(colSpan) ? Math.max(1, Math.floor(colSpan)) : 1
  const durationMs = 220 + ((index * 37) % 5) * 18
  return {
    angleDeg: Math.round((0.9 / span) * 100) / 100,
    durationMs,
    delayMs: -((index * 97) % durationMs),
  }
}
