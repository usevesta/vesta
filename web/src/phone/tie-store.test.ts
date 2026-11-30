import { afterEach, describe, expect, it } from 'vitest'

import type { TieOutcome, TieState } from '@/api/generated/phone-shell'
import type { PhonePlatform } from '@/platform/phone'
import {
  afterTie,
  closeTiePin,
  confirmItsMe,
  loadTie,
  noteTieFromDoor,
  resetTie,
  submitTiePin,
  tieLater,
  useTieStore,
} from '@/phone/tie-store'

const WORDS = { prompt: 'Confirm it’s you to open doors from this phone', cancel: 'Cancel' }
const NOW = Date.parse('2026-11-30T12:00:00Z')

/** A shell that answers the tie's two questions as told, and says what it was asked. */
function shell(state: TieState, answers: TieOutcome[]) {
  const asked: (string | null)[] = []
  const platform = {
    tieStatus: () => Promise.resolve(state),
    tie: (_home: string, pin: string | null) => {
      asked.push(pin)
      return Promise.resolve(answers.shift() ?? { outcome: 'failed' })
    },
  } as unknown as PhonePlatform
  return { platform, asked }
}

describe('the phone’s check tied to the faces and fingerprints set up on it', () => {
  afterEach(() => {
    resetTie()
  })

  it('not tied yet: "confirm it’s me" ties it at once, without a PIN', async () => {
    const { platform, asked } = shell('not_tied', [{ outcome: 'tied' }])
    await loadTie(platform, 'h1')
    expect(useTieStore.getState().state).toBe('not_tied')
    await confirmItsMe(platform, WORDS, () => NOW)
    expect(asked).toEqual([null])
    expect(useTieStore.getState()).toMatchObject({ state: 'tied', said: 'done', pin: null, busy: false })
  })

  it('changed: the settings PIN first, then the prompt; a wrong one asks again', async () => {
    const { platform, asked } = shell('changed', [
      { outcome: 'refused', error: 'pin_wrong' },
      { outcome: 'tied' },
    ])
    await loadTie(platform, 'h1')
    await confirmItsMe(platform, WORDS, () => NOW)
    // No prompt before the PIN.
    expect(asked).toEqual([])
    expect(useTieStore.getState().pin).toEqual({ problem: null, retryAt: null })
    await submitTiePin(platform, '1111', WORDS, () => NOW)
    expect(useTieStore.getState().pin).toEqual({ problem: 'wrong', retryAt: null })
    await submitTiePin(platform, '2468', WORDS, () => NOW)
    expect(asked).toEqual(['1111', '2468'])
    expect(useTieStore.getState()).toMatchObject({ state: 'tied', said: 'done', pin: null })
  })

  it('a phone that turns out to have a tie is asked for the PIN by the app itself', async () => {
    const { platform } = shell('tied', [{ outcome: 'refused', error: 'pin_required' }])
    await loadTie(platform, 'h1')
    await confirmItsMe(platform, WORDS, () => NOW)
    expect(useTieStore.getState().pin).toEqual({ problem: null, retryAt: null })
    closeTiePin()
    expect(useTieStore.getState().pin).toBeNull()
  })

  it('says why it did not work, in plain words', () => {
    expect(afterTie({ outcome: 'refused', error: 'at_home_only' }, NOW)).toEqual({ pin: null, said: 'atHomeOnly' })
    expect(afterTie({ outcome: 'refused', error: 'pin_locked', retry_after: 30 }, NOW)).toEqual({
      pin: { problem: 'locked', retryAt: '2026-11-30T12:00:30.000Z' },
      said: null,
    })
    expect(afterTie({ outcome: 'refused', error: 'pin_unknown' }, NOW)).toEqual({ pin: null, said: 'pinUnknown' })
    expect(afterTie({ outcome: 'refused', error: 'pin_not_set' }, NOW)).toEqual({ pin: null, said: 'pinNotSet' })
    expect(afterTie({ outcome: 'refused', error: 'something_new' }, NOW)).toEqual({ pin: null, said: 'failed' })
    // A cancelled prompt says nothing; the PIN is asked again next time.
    expect(afterTie({ outcome: 'not_confirmed', why: { outcome: 'cancelled' } }, NOW)).toEqual({ pin: null, said: null })
    expect(afterTie({ outcome: 'not_confirmed', why: { outcome: 'not_set_up' } }, NOW)).toEqual({
      pin: null,
      said: 'notSetUp',
    })
    expect(afterTie({ outcome: 'home_too_old' }, NOW)).toEqual({ pin: null, said: 'homeTooOld' })
  })

  it('a door refused for the tie shows the notice again, even after "not now"', async () => {
    const { platform } = shell('tied', [])
    await loadTie(platform, 'h1')
    tieLater()
    noteTieFromDoor('changed')
    expect(useTieStore.getState()).toMatchObject({ state: 'changed', later: false })
  })

  it('"not now" hides it, and another home starts afresh', async () => {
    const { platform } = shell('not_tied', [])
    await loadTie(platform, 'h1')
    tieLater()
    expect(useTieStore.getState().later).toBe(true)
    await loadTie(platform, 'h2')
    expect(useTieStore.getState()).toMatchObject({ home: 'h2', later: false, state: 'not_tied' })
  })
})
