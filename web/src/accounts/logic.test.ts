import { describe, expect, it } from 'vitest'

import type { FoundThing } from '@/api/generated'
import {
  allSelected,
  canSendAnswer,
  chosenThings,
  cleanAnswer,
  defaultSelection,
  formatCountdown,
  foundIcon,
  isWaiting,
  localized,
  POLL_MAX_MS,
  POLL_MS,
  pollDelayMs,
  secondsLeft,
  selectableIds,
  toggleSelected,
} from '@/accounts/logic'

const FOUND: readonly FoundThing[] = [
  { id: 'a', name: 'Lamp', kind: 'light', status: 'ready' },
  { id: 'b', name: 'Fan', kind: 'fan', status: 'already_added' },
  { id: 'c', name: 'Plug', kind: 'outlet', status: 'ready' },
  { id: 'd', name: 'Feeder', kind: 'sensor', status: 'unsupported' },
  { id: 'e', name: 'Far plug', kind: 'outlet', status: 'not_found' },
]

describe('localized', () => {
  const text = { en: 'Open the app', es: 'Abre la app' }

  it('picks the screen language, with or without a region', () => {
    expect(localized(text, 'es')).toBe('Abre la app')
    expect(localized(text, 'es-ES')).toBe('Abre la app')
    expect(localized(text, 'en-GB')).toBe('Open the app')
  })

  it('falls back to English for a language the app has no text in', () => {
    expect(localized(text, 'fr')).toBe('Open the app')
  })

  it('shows the other language rather than nothing', () => {
    expect(localized({ en: 'Only English', es: '' }, 'es')).toBe('Only English')
    expect(localized({ en: ' ', es: 'Solo español' }, 'en')).toBe('Solo español')
  })
})

describe('asking the home again', () => {
  it('keeps asking only while a code is shown or the home is busy', () => {
    const title = { en: 't', es: 't' }
    expect(isWaiting({ step: 'scan', title, help: [], qr: { size: 1, modules: '1' } })).toBe(true)
    expect(isWaiting({ step: 'working', title })).toBe(true)
    expect(isWaiting({ step: 'starting' })).toBe(false)
    expect(isWaiting({ step: 'review', found: [] })).toBe(false)
    expect(isWaiting({ step: 'done', added: 1 })).toBe(false)
    expect(isWaiting({ step: 'failed', reason: 'unreachable' })).toBe(false)
  })

  it('slows down with each unanswered ask, up to a limit', () => {
    expect(pollDelayMs(0)).toBe(POLL_MS)
    expect(pollDelayMs(1)).toBe(POLL_MS * 2)
    expect(pollDelayMs(2)).toBe(POLL_MS * 4)
    expect(pollDelayMs(3)).toBe(POLL_MAX_MS)
    expect(pollDelayMs(500)).toBe(POLL_MAX_MS)
    expect(pollDelayMs(-1)).toBe(POLL_MS)
  })
})

describe('the remaining time of a code', () => {
  const now = new Date('2026-01-01T10:00:00Z')

  it('counts whole seconds and never goes below zero', () => {
    expect(secondsLeft('2026-01-01T10:01:35Z', now)).toBe(95)
    expect(secondsLeft('2026-01-01T10:00:00.400Z', now)).toBe(1)
    expect(secondsLeft('2026-01-01T09:59:00Z', now)).toBe(0)
  })

  it('is unknown without a (valid) time', () => {
    expect(secondsLeft(undefined, now)).toBeNull()
    expect(secondsLeft('soon', now)).toBeNull()
  })

  it('reads as minutes and seconds', () => {
    expect(formatCountdown(95)).toBe('1:35')
    expect(formatCountdown(9)).toBe('0:09')
    expect(formatCountdown(-3)).toBe('0:00')
  })
})

describe('what the person typed', () => {
  it('is sent trimmed and otherwise untouched', () => {
    expect(cleanAnswer('  aB3-x \n')).toBe('aB3-x')
  })

  it('can be sent when there is something within the limit', () => {
    expect(canSendAnswer('abc', 6)).toBe(true)
    expect(canSendAnswer('   ', 6)).toBe(false)
    expect(canSendAnswer('abcdefg', 6)).toBe(false)
    expect(canSendAnswer('  abcdef  ', 6)).toBe(true)
  })
})

describe('choosing what to add', () => {
  it('offers only what can be added now, all selected to begin with', () => {
    expect(selectableIds(FOUND)).toEqual(['a', 'c'])
    expect([...defaultSelection(FOUND)]).toEqual(['a', 'c'])
    expect(allSelected(FOUND, defaultSelection(FOUND))).toBe(true)
  })

  it('toggles one thing without touching the selection it was given', () => {
    const start = defaultSelection(FOUND)
    const without = toggleSelected(start, 'a')
    expect([...without]).toEqual(['c'])
    expect([...start]).toEqual(['a', 'c'])
    expect(allSelected(FOUND, without)).toBe(false)
    expect([...toggleSelected(without, 'a')].sort()).toEqual(['a', 'c'])
  })

  it('never sends something that cannot be added, and keeps the list order', () => {
    expect(chosenThings(FOUND, new Set(['c', 'b', 'a', 'zzz']))).toEqual(['a', 'c'])
    expect(chosenThings(FOUND, new Set())).toEqual([])
  })

  it('has nothing selected when nothing can be added', () => {
    const none = FOUND.filter((thing) => thing.status !== 'ready')
    expect(defaultSelection(none).size).toBe(0)
    expect(allSelected(none, new Set())).toBe(false)
  })

  it('draws a thing by its kind, with a fallback for kinds it does not know', () => {
    expect(foundIcon('light')).toBe('light')
    expect(foundIcon('window_covering')).toBe('window_covering')
    expect(foundIcon('teleporter')).toBe('unknown')
  })
})
