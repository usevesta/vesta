/**
 * End to end: a thing's settings against `vesta-hubd --dev`, through the
 * app's own layers (`src/things/things-store.ts` over `src/live/things.ts`),
 * with a second screen connected: the simulated car charger's solar panels
 * switched off behind the settings PIN, and every screen sees the charger
 * without its solar meter.
 *
 *   pnpm test:e2e                                        # starts a hub with cargo
 *
 * Only against a hub of its own: it chooses the home's settings PIN, which
 * a shared hub (`VESTA_HUB_URL`) must keep as it is.
 */
import { afterAll, beforeAll, describe, expect, it } from 'vitest'

import { startHub, type RunningHub } from './hub'

import { createDeviceStore, type DeviceStore } from '@/live/device-store'
import { createLiveClient, requestIdGenerator, type LiveClient } from '@/live/live-client'
import { createLiveThingsApi } from '@/live/things'
import { WS_PATH } from '@/lib/ws/url'
import { changeSettings, connectThings, loadSettings } from '@/things/things-store'

const NO_WAKE_SIGNALS = { subscribe: () => () => undefined }
const PIN = '2468'
const shared = (process.env.VESTA_HUB_URL ?? '') !== ''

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

let hub: RunningHub | undefined
let here: { store: DeviceStore; client: LiveClient } | undefined
let there: { store: DeviceStore; client: LiveClient } | undefined
let disconnect: (() => void) | undefined

function running(): RunningHub {
  if (hub === undefined) throw new Error('no hub')
  return hub
}

function solarShown(screen: typeof here): boolean {
  if (screen === undefined) throw new Error('not connected')
  return screen.store.getState().endpoints['car_charger/solar'] !== undefined
}

describe.skipIf(shared)("a thing's settings (vesta-hubd --dev)", () => {
  beforeAll(async () => {
    hub = await startHub()
    here = screen(hub.baseUrl, 'here')
    there = screen(hub.baseUrl, 'there')
    await waitUntil(() => solarShown(here) && solarShown(there))
    disconnect = connectThings(createLiveThingsApi({ baseUrl: hub.baseUrl, fetch: hub.fetch }, here.store))
  }, 600_000)

  afterAll(async () => {
    disconnect?.()
    here?.client.stop()
    there?.client.stop()
    await hub?.stop()
  })

  it('shows what may be set on the charger, and nothing on a light', async () => {
    const charger = await loadSettings('car_charger')
    if (!charger.ok) throw new Error(charger.problem)
    expect(charger.settings.settings.map((setting) => [setting.key, setting.value])).toEqual([
      ['solar', { kind: 'switch', on: true }],
      ['battery', { kind: 'switch', on: false }],
    ])
    expect(charger.settings.settings[0]?.label).toEqual({ en: 'Solar panels at home', es: 'Placas solares en casa' })
    const light = await loadSettings('living_room_light')
    expect(light).toEqual({ ok: true, settings: { settings: [] } })
    expect(await loadSettings('no_such_thing')).toEqual({ ok: false, problem: 'gone' })
  })

  it('takes the settings PIN, chosen first when the home has none', async () => {
    const off = [{ key: 'solar', to: { kind: 'switch' as const, on: false } }]
    expect(await changeSettings('car_charger', off, PIN)).toEqual({ ok: false, problem: 'pin_not_set' })
    const chosen = await running().fetch(`${running().baseUrl}/api/v1/settings-pin`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ new: PIN }),
    })
    expect(chosen.status).toBe(204)
    expect(await changeSettings('car_charger', off, null)).toEqual({ ok: false, problem: 'pin_required' })
    expect(await changeSettings('car_charger', off, '1357')).toEqual({ ok: false, problem: 'pin_wrong' })
    expect(solarShown(here)).toBe(true)
  })

  it('switches the solar panels off, and every screen sees the charger without them', async () => {
    const result = await changeSettings('car_charger', [{ key: 'solar', to: { kind: 'switch', on: false } }], PIN)
    if (!result.ok) throw new Error(result.problem)
    expect(result.settings.settings.find((setting) => setting.key === 'solar')?.value).toEqual({ kind: 'switch', on: false })
    await waitUntil(() => !solarShown(here) && !solarShown(there))
    // The charger itself is still there, and answers.
    await waitUntil(() => here?.store.getState().devices.car_charger?.online === true)
    // On again.
    const back = await changeSettings('car_charger', [{ key: 'solar', to: { kind: 'switch', on: true } }], PIN)
    expect(back.ok).toBe(true)
    await waitUntil(() => solarShown(here) && solarShown(there))
  })
})
