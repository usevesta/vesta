import { describe, expect, it } from 'vitest'

import {
  guestUntil,
  minutesUntil,
  newPinEntry,
  pinComplete,
  pinStep,
  qrDrawing,
  roleWording,
  ROTATION_MAX_WAIT_MS,
  ROTATION_MIN_WAIT_MS,
  rotationDelayMs,
  secondsUntil,
  seenWording,
  type PinEntry,
} from '@/phones/logic'

function type(entry: PinEntry, digits: string): PinEntry {
  let current = entry
  for (const digit of digits) current = pinStep(current, { type: 'digit', digit }).entry
  return current
}

describe('settings PIN entry', () => {
  it('reports the PIN once at least four digits were typed and OK pressed', () => {
    let entry = type(newPinEntry('enter'), '123')
    expect(pinComplete(entry)).toBe(false)
    expect(pinStep(entry, { type: 'submit' })).toEqual({ entry, pin: null })

    entry = type(entry, '4')
    expect(pinComplete(entry)).toBe(true)
    const done = pinStep(entry, { type: 'submit' })
    expect(done.pin).toBe('1234')
    // The pad is empty again for the next try.
    expect(done.entry.digits).toBe('')
  })

  it('takes at most eight digits and only digits', () => {
    const entry = type(newPinEntry('enter'), '1234567890')
    expect(entry.digits).toBe('12345678')
    expect(pinStep(newPinEntry('enter'), { type: 'digit', digit: 'a' }).entry.digits).toBe('')
    expect(pinStep(newPinEntry('enter'), { type: 'digit', digit: '12' }).entry.digits).toBe('')
  })

  it('deletes the last digit', () => {
    const entry = type(newPinEntry('enter'), '12')
    expect(pinStep(entry, { type: 'backspace' }).entry.digits).toBe('1')
    expect(pinStep(newPinEntry('enter'), { type: 'backspace' }).entry.digits).toBe('')
  })

  it('asks for a new PIN twice and reports it only when both are the same', () => {
    const first = pinStep(type(newPinEntry('choose'), '2468'), { type: 'submit' })
    expect(first.pin).toBeNull()
    expect(first.entry).toMatchObject({ repeating: true, digits: '', first: '2468' })

    const second = pinStep(type(first.entry, '2468'), { type: 'submit' })
    expect(second.pin).toBe('2468')
  })

  it('starts again when the two tries differ', () => {
    const first = pinStep(type(newPinEntry('choose'), '2468'), { type: 'submit' })
    const second = pinStep(type(first.entry, '2469'), { type: 'submit' })
    expect(second.pin).toBeNull()
    expect(second.entry).toEqual({ ...newPinEntry('choose'), mismatch: true })
    // Typing again clears the notice.
    expect(type(second.entry, '1').mismatch).toBe(false)
  })
})

describe('how long a guest stays', () => {
  const at = (hours: number, minutes = 0) => new Date(2026, 0, 10, hours, minutes)

  it('ends tonight just before midnight', () => {
    expect(guestUntil('tonight', at(18, 30))).toEqual(new Date(2026, 0, 10, 23, 59))
  })

  it('runs until the morning when it is already late', () => {
    expect(guestUntil('tonight', at(23, 40))).toEqual(new Date(2026, 0, 11, 6, 0))
    expect(guestUntil('tonight', at(1, 15))).toEqual(new Date(2026, 0, 10, 6, 0))
  })

  it('ends tomorrow night or in a week', () => {
    expect(guestUntil('tomorrow', at(9))).toEqual(new Date(2026, 0, 11, 23, 59))
    expect(guestUntil('week', at(9))).toEqual(new Date(2026, 0, 17, 23, 59))
  })

  it('is always at least an hour away', () => {
    for (let hour = 0; hour < 24; hour += 1) {
      for (const stay of ['tonight', 'tomorrow', 'week'] as const) {
        const now = at(hour, 59)
        expect(guestUntil(stay, now).getTime() - now.getTime(), `${stay} at ${String(hour)}:59`).toBeGreaterThanOrEqual(
          60 * 60_000,
        )
      }
    }
  })
})

describe('what a phone may do', () => {
  const now = new Date('2026-01-10T12:00:00Z')

  it('names the two kinds of people who live here', () => {
    expect(roleWording({ role: 'admin' }, now)).toEqual({ key: 'admin' })
    expect(roleWording({ role: 'member' }, now)).toEqual({ key: 'member' })
  })

  it('says until when a guest stays, or that the visit is over', () => {
    expect(roleWording({ role: 'guest', expires_at: '2026-01-11T22:59:00Z' }, now)).toEqual({
      key: 'guestUntil',
      until: new Date('2026-01-11T22:59:00Z'),
    })
    expect(roleWording({ role: 'guest', expires_at: '2026-01-10T11:59:00Z' }, now)).toEqual({ key: 'guestEnded' })
    expect(roleWording({ role: 'guest' }, now)).toEqual({ key: 'guest' })
    expect(roleWording({ role: 'guest', expires_at: 'soon' }, now)).toEqual({ key: 'guest' })
  })
})

describe('when a phone was last seen', () => {
  const now = new Date(2026, 0, 10, 12, 0)
  const seen = (date: Date, connected = false) => seenWording({ connected, last_seen_at: date.toISOString() }, now)

  it('prefers "connected now"', () => {
    expect(seen(new Date(2026, 0, 1), true)).toEqual({ key: 'now' })
  })

  it('says so when it never connected', () => {
    expect(seenWording({ connected: false }, now)).toEqual({ key: 'never' })
    expect(seenWording({ connected: false, last_seen_at: 'never' }, now)).toEqual({ key: 'never' })
  })

  it('counts minutes, then hours, then days', () => {
    expect(seen(new Date(2026, 0, 10, 11, 59))).toEqual({ key: 'justNow' })
    expect(seen(new Date(2026, 0, 10, 11, 35))).toEqual({ key: 'minutes', count: 25 })
    expect(seen(new Date(2026, 0, 10, 9, 10))).toEqual({ key: 'hours', count: 2 })
    expect(seen(new Date(2026, 0, 9, 20, 0))).toEqual({ key: 'yesterday' })
    expect(seen(new Date(2026, 0, 7, 23, 0))).toEqual({ key: 'days', count: 3 })
    expect(seen(new Date(2025, 10, 2, 8, 0))).toEqual({ key: 'date', date: new Date(2025, 10, 2, 8, 0) })
  })

  it('does not call a few hours ago, across midnight, "yesterday"', () => {
    const lateNight = new Date(2026, 0, 10, 1, 0)
    expect(seenWording({ connected: false, last_seen_at: new Date(2026, 0, 9, 23, 0).toISOString() }, lateNight)).toEqual({
      key: 'hours',
      count: 2,
    })
  })

  it('never speaks of the future when clocks disagree', () => {
    expect(seen(new Date(2026, 0, 10, 12, 5))).toEqual({ key: 'justNow' })
  })
})

describe('time left', () => {
  const now = new Date('2026-01-10T12:00:00Z')

  it('rounds up and stops at zero', () => {
    expect(minutesUntil('2026-01-10T12:09:01Z', now)).toBe(10)
    expect(minutesUntil('2026-01-10T11:00:00Z', now)).toBe(0)
    expect(minutesUntil('nonsense', now)).toBe(0)
    expect(secondsUntil('2026-01-10T12:00:29.200Z', now)).toBe(30)
    expect(secondsUntil('2026-01-10T11:59:00Z', now)).toBe(0)
  })
})

describe('when to fetch the next code', () => {
  const now = new Date('2026-01-10T12:00:00Z')

  it('follows the time the home gave, with a little slack', () => {
    expect(rotationDelayMs('2026-01-10T12:00:30Z', now)).toBe(30_300)
  })

  it('never hammers the home and never waits past a code’s life, even with a wrong clock', () => {
    expect(rotationDelayMs('2026-01-10T11:00:00Z', now)).toBe(ROTATION_MIN_WAIT_MS)
    expect(rotationDelayMs('2026-01-10T15:00:00Z', now)).toBe(ROTATION_MAX_WAIT_MS)
    expect(rotationDelayMs('nonsense', now)).toBe(ROTATION_MAX_WAIT_MS)
  })
})

describe('drawing the code', () => {
  it('adds the quiet zone and merges runs of dark modules', () => {
    const drawing = qrDrawing({ size: 3, modules: '110' + '000' + '101' })
    expect(drawing).toEqual({
      side: 11,
      path: 'M4 4h2v1h-2z' + 'M4 6h1v1h-1z' + 'M6 6h1v1h-1z',
    })
  })

  it('draws nothing for an all-light matrix', () => {
    expect(qrDrawing({ size: 2, modules: '0000' })).toEqual({ side: 10, path: '' })
  })

  it('refuses a matrix that is not a square of 1 and 0', () => {
    expect(qrDrawing({ size: 3, modules: '1010' })).toBeNull()
    expect(qrDrawing({ size: 2, modules: '10x1' })).toBeNull()
    expect(qrDrawing({ size: 0, modules: '' })).toBeNull()
    expect(qrDrawing({ size: 1.5, modules: '10' })).toBeNull()
  })
})
