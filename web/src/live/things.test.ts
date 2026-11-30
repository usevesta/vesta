import { describe, expect, it } from 'vitest'

import type { Device } from '@/api/generated'
import { applySnapshot, createDeviceStore, EMPTY_DEVICE_DATA } from '@/live/device-store'
import { sampleSnapshot } from '@/live/test-fixtures'
import { createLiveThingsApi, homeThings, withDevice, withoutDevice } from '@/live/things'
import type { HomeThings } from '@/things/api'

interface Call {
  method: string
  url: string
  body: unknown
}

function reply(status: number, body?: unknown): Response {
  return new Response(body === undefined ? null : JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })
}

/** A home with the sample devices, answering requests with `replies` in order. */
function home(...replies: (Response | Error)[]) {
  const store = createDeviceStore()
  store.setState(applySnapshot(EMPTY_DEVICE_DATA, sampleSnapshot()))
  const calls: Call[] = []
  let next = 0
  const fetch: typeof globalThis.fetch = (input, init) => {
    const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url
    const body: unknown = typeof init?.body === 'string' ? JSON.parse(init.body) : undefined
    calls.push({ method: init?.method ?? 'GET', url, body })
    const answer = replies[Math.min(next, replies.length - 1)]
    next += 1
    if (answer === undefined || answer instanceof Error) return Promise.reject(answer ?? new Error('no reply'))
    return Promise.resolve(answer)
  }
  return { api: createLiveThingsApi({ fetch, baseUrl: 'http://home' }, store), store, calls }
}

function renamedLight(): Device {
  const light = sampleSnapshot().devices[0]
  if (light === undefined) throw new Error('no light')
  return {
    ...light,
    name: 'Luz del sofá',
    room: 'guest_room',
    // The answer's state is older than what the screen has: it is not used.
    endpoints: light.endpoints.map((endpoint) => ({ ...endpoint, name: 'Luz del sofá', capabilities: {} })),
  }
}

describe('withDevice and withoutDevice', () => {
  it('takes the names and rooms of the answer, and keeps the state the screen has', () => {
    const data = applySnapshot(EMPTY_DEVICE_DATA, sampleSnapshot())
    const next = withDevice(data, renamedLight(), 'Habitación de invitados')
    expect(next.devices.living_room_light).toMatchObject({ name: 'Luz del sofá', room: 'guest_room', online: true })
    expect(next.endpoints['living_room_light/main']?.name).toBe('Luz del sofá')
    expect(next.endpoints['living_room_light/main']?.capabilities.on_off).toBeDefined()
    expect(next.rooms.guest_room).toBe('Habitación de invitados')
    // An unknown device changes nothing.
    expect(withDevice(data, { ...renamedLight(), id: 'other' })).toBe(data)
  })

  it('drops a removed device with its parts and their commands on their way', () => {
    const data = applySnapshot(EMPTY_DEVICE_DATA, sampleSnapshot())
    const next = withoutDevice(data, 'living_room_fan')
    expect(Object.keys(next.devices)).not.toContain('living_room_fan')
    expect(Object.keys(next.endpoints).filter((target) => target.startsWith('living_room_fan/'))).toEqual([])
    expect(withoutDevice(next, 'living_room_fan')).toBe(next)
  })
})

describe('the live things api', () => {
  it('lists the home, and says so again only when the list changes', () => {
    const { api, store } = home()
    const seen: HomeThings[] = []
    const stop = api.watch((list) => seen.push(list))
    expect(seen).toHaveLength(1)
    expect(seen[0]).toEqual(homeThings(store.getState()))
    expect(seen[0]?.things).toHaveLength(6)
    // A light switching on is not a change to the list.
    store.setState((data) => ({ ...data, endpoints: { ...data.endpoints } }))
    expect(seen).toHaveLength(1)
    store.setState((data) => withoutDevice(data, 'garage_door'))
    expect(seen).toHaveLength(2)
    stop()
  })

  it('renames over PATCH and shows it on the tile at once', async () => {
    const { api, store, calls } = home(reply(200, renamedLight()))
    const result = await api.update('living_room_light', {
      name: 'Luz del sofá',
      room: { kind: 'new', name: 'Habitación de invitados' },
    })
    expect(result).toEqual({ ok: true })
    expect(calls).toEqual([
      {
        method: 'PATCH',
        url: 'http://home/api/v1/devices/living_room_light',
        body: { name: 'Luz del sofá', room: { kind: 'new', name: 'Habitación de invitados' } },
      },
    ])
    expect(store.getState().endpoints['living_room_light/main']?.name).toBe('Luz del sofá')
    expect(store.getState().rooms.guest_room).toBe('Habitación de invitados')
  })

  it('removes over DELETE; a thing already gone counts as removed', async () => {
    for (const answer of [reply(204), reply(404, { error: 'unknown_device' })]) {
      const { api, store, calls } = home(answer)
      expect(await api.remove('garage_door')).toEqual({ ok: true })
      expect(calls[0]?.method).toBe('DELETE')
      expect(calls[0]?.url).toBe('http://home/api/v1/devices/garage_door')
      expect(store.getState().devices.garage_door).toBeUndefined()
    }
  })

  it('says plainly why the home did not make a change, and changes nothing', async () => {
    for (const [answer, problem] of [
      [reply(404, { error: 'unknown_device' }), 'gone'],
      [reply(403, { error: 'not_allowed' }), 'not_allowed'],
      [reply(422, { error: 'invalid_name' }), 'refused'],
      [reply(500, { error: 'save_failed' }), 'failed'],
      // A home without these changes: no such route.
      [reply(404), 'failed'],
      [reply(200, { nonsense: true }), 'failed'],
      [new Error('offline'), 'failed'],
    ] as const) {
      const { api, store } = home(answer)
      const before = store.getState()
      expect(await api.update('living_room_light', { name: 'X' }), problem).toEqual({ ok: false, problem })
      expect(store.getState()).toBe(before)
    }
    for (const [answer, problem] of [
      [reply(403, { error: 'not_allowed' }), 'not_allowed'],
      [reply(500, { error: 'save_failed' }), 'failed'],
      [reply(404), 'failed'],
      [new Error('offline'), 'failed'],
    ] as const) {
      const { api, store } = home(answer)
      expect(await api.remove('garage_door'), problem).toEqual({ ok: false, problem })
      expect(store.getState().devices.garage_door).toBeDefined()
    }
  })

  it("reads a thing's settings and changes them with the PIN", async () => {
    const settings = {
      settings: [
        { key: 'cloud_key', label: { en: 'Key', es: 'Clave' }, help: [], value: { kind: 'secret', set: true, max_chars: 512 } },
      ],
    }
    const { api, calls } = home(reply(200, settings))
    expect(await api.settings('car_charger')).toEqual({ ok: true, settings })
    expect(calls[0]).toMatchObject({ method: 'GET', url: 'http://home/api/v1/devices/car_charger/settings' })

    const change = { pin: '2468', changes: [{ key: 'cloud_key', to: { kind: 'secret' as const, value: 'SECRET-key' } }] }
    const sent = home(reply(200, settings))
    const result = await sent.api.changeSettings('car_charger', change)
    expect(result).toEqual({ ok: true, settings })
    expect(sent.calls[0]).toMatchObject({ method: 'PUT', url: 'http://home/api/v1/devices/car_charger/settings', body: change })
    // What comes back never holds what was sent.
    expect(JSON.stringify(result)).not.toContain('SECRET')
  })

  it('says why a setting was not changed, and when to try the PIN again', async () => {
    const change = { changes: [{ key: 'solar', to: { kind: 'switch' as const, on: true } }] }
    for (const [answer, problem] of [
      [reply(404, { error: 'unknown_device' }), 'gone'],
      [reply(403, { error: 'pin_not_set' }), 'pin_not_set'],
      [reply(403, { error: 'pin_required' }), 'pin_required'],
      [reply(403, { error: 'pin_wrong' }), 'pin_wrong'],
      [reply(403, { error: 'pin_unknown' }), 'pin_unknown'],
      [reply(422, { error: 'not_accepted' }), 'not_accepted'],
      [reply(422, { error: 'invalid_setting' }), 'invalid_setting'],
      [reply(422, { error: 'unknown_setting' }), 'unknown_setting'],
      [reply(503, { error: 'not_checked' }), 'not_checked'],
      [reply(429, { error: 'try_later' }), 'try_later'],
      [reply(500, { error: 'save_failed' }), 'failed'],
      [reply(200, { nonsense: true }), 'failed'],
      [new Error('offline'), 'failed'],
    ] as const) {
      const { api } = home(answer)
      expect(await api.changeSettings('car_charger', change), problem).toEqual({ ok: false, problem })
    }
    const locked = new Response(JSON.stringify({ error: 'pin_locked' }), {
      status: 429,
      headers: { 'Content-Type': 'application/json', 'Retry-After': '30' },
    })
    const store = createDeviceStore()
    const fetch: typeof globalThis.fetch = () => Promise.resolve(locked)
    const api = createLiveThingsApi({ fetch, baseUrl: 'http://home', now: () => Date.parse('2026-11-30T10:00:00Z') }, store)
    expect(await api.changeSettings('car_charger', change)).toEqual({
      ok: false,
      problem: 'pin_locked',
      retryAt: '2026-11-30T10:00:30.000Z',
    })
  })
})
