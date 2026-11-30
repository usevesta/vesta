import { describe, expect, it } from 'vitest'

import { decodeProviders, decodeSession } from '@/accounts/decode'

const PROVIDER = { id: 'sample', name: 'Sample', summary: { en: 'Things', es: 'Cosas' } }
const TEXT = { en: 'Text', es: 'Texto' }
const QR = { size: 2, modules: '1001' }

function session(step: unknown): unknown {
  return { id: 's1', provider: PROVIDER, step }
}

describe('decodeProviders', () => {
  it('reads the list and leaves out what it cannot read', () => {
    expect(decodeProviders({ providers: [PROVIDER, { id: 'x' }, null] })).toEqual({ providers: [PROVIDER] })
    expect(decodeProviders({ providers: [] })).toEqual({ providers: [] })
  })

  it('refuses anything that is not a list of apps', () => {
    expect(decodeProviders(null)).toBeNull()
    expect(decodeProviders({ providers: 'none' })).toBeNull()
  })
})

describe('decodeSession', () => {
  it('reads every step the home can show', () => {
    const input = { kind: 'secret', label: TEXT, max_chars: 32 }
    const found = [{ id: 'a', name: 'Lamp', kind: 'light', status: 'not_found' }]
    const steps = [
      { step: 'ask', title: TEXT, help: [TEXT, TEXT], input },
      { step: 'ask', title: TEXT, help: [], input, error: 'wrong_answer' },
      { step: 'scan', title: TEXT, help: [TEXT], qr: QR },
      { step: 'scan', title: TEXT, help: [TEXT], qr: QR, expires_at: '2026-01-01T10:00:00Z' },
      { step: 'working', title: TEXT },
      { step: 'review', found },
      { step: 'review', found: [] },
      { step: 'done', added: 3 },
      { step: 'failed', reason: 'declined' },
    ]
    for (const step of steps) {
      expect(decodeSession(session(step)), JSON.stringify(step)).toEqual(session(step))
    }
  })

  it('drops fields it does not know', () => {
    const decoded = decodeSession({ ...(session({ step: 'done', added: 1, extra: true }) as object), secret: 'x' })
    expect(decoded).toEqual(session({ step: 'done', added: 1 }))
  })

  it('reads a question that can be left unanswered, and a refusal to try later', () => {
    const skip = { en: 'Go on without it', es: 'Seguir sin ella' }
    const ask = { step: 'ask', title: TEXT, help: [], input: { kind: 'secret', label: TEXT, max_chars: 512, skip }, error: 'try_later' }
    expect(decodeSession(session(ask))?.step).toEqual(ask)
    // A way on that cannot be shown is not offered; the question stays.
    const broken = { ...ask, input: { ...ask.input, skip: 'Go on' } }
    expect(decodeSession(session(broken))?.step).toEqual({ ...ask, input: { kind: 'secret', label: TEXT, max_chars: 512 } })
  })

  it('still shows a failure it has no words for', () => {
    expect(decodeSession(session({ step: 'failed', reason: 'moon_phase' }))?.step).toEqual({ step: 'failed', reason: 'other' })
    const ask = { step: 'ask', title: TEXT, help: [], input: { kind: 'code', label: TEXT, max_chars: 6 }, error: 'moon_phase' }
    expect(decodeSession(session(ask))?.step).toMatchObject({ step: 'ask', error: 'other' })
  })

  it('leaves out a thing it cannot show, and keeps the rest of the list', () => {
    const lamp = { id: 'a', name: 'Lamp', kind: 'light', status: 'ready' }
    const found = [
      lamp,
      { id: 'b', name: 'Portal', kind: 'teleporter', status: 'ready' },
      { id: 'c', name: 'Plug', kind: 'outlet', status: 'maybe' },
      { id: '', name: 'Nameless', kind: 'light', status: 'ready' },
      'plain',
    ]
    expect(decodeSession(session({ step: 'review', found }))?.step).toEqual({
      step: 'review',
      // A state it does not know: shown, but not something to add from here.
      found: [lamp, { id: 'c', name: 'Plug', kind: 'outlet', status: 'unsupported' }],
    })
  })

  it('refuses what it cannot draw or does not understand', () => {
    const bad = [
      { step: 'dance' },
      { step: 'ask', title: TEXT, help: [], input: { kind: 'voice', label: TEXT, max_chars: 6 } },
      { step: 'ask', title: TEXT, help: [], input: { kind: 'code', label: TEXT, max_chars: 0 } },
      { step: 'ask', title: TEXT, help: ['plain'], input: { kind: 'code', label: TEXT, max_chars: 6 } },
      { step: 'scan', title: TEXT, help: [], qr: { size: 2, modules: '10' } },
      { step: 'working', title: 'plain' },
      { step: 'review', found: 'everything' },
      { step: 'done', added: -1 },
    ]
    for (const step of bad) {
      expect(decodeSession(session(step)), JSON.stringify(step)).toBeNull()
    }
    expect(decodeSession({ id: '', provider: PROVIDER, step: { step: 'done', added: 1 } })).toBeNull()
    expect(decodeSession({ id: 's1', step: { step: 'done', added: 1 } })).toBeNull()
    expect(decodeSession('nope')).toBeNull()
  })
})
