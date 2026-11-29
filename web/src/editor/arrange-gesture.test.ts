/**
 * `watchForHold` against stand-ins for the few browser pieces it touches
 * (the tests run in Node, without a DOM): elements that know their parent,
 * pointer events, and a window that events are sent to.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { LONG_PRESS_MS } from '@/editor/arrange'
import { takeHeldTile, watchForHold } from '@/editor/arrange-gesture'

class FakeElement extends EventTarget {
  parentElement: FakeElement | null = null
  scrollTop = 0
  /** A slider or a text field (what `closest` finds). */
  noHold = false
  /** Scrolls up and down. */
  scrolls = false

  append<T extends FakeElement>(child: T): T {
    child.parentElement = this
    return child
  }

  contains(other: FakeElement | null): boolean {
    for (let node = other; node !== null; node = node.parentElement) if (node === this) return true
    return false
  }

  closest(): FakeElement | null {
    if (this.noHold) return this
    return this.parentElement?.closest() ?? null
  }

  getBoundingClientRect() {
    return { left: 100, top: 200, width: 300, height: 150 }
  }
}

interface PointerInit {
  pointerId?: number
  isPrimary?: boolean
  button?: number
  buttons?: number
  clientX?: number
  clientY?: number
}

class FakePointerEvent extends Event {
  readonly pointerId: number
  readonly pointerType = 'touch'
  readonly isPrimary: boolean
  readonly button: number
  readonly buttons: number
  readonly clientX: number
  readonly clientY: number

  constructor(type: string, init: PointerInit = {}) {
    super(type, { cancelable: true })
    this.pointerId = init.pointerId ?? 1
    this.isPrimary = init.isPrimary ?? true
    this.button = init.button ?? 0
    this.buttons = init.buttons ?? (type === 'pointerup' ? 0 : 1)
    this.clientX = init.clientX ?? 0
    this.clientY = init.clientY ?? 0
  }
}

let page: EventTarget
let scroller: FakeElement
let tile: FakeElement
let button: FakeElement
let onHold: ReturnType<typeof vi.fn<() => void>>

/** Press on `source`, the way React hands the event to the tile's handler. */
function press(source: FakeElement, init: PointerInit = { clientX: 150, clientY: 260 }): void {
  source.addEventListener(
    'pointerdown',
    (event) => {
      watchForHold(event as unknown as PointerEvent, tile as unknown as HTMLElement, { pageId: 'home', index: 2 }, onHold)
    },
    { once: true },
  )
  source.dispatchEvent(new FakePointerEvent('pointerdown', init))
}

/** A tap reaching the page: true when it was swallowed. */
function clickIsSwallowed(): boolean {
  const click = new Event('click', { cancelable: true })
  page.dispatchEvent(click)
  return click.defaultPrevented
}

beforeEach(() => {
  vi.useFakeTimers()
  page = new EventTarget()
  scroller = new FakeElement()
  scroller.scrolls = true
  tile = scroller.append(new FakeElement())
  button = tile.append(new FakeElement())
  onHold = vi.fn<() => void>()
  vi.stubGlobal('window', page)
  vi.stubGlobal('Element', FakeElement)
  vi.stubGlobal('PointerEvent', FakePointerEvent)
  vi.stubGlobal('document', { querySelector: () => null })
  vi.stubGlobal('getComputedStyle', (element: FakeElement) => ({ overflowY: element.scrolls ? 'auto' : 'visible' }))
  takeHeldTile('home')
})

afterEach(() => {
  // Lift whatever finger a test left down, so nothing stays locked for the next one.
  page.dispatchEvent(new FakePointerEvent('pointerup'))
  vi.runAllTimers()
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

describe('holding a tile on the everyday screen', () => {
  it('starts arranging, hands the tile over, and swallows the tap that ends the hold', () => {
    press(button)
    vi.advanceTimersByTime(LONG_PRESS_MS - 1)
    expect(onHold).not.toHaveBeenCalled()
    vi.advanceTimersByTime(1)
    expect(onHold).toHaveBeenCalledTimes(1)

    // The finger moves on while arrange mode loads: the hand-over follows it.
    button.dispatchEvent(new FakePointerEvent('pointermove', { clientX: 180, clientY: 300 }))
    const held = takeHeldTile('home')
    expect(held).toMatchObject({ pageId: 'home', index: 2, pointerId: 1, x: 180, y: 300, grabX: 50, grabY: 60, down: true })
    expect(takeHeldTile('home')).toBeNull()

    page.dispatchEvent(new FakePointerEvent('pointerup', { clientX: 180, clientY: 300 }))
    expect(held?.down).toBe(false)
    // Well after the finger lifted (a slow browser): still swallowed, and only once.
    vi.advanceTimersByTime(500)
    expect(clickIsSwallowed()).toBe(true)
    expect(clickIsSwallowed()).toBe(false)
  })

  it('swallows nothing once the next press has started, or after a while', () => {
    press(button)
    vi.advanceTimersByTime(LONG_PRESS_MS)
    page.dispatchEvent(new FakePointerEvent('pointerup'))
    page.dispatchEvent(new FakePointerEvent('pointerdown', { pointerId: 2 }))
    expect(clickIsSwallowed()).toBe(false)

    press(button)
    vi.advanceTimersByTime(LONG_PRESS_MS)
    page.dispatchEvent(new FakePointerEvent('pointerup'))
    vi.advanceTimersByTime(701)
    expect(clickIsSwallowed()).toBe(false)
    expect(onHold).toHaveBeenCalledTimes(2)
  })

  it('is not a hold when the browser takes the gesture or the finger lifts early', () => {
    press(button)
    vi.advanceTimersByTime(LONG_PRESS_MS - 100)
    page.dispatchEvent(new FakePointerEvent('pointercancel'))
    vi.advanceTimersByTime(LONG_PRESS_MS)
    expect(onHold).not.toHaveBeenCalled()
    expect(takeHeldTile('home')).toBeNull()
    // An ordinary tap goes through.
    expect(clickIsSwallowed()).toBe(false)

    press(button)
    vi.advanceTimersByTime(200)
    page.dispatchEvent(new FakePointerEvent('pointerup'))
    vi.advanceTimersByTime(LONG_PRESS_MS)
    expect(onHold).not.toHaveBeenCalled()
    expect(clickIsSwallowed()).toBe(false)
  })

  it('is not a hold when the finger travels or the page scrolls', () => {
    press(button)
    page.dispatchEvent(new FakePointerEvent('pointermove', { clientX: 150, clientY: 275 }))
    vi.advanceTimersByTime(LONG_PRESS_MS)
    expect(onHold).not.toHaveBeenCalled()
    page.dispatchEvent(new FakePointerEvent('pointerup'))

    press(button)
    scroller.dispatchEvent(new Event('scroll'))
    vi.advanceTimersByTime(LONG_PRESS_MS)
    expect(onHold).not.toHaveBeenCalled()
  })

  it('never starts from a dialog the tile opened (React passes its presses on to the tile)', () => {
    // On the page the dialog is not inside the tile.
    const dialogButton = new FakeElement().append(new FakeElement())
    press(dialogButton)
    vi.advanceTimersByTime(LONG_PRESS_MS * 2)
    expect(onHold).not.toHaveBeenCalled()
    expect(takeHeldTile('home')).toBeNull()
    expect(clickIsSwallowed()).toBe(false)
  })

  it('never starts on a slider or a text field, with a second finger or another button', () => {
    const slider = tile.append(new FakeElement())
    slider.noHold = true
    press(slider.append(new FakeElement()))
    press(button, { isPrimary: false })
    press(button, { button: 2 })
    vi.advanceTimersByTime(LONG_PRESS_MS * 2)
    expect(onHold).not.toHaveBeenCalled()
  })
})
