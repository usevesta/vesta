import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import type { Dashboard, DoorbellOverlay, EndpointEvent, Kiosk } from '@/api/generated'
import { startScreensaver, useKioskStore, type EventSource } from '@/live/kiosk/kiosk'
import type { CommandOutcome, LiveClient } from '@/live/live-client'
import {
  dismissPhoneDoorbell,
  doorbellToShow,
  formatRingTime,
  HELD_RING_MS,
  openLinkedDoor,
  RING_ATTENTION_GAP_MS,
  ringShowing,
  startPhoneDoorbell,
  timeLeft,
  usePhoneDoorbellStore,
  type PageVisibility,
} from '@/phone/doorbell'

class FakeEvents implements EventSource {
  readonly #listeners = new Set<(event: EndpointEvent) => void>()
  onEvent = (listener: (event: EndpointEvent) => void) => {
    this.#listeners.add(listener)
    return () => {
      this.#listeners.delete(listener)
    }
  }
  emit(target: string, event: EndpointEvent['event'], at = '2026-12-01T17:42:05Z') {
    for (const listener of this.#listeners) listener({ target, event, at })
  }
  get listening() {
    return this.#listeners.size
  }
}

/** The page on screen or not, as a test says. */
class FakeVisibility implements PageVisibility {
  shown = true
  readonly #listeners = new Set<(visible: boolean) => void>()
  visible = () => this.shown
  onChange = (listener: (visible: boolean) => void) => {
    this.#listeners.add(listener)
    return () => {
      this.#listeners.delete(listener)
    }
  }
  hide() {
    this.shown = false
    for (const listener of this.#listeners) listener(false)
  }
  show() {
    this.shown = true
    for (const listener of this.#listeners) listener(true)
  }
  get watching() {
    return this.#listeners.size
  }
}

const OVERLAY: DoorbellOverlay = {
  doorbell_target: 'front_doorbell/main',
  open_target: 'front_door_strike/main',
  auto_dismiss_sec: 45,
}

const DASHBOARD: Dashboard = {
  schema_version: 1,
  theme: { preset: 'glass-dark', auto_dark_mode: true, touch_scale: 'large' },
  kiosk: { screensaver_timeout_sec: 120, wake_on: [] },
  doorbell_overlay: OVERLAY,
  pages: [],
}

/** The phone's clock in these tests: a few seconds after the home's ring. */
const ARRIVED = Date.parse('2026-12-01T17:42:07Z')
const RANG = Date.parse('2026-12-01T17:42:05Z')

let now = ARRIVED
const clock = () => now
let page: FakeVisibility

beforeEach(() => {
  vi.useFakeTimers()
  now = ARRIVED
  page = new FakeVisibility()
})

afterEach(() => {
  dismissPhoneDoorbell()
  vi.useRealTimers()
})

function ring() {
  return usePhoneDoorbellStore.getState().ring
}

/** Both clocks move on: the timers' and the one the logic reads. */
function wait(ms: number) {
  now += ms
  vi.advanceTimersByTime(ms)
}

function start(onRing = vi.fn(), settings: DoorbellOverlay = OVERLAY) {
  const events = new FakeEvents()
  const stop = startPhoneDoorbell(settings, events, { now: clock, visibility: page, onRing })
  return { events, onRing, stop }
}

describe('where the phone notice shows', () => {
  it('follows the dashboard’s doorbell once the home is known and set up', () => {
    expect(doorbellToShow(DASHBOARD, { set_up: true })).toBe(OVERLAY)
    expect(doorbellToShow({ ...DASHBOARD, doorbell_overlay: undefined }, { set_up: true })).toBeUndefined()
    expect(doorbellToShow(null, { set_up: true })).toBeUndefined()
    // Not yet known, or still being set up (the phone says only that).
    expect(doorbellToShow(DASHBOARD, null)).toBeUndefined()
    expect(doorbellToShow(DASHBOARD, { set_up: false })).toBeUndefined()
  })

  it('only in the phone’s own shell: the wall panel keeps its overlay', () => {
    const sources = import.meta.glob<string>('/src/**/*.tsx', { query: '?raw', import: 'default', eager: true })
    const showing = Object.entries(sources)
      .filter(([, source]) => source.includes("from '@/phone/DoorbellNotice'"))
      .map(([path]) => path)
    // `PhoneApp` is only loaded in the app built for a phone (`App.tsx`).
    expect(showing).toEqual(['/src/phone/PhoneApp.tsx'])
    expect(sources['/src/App.tsx']).toContain("lazy(() => import('@/phone/PhoneApp')")
  })
})

describe('the doorbell on a phone with VESTA on screen', () => {
  it('shows on a press of the dashboard’s doorbell, with the home’s time, and closes by itself', () => {
    const { events, onRing, stop } = start()

    events.emit('front_doorbell/main', 'doorbell.pressed')
    expect(ring()).toMatchObject({ at: RANG, until: ARRIVED + 45_000 })
    expect(onRing).toHaveBeenCalledTimes(1)

    wait(44_999)
    expect(ring()).not.toBeNull()
    wait(1)
    expect(ring()).toBeNull()
    expect(onRing).toHaveBeenCalledTimes(1)
    stop()
  })

  it('stays quiet for another doorbell and for other events', () => {
    const { events, onRing, stop } = start()

    events.emit('back_doorbell/main', 'doorbell.pressed')
    events.emit('front_doorbell/main', 'occupancy.detected')
    expect(ring()).toBeNull()
    expect(onRing).not.toHaveBeenCalled()
    stop()
  })

  it('stays quiet while VESTA is off screen, and shows the next ring once it is back', () => {
    const { events, onRing, stop } = start()
    page.shown = false

    events.emit('front_doorbell/main', 'doorbell.pressed')
    expect(ring()).toBeNull()
    expect(onRing).not.toHaveBeenCalled()

    page.shown = true
    events.emit('front_doorbell/main', 'doorbell.pressed')
    expect(ring()).not.toBeNull()
    expect(onRing).toHaveBeenCalledTimes(1)
    stop()
  })

  it('closes as soon as VESTA leaves the screen, its timer with it', () => {
    const { events, stop } = start()

    events.emit('front_doorbell/main', 'doorbell.pressed')
    page.hide()
    expect(ring()).toBeNull()
    expect(vi.getTimerCount()).toBe(0)
    stop()
  })

  it('counts a ring held while VESTA was away from the home’s time of it, without a vibration', () => {
    const { events, onRing, stop } = start()
    page.hide()
    wait(20_000)
    page.show()
    wait(1_000)

    // Rang 30 s ago by the home's clock, delivered as VESTA came back.
    events.emit('front_doorbell/main', 'doorbell.pressed', new Date(now - 30_000).toISOString())
    expect(ring()).toMatchObject({ until: now - 30_000 + 45_000 })
    expect(onRing).not.toHaveBeenCalled()
    wait(14_999)
    expect(ring()).not.toBeNull()
    wait(1)
    expect(ring()).toBeNull()

    // One already over by then is not shown at all.
    page.hide()
    page.show()
    events.emit('front_doorbell/main', 'doorbell.pressed', new Date(now - 50_000).toISOString())
    expect(ring()).toBeNull()
    expect(onRing).not.toHaveBeenCalled()
    stop()
  })

  it('trusts only its own clock while VESTA stays on screen: a home whose clock is off loses no ring', () => {
    const { events, onRing, stop } = start()
    page.hide()
    page.show()
    wait(HELD_RING_MS)

    // The home's clock is ten minutes behind.
    events.emit('front_doorbell/main', 'doorbell.pressed', new Date(now - 600_000).toISOString())
    expect(ring()).toMatchObject({ at: now - 600_000, until: now + 45_000 })
    expect(onRing).toHaveBeenCalledTimes(1)
    stop()
  })

  it('starts the countdown again on another press, within the same visit', () => {
    const { events, stop } = start()

    events.emit('front_doorbell/main', 'doorbell.pressed')
    const first = ring()
    wait(30_000)
    events.emit('front_doorbell/main', 'doorbell.pressed', '2026-12-01T17:42:35Z')
    expect(ring()).toEqual({ visit: first?.visit, at: Date.parse('2026-12-01T17:42:35Z'), until: now + 45_000 })

    wait(44_999)
    expect(ring()).not.toBeNull()
    wait(1)
    expect(ring()).toBeNull()
    stop()
  })

  it('makes a new visit after the notice closed or ran out, so the card starts afresh', () => {
    const { events, stop } = start()

    events.emit('front_doorbell/main', 'doorbell.pressed')
    const first = ring()?.visit
    dismissPhoneDoorbell()
    events.emit('front_doorbell/main', 'doorbell.pressed')
    const second = ring()?.visit
    expect(second).not.toBe(first)

    // Past its time while the timer has not run yet (the app was asleep):
    // the next press is a new visit, never the old one's question.
    now += 46_000
    events.emit('front_doorbell/main', 'doorbell.pressed')
    expect(ring()?.visit).not.toBe(second)
    stop()
  })

  it('gets attention at most once every few seconds, however often the bell is pressed', () => {
    const { events, onRing, stop } = start()

    events.emit('front_doorbell/main', 'doorbell.pressed')
    wait(1_000)
    events.emit('front_doorbell/main', 'doorbell.pressed')
    wait(1_000)
    events.emit('front_doorbell/main', 'doorbell.pressed')
    expect(onRing).toHaveBeenCalledTimes(1)
    // The notice itself follows every press.
    expect(ring()?.until).toBe(now + 45_000)

    wait(RING_ATTENTION_GAP_MS - 2_000)
    events.emit('front_doorbell/main', 'doorbell.pressed')
    expect(onRing).toHaveBeenCalledTimes(2)
    stop()
  })

  it('closes when tapped, and its timer with it', () => {
    const { events, stop } = start()

    events.emit('front_doorbell/main', 'doorbell.pressed')
    dismissPhoneDoorbell()
    expect(ring()).toBeNull()
    expect(vi.getTimerCount()).toBe(0)
    stop()
  })

  it('stays until tapped (or VESTA leaves the screen) when the dashboard says 0 seconds', () => {
    const { events, stop } = start(vi.fn(), { ...OVERLAY, auto_dismiss_sec: 0 })

    events.emit('front_doorbell/main', 'doorbell.pressed')
    expect(ring()).toMatchObject({ at: RANG, until: null })
    wait(3_600_000)
    expect(ringShowing(ring(), now)).toBe(true)
    page.hide()
    expect(ring()).toBeNull()
    stop()
  })

  it('uses the time it arrived when the home’s time cannot be read', () => {
    const { events, stop } = start()

    events.emit('front_doorbell/main', 'doorbell.pressed', 'not a time')
    expect(ring()?.at).toBe(ARRIVED)
    stop()
  })

  it('never wakes the screen or keeps it on (that is the wall panel’s)', () => {
    const kiosk: Kiosk = { screensaver_timeout_sec: 1, wake_on: [] }
    const target = new EventTarget()
    const stopScreensaver = startScreensaver(kiosk, new FakeEvents(), target)
    wait(1_000)
    expect(useKioskStore.getState().asleep).toBe(true)

    const { events, stop } = start()
    events.emit('front_doorbell/main', 'doorbell.pressed')
    expect(ring()).not.toBeNull()
    expect(useKioskStore.getState()).toEqual({ asleep: true, ringing: false, ringingUntil: null })
    stop()
    stopScreensaver()
  })

  it('stops listening and closes the notice when stopped', () => {
    const { events, stop } = start()

    events.emit('front_doorbell/main', 'doorbell.pressed')
    stop()
    expect(ring()).toBeNull()
    expect(events.listening).toBe(0)
    expect(page.watching).toBe(0)
    expect(vi.getTimerCount()).toBe(0)
  })
})

describe('opening the door from the notice', () => {
  const DOOR = {
    target: 'front_door_strike/main',
    command: { capability: 'trigger', action: 'fire' },
    name: 'Front door',
  } as const

  function client(outcome: CommandOutcome) {
    const sendCommand = vi.fn<LiveClient['sendCommand']>(() => Promise.resolve(outcome))
    return { sendCommand }
  }

  it('sends it as confirmed, so the phone’s own check and the home’s rules come next, and closes on yes', async () => {
    const { events, stop } = start()
    events.emit('front_doorbell/main', 'doorbell.pressed')
    const home = client({ ok: true })

    await expect(openLinkedDoor(home, DOOR, ring()?.visit ?? 0)).resolves.toEqual({ ok: true })
    expect(home.sendCommand).toHaveBeenCalledWith(
      'front_door_strike/main',
      { capability: 'trigger', action: 'fire' },
      { label: 'Front door', confirmed: true },
    )
    expect(ring()).toBeNull()
    stop()
  })

  it('leaves the notice up after a refusal (the refusal says why)', async () => {
    const { events, stop } = start()
    events.emit('front_doorbell/main', 'doorbell.pressed')
    const refusal: CommandOutcome = {
      ok: false,
      target: DOOR.target,
      command: DOOR.command,
      reason: 'rejected',
      rejectReason: 'at_home_only',
    }

    await expect(openLinkedDoor(client(refusal), DOOR, ring()?.visit ?? 0)).resolves.toMatchObject({ ok: false })
    expect(ring()).not.toBeNull()
    stop()
  })
})

describe('opening the door from an earlier ring', () => {
  it('leaves a newer ring’s notice up', async () => {
    const { events, stop } = start()
    events.emit('front_doorbell/main', 'doorbell.pressed')
    const first = ring()?.visit ?? 0
    // The person confirms; meanwhile the first notice runs out and the bell rings again.
    let answer: (outcome: CommandOutcome) => void = () => undefined
    const home = { sendCommand: vi.fn<LiveClient['sendCommand']>(() => new Promise((resolve) => (answer = resolve))) }
    const opening = openLinkedDoor(
      home,
      { target: 'front_door_strike/main', command: { capability: 'trigger', action: 'fire' }, name: 'Front door' },
      first,
    )
    wait(46_000)
    events.emit('front_doorbell/main', 'doorbell.pressed')
    expect(ring()?.visit).not.toBe(first)

    answer({ ok: true })
    await opening
    expect(ring()).not.toBeNull()
    stop()
  })
})

describe('what the notice shows', () => {
  it('runs its bar down from full to empty, and keeps it full when it stays until tapped', () => {
    const shown = { visit: 1, at: ARRIVED, until: ARRIVED + 45_000 }
    expect(timeLeft(shown, ARRIVED, 45)).toBe(1)
    expect(timeLeft(shown, ARRIVED + 22_500, 45)).toBe(0.5)
    expect(timeLeft(shown, ARRIVED + 50_000, 45)).toBe(0)
    expect(timeLeft({ ...shown, until: null }, ARRIVED + 50_000, 0)).toBe(1)
  })

  it('hides a ring past its time, even before its timer ran (VESTA was in the background)', () => {
    const shown = { visit: 1, at: ARRIVED, until: ARRIVED + 45_000 }
    expect(ringShowing(shown, ARRIVED + 44_999)).toBe(true)
    expect(ringShowing(shown, ARRIVED + 45_000)).toBe(false)
    expect(ringShowing(null, ARRIVED)).toBe(false)
  })

  it('says when it rang in the language of the screen', () => {
    const at = new Date(2026, 11, 1, 18, 42).getTime()
    expect(formatRingTime(at, 'es')).toBe('18:42')
    expect(formatRingTime(at, 'en')).toMatch(/^6:42\sPM$/)
  })
})
