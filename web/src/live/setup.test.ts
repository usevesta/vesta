import { describe, expect, it, vi } from 'vitest'

import type { ServerMessage } from '@/api/generated'
import { createLiveHomeApi, type SetupEventSource } from '@/live/setup'

function reply(status: number, body?: unknown): Response {
  return new Response(body === undefined ? null : JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })
}

function source(): SetupEventSource & { send: (message: ServerMessage) => void } {
  const listeners = new Set<(message: ServerMessage) => void>()
  return {
    onMessage: (listener) => {
      listeners.add(listener)
      return () => listeners.delete(listener)
    },
    send: (message) => {
      for (const listener of listeners) listener(message)
    },
  }
}

function setup(answer: () => Promise<Response>) {
  const fetchMock = vi.fn<typeof fetch>(answer)
  const events = source()
  return { fetchMock, events, api: createLiveHomeApi(events, { fetch: fetchMock, baseUrl: 'http://home.test' }) }
}

describe('the home, for the first run', () => {
  it('is read from the home', async () => {
    const { api, fetchMock } = setup(() => Promise.resolve(reply(200, { name: 'Casa', set_up: false })))
    expect(await api.read()).toEqual({ name: 'Casa', set_up: false })
    expect(fetchMock.mock.calls[0]?.[0]).toBe('http://home.test/api/v1/home')
  })

  it('is set up when the home is older than the first run', async () => {
    expect(await setup(() => Promise.resolve(reply(404))).api.read()).toEqual({ set_up: true })
  })

  it('is unknown when the home cannot be asked or answers something odd', async () => {
    expect(await setup(() => Promise.reject(new TypeError('offline'))).api.read()).toBeNull()
    expect(await setup(() => Promise.resolve(reply(500))).api.read()).toBeNull()
    expect(await setup(() => Promise.resolve(reply(200, { name: 'x' }))).api.read()).toBeNull()
    expect(await setup(() => Promise.resolve(reply(200, { set_up: 'no' }))).api.read()).toBeNull()
  })

  it('is changed with a PATCH, and says why not', async () => {
    const { api, fetchMock } = setup(() => Promise.resolve(reply(200, { name: 'Casa', set_up: true })))
    expect(await api.update({ name: 'Casa', set_up: true })).toEqual({ ok: true, home: { name: 'Casa', set_up: true } })
    const [, init] = fetchMock.mock.calls[0] ?? []
    expect(init?.method).toBe('PATCH')
    expect(init?.body).toBe('{"name":"Casa","set_up":true}')
    for (const [status, code, problem] of [
      [403, 'pin_not_set', 'pin_not_set'],
      [403, 'not_allowed', 'not_allowed'],
      [422, 'invalid_name', 'invalid_name'],
      [500, 'save_failed', 'failed'],
    ] as const) {
      const refused = setup(() => Promise.resolve(reply(status, { error: code })))
      expect(await refused.api.update({ set_up: true }), code).toEqual({ ok: false, problem })
    }
    expect(await setup(() => Promise.reject(new TypeError('offline'))).api.update({ set_up: true })).toEqual({
      ok: false,
      problem: 'failed',
    })
  })

  it('is asked again on every fresh snapshot, and only then', () => {
    const { api, events } = setup(() => Promise.resolve(reply(200, {})))
    const listener = vi.fn()
    const unsubscribe = api.subscribe(listener)
    events.send({ type: 'snapshot', devices: [], rooms: [] })
    events.send({ type: 'dashboard_changed', revision: 'r2' })
    expect(listener).toHaveBeenCalledTimes(1)
    unsubscribe()
    events.send({ type: 'snapshot', devices: [], rooms: [] })
    expect(listener).toHaveBeenCalledTimes(1)
  })
})
