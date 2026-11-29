import { describe, expect, it } from 'vitest'

import type { Dashboard } from '@/api/generated'
import { groupByRoom, MAX_PAGES, MAX_WIDGETS_PER_PAGE, widgetForItem, type HomeItem } from '@/editor/model'
import { SCENE_WIDGET } from '@/scenes/scenes'
import { makeScreen, pageIconFor } from '@/setup/make-screen'

const BASE: Dashboard = {
  schema_version: 1,
  theme: { preset: 'default', auto_dark_mode: true, touch_scale: 'large' },
  kiosk: { screensaver_timeout_sec: 120, wake_on: [] },
  pages: [],
}

const TITLES = { home: 'Home', other: 'Other things' }

function item(target: string, room?: { id: string; name: string }, overrides: Partial<HomeItem> = {}): HomeItem {
  return { target, name: target, type: 'light', capabilities: ['on_off'], ...(room === undefined ? {} : { room }), ...overrides }
}

const KITCHEN = { id: 'kitchen', name: 'Kitchen' }
const SALON = { id: 'salon', name: 'Salón' }

/** Page ids as the home accepts them (`vesta-core`'s `validate_id`). */
const PAGE_ID = /^[a-z0-9]+(_[a-z0-9]+)*$/

describe('make my screen for me', () => {
  it('puts a home with no rooms on one page, the clock first', () => {
    const screen = makeScreen(BASE, [item('lamp/main'), item('plug/main', undefined, { type: 'outlet' })], TITLES)
    expect(screen.pages).toHaveLength(1)
    const [page] = screen.pages
    expect(page?.id).toBe('home')
    expect(page?.title).toBe('Home')
    expect(page?.icon).toBe('home')
    expect(page?.widgets.map((widget) => widget.type)).toEqual(['clock-weather', 'light-control', 'outlet-control'])
  })

  it('gives every thing the tile the editor would give it', () => {
    const items = [
      item('fan/fan', KITCHEN, { type: 'fan', capabilities: ['on_off', 'fan'] }),
      item('fan/light', KITCHEN),
      item('blind/main', KITCHEN, { type: 'window_covering', capabilities: ['cover'] }),
      item('sensor/main', KITCHEN, { type: 'sensor', capabilities: ['temperature'] }),
    ]
    const tiles = makeScreen(BASE, items, TITLES).pages.flatMap((page) => page.widgets).filter((widget) => widget.target !== undefined)
    const expected = items.map((thing) => widgetForItem(thing, 4)).filter((widget) => widget !== null)
    expect(tiles).toEqual(expected)
    // A thing no tile can show is left out, as in the editor's "Add" list.
    expect(tiles.some((widget) => widget.target === 'sensor/main')).toBe(false)
  })

  it('makes a page per room, in the editor order, and one for things in no room', () => {
    const items = [item('a/main', SALON), item('b/main'), item('c/main', KITCHEN), item('d/main', SALON)]
    const screen = makeScreen(BASE, items, TITLES)
    const groups = groupByRoom(items)
    expect(screen.pages.map((page) => page.title)).toEqual(groups.map((group) => group.room?.name ?? 'Other things'))
    expect(screen.pages.map((page) => page.id)).toEqual(['salon', 'kitchen', 'other'])
    expect(screen.pages.map((page) => page.icon)).toEqual(['living_room', 'kitchen', 'home'])
    expect(screen.pages[0]?.widgets[0]?.type).toBe('clock-weather')
    expect(screen.pages.slice(1).every((page) => page.widgets.every((widget) => widget.type !== 'clock-weather'))).toBe(true)
    expect(screen.pages[0]?.widgets.map((widget) => widget.target)).toEqual([undefined, 'a/main', 'd/main'])
  })

  it('keeps the look, the screensaver and the doorbell', () => {
    const base: Dashboard = { ...BASE, theme: { ...BASE.theme, preset: 'glass-dark' }, pages: [{ id: 'old', title: 'Old', grid_columns: 4, widgets: [] }] }
    const screen = makeScreen(base, [item('lamp/main')], TITLES)
    expect(screen.theme).toEqual(base.theme)
    expect(screen.kiosk).toEqual(base.kiosk)
    expect(screen.pages.map((page) => page.id)).toEqual(['home'])
  })

  it('builds tiles for things only: no scene buttons, even over a screen that had one', () => {
    const base: Dashboard = {
      ...BASE,
      pages: [{ id: 'home', title: 'Home', grid_columns: 4, widgets: [{ type: SCENE_WIDGET, col_span: 2, row_span: 1, props: { scene: 'good_night' } }] }],
    }
    const items = [
      item('lamp/main', KITCHEN),
      item('blind/main', SALON, { type: 'window_covering', capabilities: ['cover'] }),
      item('plug/main', undefined, { type: 'outlet', capabilities: ['on_off', 'power_meter'] }),
    ]
    for (const screen of [makeScreen(BASE, items, TITLES), makeScreen(base, items, TITLES), makeScreen(base, [], TITLES)]) {
      const widgets = screen.pages.flatMap((page) => page.widgets)
      expect(widgets.some((widget) => widget.type === SCENE_WIDGET)).toBe(false)
      // Every tile is a thing's, but the clock.
      expect(widgets.filter((widget) => widget.target === undefined).map((widget) => widget.type)).toEqual(['clock-weather'])
    }
  })

  it('shows the clock when there is nothing else to show', () => {
    const screen = makeScreen(BASE, [], TITLES)
    expect(screen.pages).toHaveLength(1)
    expect(screen.pages[0]?.widgets.map((widget) => widget.type)).toEqual(['clock-weather'])
  })

  it('stays within what the home accepts', () => {
    const many = Array.from({ length: MAX_WIDGETS_PER_PAGE + 5 }, (_, n) => item(`lamp_${String(n)}/main`, KITCHEN))
    const rooms = Array.from({ length: MAX_PAGES + 3 }, (_, n) => item(`x_${String(n)}/main`, { id: `room_${String(n)}`, name: `Room ${String(n)}` }))
    const screen = makeScreen(BASE, [...many, ...rooms, item('odd/main', { id: 'bad id!', name: '' })], TITLES)
    expect(screen.pages.length).toBeLessThanOrEqual(MAX_PAGES)
    expect(screen.pages.every((page) => page.widgets.length <= MAX_WIDGETS_PER_PAGE)).toBe(true)
    expect(screen.pages[0]?.title).toBe('Kitchen')
    expect(screen.pages[1]?.title).toBe('Kitchen (2)')
    expect(screen.pages[1]?.id).toBe('kitchen_2')
    expect(new Set(screen.pages.map((page) => page.id)).size).toBe(screen.pages.length)
    expect(screen.pages.every((page) => PAGE_ID.test(page.id) && page.id.length <= 64)).toBe(true)
    expect(screen.pages.every((page) => page.title.trim() !== '')).toBe(true)
  })

  it('picks page icons from room names in either language', () => {
    expect(pageIconFor('living_room')).toBe('living_room')
    expect(pageIconFor('salon')).toBe('living_room')
    expect(pageIconFor('habitacion_de_invitados')).toBe('bedroom')
    expect(pageIconFor('bano')).toBe('bathroom')
    expect(pageIconFor('jardin')).toBe('garden')
    expect(pageIconFor('garaje')).toBe('garage')
    expect(pageIconFor('study')).toBe('home')
    // Whole words only: a bedside shed is not a bedroom.
    expect(pageIconFor('bedside_shed')).toBe('home')
  })
})
