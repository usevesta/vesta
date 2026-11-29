/**
 * Pointer plumbing for arranging the screen by hand, shared by the everyday
 * screen (press and hold a tile to start) and the arrange grid (drag).
 *
 * Holding a tile on the everyday screen swaps that screen for the arrange
 * screen under the finger. The finger stays down through the swap, so the
 * hold is handed over here: the arrange grid picks up the same tile and the
 * gesture goes straight on into a drag.
 */
import { allowsLongPress, createLongPress, type Rect } from '@/editor/arrange'

// ---------------------------------------------------------------------------
// Scrolling stands still while a tile is held
// ---------------------------------------------------------------------------

let scrollLocked = false

/** While locked, a moving finger drags the tile instead of scrolling the page. */
export function lockScroll(locked: boolean): void {
  scrollLocked = locked
}

function blockScroll(event: TouchEvent): void {
  if (scrollLocked && event.cancelable) event.preventDefault()
}

/**
 * Ref callback for tiles that can be held. The listener is never removed on
 * purpose: it does nothing unless a tile is held, and a touch keeps going to
 * the element it started on even after that element left the page (where
 * the listener on the document below no longer hears it).
 */
export function holdsScroll(element: HTMLElement | null): void {
  element?.addEventListener('touchmove', blockScroll, { passive: false })
}

// Everywhere else on the page: while a tile is held, no finger scrolls (a
// second finger or a palm on the header would hand the gesture to the browser).
if (typeof document !== 'undefined') {
  document.addEventListener('touchmove', blockScroll, { passive: false, capture: true })
}

function tileScroller(): HTMLElement | null {
  const grid = document.querySelector<HTMLElement>('[data-slot="dashboard-grid"]')
  return grid === null ? null : scrollParent(grid)
}

/** How far the page was scrolled, carried over while the screen is swapped. */
let carriedScroll: number | null = null

/** Remember how far the page is scrolled, before the screen under it is swapped. */
export function rememberScroll(): void {
  const scroller = tileScroller()
  if (scroller !== null) carriedScroll = scroller.scrollTop
}

/**
 * Scroll the (new) page to where the old one was. `keep`: another swap
 * follows (arrange mode is still loading), so it is restored once more.
 */
export function restoreScroll(keep = false): void {
  if (carriedScroll === null) return
  const scroller = tileScroller()
  if (scroller !== null && scroller.scrollTop !== carriedScroll) scroller.scrollTop = carriedScroll
  if (!keep) carriedScroll = null
}

/** The nearest ancestor that scrolls up and down. */
export function scrollParent(element: HTMLElement): HTMLElement | null {
  for (let parent = element.parentElement; parent !== null; parent = parent.parentElement) {
    const { overflowY } = getComputedStyle(parent)
    if (overflowY === 'auto' || overflowY === 'scroll') return parent
  }
  return null
}

/** A short buzz where the device can (most phones; no tablets or iPhones). */
export function vibrate(): void {
  try {
    ;(navigator as Partial<Navigator>).vibrate?.(12)
  } catch {
    // Not allowed here: arranging works the same without it.
  }
}

export function prefersReducedMotion(): boolean {
  return typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches
}

// ---------------------------------------------------------------------------
// Following one finger
// ---------------------------------------------------------------------------

export interface PointerTrack {
  readonly onMove: (event: PointerEvent) => void
  /** The finger lifted, or the browser took the gesture away. */
  readonly onEnd: (event: PointerEvent) => void
}

/**
 * Follow pointer `pointerId` until it lifts. Listens on the window and on
 * `source` (what the finger went down on): once `source` has left the page
 * its events no longer reach the window. Returns a function that stops.
 */
export function trackPointer(pointerId: number, source: EventTarget | null, { onMove, onEnd }: PointerTrack): () => void {
  let last: Event | null = null
  const fresh = (event: Event): event is PointerEvent => {
    if (event === last || !(event instanceof PointerEvent) || event.pointerId !== pointerId) return false
    last = event
    return true
  }
  const move = (event: Event) => {
    if (fresh(event)) onMove(event)
  }
  const end = (event: Event) => {
    if (!fresh(event)) return
    stop()
    onEnd(event)
  }
  const targets: EventTarget[] = source === null ? [window] : [window, source]
  const stop = () => {
    for (const target of targets) {
      target.removeEventListener('pointermove', move, { capture: true })
      target.removeEventListener('pointerup', end, { capture: true })
      target.removeEventListener('pointercancel', end, { capture: true })
    }
  }
  for (const target of targets) {
    target.addEventListener('pointermove', move, { capture: true })
    target.addEventListener('pointerup', end, { capture: true })
    target.addEventListener('pointercancel', end, { capture: true })
  }
  return stop
}

// ---------------------------------------------------------------------------
// From the everyday screen into arranging
// ---------------------------------------------------------------------------

/** A tile held on the everyday screen, for the arrange grid to take over. */
export interface HeldTile {
  readonly pageId: string
  /** Its place on the page. */
  readonly index: number
  readonly pointerId: number
  /** Where the finger is now (kept up to date until it lifts). */
  x: number
  y: number
  /** Where inside the tile the finger went down. */
  readonly grabX: number
  readonly grabY: number
  /** The finger is still down. */
  down: boolean
  readonly source: EventTarget
}

let held: HeldTile | null = null
let enterLayout: { readonly pageId: string; readonly rects: readonly Rect[] } | null = null

/** The tile being held when arranging started on `pageId`, once. */
export function takeHeldTile(pageId: string): HeldTile | null {
  const tile = held
  held = null
  return tile?.pageId === pageId ? tile : null
}

/** Hand a taken hold back (the arrange grid was mounted twice, as React does in development). */
export function returnHeldTile(tile: HeldTile): void {
  held ??= tile
}

/**
 * Remember where the tiles of `pageId` are on the screen right now, so the
 * arrange grid can let them glide to where it puts them instead of jumping
 * (it never fills gaps with later tiles, and it sits under a hint).
 */
export function rememberLayout(pageId: string): void {
  rememberScroll()
  const grid = document.querySelector('[data-slot="dashboard-grid"]')
  if (grid === null) return
  const rects = Array.from(grid.querySelectorAll(':scope > [data-slot="dashboard-grid-item"]'), (tile) => {
    const { left, top, width, height } = tile.getBoundingClientRect()
    return { left, top, width, height }
  })
  enterLayout = { pageId, rects }
}

/** Where the tiles of `pageId` were just before arranging started, once. */
export function takeEnterLayout(pageId: string): readonly Rect[] | null {
  const layout = enterLayout
  enterLayout = null
  return layout?.pageId === pageId ? layout.rects : null
}

function swallow(event: Event): void {
  event.preventDefault()
  event.stopPropagation()
}

/** After the finger lifted, the tap it may cause is swallowed for at most this long. */
const SWALLOW_AFTER_LIFT_MS = 700

/**
 * Swallow the tap that ends a hold, so it reaches no switch (old or new):
 * the first click, or until the next press. Returns what to call when the
 * finger lifts; from then on a timer is only the fallback (some browsers
 * send no click after a long hold, others send it late).
 */
function swallowNextClick(): () => void {
  let timer: ReturnType<typeof setTimeout> | null = null
  const stop = () => {
    window.removeEventListener('click', once, { capture: true })
    window.removeEventListener('pointerdown', pressed, { capture: true })
    if (timer !== null) clearTimeout(timer)
  }
  const once = (event: Event) => {
    swallow(event)
    stop()
  }
  const pressed = (event: PointerEvent) => {
    if (event.isPrimary) stop()
  }
  window.addEventListener('click', once, { capture: true })
  window.addEventListener('pointerdown', pressed, { capture: true })
  return () => {
    timer = setTimeout(stop, SWALLOW_AFTER_LIFT_MS)
  }
}

/**
 * Call on `pointerdown` on a tile of the everyday screen. If the finger
 * then rests there, `onHold` runs (start arranging) and the tap that would
 * follow is swallowed, so nothing in the home is switched. A finger that
 * moves or a page that scrolls is not a hold; neither is a press on a
 * slider or a text field, or one that only reaches the tile through React
 * (a dialog opened from the tile is not inside it on the page).
 */
export function watchForHold(
  event: PointerEvent,
  tile: HTMLElement,
  where: { readonly pageId: string; readonly index: number },
  onHold: () => void,
): void {
  const source = event.target
  if (!event.isPrimary || event.button !== 0 || !(source instanceof Element)) return
  if (!tile.contains(source) || !allowsLongPress(source)) return

  const { pointerId, pointerType } = event
  const scroller = scrollParent(tile)
  let x = event.clientX
  let y = event.clientY
  let holding: HeldTile | null = null
  let lifted: (() => void) | null = null

  const press = createLongPress({
    onLongPress: () => {
      const box = tile.getBoundingClientRect()
      holding = { ...where, pointerId, x, y, grabX: x - box.left, grabY: y - box.top, down: true, source }
      held = holding
      lockScroll(true)
      lifted = swallowNextClick()
      vibrate()
      rememberLayout(where.pageId)
      onHold()
    },
  })
  const scrolled = () => {
    press.cancel()
  }
  let over = false
  const finish = () => {
    if (over) return
    over = true
    stop()
    press.cancel()
    scroller?.removeEventListener('scroll', scrolled)
    window.removeEventListener('contextmenu', swallow, { capture: true })
    window.removeEventListener('pointerdown', superseded, { capture: true })
    if (holding === null) return
    holding.down = false
    lockScroll(false)
    lifted?.()
  }
  // A new press means this one is over, even if its end never arrived
  // (nothing may stay locked or swallowed because of a lost event).
  const superseded = (next: PointerEvent) => {
    if (next.isPrimary && next !== event) finish()
  }
  const stop = trackPointer(pointerId, source, {
    onMove: (moved) => {
      if (moved.buttons === 0) {
        // Let go where no event told us: this press is over.
        finish()
        return
      }
      x = moved.clientX
      y = moved.clientY
      press.move(x, y)
      if (holding !== null) {
        holding.x = x
        holding.y = y
      }
    },
    onEnd: finish,
  })
  scroller?.addEventListener('scroll', scrolled, { passive: true })
  window.addEventListener('pointerdown', superseded, { capture: true })
  // Holding a finger on text or a picture must not open the browser's own menu.
  if (pointerType === 'touch') window.addEventListener('contextmenu', swallow, { capture: true })
  press.start(x, y)
}
