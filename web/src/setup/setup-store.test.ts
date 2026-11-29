import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import type { Dashboard, HomeInfo, HomeUpdate } from '@/api/generated'
import { createDemoHomeApi } from '@/demo/demo-setup'
import type { SaveDashboard } from '@/editor/editor-store'
import type { HomeItem } from '@/editor/model'
import type { HomeApi, HomeResult } from '@/setup/api'
import {
  connectSetup,
  dismissFinishedHint,
  finishSetup,
  goBack,
  goNext,
  goTo,
  makeMyScreen,
  resume,
  saveName,
  SETUP_STEP_KEY,
  useSetupStore,
} from '@/setup/setup-store'

const BASE: Dashboard = {
  schema_version: 1,
  theme: { preset: 'default', auto_dark_mode: true, touch_scale: 'large' },
  kiosk: { screensaver_timeout_sec: 120, wake_on: [] },
  pages: [],
}
const TITLES = { home: 'Home', other: 'Other things' }
const LAMP: HomeItem = { target: 'lamp/main', name: 'Lamp', type: 'light', capabilities: ['on_off'] }

/** A home that answers at once, like the real one would. */
function fakeHome(start: HomeInfo = { set_up: false }, pinChosen = () => true) {
  let home = start
  let listener: (() => void) | null = null
  const updates: HomeUpdate[] = []
  let reachable = true
  const api: HomeApi = {
    read: () => Promise.resolve(reachable ? { ...home } : null),
    update: (update): Promise<HomeResult> => {
      updates.push(update)
      if (!reachable) return Promise.resolve({ ok: false, problem: 'failed' })
      if (update.name?.trim() === '') return Promise.resolve({ ok: false, problem: 'invalid_name' })
      if (update.set_up === true && !pinChosen()) return Promise.resolve({ ok: false, problem: 'pin_not_set' })
      home = { ...home, ...(update.name === undefined ? {} : { name: update.name }), ...(update.set_up === true ? { set_up: true } : {}) }
      return Promise.resolve({ ok: true, home: { ...home } })
    },
    subscribe: (next) => {
      listener = next
      return () => {
        listener = null
      }
    },
  }
  return {
    api,
    updates,
    /** Another screen changed the home: it tells every screen to look again. */
    changeElsewhere: (next: HomeInfo) => {
      home = next
      listener?.()
    },
    setReachable: (next: boolean) => {
      reachable = next
    },
  }
}

const flush = () => new Promise((resolve) => setTimeout(resolve, 0))

function memoryStorage() {
  const values = new Map<string, string>()
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value),
    removeItem: (key: string) => values.delete(key),
    values,
  }
}

let stop: (() => void) | null = null
let storage = memoryStorage()

beforeEach(() => {
  storage = memoryStorage()
  vi.stubGlobal('localStorage', storage)
})

afterEach(() => {
  stop?.()
  stop = null
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

describe('the first run store', () => {
  it('asks the home how it is, and again when the home says so', async () => {
    const home = fakeHome()
    stop = connectSetup(home.api)
    await flush()
    expect(useSetupStore.getState().home).toEqual({ set_up: false })
    home.changeElsewhere({ name: 'Casa', set_up: true })
    await flush()
    expect(useSetupStore.getState().home).toEqual({ name: 'Casa', set_up: true })
  })

  it('asks again by itself when the home could not be asked', async () => {
    vi.useFakeTimers()
    const home = fakeHome()
    home.setReachable(false)
    stop = connectSetup(home.api)
    await vi.advanceTimersByTimeAsync(0)
    expect(useSetupStore.getState().home).toBeNull()
    home.setReachable(true)
    await vi.advanceTimersByTimeAsync(3_000)
    expect(useSetupStore.getState().home).toEqual({ set_up: false })
  })

  it('resumes once, at the step this screen was on, and remembers each step', async () => {
    storage.setItem(SETUP_STEP_KEY, 'screen')
    stop = connectSetup(fakeHome({ name: 'Casa', set_up: false }).api)
    await flush()
    resume({ named: true, pinChosen: false, pages: 0 })
    // The PIN is not chosen yet: no further than that.
    expect(useSetupStore.getState().step).toBe('pin')
    resume({ named: true, pinChosen: true, pages: 0 })
    expect(useSetupStore.getState().step).toBe('pin')
    goNext()
    expect(useSetupStore.getState().step).toBe('things')
    expect(storage.getItem(SETUP_STEP_KEY)).toBe('things')
    goBack()
    expect(storage.getItem(SETUP_STEP_KEY)).toBe('pin')
  })

  it('saves the name, then goes on to the PIN', async () => {
    const home = fakeHome()
    stop = connectSetup(home.api)
    await flush()
    goTo('name')
    await saveName('   ')
    expect(useSetupStore.getState().problem).toBe('invalid_name')
    expect(home.updates).toEqual([])
    await saveName('  Casa de prueba ')
    expect(home.updates).toEqual([{ name: 'Casa de prueba' }])
    expect(useSetupStore.getState().home?.name).toBe('Casa de prueba')
    expect(useSetupStore.getState().step).toBe('pin')
    expect(useSetupStore.getState().problem).toBeNull()
    // The same name again: nothing to send.
    goTo('name')
    await saveName('Casa de prueba')
    expect(home.updates).toHaveLength(1)
    expect(useSetupStore.getState().step).toBe('pin')
  })

  it('cannot finish without a PIN: back to that step', async () => {
    let pin = false
    const home = fakeHome({ name: 'Casa', set_up: false }, () => pin)
    stop = connectSetup(home.api)
    await flush()
    goTo('screen')
    expect(await finishSetup()).toBe(false)
    expect(useSetupStore.getState().step).toBe('pin')
    expect(useSetupStore.getState().problem).toBe('pin_not_set')
    expect(useSetupStore.getState().home?.set_up).toBe(false)
    pin = true
    goTo('screen')
    expect(await finishSetup()).toBe(true)
    expect(useSetupStore.getState().home?.set_up).toBe(true)
    expect(useSetupStore.getState().justFinished).toBe(true)
    expect(storage.getItem(SETUP_STEP_KEY)).toBeNull()
    dismissFinishedHint()
    expect(useSetupStore.getState().justFinished).toBe(false)
  })

  it('makes the screen, saves it, then finishes', async () => {
    const home = fakeHome({ name: 'Casa', set_up: false })
    stop = connectSetup(home.api)
    await flush()
    const saved: Dashboard[] = []
    const save: SaveDashboard = (dashboard, revision) => {
      expect(revision).toBe('r1')
      saved.push(dashboard)
      return Promise.resolve({ ok: true })
    }
    expect(await makeMyScreen(BASE, 'r1', [LAMP], TITLES, save)).toBe(true)
    expect(saved[0]?.pages.map((page) => page.id)).toEqual(['home'])
    expect(home.updates).toEqual([{ set_up: true }])
    expect(useSetupStore.getState().home?.set_up).toBe(true)
  })

  it('does not finish when the screen could not be saved', async () => {
    const home = fakeHome({ name: 'Casa', set_up: false })
    stop = connectSetup(home.api)
    await flush()
    const conflict: SaveDashboard = () => Promise.resolve({ ok: false, reason: 'conflict' })
    expect(await makeMyScreen(BASE, 'r1', [LAMP], TITLES, conflict)).toBe(false)
    expect(useSetupStore.getState().problem).toBe('conflict')
    expect(home.updates).toEqual([])
    expect(useSetupStore.getState().home?.set_up).toBe(false)
  })

  it('forgets everything when disconnected', async () => {
    stop = connectSetup(fakeHome({ name: 'Casa', set_up: false }).api)
    await flush()
    goTo('things')
    stop()
    stop = null
    expect(useSetupStore.getState()).toMatchObject({ home: null, step: 'welcome', resumed: false })
  })
})

describe('the demo home', () => {
  it('has the same rules as a real one', async () => {
    vi.useFakeTimers()
    let pin = false
    const api = createDemoHomeApi({ pinChosen: () => pin, delayMs: 0 })
    const read = api.read()
    await vi.advanceTimersByTimeAsync(0)
    expect(await read).toEqual({ set_up: false })
    const refused = api.update({ name: 'x'.repeat(41) })
    await vi.advanceTimersByTimeAsync(0)
    expect(await refused).toEqual({ ok: false, problem: 'invalid_name' })
    const early = api.update({ set_up: true })
    await vi.advanceTimersByTimeAsync(0)
    expect(await early).toEqual({ ok: false, problem: 'pin_not_set' })
    pin = true
    const done = api.update({ name: ' Casa ', set_up: true })
    await vi.advanceTimersByTimeAsync(0)
    expect(await done).toEqual({ ok: true, home: { name: 'Casa', set_up: true } })
  })
})
