import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import type { KeepRunning } from '@/api/generated/shell'
import {
  allow,
  closeOffer,
  hasKeepRunning,
  offerFor,
  refreshKeepRunning,
  setOpenOnStart,
  shouldOffer,
  startKeepRunning,
  useKeepRunningStore,
} from '@/live/kiosk/keep-running'
import { browserPlatform, NOTHING_TO_KEEP_RUNNING, type Platform } from '@/platform'

const NEVER_ASKED: KeepRunning = { notice: 'ask', battery: 'ask', open_on_start: false }

/** A tablet whose answers are scripted: each call takes the next one. */
function tablet(...answers: (KeepRunning | 'failed')[]) {
  const calls: string[] = []
  const next = (call: string) => {
    calls.push(call)
    const answer = answers.shift()
    if (answer === undefined) throw new Error(`no answer scripted for ${call}`)
    return Promise.resolve(answer)
  }
  const device: Platform = {
    ...browserPlatform,
    keepRunning: () => next('status') as Promise<KeepRunning>,
    allowNotice: () => next('notice'),
    allowBattery: () => next('battery'),
    setOpenOnStart: (on) => next(`open_on_start:${String(on)}`),
  }
  return { device, calls }
}

function memoryStorage() {
  const items = new Map<string, string>()
  return {
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => {
      items.set(key, value)
    },
    removeItem: (key: string) => {
      items.delete(key)
    },
  }
}

beforeEach(() => {
  vi.stubGlobal('localStorage', memoryStorage())
  useKeepRunningStore.setState({
    status: NOTHING_TO_KEEP_RUNNING,
    busy: false,
    offered: false,
    offer: [],
    failed: false,
  })
})

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('what to show', () => {
  it('shows nothing where the home does not run on the device', () => {
    expect(hasKeepRunning(NOTHING_TO_KEEP_RUNNING)).toBe(false)
    expect(hasKeepRunning({ ...NOTHING_TO_KEEP_RUNNING, open_on_start: false })).toBe(true)
    expect(hasKeepRunning({ ...NOTHING_TO_KEEP_RUNNING, battery: 'allowed' })).toBe(true)
  })

  it('offers only what was never asked, once', () => {
    expect(offerFor(NEVER_ASKED)).toEqual(['notice', 'battery'])
    expect(offerFor({ ...NEVER_ASKED, notice: 'refused' })).toEqual(['battery'])
    expect(offerFor({ notice: 'allowed', battery: 'refused', open_on_start: null })).toEqual([])
    expect(shouldOffer({ status: NEVER_ASKED, offered: false })).toBe(true)
    expect(shouldOffer({ status: NEVER_ASKED, offered: true })).toBe(false)
    expect(shouldOffer({ status: NOTHING_TO_KEEP_RUNNING, offered: false })).toBe(false)
  })
})

describe('the one-time offer', () => {
  it('opens with the questions never asked and keeps them while they are answered', async () => {
    const answered: KeepRunning = { ...NEVER_ASKED, notice: 'refused' }
    const { device } = tablet(NEVER_ASKED, answered, answered)
    await refreshKeepRunning(device)
    expect(useKeepRunningStore.getState().offer).toEqual(['notice', 'battery'])

    await allow(device, 'notice')
    expect(useKeepRunningStore.getState().status.notice).toBe('refused')
    // A refresh while it shows (the panel came back from the tablet's dialog)
    // keeps the same questions in view.
    await refreshKeepRunning(device)
    expect(useKeepRunningStore.getState().offer).toEqual(['notice', 'battery'])
  })

  it('never shows again on this screen once closed', async () => {
    const { device } = tablet(NEVER_ASKED, NEVER_ASKED)
    await refreshKeepRunning(device)
    closeOffer()
    expect(useKeepRunningStore.getState()).toMatchObject({ offered: true, offer: [] })
    expect(localStorage.getItem('vesta.keepRunning.offered')).toBe('yes')
    await refreshKeepRunning(device)
    expect(useKeepRunningStore.getState().offer).toEqual([])
  })

  it('does not open where nothing needs asking', async () => {
    const { device } = tablet({ notice: 'allowed', battery: 'allowed', open_on_start: false })
    await refreshKeepRunning(device)
    expect(useKeepRunningStore.getState().offer).toEqual([])
  })
})

describe('requests', () => {
  it('ends with what the tablet says is true now', async () => {
    const on: KeepRunning = { notice: 'allowed', battery: 'allowed', open_on_start: true }
    const { device, calls } = tablet(on, { ...on, open_on_start: false })
    await setOpenOnStart(device, true)
    expect(useKeepRunningStore.getState().status).toEqual(on)
    await setOpenOnStart(device, false)
    expect(useKeepRunningStore.getState().status.open_on_start).toBe(false)
    expect(calls).toEqual(['open_on_start:true', 'open_on_start:false'])
    expect(useKeepRunningStore.getState().busy).toBe(false)
  })

  it('keeps the last known status and says so when the tablet refuses', async () => {
    useKeepRunningStore.setState({ status: NEVER_ASKED })
    const { device } = tablet('failed')
    await allow(device, 'battery')
    expect(useKeepRunningStore.getState()).toMatchObject({ status: NEVER_ASKED, failed: true, busy: false })
  })

  it('asks one thing at a time', async () => {
    const { device, calls } = tablet(NEVER_ASKED)
    const first = allow(device, 'notice')
    await allow(device, 'battery')
    await first
    expect(calls).toEqual(['notice'])
  })
})

class FakePage extends EventTarget {
  visibilityState: DocumentVisibilityState = 'visible'
}

describe('startKeepRunning', () => {
  it('reads the status now and whenever the panel shows again', async () => {
    const page = new FakePage()
    const { device, calls } = tablet(NEVER_ASKED, NEVER_ASKED)
    const stop = startKeepRunning(device, page as unknown as Document)
    await vi.waitFor(() => {
      expect(useKeepRunningStore.getState().status).toEqual(NEVER_ASKED)
    })

    page.visibilityState = 'hidden'
    page.dispatchEvent(new Event('visibilitychange'))
    page.visibilityState = 'visible'
    page.dispatchEvent(new Event('visibilitychange'))
    stop()
    page.dispatchEvent(new Event('visibilitychange'))
    expect(calls).toEqual(['status', 'status'])
  })
})
