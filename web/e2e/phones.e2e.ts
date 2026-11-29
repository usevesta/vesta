/**
 * End to end: "Add a phone" against `vesta-hubd --dev`, through the app's
 * own layers (the REST calls of `src/live/phones.ts`, the two WebSocket
 * messages, and the store behind the screen). The simulated home has no
 * real phones: its development routes play the phone that scans the code.
 *
 *   pnpm test:e2e                                        # starts a hub with cargo
 *   VESTA_HUB_URL=http://127.0.0.1:8080 pnpm test:e2e    # uses a running hub
 */
import { afterAll, beforeAll, describe, expect, it } from 'vitest'

import { startHub, type RunningHub } from './hub'

import { createDeviceStore } from '@/live/device-store'
import { createLiveClient, requestIdGenerator, type LiveClient } from '@/live/live-client'
import { createLivePhonesApi } from '@/live/phones'
import { WS_PATH } from '@/lib/ws/url'
import type { PhonesApi } from '@/phones/api'
import { qrDrawing } from '@/phones/logic'
import {
  chooseGrant,
  closeAddFlow,
  connectPhones,
  loadPhones,
  openAddFlow,
  removePhone,
  renamePhone,
  submitPin,
  usePhonesStore,
  type AddFlow,
} from '@/phones/phones-store'

const NO_WAKE_SIGNALS = { subscribe: () => () => undefined }
const PIN = '2468'

function waitUntil(check: () => boolean, timeoutMs = 10_000): Promise<void> {
  return new Promise((resolve, reject) => {
    const started = Date.now()
    const poll = () => {
      if (check()) resolve()
      else if (Date.now() - started > timeoutMs) reject(new Error('timed out'))
      else setTimeout(poll, 20)
    }
    poll()
  })
}

let hub: RunningHub | undefined
let client: LiveClient | undefined
let api: PhonesApi | undefined
let disconnect: () => void = () => undefined

const flow = (): AddFlow | null => usePhonesStore.getState().flow
const step = () => flow()?.step

function home(): PhonesApi {
  if (api === undefined) throw new Error('not connected')
  return api
}

/** A development route of the simulated home (a phone scanning the code…). */
async function dev(path: string, body?: unknown): Promise<Response> {
  if (hub === undefined) throw new Error('no hub')
  return fetch(`${hub.baseUrl}/api/v1/dev/${path}`, {
    method: 'POST',
    ...(body === undefined ? {} : { headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }),
  })
}

function tomorrow(): string {
  return new Date(Date.now() + 24 * 60 * 60_000).toISOString()
}

beforeAll(async () => {
  hub = await startHub()
  const store = createDeviceStore()
  client = createLiveClient({
    url: `${hub.baseUrl.replace(/^http/, 'ws')}${WS_PATH}`,
    wakeSignals: NO_WAKE_SIGNALS,
    store,
    newRequestId: requestIdGenerator('e2e-phones'),
  })
  client.start()
  await waitUntil(() => store.getState().synced)
  api = createLivePhonesApi(client, { baseUrl: hub.baseUrl })
  disconnect = connectPhones(api)
}, 600_000)

afterAll(async () => {
  closeAddFlow()
  disconnect()
  await api?.closePairing()
  client?.stop()
  await hub?.stop()
})

describe('adding a phone to the simulated home, end to end', () => {
  it('lists the phones of the home', async () => {
    await loadPhones()
    const { status, phones } = usePhonesStore.getState()
    expect(status).toBe('ready')
    for (const phone of phones) {
      expect(phone.id).not.toBe('')
      expect(['admin', 'member', 'guest']).toContain(phone.role)
    }
  })

  it('shows a code for a guest, sees the phone join, names it, and hears about a reused code', async () => {
    await openAddFlow()
    expect(step()).toBe('who')

    const until = tomorrow()
    await chooseGrant({ role: 'guest', until })
    const shown = flow()
    if (shown?.step !== 'code') throw new Error(`expected the code, got ${String(shown?.step)}`)
    expect(shown.window.role).toBe('guest')
    expect(qrDrawing(shown.window.qr)).not.toBeNull()
    expect(new Date(shown.window.closes_at).getTime()).toBeGreaterThan(Date.now())
    expect((await home().pairingStatus())?.window).toBeDefined()

    // A phone scans the code.
    expect((await dev('phone-joined', { name: 'iPhone' })).ok).toBe(true)
    await waitUntil(() => step() === 'added')
    const added = flow()
    if (added?.step !== 'added') throw new Error('expected the added step')
    expect(added.phone).toMatchObject({ name: 'iPhone', role: 'guest' })
    await waitUntil(() => usePhonesStore.getState().phones.some((phone) => phone.id === added.phone.id))

    // "Whose phone is this?"
    expect(await renamePhone(added.phone.id, "Robin's phone")).toBe(true)
    expect(flow()).toMatchObject({ step: 'added', phone: { name: "Robin's phone" } })

    // A second phone tries the same code.
    const reused = await dev('code-reused')
    if (reused.ok) {
      await waitUntil(() => step() === 'reused')
      expect(flow()).toMatchObject({ step: 'reused', phone: { id: added.phone.id } })
    }

    // "Remove": gone at once.
    expect(await removePhone(added.phone.id)).toBe(true)
    expect((await home().list())?.some((phone) => phone.id === added.phone.id)).toBe(false)

    // Leaving the screen stops the code.
    closeAddFlow()
    await waitUntil(() => step() === undefined)
    await home().closePairing()
    expect((await home().pairingStatus())?.window).toBeUndefined()
  })

  it('asks for the settings PIN before adding someone who lives here', async () => {
    await openAddFlow()
    expect(step()).toBe('who')
    await chooseGrant({ role: 'member' })
    const asked = flow()
    if (asked?.step !== 'pin') throw new Error(`expected the PIN pad, got ${String(asked?.step)}`)

    if (asked.mode === 'choose') {
      // A fresh home: choose the PIN, which then shows the code.
      await submitPin(PIN)
      expect(step()).toBe('code')
      closeAddFlow()

      // Now it is asked for, and a wrong one is refused in plain terms.
      await openAddFlow()
      expect(usePhonesStore.getState().pinSet).toBe(true)
      await chooseGrant({ role: 'admin' })
      expect(flow()).toMatchObject({ step: 'pin', mode: 'enter' })
      await submitPin('0000')
      expect(flow()).toMatchObject({ step: 'pin', mode: 'enter', problem: 'wrong' })
      await submitPin(PIN)
      expect(flow()).toMatchObject({ step: 'code', window: { role: 'admin' } })
    } else {
      // A shared hub that already has a PIN this test does not know.
      expect(asked.mode).toBe('enter')
    }
    closeAddFlow()
  })
})
