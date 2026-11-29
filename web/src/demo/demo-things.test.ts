import type { TFunction } from 'i18next'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { demoItems } from '@/demo/demo-home'
import {
  applyDemoUpdate,
  createDemoThingsApi,
  demoItemsNow,
  demoPartName,
  demoThings,
  useDemoThingsStore,
} from '@/demo/demo-things'
import type { HomeThings } from '@/things/api'

/** Keys as names: enough to tell things apart. */
const t = ((key: string) => key) as unknown as TFunction

beforeEach(() => {
  useDemoThingsStore.setState(demoThings(demoItems(t)))
  vi.useFakeTimers()
})

afterEach(() => {
  vi.useRealTimers()
  useDemoThingsStore.setState({ things: null, rooms: [] })
})

function things() {
  const { things: list } = useDemoThingsStore.getState()
  if (list === null) throw new Error('not started')
  return list
}

describe('the sample home things', () => {
  it('are the sample home devices, a fan with its light as one thing', () => {
    const fan = things().find((thing) => thing.id === 'ceiling_fan')
    expect(fan?.name).toBe('demo.devices.ceilingFan')
    expect(fan?.parts.map((part) => part.name)).toEqual(['demo.devices.ceilingFan', 'demo.devices.fanLight'])
    expect(things().find((thing) => thing.id === 'garden_camera')?.online).toBe(false)
    expect(useDemoThingsStore.getState().rooms.map((room) => room.id)).toContain('living_room')
  })

  it('change like the home changes them', () => {
    const { rooms } = useDemoThingsStore.getState()
    const lamp = things().find((thing) => thing.id === 'hall_lamp')
    if (lamp === undefined) throw new Error('no lamp')
    const moved = applyDemoUpdate(lamp, { name: 'Lámpara', room: { kind: 'new', name: 'Desván' } }, rooms)
    expect(moved?.thing.name).toBe('Lámpara')
    expect(moved?.thing.parts[0]?.name).toBe('Lámpara')
    expect(moved?.added?.name).toBe('Desván')
    // A room typed with a name the home has is that room.
    const again = applyDemoUpdate(lamp, { room: { kind: 'new', name: ' DEMO.ROOMS.KITCHEN ' } }, rooms)
    expect(again?.thing.room?.id).toBe('kitchen')
    expect(again?.added).toBeUndefined()
    expect(applyDemoUpdate(lamp, { endpoints: { main: { type: 'light' } } }, rooms)?.thing.parts[0]?.type).toBe('light')
    // What the home would refuse.
    const garage = things().find((thing) => thing.id === 'garage_door')
    if (garage === undefined) throw new Error('no garage')
    expect(applyDemoUpdate(garage, { endpoints: { main: { type: 'light' } } }, rooms)).toBeNull()
    expect(applyDemoUpdate(lamp, { name: ' ' }, rooms)).toBeNull()
    expect(applyDemoUpdate(lamp, { room: { kind: 'existing', id: 'attic' } }, rooms)).toBeNull()
    expect(applyDemoUpdate(lamp, { endpoints: { motor: { name: 'X' } } }, rooms)).toBeNull()
  })

  it('show on the tiles and in the Add list, removed ones as gone', async () => {
    const api = createDemoThingsApi()
    const seen: HomeThings[] = []
    const stop = api.watch((home) => seen.push(home))
    const renamed = api.update('porch_light', { name: 'Farol' })
    await vi.runAllTimersAsync()
    expect(await renamed).toEqual({ ok: true })
    const removed = api.remove('washing_machine')
    await vi.runAllTimersAsync()
    expect(await removed).toEqual({ ok: true })
    expect(seen).toHaveLength(3)
    stop()

    expect(demoPartName(things(), 'porch_light/main')).toBe('Farol')
    expect(demoPartName(things(), 'washing_machine/main')).toBeNull()
    expect(demoPartName(null, 'porch_light/main')).toBeUndefined()
    const items = demoItemsNow(demoItems(t), things())
    expect(items.find((item) => item.target === 'porch_light/main')?.name).toBe('Farol')
    expect(items.some((item) => item.target === 'washing_machine/main')).toBe(false)
    expect(items.find((item) => item.target === 'ceiling_fan/light')?.partOf).toBe('demo.devices.ceilingFan')

    const gone = api.update('washing_machine', { name: 'X' })
    await vi.runAllTimersAsync()
    expect(await gone).toEqual({ ok: false, problem: 'gone' })
  })
})
