/**
 * End to end: scenes against `vesta-hubd --dev`, through the app's own API
 * layer and live client. Saves how the living room is, changes it by hand,
 * presses the scene and sees it come back; then switches the light off by
 * hand and sees it stay off (the home keeps no "expected" state and never
 * sends a scene again).
 *
 *   pnpm test:e2e                                        # starts a hub with cargo
 *   VESTA_HUB_URL=http://127.0.0.1:8080 pnpm test:e2e    # uses a running hub
 *
 * The scene it saves is removed again at the end, and the light is put
 * back the way it was.
 */
import { afterAll, beforeAll, describe, expect, it } from 'vitest'

import { startHub, type RunningHub } from './hub'

import type { Command, OnOffState } from '@/api/generated'
import { activateScene, captureScene, deleteScene, fetchScenes } from '@/api/scenes-api'
import { createDeviceStore, type DeviceStore } from '@/live/device-store'
import { createLiveClient, requestIdGenerator, type LiveClient } from '@/live/live-client'
import { WS_PATH } from '@/lib/ws/url'

const LIGHT = 'living_room_light/main'
const BLIND = 'bedroom_blind/main'
const GARAGE = 'garage_door/main'
const NO_WAKE_SIGNALS = { subscribe: () => () => undefined }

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

const sleep = (ms: number) =>
  new Promise<void>((resolve) => {
    setTimeout(resolve, ms)
  })

let hub: RunningHub | undefined
let client: LiveClient | undefined
let store: DeviceStore
let before: { on?: boolean; level?: number } = {}
let saved: string | undefined

function base(): { baseUrl: string } {
  if (hub === undefined) throw new Error('no hub')
  return { baseUrl: hub.baseUrl }
}

function live(): LiveClient {
  if (client === undefined) throw new Error('client not started')
  return client
}

function light(): { on?: boolean; level?: number } {
  const capabilities = store.getState().endpoints[LIGHT]?.capabilities
  const onOff: OnOffState | undefined = capabilities?.on_off?.state
  return { on: onOff?.on, level: capabilities?.level?.state?.level }
}

const on: Command = { capability: 'on_off', action: 'on' }
const off: Command = { capability: 'on_off', action: 'off' }
const dim = (level: number): Command => ({ capability: 'level', action: 'set', level })

beforeAll(async () => {
  hub = await startHub()
  store = createDeviceStore()
  client = createLiveClient({
    url: `${hub.baseUrl.replace(/^http/, 'ws')}${WS_PATH}`,
    wakeSignals: NO_WAKE_SIGNALS,
    store,
    newRequestId: requestIdGenerator('e2e-scenes'),
  })
  client.start()
  await waitUntil(() => store.getState().synced && light().on !== undefined)
  before = light()
}, 600_000)

afterAll(async () => {
  if (saved !== undefined) await deleteScene(saved, base())
  if (client !== undefined) {
    if (before.level !== undefined) await client.sendCommand(LIGHT, dim(before.level))
    if (before.on !== undefined) await client.sendCommand(LIGHT, before.on ? on : off)
    client.stop()
  }
  await hub?.stop()
})

describe('scenes, end to end', () => {
  it('save how things are, leaving out what a scene never touches', async () => {
    await expect(live().sendCommand(LIGHT, dim(40))).resolves.toEqual({ ok: true })
    await waitUntil(() => light().on === true && light().level === 40)

    const result = await captureScene({ name: 'Evening', targets: [LIGHT, BLIND, GARAGE] }, base())
    if (result.status !== 'saved') throw new Error(`not saved: ${result.status}`)
    saved = result.captured.scene.id
    // The garage door guards the home: never part of a scene.
    expect(result.captured.skipped).toEqual([GARAGE])
    // Brightness first, then on, then the white tone it has now.
    expect(result.captured.scene.steps.filter((step) => step.target === LIGHT).map((step) => step.command)).toEqual([
      dim(40),
      on,
      expect.objectContaining({ capability: 'color_temperature', action: 'set' }),
    ])
    const listed = await fetchScenes(base())
    expect(listed.scenes.map((scene) => scene.id)).toContain(saved)
  })

  it('bring them back once when pressed, and the hand switch wins afterwards', async () => {
    if (saved === undefined) throw new Error('no scene')
    await live().sendCommand(LIGHT, off)
    await waitUntil(() => light().on === false)

    const result = await activateScene(saved, base())
    expect(result).toEqual({ scene_id: saved, targets: 2, failed: [], missing: [] })
    await waitUntil(() => light().on === true && light().level === 40)

    // Someone switches it off right after: it stays off.
    await live().sendCommand(LIGHT, off)
    await waitUntil(() => light().on === false)
    await sleep(800)
    expect(light().on).toBe(false)
  })
})
