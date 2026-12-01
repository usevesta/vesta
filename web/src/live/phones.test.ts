import { describe, expect, it, vi } from 'vitest'

import type { PairingStatus, Phone, ServerMessage } from '@/api/generated'
import { createLivePhonesApi, decodeUseAway } from '@/live/phones'
import type { PhonesEvent } from '@/phones/api'

interface Call {
  method: string
  url: string
  body: unknown
}

type Reply = Response | Error

const NOW = Date.parse('2026-01-10T12:00:00Z')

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
    { fetch, now: () => NOW },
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
  pin_unknown: false,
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
    expect(await api.rename('p/1', 'Hall tablet')).toEqual({ ok: true, phone: { ...PHONE, name: 'Hall tablet' } })
    expect(await api.remove('p1')).toEqual({ ok: true })
    expect(calls).toEqual([
      { method: 'GET', url: '/api/v1/phones', body: undefined },
      { method: 'PATCH', url: '/api/v1/phones/p%2F1', body: { name: 'Hall tablet' } },
      { method: 'DELETE', url: '/api/v1/phones/p1', body: undefined },
    ])
  })

  it('sends the settings PIN in the body, never in the address', async () => {
    const { api, calls } = home(json(PHONE), empty(204))
    expect(await api.rename('p1', 'Kitchen tablet', '2468')).toEqual({ ok: true, phone: PHONE })
    expect(await api.remove('p1', '2468')).toEqual({ ok: true })
    expect(calls).toEqual([
      { method: 'PATCH', url: '/api/v1/phones/p1', body: { name: 'Kitchen tablet', pin: '2468' } },
      { method: 'DELETE', url: '/api/v1/phones/p1', body: { pin: '2468' } },
    ])
    for (const call of calls) expect(call.url).not.toContain('2468')
  })

  it('says why a phone of someone who lives here was not changed', async () => {
    for (const [code, status] of [
      ['pin_required', 403],
      ['pin_wrong', 403],
      ['pin_not_set', 403],
      ['pin_unknown', 403],
      ['pin_invalid', 422],
    ] as const) {
      expect(await home(json({ error: code }, status)).api.remove('p1')).toEqual({ ok: false, problem: code })
      expect(await home(json({ error: code }, status)).api.rename('p1', 'x')).toEqual({ ok: false, problem: code })
    }
    expect(await home(json({ error: 'invalid_name' }, 422)).api.rename('p1', 'x')).toEqual({
      ok: false,
      problem: 'invalid_name',
    })
  })

  it('reports what did not work as values, never as exceptions', async () => {
    const down = home(new TypeError('network'))
    expect(await down.api.list()).toBeNull()
    expect(await down.api.rename('p1', 'x')).toEqual({ ok: false, problem: 'failed' })
    expect(await down.api.remove('p1')).toEqual({ ok: false, problem: 'failed' })
    expect(await down.api.pairingStatus()).toBeNull()
    expect(await down.api.openPairing({ role: 'guest' })).toEqual({ ok: false, problem: 'failed' })
    expect(await down.api.setPin({ new: '2468' })).toEqual({ ok: false, problem: 'failed' })
    await expect(down.api.closePairing()).resolves.toBeUndefined()

    expect(await home(json({ error: 'not_allowed' }, 403)).api.list()).toBeNull()
    expect(await home(json({ error: 'not_allowed' }, 403)).api.remove('p1')).toEqual({ ok: false, problem: 'failed' })
    // Already removed counts as removed.
    expect(await home(json({ error: 'unknown_phone' }, 404)).api.remove('p1')).toEqual({ ok: true })
  })

  it('treats a home without these routes as "cannot add phones right now"', async () => {
    const none = { available: false, pin_set: false, pin_unknown: false }
    expect(await home(empty(404)).api.pairingStatus()).toEqual(none)
    expect(await home(json({ error: 'unavailable' }, 503)).api.pairingStatus()).toEqual(none)
    expect(await home(empty(404)).api.openPairing({ role: 'guest' })).toEqual({ ok: false, problem: 'unavailable' })
    expect(await home(json({ error: 'unavailable' }, 503)).api.openPairing({ role: 'guest' })).toEqual({
      ok: false,
      problem: 'unavailable',
    })
    expect(await home(json({ available: false, pin_set: true })).api.pairingStatus()).toEqual({
      available: false,
      pin_set: true,
      pin_unknown: false,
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

  it('closes the code with a request that outlives the page when the page goes away', async () => {
    const fetchMock = vi.fn<typeof fetch>(() => Promise.resolve(empty(204)))
    const api = createLivePhonesApi({ onMessage: () => () => undefined }, { fetch: fetchMock })
    await api.closePairing()
    await api.closePairing({ keepalive: true })
    expect(fetchMock.mock.calls.map(([, init]) => [init?.method, init?.keepalive])).toEqual([
      ['DELETE', undefined],
      ['DELETE', true],
    ])
  })

  it('names every PIN problem', async () => {
    for (const problem of ['pin_not_set', 'pin_required', 'pin_wrong', 'pin_unknown'] as const) {
      expect(await home(json({ error: problem }, 403)).api.openPairing({ role: 'member' })).toEqual({ ok: false, problem })
    }
    expect(await home(json({ error: 'pin_invalid' }, 422)).api.openPairing({ role: 'member', pin: ' 12' })).toEqual({
      ok: false,
      problem: 'pin_invalid',
    })
    expect(await home(json({ error: 'invalid_grant' }, 422)).api.openPairing({ role: 'guest' })).toEqual({
      ok: false,
      problem: 'failed',
    })
    expect(await home(new Response('oops', { status: 500 })).api.openPairing({ role: 'guest' })).toEqual({
      ok: false,
      problem: 'failed',
    })
  })

  it('counts down from the home\'s Retry-After, on this screen\'s own clock', async () => {
    const locked = (seconds: string | null) =>
      new Response(JSON.stringify({ error: 'pin_locked' }), {
        status: 429,
        headers: { 'Content-Type': 'application/json', ...(seconds === null ? {} : { 'Retry-After': seconds }) },
      })
    const opened = home(locked('90'))
    expect(await opened.api.openPairing({ role: 'admin', pin: '0000' })).toEqual({
      ok: false,
      problem: 'pin_locked',
      retryAt: '2026-01-10T12:01:30.000Z',
    })
    // One request: nothing compares the home's clock with this one.
    expect(opened.calls.map((call) => `${call.method} ${call.url}`)).toEqual(['POST /api/v1/pairing'])
    expect(await home(locked('30')).api.setPin({ current: '0000', new: '1111' })).toEqual({
      ok: false,
      problem: 'pin_locked',
      retryAt: '2026-01-10T12:00:30.000Z',
    })
    expect(await home(locked('5')).api.remove('p1', '0000')).toEqual({
      ok: false,
      problem: 'pin_locked',
      retryAt: '2026-01-10T12:00:05.000Z',
    })
    // Without a usable time, the screen just says "in a moment".
    for (const header of [null, 'soon', '-3', 'Wed, 21 Oct 2026 07:28:00 GMT']) {
      expect(await home(locked(header)).api.openPairing({ role: 'admin', pin: '0' })).toEqual({
        ok: false,
        problem: 'pin_locked',
      })
    }
  })

  it('chooses the settings PIN', async () => {
    const { api, calls } = home(empty(204))
    expect(await api.setPin({ new: '2468' })).toEqual({ ok: true })
    expect(calls).toEqual([{ method: 'PUT', url: '/api/v1/settings-pin', body: { new: '2468' } }])
    for (const [code, status] of [['pin_wrong', 403], ['pin_invalid', 422], ['pin_locked', 429], ['pin_unknown', 403]] as const) {
      expect(await home(json({ error: code }, status)).api.setPin({ new: '1' })).toEqual({ ok: false, problem: code })
    }
  })

  it('passes on the two messages about phones, a new connection, and nothing else', () => {
    const { api, send, listening } = home(empty(204))
    const events: PhonesEvent[] = []
    const unsubscribe = api.subscribe((event) => events.push(event))
    send({ type: 'availability', device_id: 'fan', online: true })
    // First on every connection: what was said while away was missed.
    send({ type: 'snapshot', devices: [] })
    send({ type: 'phones_changed' })
    send({ type: 'phones_changed', added: PHONE })
    send({ type: 'pairing_alert', kind: 'code_reused', phone: PHONE })
    send({ type: 'pairing_alert', kind: 'window_closed' })
    send({ type: 'pairing_alert', kind: 'pin_changed' })
    expect(events).toEqual([
      { type: 'resync' },
      { type: 'phones_changed' },
      { type: 'phones_changed', added: PHONE },
      { type: 'pairing_alert', kind: 'code_reused', phone: PHONE },
      { type: 'pairing_alert', kind: 'window_closed' },
      { type: 'pairing_alert', kind: 'pin_changed' },
    ])
    unsubscribe()
    expect(listening()).toBe(false)
  })

  it('reads and changes the switches for away from home, with the PIN in the body', async () => {
    const away = { offered: true, on: true, doors_only_at_home: false }
    const off = { ...away, on: false }
    const { api, calls } = home(
      json(away),
      json(off),
      json({ error: 'pin_required' }, 403),
      json({ error: 'away_not_offered' }, 409),
      json({ error: 'at_home_only' }, 409),
    )
    expect(await api.away()).toEqual(away)
    expect(await api.changeAway({ pin: '2468', on: false })).toEqual({ ok: true, away: off })
    expect(await api.changeAway({ on: true })).toEqual({ ok: false, problem: 'pin_required' })
    expect(await api.changeAway({ pin: '2468', on: true })).toEqual({ ok: false, problem: 'away_not_offered' })
    expect(await api.changeAway({ on: false })).toEqual({ ok: false, problem: 'at_home_only' })
    expect(calls[1]).toEqual({ method: 'PUT', url: '/api/v1/away', body: { pin: '2468', on: false } })
    for (const call of calls) expect(call.url).not.toContain('2468')
  })

  it('invites with the PIN in the body, and says what cancelling and refusing really did', async () => {
    const made = {
      invitation: {
        id: 'inv-1',
        name: 'Sam',
        role: 'member',
        by: { by: 'panel' },
        made_at: '2026-01-10T12:00:00Z',
        ends_at: '2026-01-11T12:00:00Z',
        state: { state: 'open' },
      },
      link: 'https://example.com/p#secret',
    }
    const invited = home(json(made, 201))
    expect(await invited.api.invite({ name: 'Sam', role: 'member', pin: '2468' })).toEqual({ ok: true, made })
    expect(invited.calls[0]).toMatchObject({ method: 'POST', body: { name: 'Sam', role: 'member', pin: '2468' } })
    expect(invited.calls[0]?.url).not.toContain('2468')

    expect(await home(json({ error: 'too_many_invitations' }, 409)).api.invite({ name: 'Sam', role: 'member' })).toEqual({
      ok: false,
      problem: 'too_many_invitations',
    })
    // Off for this home: not offered, rather than "could not ask".
    expect(await home(json({ error: 'invitations_off' }, 404)).api.invitations()).toEqual({ offered: false })

    // Cancelled even when the home could not save it; gone already counts.
    expect(await home(json({ error: 'save_failed' }, 500)).api.cancelInvitation('inv-1')).toBe(true)
    expect(await home(json({ error: 'unknown_invitation' }, 404)).api.cancelInvitation('inv-1')).toBe(true)
    expect(await home(json({ error: 'unavailable' }, 503)).api.cancelInvitation('inv-1')).toBe(false)

    expect(await home(empty(204)).api.refuseInvitation('inv-1')).toBe('done')
    expect(await home(json({ error: 'invitation_decided' }, 409)).api.refuseInvitation('inv-1')).toBe('gone')
    expect(await home(json({ error: 'unknown_invitation' }, 404)).api.refuseInvitation('inv-1')).toBe('gone')
    expect(await home(new Error('offline')).api.refuseInvitation('inv-1')).toBe('failed')
  })

  it('reads the switches strictly', () => {
    expect(decodeUseAway({ offered: true, on: false, doors_only_at_home: true })).toEqual({
      offered: true,
      on: false,
      doors_only_at_home: true,
    })
    for (const odd of [null, {}, { offered: 'yes', on: true, doors_only_at_home: false }, { offered: true, on: true }]) {
      expect(decodeUseAway(odd)).toBeNull()
    }
  })

})
