/**
 * End to end: the first run against `vesta-hubd --home <empty folder>`
 * (a real home, sign-in on, signed in like the panel), through the app's
 * own layers: the first run's store over `src/live/setup.ts`, the settings
 * PIN through the phones store over `src/live/phones.ts`, "connect an app"
 * through the accounts store over `src/live/accounts.ts` (with the made-up
 * app, `--demo-app`), "make my screen for me" saved like the editor saves.
 * Then the hub is stopped and started again on the same folder: the same
 * home, set up.
 *
 *   pnpm test:e2e      # starts the hub with cargo (VESTA_HUB_URL does not apply: it needs an empty folder)
 */
import { existsSync } from 'node:fs'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { afterAll, beforeAll, describe, expect, it } from 'vitest'

import { startHub, type RunningHub } from './hub'

import { addThings, connectAccounts, loadProviders, openFlow, submitAnswer, useAccountsStore } from '@/accounts/accounts-store'
import { fetchVersionedDashboard, saveDashboard } from '@/api/dashboard-api'
import { fetchDevices } from '@/api/http'
import type { SaveDashboard } from '@/editor/editor-store'
import { applySnapshot, EMPTY_DEVICE_DATA } from '@/live/device-store'
import { homeItems } from '@/live/editor'
import { createLiveAccountsApi } from '@/live/accounts'
import { createLivePhonesApi } from '@/live/phones'
import { createLiveHomeApi } from '@/live/setup'
import { chooseFirstPin, connectPhones, loadPinStatus, usePhonesStore } from '@/phones/phones-store'
import { thingCount } from '@/setup/logic'
import { connectSetup, finishSetup, goTo, makeMyScreen, saveName, useSetupStore } from '@/setup/setup-store'

/**
 * The home itself, as the hub keeps it in its folder (`HomeFolder::HOME_FILES`):
 * what the household made. The hub keeps files of its own there too (the
 * link's key, the phones, where it listens, …): they are not the home.
 */
const HOME_FILES = ['config.json', 'dashboard.json', 'scenes.json', 'state']

function homeFilesIn(dir: string): string[] {
  return HOME_FILES.filter((name) => existsSync(join(dir, name)))
}

/** The hub tells screens to look again over the WebSocket; these steps ask by themselves. */
const NO_EVENTS = { onMessage: () => () => undefined }

function waitUntil(check: () => boolean, timeoutMs = 20_000): Promise<void> {
  return new Promise((resolve, reject) => {
    const started = Date.now()
    const poll = () => {
      if (check()) resolve()
      else if (Date.now() - started > timeoutMs) reject(new Error('timed out'))
      else setTimeout(poll, 25)
    }
    poll()
  })
}

let folder = ''
let hub: RunningHub | undefined
let disconnect: (() => void)[] = []

function running(): RunningHub {
  if (hub === undefined) throw new Error('no hub')
  return hub
}

/** The panel's view of the home: the stores, connected to this hub. */
function connect(): void {
  const options = { baseUrl: running().baseUrl, fetch: running().fetch }
  disconnect = [
    connectSetup(createLiveHomeApi(NO_EVENTS, options)),
    connectPhones(createLivePhonesApi(NO_EVENTS, options)),
    connectAccounts(createLiveAccountsApi(options)),
  ]
}

function disconnectAll(): void {
  for (const stop of disconnect) stop()
  disconnect = []
}

async function itemsNow() {
  const snapshot = await fetchDevices({ baseUrl: running().baseUrl, fetch: running().fetch })
  return homeItems(applySnapshot(EMPTY_DEVICE_DATA, snapshot))
}

beforeAll(async () => {
  // The folder the hub keeps the home in does not exist yet: it makes it.
  folder = join(await mkdtemp(join(tmpdir(), 'vesta-first-run-')), 'home')
  hub = await startHub({ home: folder, demoApp: true })
  connect()
})

afterAll(async () => {
  disconnectAll()
  await hub?.stop()
  if (folder !== '') await rm(join(folder, '..'), { recursive: true, force: true })
})

describe('the first run', () => {
  it('starts with a real, empty home that is not set up', async () => {
    await waitUntil(() => useSetupStore.getState().home !== null)
    expect(useSetupStore.getState().home).toEqual({ set_up: false })
    expect(await itemsNow()).toEqual([])
    const { dashboard } = await fetchVersionedDashboard({ baseUrl: running().baseUrl, fetch: running().fetch })
    expect(dashboard.pages).toEqual([])
    // Nothing of the home yet, whatever the hub keeps there for itself.
    expect(homeFilesIn(folder)).toEqual([])
  })

  it('will not finish before a settings PIN is chosen', async () => {
    goTo('screen')
    expect(await finishSetup()).toBe(false)
    expect(useSetupStore.getState().step).toBe('pin')
    expect(useSetupStore.getState().problem).toBe('pin_not_set')
    expect(useSetupStore.getState().home?.set_up).toBe(false)
  })

  it('names the home', async () => {
    goTo('name')
    await saveName('  Casa de prueba ')
    expect(useSetupStore.getState().problem).toBeNull()
    expect(useSetupStore.getState().home).toEqual({ name: 'Casa de prueba', set_up: false })
    expect(useSetupStore.getState().step).toBe('pin')
    // Its name is the first thing of the home that is saved.
    expect(homeFilesIn(folder)).toEqual(['config.json'])
  })

  it('chooses the settings PIN', async () => {
    expect(await loadPinStatus()).toBe(true)
    expect(usePhonesStore.getState().pinSet).toBe(false)
    expect(await chooseFirstPin('2468')).toEqual({ ok: true })
    expect(await loadPinStatus()).toBe(true)
    expect(usePhonesStore.getState().pinSet).toBe(true)
  })

  it('brings things in from an app', async () => {
    await loadProviders()
    const app = useAccountsStore.getState().providers.find((provider) => provider.id === 'demo_app')
    if (app === undefined) throw new Error('the made-up app is not offered')
    await openFlow(app)
    await waitUntil(() => useAccountsStore.getState().flow?.step.step === 'ask')
    await submitAnswer('abc123')
    // The made-up app's code "is scanned" by itself after a few seconds.
    await waitUntil(() => useAccountsStore.getState().flow?.step.step === 'review', 30_000)
    const step = useAccountsStore.getState().flow?.step
    if (step?.step !== 'review') throw new Error('no list')
    const ready = step.found.filter((thing) => thing.status === 'ready').map((thing) => thing.id)
    expect(ready.length).toBeGreaterThan(0)
    await addThings(ready)
    await waitUntil(() => useAccountsStore.getState().flow?.step.step === 'done')
    expect(thingCount(await itemsNow())).toBe(ready.length)
  }, 60_000)

  it('makes the screen and is set up', async () => {
    const options = { baseUrl: running().baseUrl, fetch: running().fetch }
    const { dashboard, revision } = await fetchVersionedDashboard(options)
    const items = await itemsNow()
    const save: SaveDashboard = async (next, base) => {
      const result = await saveDashboard(next, base, options)
      return result.status === 'saved' ? { ok: true } : { ok: false, reason: result.status === 'conflict' ? 'conflict' : 'failed' }
    }
    goTo('screen')
    expect(await makeMyScreen(dashboard, revision, items, { home: 'Home', other: 'Other things' }, save)).toBe(true)
    expect(useSetupStore.getState().home).toEqual({ name: 'Casa de prueba', set_up: true })
    expect(useSetupStore.getState().justFinished).toBe(true)
    const saved = (await fetchVersionedDashboard(options)).dashboard
    expect(saved.pages.length).toBeGreaterThan(0)
    const shown = saved.pages.flatMap((page) => page.widgets).filter((widget) => widget.target !== undefined)
    expect(shown.length).toBe(items.length)
    expect(saved.pages[0]?.widgets[0]?.type).toBe('clock-weather')
  })

  it('is the same home after a restart', async () => {
    const before = {
      items: await itemsNow(),
      dashboard: (await fetchVersionedDashboard({ baseUrl: running().baseUrl, fetch: running().fetch })).dashboard,
    }
    disconnectAll()
    await running().stop()
    hub = await startHub({ home: folder })
    connect()
    await waitUntil(() => useSetupStore.getState().home !== null)
    expect(useSetupStore.getState().home).toEqual({ name: 'Casa de prueba', set_up: true })
    expect((await itemsNow()).map((item) => item.target)).toEqual(before.items.map((item) => item.target))
    const after = await fetchVersionedDashboard({ baseUrl: running().baseUrl, fetch: running().fetch })
    expect(after.dashboard).toEqual(before.dashboard)
    expect(await loadPinStatus()).toBe(true)
    expect(usePhonesStore.getState().pinSet).toBe(true)
    // Without --demo-app now: the made-up app is not offered to a real home.
    await loadProviders()
    expect(useAccountsStore.getState().providers.some((provider) => provider.id === 'demo_app')).toBe(false)
  }, 600_000)
})
