import { describe, expect, it } from 'vitest'

import type { PairingStatus, Phone, ServerMessage } from '@/api/generated'
import { createLivePhonesApi } from '@/live/phones'
import type { PhonesEvent } from '@/phones/api'

interface Call {
  method: string
  url: string
  body: unknown
}

type Reply = Response | Error

/** Answers requests in order with `replies` (the last one repeats). */
function home(...replies: Reply[]) {
  const calls: Call[] = []
  let listener: ((message: ServerMessage) => void) | null = null
  let next = 0
  const fetch: typeof globalThis.fetch = (input, init) => {
    const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url
    const body: unknown = typeof init?.body === 'string' ? JSON.parse(init.body) : undefined
    calls.push({ method: init?.method ?? 'GET', url, body })
    const reply = replies[Math.min(next, replies.length - 1)]
    next += 1
    if (reply === undefined || reply instanceof Error) return Promise.reject(reply ?? new Error('no reply'))
    return Promise.resolve(reply)
  }
  const api = createLivePhonesApi(
    {
      onMessage: (added) => {
        listener = added
        return () => {
          listener = null
        }
      },
    },
    { fetch },
  )
  return { api, calls, send: (message: ServerMessage) => listener?.(message), listening: () => listener !== null }
}

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
}

const empty = (status: number) => new Response(null, { status })

const PHONE: Phone = {
  id: 'p1',
  name: 'Kitchen tablet',
  role: 'member',
  added_at: '2026-01-10T12:00:00Z',
  connected: false,
}

const OPEN: PairingStatus = {
  available: true,
  pin_set: true,
  window: {
    role: 'member',
    qr: { size: 2, modules: '1001' },
    rotates_at: '2026-01-10T12:00:30Z',
    closes_at: '2026-01-10T12:10:00Z',
  },
}

describe('phones of the real home', () => {
  it('lists, renames and removes phones', async () => {
    const { api, calls } = home(json({ phones: [PHONE, { id: 7 }] }), json({ ...PHONE, name: 'Hall tablet' }), empty(204))
    expect(await api.list()).toEqual([PHONE])
    expect(await api.rename('p/1', 'Hall tablet')).toEqual({ ...PHONE, name: 'Hall tablet' })
    expect(await api.remove('p1')).toBe(true)
    expect(calls).toEqual([
      { method: 'GET', url: '/api/v1/phones', body: undefined },
      { method: 'PATCH', url: '/api/v1/phones/p%2F1', body: { name: 'Hall tablet' } },
      { method: 'DELETE', url: '/api/v1/phones/p1', body: undefined },
    ])
  })

  it('reports what did not work as values, never as exceptions', async () => {
    const down = home(new TypeError('network'))
    expect(await down.api.list()).toBeNull()
    expect(await down.api.rename('p1', 'x')).toBeNull()
    expect(await down.api.remove('p1')).toBe(false)
    expect(await down.api.pairingStatus()).toBeNull()
    expect(await down.api.openPairing({ role: 'guest' })).toEqual({ ok: false, problem: 'failed' })
    expect(await down.api.setPin({ new: '2468' })).toEqual({ ok: false, problem: 'failed' })
    await expect(down.api.closePairing()).resolves.toBeUndefined()

    expect(await home(json({ error: 'invalid_name' }, 422)).api.rename('p1', '')).toBeNull()
    expect(await home(json({ error: 'not_allowed' }, 403)).api.list()).toBeNull()
    // Already removed counts as removed.
    expect(await home(json({ error: 'unknown_phone' }, 404)).api.remove('p1')).toBe(true)
  })

  it('treats a home without these routes as "cannot add phones right now"', async () => {
    expect(await home(empty(404)).api.pairingStatus()).toEqual({ available: false, pin_set: false })
    expect(await home(json({ error: 'unavailable' }, 503)).api.pairingStatus()).toEqual({ available: false, pin_set: false })
    expect(await home(empty(404)).api.openPairing({ role: 'guest' })).toEqual({ ok: false, problem: 'unavailable' })
    expect(await home(json({ error: 'unavailable' }, 503)).api.openPairing({ role: 'guest' })).toEqual({
      ok: false,
      problem: 'unavailable',
    })
    expect(await home(json({ available: false, pin_set: true })).api.pairingStatus()).toEqual({
      available: false,
      pin_set: true,
    })
  })

  it('opens and closes the code', async () => {
    const { api, calls } = home(json(OPEN), empty(204))
    expect(await api.openPairing({ role: 'member', pin: '2468' })).toEqual({ ok: true, status: OPEN })
    await api.closePairing()
    expect(calls).toEqual([
      { method: 'POST', url: '/api/v1/pairing', body: { role: 'member', pin: '2468' } },
      { method: 'DELETE', url: '/api/v1/pairing', body: undefined },
    ])
  })

  it('names every PIN problem', async () => {
    for (const problem of ['pin_not_set', 'pin_required', 'pin_wrong'] as const) {
      expect(await home(json({ error: problem }, 403)).api.openPairing({ role: 'member' })).toEqual({ ok: false, problem })
    }
    expect(await home(json({ error: 'invalid_grant' }, 422)).api.openPairing({ role: 'guest' })).toEqual({
      ok: false,
      problem: 'failed',
    })
    expect(await home(new Response('oops', { status: 500 })).api.openPairing({ role: 'guest' })).toEqual({
      ok: false,
      problem: 'failed',
    })
  })

  it('asks when to try again once the PIN is locked', async () => {
    const locked = home(
      json({ error: 'pin_locked' }, 429),
      json({ available: true, pin_set: true, pin_retry_at: '2026-01-10T12:05:00Z' }),
    )
    expect(await locked.api.openPairing({ role: 'admin', pin: '0000' })).toEqual({
      ok: false,
      problem: 'pin_locked',
      retryAt: '2026-01-10T12:05:00Z',
    })
    expect(locked.calls.map((call) => `${call.method} ${call.url}`)).toEqual([
      'POST /api/v1/pairing',
      'GET /api/v1/pairing',
    ])
    // Without a time, the screen just says "in a moment".
    expect(await home(json({ error: 'pin_locked' }, 429), empty(500)).api.openPairing({ role: 'admin', pin: '0' })).toEqual({
      ok: false,
      problem: 'pin_locked',
    })
  })

  it('chooses the settings PIN', async () => {
    const { api, calls } = home(empty(204))
    expect(await api.setPin({ new: '2468' })).toEqual({ ok: true })
    expect(calls).toEqual([{ method: 'PUT', url: '/api/v1/settings-pin', body: { new: '2468' } }])
    for (const [code, status] of [['pin_wrong', 403], ['pin_invalid', 422], ['pin_locked', 429]] as const) {
      expect(await home(json({ error: code }, status)).api.setPin({ new: '1' })).toEqual({ ok: false, problem: code })
    }
  })

  it('passes on the two messages about phones, and nothing else', () => {
    const { api, send, listening } = home(empty(204))
    const events: PhonesEvent[] = []
    const unsubscribe = api.subscribe((event) => events.push(event))
    send({ type: 'availability', device_id: 'fan', online: true })
    send({ type: 'phones_changed' })
    send({ type: 'phones_changed', added: PHONE })
    send({ type: 'pairing_alert', kind: 'code_reused', phone: PHONE })
    send({ type: 'pairing_alert', kind: 'window_closed' })
    expect(events).toEqual([
      { type: 'phones_changed' },
      { type: 'phones_changed', added: PHONE },
      { type: 'pairing_alert', kind: 'code_reused', phone: PHONE },
      { type: 'pairing_alert', kind: 'window_closed' },
    ])
    unsubscribe()
    expect(listening()).toBe(false)
  })
})
