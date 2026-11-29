import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { Slider } from '@/components/ui/slider'

import {
  allowsLongPress,
  autoScrollSpeed,
  createLongPress,
  jiggleOf,
  LONG_PRESS_MS,
  NO_LONG_PRESS_SELECTOR,
  planReorder,
  REORDER_TRAVEL_PX,
  scrollStepPx,
  type DragMemory,
  type TileSlot,
} from '@/editor/arrange'

describe('press and hold', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it('fires once after the finger rested long enough', () => {
    const onLongPress = vi.fn()
    const press = createLongPress({ onLongPress })
    press.start(100, 100)
    expect(press.pending).toBe(true)
    vi.advanceTimersByTime(LONG_PRESS_MS - 1)
    expect(onLongPress).not.toHaveBeenCalled()
    expect(press.fired).toBe(false)
    vi.advanceTimersByTime(1)
    expect(onLongPress).toHaveBeenCalledTimes(1)
    expect(press.fired).toBe(true)
    expect(press.pending).toBe(false)
    vi.advanceTimersByTime(5_000)
    expect(onLongPress).toHaveBeenCalledTimes(1)
  })

  it('puts up with a trembling finger but not with a moving one', () => {
    const onLongPress = vi.fn()
    const press = createLongPress({ onLongPress })
    press.start(100, 100)
    press.move(106, 107)
    vi.advanceTimersByTime(LONG_PRESS_MS)
    expect(onLongPress).toHaveBeenCalledTimes(1)

    press.start(100, 100)
    expect(press.fired).toBe(false)
    press.move(100, 111)
    expect(press.pending).toBe(false)
    // Coming back does not revive it: that was a scroll.
    press.move(100, 100)
    vi.advanceTimersByTime(LONG_PRESS_MS * 2)
    expect(onLongPress).toHaveBeenCalledTimes(1)
    expect(press.fired).toBe(false)
  })

  it('is cancelled by a lifted finger or a scrolling page', () => {
    const onLongPress = vi.fn()
    const press = createLongPress({ onLongPress })
    press.start(0, 0)
    vi.advanceTimersByTime(LONG_PRESS_MS - 50)
    press.cancel()
    vi.advanceTimersByTime(LONG_PRESS_MS)
    expect(onLongPress).not.toHaveBeenCalled()
    // Moving after it fired changes nothing.
    press.start(0, 0)
    vi.advanceTimersByTime(LONG_PRESS_MS)
    press.move(500, 500)
    expect(press.fired).toBe(true)
  })

  it('takes its own delay and slop (picking a tile up while arranging)', () => {
    const onLongPress = vi.fn()
    const press = createLongPress({ onLongPress, delayMs: 160, slopPx: 8 })
    press.start(0, 0)
    press.move(0, 9)
    vi.advanceTimersByTime(160)
    expect(onLongPress).not.toHaveBeenCalled()
    press.start(0, 0)
    vi.advanceTimersByTime(160)
    expect(onLongPress).toHaveBeenCalledTimes(1)
  })

  it('never starts on sliders or text fields', () => {
    const inside = (matches: boolean) => ({
      closest: (selector: string) => (selector === NO_LONG_PRESS_SELECTOR && matches ? {} : null),
    })
    expect(allowsLongPress(inside(false))).toBe(true)
    expect(allowsLongPress(inside(true))).toBe(false)
    expect(allowsLongPress(null)).toBe(false)
    for (const part of ['[role="slider"]', '[data-slot^="slider"]', 'input', 'textarea']) {
      expect(NO_LONG_PRESS_SELECTOR).toContain(part)
    }
  })
})

/** A 4-column page, 100 px columns and rows, no gaps: `[column, row, columns wide, rows tall]`. */
function slots(layout: Record<string, [number, number, number?, number?]>): TileSlot[] {
  return Object.entries(layout).map(([key, [column, row, wide = 1, tall = 1]]) => ({
    key,
    rect: { left: column * 100, top: row * 100, width: wide * 100, height: tall * 100 },
  }))
}

describe('where a dragged tile goes', () => {
  const row = slots({ a: [0, 0], b: [1, 0], c: [2, 0], d: [3, 0] })

  it('stays while the finger is over its own place or over nothing', () => {
    expect(planReorder({ x: 50, y: 50 }, row, 'a', null)).toEqual({ toIndex: null, memory: null })
    expect(planReorder({ x: 50, y: -40 }, row, 'a', null).toIndex).toBeNull()
    expect(planReorder({ x: 50, y: 50 }, row, 'nope', null).toIndex).toBeNull()
  })

  it('takes the place of the tile whose middle the finger is over', () => {
    expect(planReorder({ x: 250, y: 50 }, row, 'a', null)).toEqual({
      toIndex: 2,
      memory: { x: 250, y: 50, avoidKey: 'c' },
    })
    expect(planReorder({ x: 150, y: 50 }, row, 'd', null).toIndex).toBe(1)
  })

  it('does not react to the rim of a tile (no flicker between neighbours)', () => {
    expect(planReorder({ x: 105, y: 50 }, row, 'a', null).toIndex).toBeNull()
    expect(planReorder({ x: 195, y: 50 }, row, 'a', null).toIndex).toBeNull()
    expect(planReorder({ x: 150, y: 5 }, row, 'a', null).toIndex).toBeNull()
  })

  it('goes to the end past the last tile, in its row or below', () => {
    const page = slots({ a: [0, 0], b: [1, 0], c: [2, 0] })
    expect(planReorder({ x: 350, y: 50 }, page, 'a', null).toIndex).toBe(2)
    expect(planReorder({ x: 50, y: 250 }, page, 'a', null).toIndex).toBe(2)
    // Already last: nothing to do.
    expect(planReorder({ x: 350, y: 50 }, page, 'c', null).toIndex).toBeNull()
    // Above the last row is not "the end".
    expect(planReorder({ x: 350, y: -50 }, page, 'a', null).toIndex).toBeNull()
  })

  it('waits for the finger to travel before the next move', () => {
    const memory: DragMemory = { x: 250, y: 50, avoidKey: null }
    expect(planReorder({ x: 250 + REORDER_TRAVEL_PX - 1, y: 50 }, row, 'a', memory).toIndex).toBeNull()
    expect(planReorder({ x: 250 + REORDER_TRAVEL_PX, y: 50 }, row, 'a', memory).toIndex).toBe(2)
  })

  it('does not trade places straight back with the tile that just made room', () => {
    // `a` was dragged onto the big tile `b`; `b` moved up and is still under the finger.
    const after = slots({ b: [0, 0, 2, 2], a: [2, 0], c: [3, 0] })
    const memory: DragMemory = { x: 100, y: 100, avoidKey: 'b' }
    const still = planReorder({ x: 130, y: 110 }, after, 'a', memory)
    expect(still.toIndex).toBeNull()
    expect(still.memory?.avoidKey).toBe('b')
    // Once the finger has left `b`, coming back moves the tile again.
    const left = planReorder({ x: 250, y: 50 }, after, 'a', still.memory)
    expect(left).toEqual({ toIndex: null, memory: { x: 100, y: 100, avoidKey: null } })
    expect(planReorder({ x: 100, y: 100 }, after, 'a', { x: 250, y: 50, avoidKey: null }).toIndex).toBe(0)
  })

  it('settles when tiles of different sizes shuffle under a resting finger', () => {
    let tiles = slots({ a: [0, 0], b: [1, 0, 2, 2], c: [3, 0], d: [0, 1] })
    let memory: DragMemory | null = null
    const point = { x: 200, y: 100 }
    let moves = 0
    for (let frame = 0; frame < 20; frame += 1) {
      const plan = planReorder(point, tiles, 'a', memory)
      memory = plan.memory
      if (plan.toIndex === null) continue
      moves += 1
      // The grid lays the page out again; here: `a` and `b` trade places.
      tiles = slots({ b: [0, 0, 2, 2], a: [2, 0], c: [3, 0], d: [2, 1] })
    }
    expect(moves).toBe(1)
  })
})

describe('scrolling while a tile is held', () => {
  it('scrolls only near the top and bottom edges, faster closer to them', () => {
    expect(autoScrollSpeed(400, 100, 700)).toBe(0)
    expect(autoScrollSpeed(100, 100, 700)).toBe(-16)
    expect(autoScrollSpeed(700, 100, 700)).toBe(16)
    expect(autoScrollSpeed(60, 100, 700)).toBe(-16)
    const slow = autoScrollSpeed(160, 100, 700)
    expect(slow).toBeLessThan(0)
    expect(slow).toBeGreaterThan(-16)
    expect(autoScrollSpeed(650, 100, 700)).toBeGreaterThan(0)
  })

  it('does nothing in an area too short to have edges', () => {
    expect(autoScrollSpeed(10, 0, 100)).toBe(0)
  })
})

describe('the real slider', () => {
  it('is covered whole by what a hold never starts on', () => {
    const html = renderToStaticMarkup(createElement(Slider, { value: [40], thumbLabel: 'Brightness' }))
    // Its root carries the mark the selector looks for, so every part inside it (track, range, thumb) is covered.
    const root = /^<[a-z]+[^>]*>/.exec(html)?.[0] ?? ''
    const slot = /data-slot="([^"]+)"/.exec(root)?.[1] ?? ''
    expect(slot.startsWith('slider')).toBe(true)
    expect(NO_LONG_PRESS_SELECTOR).toContain('[data-slot^="slider"]')
    // And the thumb is a slider by role as well.
    expect(html).toContain('role="slider"')
    expect(NO_LONG_PRESS_SELECTOR).toContain('[role="slider"]')
    // Nothing of the slider sits outside its root.
    expect(html.endsWith('</span>')).toBe(true)
    expect((html.match(/data-slot="slider/g) ?? []).length).toBeGreaterThanOrEqual(3)
  })
})

describe('scrolling by time, not by frame', () => {
  it('covers the same distance per second at any refresh rate', () => {
    const at60 = scrollStepPx(16, 1000 / 60) * 60
    const at120 = scrollStepPx(16, 1000 / 120) * 120
    expect(at60).toBeCloseTo(960)
    expect(at120).toBeCloseTo(960)
    expect(scrollStepPx(-16, 1000 / 60)).toBeCloseTo(-16)
  })

  it('does not leap after a long frame, and stands still without time', () => {
    expect(scrollStepPx(16, 400)).toBeCloseTo(scrollStepPx(16, 50))
    expect(scrollStepPx(16, 0)).toBe(0)
    expect(scrollStepPx(16, Number.NaN)).toBe(0)
    expect(scrollStepPx(0, 16)).toBe(0)
  })
})

describe('jiggle', () => {
  it('turns big tiles less and keeps neighbours out of step', () => {
    expect(jiggleOf(0, 1).angleDeg).toBeGreaterThan(jiggleOf(0, 2).angleDeg)
    expect(jiggleOf(0, 2).angleDeg).toBeGreaterThan(jiggleOf(0, 4).angleDeg)
    expect(jiggleOf(0, Number.NaN).angleDeg).toBe(jiggleOf(0, 1).angleDeg)
    const first = jiggleOf(0, 1)
    const second = jiggleOf(1, 1)
    expect(second.durationMs).not.toBe(first.durationMs)
    expect(second.delayMs).not.toBe(first.delayMs)
    for (let index = 0; index < 64; index += 1) {
      const { angleDeg, durationMs, delayMs } = jiggleOf(index, 1)
      expect(angleDeg).toBeLessThanOrEqual(1)
      expect(durationMs).toBeGreaterThanOrEqual(200)
      expect(durationMs).toBeLessThanOrEqual(320)
      expect(delayMs).toBeLessThanOrEqual(0)
      expect(delayMs).toBeGreaterThan(-durationMs)
    }
  })
})
