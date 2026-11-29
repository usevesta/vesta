import { describe, expect, it } from 'vitest'

import type { PhoneHome, PhoneState } from '@/api/generated/phone-shell'
import { canChangeSettings } from '@/app/viewer'
import {
  canScanAgain,
  homeName,
  notAnsweringSince,
  QUIET_MS,
  sayNotAnswering,
  screenOf,
  showingHome,
} from '@/phone/logic'

const CASA: PhoneHome = { id: 'a1', name: 'Casa', role: 'member' }
const PUEBLO: PhoneHome = { id: 'b2', name: 'Pueblo', role: 'guest', guest_until: '2026-12-01T18:00:00Z' }

function state(patch: Partial<PhoneState> = {}): PhoneState {
  return {
    version: 1,
    homes: [],
    link: { state: 'no_home' },
    join: { status: 'idle' },
    camera: true,
    dev_join: false,
    ...patch,
  }
}

describe('which screen the phone shows', () => {
  it('waits for the shell, then asks for the code while there is no home', () => {
    expect(screenOf(null, false)).toEqual({ kind: 'starting' })
    expect(screenOf(state(), false)).toEqual({ kind: 'scan' })
  })

  it('shows the home on screen, and how its link ended', () => {
    const shown = state({ homes: [CASA, PUEBLO], showing: 'a1', link: { state: 'connected' } })
    expect(screenOf(shown, false)).toEqual({ kind: 'home', home: CASA })
    // Not answering is still the home: the phone says it quietly, over it.
    expect(screenOf({ ...shown, link: { state: 'unreachable', attempts: 4 } }, false)).toEqual({
      kind: 'home',
      home: CASA,
    })
    for (const reason of ['removed', 'guest_time_over', 'add_again'] as const) {
      expect(screenOf({ ...shown, link: { state: reason } }, false)).toEqual({ kind: 'gone', reason, home: CASA })
    }
  })

  it('puts a join first, even over a home on screen (a link from the camera app)', () => {
    const shown = state({ homes: [CASA], showing: 'a1', link: { state: 'connected' } })
    expect(screenOf({ ...shown, join: { status: 'joining' } }, false)).toEqual({ kind: 'joining' })
    expect(
      screenOf({ ...shown, join: { status: 'done', outcome: { outcome: 'joined', home: 'b2', name: 'Pueblo' } } }, true),
    ).toEqual({ kind: 'joined', home: 'b2', name: 'Pueblo' })
    expect(screenOf({ ...shown, join: { status: 'done', outcome: { outcome: 'code_used' } } }, false)).toEqual({
      kind: 'join_failed',
      outcome: 'code_used',
    })
  })

  it('asks for a code when adding another home, or when the home on screen is gone from the list', () => {
    const shown = state({ homes: [CASA], showing: 'a1', link: { state: 'connected' } })
    expect(screenOf(shown, true)).toEqual({ kind: 'scan' })
    expect(screenOf({ ...shown, homes: [] }, false)).toEqual({ kind: 'scan' })
    expect(showingHome({ ...shown, showing: 'zz' })).toBeNull()
  })
})

describe('a home that does not answer', () => {
  it('is mentioned only after a while, and forgotten once it answers', () => {
    const unreachable = { state: 'unreachable', attempts: 2 } as const
    const since = notAnsweringSince(unreachable, false, null, 1_000)
    expect(since).toBe(1_000)
    // Still not answering: the first moment is kept.
    expect(notAnsweringSince(unreachable, false, since, 9_000)).toBe(1_000)
    expect(sayNotAnswering(since, 1_000 + QUIET_MS - 1)).toBe(false)
    expect(sayNotAnswering(since, 1_000 + QUIET_MS)).toBe(true)
    // It answered: start again.
    expect(notAnsweringSince({ state: 'connected' }, true, since, 50_000)).toBeNull()
    expect(sayNotAnswering(null, 1_000_000)).toBe(false)
  })

  it('counts from whichever notices first: the link, or the page losing its live connection', () => {
    // The home went quiet: the page's connection drops before the link
    // gives up on the old connection.
    expect(notAnsweringSince({ state: 'connected' }, false, null, 5_000)).toBe(5_000)
    expect(notAnsweringSince({ state: 'connecting' }, false, 5_000, 30_000)).toBe(5_000)
    // The link tries again and again while the page waits.
    expect(notAnsweringSince({ state: 'unreachable', attempts: 3 }, true, 5_000, 40_000)).toBe(5_000)
    expect(notAnsweringSince({ state: 'connected' }, true, 5_000, 41_000)).toBeNull()
  })
})

describe('words', () => {
  it('call a home without a name "your home"', () => {
    expect(homeName(CASA, 'Your home')).toBe('Casa')
    expect(homeName({ name: '  ' }, 'Your home')).toBe('Your home')
    expect(homeName(null, 'Tu casa')).toBe('Tu casa')
  })

  it('offer to scan again unless an update is needed first', () => {
    expect(canScanAgain('code_gone')).toBe(true)
    expect(canScanAgain('not_at_home')).toBe(true)
    expect(canScanAgain('outdated')).toBe(false)
  })
})

describe('who may change settings', () => {
  it('is everyone on the wall panel, only admins on a phone', () => {
    expect(canChangeSettings(null)).toBe(true)
    expect(canChangeSettings('admin')).toBe(true)
    expect(canChangeSettings('member')).toBe(false)
    expect(canChangeSettings('guest')).toBe(false)
  })
})
