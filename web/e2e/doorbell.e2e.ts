/**
 * The doorbell on a phone with VESTA on screen, against a real `vesta-hubd
 * --dev`: its simulated doorbell rings by itself, every 10 s on the hub this
 * test starts (`VESTA_SIM_RING_EVERY_SEC`; the demo's own `ring_every_sec`
 * in `demo-config.json` is 180 s, which a hub already running at
 * `VESTA_HUB_URL` keeps), and the phone's notice
 * (`src/phone/doorbell.ts`, the logic behind the sheet) takes it from the
 * same WebSocket messages a phone's page gets through the link (here
 * straight from the hub); its button's action opens the door linked to the
 * doorbell. The wall panel's side never takes it. The tests run in order:
 * the last two need the ring the first one waited for.
 *
 *   pnpm test:e2e e2e/doorbell.e2e.ts
 */
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'

import { startHub, type RunningHub } from './hub'

import type { Dashboard, DoorbellOverlay, HomeInfo } from '@/api/generated'
import { fetchDashboard } from '@/api/http'
import { decodeHomeInfo } from '@/api/protocol'
import { createDeviceStore, selectEndpointView, type DeviceStore } from '@/live/device-store'
import { useKioskStore } from '@/live/kiosk/kiosk'
import { createLiveClient, requestIdGenerator, type LiveClient } from '@/live/live-client'
import { openCommand } from '@/live/sensitive'
import { WS_PATH } from '@/lib/ws/url'
import {
  dismissPhoneDoorbell,
  doorbellToShow,
  openLinkedDoor,
  ringShowing,
  startPhoneDoorbell,
  usePhoneDoorbellStore,
  type PageVisibility,
} from '@/phone/doorbell'

/** The simulated doorbell rings this often on the hub this test starts. */
const RING_EVERY_SEC = 10
/**
 * The first ring comes `RING_EVERY_SEC` after the hub started (180 s on a hub
 * already running at `VESTA_HUB_URL`); the wait ends as soon as it does.
 */
const RING_WAIT_MS = 200_000
const NO_WAKE_SIGNALS = { subscribe: () => () => undefined }
/** No page here: always on screen. */
const ON_SCREEN: PageVisibility = { visible: () => true, onChange: () => () => undefined }

function waitUntil(check: () => boolean, timeoutMs: number): Promise<void> {
  return new Promise((resolve, reject) => {
    const started = Date.now()
    const poll = () => {
      if (check()) resolve()
      else if (Date.now() - started > timeoutMs) reject(new Error('timed out'))
      else setTimeout(poll, 50)
    }
    poll()
  })
}

let hub: RunningHub | undefined
let client: LiveClient | undefined
let store: DeviceStore
let dashboard: Dashboard
let home: HomeInfo | null
let stopDoorbell: (() => void) | undefined

function live(): LiveClient {
  if (client === undefined) throw new Error('client not started')
  return client
}

function overlay(): DoorbellOverlay {
  const settings = doorbellToShow(dashboard, home)
  if (settings === undefined) throw new Error('the dev dashboard has no doorbell')
  return settings
}

beforeAll(async () => {
  hub = await startHub({ env: { VESTA_SIM_RING_EVERY_SEC: String(RING_EVERY_SEC) } })
  dashboard = await fetchDashboard({ baseUrl: hub.baseUrl })
  home = decodeHomeInfo(await (await hub.fetch(`${hub.baseUrl}/api/v1/home`)).json())
  store = createDeviceStore()
  client = createLiveClient({
    url: `${hub.baseUrl.replace(/^http/, 'ws')}${WS_PATH}`,
    wakeSignals: NO_WAKE_SIGNALS,
    store,
    newRequestId: requestIdGenerator('e2e-doorbell'),
  })
  client.start()
  await waitUntil(() => store.getState().synced, 10_000)
}, 600_000)

afterAll(async () => {
  stopDoorbell?.()
  dismissPhoneDoorbell()
  client?.stop()
  await hub?.stop()
})

describe('the doorbell on a phone with VESTA on screen, against vesta-hubd --dev', () => {
  it('follows the dashboard’s doorbell, the home being set up', () => {
    expect(home?.set_up).toBe(true)
    expect(overlay().doorbell_target).toBe('front_doorbell/main')
  })

  it(
    'shows the notice when the simulated doorbell rings, says when, and gets attention once',
    async () => {
      const onRing = vi.fn()
      stopDoorbell = startPhoneDoorbell(overlay(), live(), { visibility: ON_SCREEN, onRing })

      await waitUntil(() => usePhoneDoorbellStore.getState().ring !== null, RING_WAIT_MS)
      const ring = usePhoneDoorbellStore.getState().ring
      const arrived = Date.now()
      expect(ringShowing(ring, arrived)).toBe(true)
      // The home's own time of the ring, a moment ago on this machine's clock.
      expect(Math.abs(arrived - (ring?.at ?? 0))).toBeLessThan(5_000)
      // It closes by itself after the dashboard's 45 s.
      expect((ring?.until ?? 0) - arrived).toBeGreaterThan(40_000)
      expect((ring?.until ?? 0) - arrived).toBeLessThanOrEqual(45_000)
      expect(onRing).toHaveBeenCalledTimes(1)
      // Nothing of the wall panel's: no overlay, nothing woken or kept on.
      expect(useKioskStore.getState()).toEqual({ asleep: false, ringing: false, ringingUntil: null })
    },
    RING_WAIT_MS + 10_000,
  )

  it('opens the door linked to the doorbell from the notice, which then closes', async () => {
    expect(usePhoneDoorbellStore.getState().ring).not.toBeNull()
    const target = overlay().open_target
    const door = target === undefined ? undefined : selectEndpointView(store.getState(), target)
    const command = door === undefined ? null : openCommand(door.endpoint)
    expect(command).toEqual({ capability: 'trigger', action: 'fire' })
    if (target === undefined || command === null || door === undefined) return
    // Without a phone's prompt here (no app), the "yes" on screen confirms;
    // the home still refuses it unconfirmed (hub-smoke.e2e.ts).
    const visit = usePhoneDoorbellStore.getState().ring?.visit ?? 0
    await expect(openLinkedDoor(live(), { target, command, name: door.endpoint.name }, visit)).resolves.toEqual({
      ok: true,
    })
    expect(usePhoneDoorbellStore.getState().ring).toBeNull()
  })
})
