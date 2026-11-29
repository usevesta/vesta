/**
 * End to end: "Things in your home" against `vesta-hubd --dev`, through
 * the app's own layers (`src/things/things-store.ts` over
 * `src/live/things.ts`), with a second screen connected to see what every
 * other screen sees: a light renamed and moved to a room typed in plain
 * words, a plug removed from the home.
 *
 *   pnpm test:e2e                                        # starts a hub with cargo
 *   VESTA_HUB_URL=http://127.0.0.1:8080 pnpm test:e2e    # uses a running hub
 *
 * Against a hub of its own the changes stay in its memory. With
 * `VESTA_HUB_URL` names and rooms are put back at the end, but the plug is
 * only removed from a hub this test started.
 */
import { afterAll, beforeAll, describe, expect, it } from 'vitest'

import { startHub, type RunningHub } from './hub'

import { fetchVersionedDashboard } from '@/api/dashboard-api'
import { groupByRoom } from '@/editor/model'
import { createDeviceStore, selectEndpointView, type DeviceStore } from '@/live/device-store'
import { homeItems } from '@/live/editor'
import { createLiveClient, requestIdGenerator, type LiveClient } from '@/live/live-client'
import { createLiveThingsApi, homeThings } from '@/live/things'
import { WS_PATH } from '@/lib/ws/url'
import type { Thing } from '@/things/api'
import { draftOf } from '@/things/logic'
import { connectThings, removeThing, saveThing, useThingsStore } from '@/things/things-store'

const NO_WAKE_SIGNALS = { subscribe: () => () => undefined }

function waitUntil(check: () => boolean, timeoutMs = 10_000): Promise<void> {
  return new Promise((resolve, reject) => {
    const started = Date.now()
    const poll = () => {
      if (check()) {
        resolve()
      } else if (Date.now() - started > timeoutMs) {
        reject(new Error('timed out'))
      } else {
        setTimeout(poll, 20)
      }
    }
    poll()
  })
}

let hub: RunningHub | undefined
/** This screen: the one the settings are open on. */
let here: { store: DeviceStore; client: LiveClient } | undefined
/** Another screen of the home. */
let there: { store: DeviceStore; client: LiveClient } | undefined
let disconnect: (() => void) | undefined
let originals: Thing[] = []
const shared = (process.env.VESTA_HUB_URL ?? '') !== ''

function screen(baseUrl: string, name: string) {
  const store = createDeviceStore()
  const client = createLiveClient({
    url: `${baseUrl.replace(/^http/, 'ws')}${WS_PATH}`,
    wakeSignals: NO_WAKE_SIGNALS,
    store,
    newRequestId: requestIdGenerator(name),
  })
  client.start()
  return { store, client }
}

function on(screen: typeof here): { store: DeviceStore; client: LiveClient } {
  if (screen === undefined) throw new Error('not connected')
  return screen
}

function thing(id: string): Thing {
  const found = useThingsStore.getState().home.things.find((candidate) => candidate.id === id)
  if (found === undefined) throw new Error(`${id} is not in the home`)
  return found
}

beforeAll(async () => {
  hub = await startHub()
  here = screen(hub.baseUrl, 'here')
  there = screen(hub.baseUrl, 'there')
  await waitUntil(() => on(here).store.getState().synced && on(there).store.getState().synced)
  disconnect = connectThings(createLiveThingsApi({ baseUrl: hub.baseUrl }, on(here).store))
  originals = [...useThingsStore.getState().home.things]
}, 600_000)

afterAll(async () => {
  if (shared) {
    // Leave a shared hub the way it was.
    for (const before of originals) {
      const now = useThingsStore.getState().home.things.find((candidate) => candidate.id === before.id)
      if (now === undefined) continue
      const draft = draftOf(before)
      await saveThing(now, {
        ...draft,
        room: before.room === null ? { kind: 'none' } : { kind: 'new', name: before.room.name },
      })
    }
  }
  disconnect?.()
  here?.client.stop()
  there?.client.stop()
  await hub?.stop()
})

describe('things in your home (vesta-hubd --dev)', () => {
  it('lists the home by room, with whether each thing responds, in plain words', () => {
    const { things, rooms, ready } = useThingsStore.getState().home
    expect(ready).toBe(true)
    expect(things.map((one) => one.id)).toEqual(expect.arrayContaining(['living_room_light', 'living_room_fan', 'hall_lamp']))
    expect(rooms.find((room) => room.id === 'living_room')?.name).toBe('Living room')
    const fan = thing('living_room_fan')
    expect(fan.parts.map((part) => part.name)).toEqual(['Ceiling Fan', 'Fan Light'])
    expect(things.every((one) => typeof one.online === 'boolean')).toBe(true)
    expect(JSON.stringify(useThingsStore.getState().home)).not.toMatch(/"driver"|"config"/)
  })

  it('renames a light, and its tile shows the new name at once, here and on every screen', async () => {
    const light = thing('living_room_light')
    const result = await saveThing(light, { ...draftOf(light), name: 'Luz del sofá' })
    expect(result).toEqual({ ok: true })
    // This screen did not wait for anything else.
    expect(selectEndpointView(on(here).store.getState(), 'living_room_light/main')?.endpoint.name).toBe('Luz del sofá')
    expect(thing('living_room_light').name).toBe('Luz del sofá')
    // The other screen gets the home as it is now.
    await waitUntil(
      () => selectEndpointView(on(there).store.getState(), 'living_room_light/main')?.endpoint.name === 'Luz del sofá',
    )
  })

  it('moves it to a room typed in plain words, and the Add list groups it there', async () => {
    const light = thing('living_room_light')
    expect(
      await saveThing(light, { ...draftOf(light), room: { kind: 'new', name: 'Habitación de invitados' } }),
    ).toEqual({ ok: true })
    const guestRoom = useThingsStore.getState().home.rooms.find((room) => room.name === 'Habitación de invitados')
    expect(guestRoom).toBeDefined()
    expect(thing('living_room_light').room).toEqual(guestRoom)

    // Every screen's Add list (the editor) groups it under that name.
    for (const screen of [here, there]) {
      await waitUntil(() => on(screen).store.getState().rooms[guestRoom?.id ?? ''] === 'Habitación de invitados')
      const groups = groupByRoom(homeItems(on(screen).store.getState()))
      const group = groups.find((candidate) => candidate.room?.name === 'Habitación de invitados')
      expect(group?.items.map((item) => item.target)).toEqual(['living_room_light/main'])
    }

    // Picking that room for the fan, as one of the existing choices.
    const fan = thing('living_room_fan')
    expect(await saveThing(fan, { ...draftOf(fan), room: { kind: 'existing', id: guestRoom?.id ?? '' } })).toEqual({
      ok: true,
    })
    expect(thing('living_room_fan').room?.name).toBe('Habitación de invitados')
    // Typing a room the home has, in other letters, is that same room.
    const lamp = thing('hall_lamp')
    expect(await saveThing(lamp, { ...draftOf(lamp), room: { kind: 'new', name: ' habitación DE invitados ' } })).toEqual({
      ok: true,
    })
    expect(thing('hall_lamp').room).toEqual(guestRoom)
    expect(useThingsStore.getState().home.rooms.filter((room) => room.name === 'Habitación de invitados')).toHaveLength(1)
  })

  it('shows a plain on/off thing as another kind, and refuses it for a garage door', async () => {
    const lamp = thing('hall_lamp')
    expect(lamp.parts[0]?.type).toBe('outlet')
    const asLight = draftOf(lamp)
    expect(await saveThing(lamp, { ...asLight, parts: { main: { name: lamp.name, type: 'light' } } })).toEqual({ ok: true })
    expect(thing('hall_lamp').parts[0]?.type).toBe('light')
    expect(await saveThing(thing('hall_lamp'), { ...draftOf(thing('hall_lamp')), parts: { main: { name: lamp.name, type: 'outlet' } } })).toEqual({
      ok: true,
    })

    const api = createLiveThingsApi({ baseUrl: hub?.baseUrl ?? '' }, on(here).store)
    expect(await api.update('garage_door', { endpoints: { main: { type: 'light' } } })).toEqual({
      ok: false,
      problem: 'refused',
    })
    expect(await api.update('no_such_thing', { name: 'X' })).toEqual({ ok: false, problem: 'gone' })
    expect(await api.update('living_room_light', { name: '   ' })).toEqual({ ok: false, problem: 'refused' })
    expect(thing('garage_door').parts[0]?.type).toBe('garage_door')
  })

  it.skipIf(shared)('removes a plug: gone from every screen, its tile left plain and harmless', async () => {
    const { dashboard } = await fetchVersionedDashboard({ baseUrl: hub?.baseUrl ?? '' })
    expect(JSON.stringify(dashboard)).toContain('hall_lamp/main')

    expect(await removeThing(thing('hall_lamp'))).toEqual({ ok: true })
    expect(useThingsStore.getState().home.things.some((one) => one.id === 'hall_lamp')).toBe(false)
    await waitUntil(() => on(there).store.getState().devices.hall_lamp === undefined)
    expect(homeThings(on(there).store.getState()).things.some((one) => one.id === 'hall_lamp')).toBe(false)
    expect(homeItems(on(there).store.getState()).some((item) => item.target === 'hall_lamp/main')).toBe(false)

    // Screens are not rewritten: the tile is still there, with nothing
    // behind it, and nothing can be sent to it.
    const after = await fetchVersionedDashboard({ baseUrl: hub?.baseUrl ?? '' })
    expect(after.dashboard).toEqual(dashboard)
    expect(selectEndpointView(on(there).store.getState(), 'hall_lamp/main')).toBeUndefined()
    const outcome = await on(there).client.sendCommand(
      'hall_lamp/main',
      { capability: 'on_off', action: 'on' },
      { label: 'Hall Lamp', confirmed: false },
    )
    expect(outcome.ok).toBe(false)

    // Asked again: it is not in the home, which is what was wanted.
    const api = createLiveThingsApi({ baseUrl: hub?.baseUrl ?? '' }, on(here).store)
    expect(await api.remove('hall_lamp')).toEqual({ ok: true })
  })
})
