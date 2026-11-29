import { describe, expect, it, vi } from 'vitest'

import { createLiveAccountsApi, startLiveAccounts } from '@/live/accounts'
import { openFlow, useAccountsStore } from '@/accounts/accounts-store'

const PROVIDER = { id: 'sample', name: 'Sample', summary: { en: 'Things', es: 'Cosas' } }
const TEXT = { en: 'Text', es: 'Texto' }
const SESSION = {
  id: 'abc/1',
  provider: PROVIDER,
  step: { step: 'ask', title: TEXT, help: [TEXT], input: { kind: 'code', label: TEXT, max_chars: 8 } },
}

function reply(status: number, body?: unknown): Response {
  return new Response(body === undefined ? null : JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })
}

function setup(answer: () => Promise<Response>) {
  const fetchMock = vi.fn<typeof fetch>(answer)
  return { fetchMock, api: createLiveAccountsApi({ fetch: fetchMock, baseUrl: 'http://home.test' }) }
}

describe('the apps a home offers', () => {
  it('are read from the home', async () => {
    const { api, fetchMock } = setup(() => Promise.resolve(reply(200, { providers: [PROVIDER, { id: 7 }] })))
    expect(await api.providers()).toEqual([PROVIDER])
    expect(fetchMock.mock.calls[0]?.[0]).toBe('http://home.test/api/v1/accounts')
  })

  it.each([404, 503, 403])('are none, silently, on %i', async (status) => {
    const { api } = setup(() => Promise.resolve(reply(status, { error: 'unavailable' })))
    expect(await api.providers()).toEqual([])
  })

  it('are unknown when the home cannot be asked or answers something odd', async () => {
    expect(await setup(() => Promise.reject(new TypeError('offline'))).api.providers()).toBeNull()
    expect(await setup(() => Promise.resolve(reply(500))).api.providers()).toBeNull()
    expect(await setup(() => Promise.resolve(reply(200, { nope: true }))).api.providers()).toBeNull()
  })
})

describe('a sign-in', () => {
  it('starts with a POST for that app', async () => {
    const { api, fetchMock } = setup(() => Promise.resolve(reply(200, SESSION)))
    expect(await api.start('sample app')).toEqual({ ok: true, session: SESSION })
    const [url, init] = fetchMock.mock.calls[0] ?? []
    expect(url).toBe('http://home.test/api/v1/accounts/sample%20app/sessions')
    expect(init?.method).toBe('POST')
    expect(init?.body).toBeUndefined()
  })

  it('is read, answered and finished by its id', async () => {
    const { api, fetchMock } = setup(() => Promise.resolve(reply(200, SESSION)))
    await api.read('abc/1')
    await api.answer('abc/1', { value: 'aB3' })
    await api.add('abc/1', { things: ['x', 'y'] })
    const calls = fetchMock.mock.calls.map(([url, init]) => [init?.method, url, init?.body])
    expect(calls).toEqual([
      ['GET', 'http://home.test/api/v1/account-sessions/abc%2F1', undefined],
      ['POST', 'http://home.test/api/v1/account-sessions/abc%2F1/answer', '{"value":"aB3"}'],
      ['POST', 'http://home.test/api/v1/account-sessions/abc%2F1/add', '{"things":["x","y"]}'],
    ])
  })

  it('is dropped with a DELETE, whatever the home says', async () => {
    const { api, fetchMock } = setup(() => Promise.resolve(reply(204)))
    await api.cancel('abc/1')
    expect(fetchMock.mock.calls[0]?.[1]?.method).toBe('DELETE')
    expect(fetchMock.mock.calls[0]?.[1]?.keepalive).toBeUndefined()
    // When the page goes away, the request has to outlive it.
    await api.cancel('abc/1', { keepalive: true })
    expect(fetchMock.mock.calls[1]?.[1]).toMatchObject({ method: 'DELETE', keepalive: true })
    await expect(setup(() => Promise.reject(new TypeError('offline'))).api.cancel('x')).resolves.toBeUndefined()
  })

  it('tells "gone", "not allowed" and "no answer" apart', async () => {
    expect(await setup(() => Promise.resolve(reply(404, { error: 'gone' }))).api.read('x')).toEqual({ ok: false, problem: 'gone' })
    expect(await setup(() => Promise.resolve(reply(403, { error: 'not_allowed' }))).api.read('x')).toEqual({
      ok: false,
      problem: 'not_allowed',
    })
    expect(await setup(() => Promise.resolve(reply(500))).api.read('x')).toEqual({ ok: false, problem: 'unreachable' })
    expect(await setup(() => Promise.reject(new TypeError('offline'))).api.read('x')).toEqual({
      ok: false,
      problem: 'unreachable',
    })
  })

  it.each([
    [409, 'busy', 'busy'],
    [503, 'unavailable', 'busy'],
    [422, 'nothing_chosen', 'refused'],
    [422, 'unknown_thing', 'refused'],
    [422, 'invalid_request', 'refused'],
    [502, undefined, 'unreachable'],
  ] as const)('reads %i %s as "%s"', async (status, error, problem) => {
    const answer = reply(status, error === undefined ? undefined : { error })
    expect(await setup(() => Promise.resolve(answer)).api.add('x', { things: ['a'] })).toEqual({ ok: false, problem })
  })

  it('says an app the home does not offer is not offered, not gone', async () => {
    const unknown = () => Promise.resolve(reply(404, { error: 'unknown_provider' }))
    expect(await setup(unknown).api.start('old app')).toEqual({ ok: false, problem: 'not_offered' })
  })

  it('does not trust an answer that is not a sign-in', async () => {
    const odd = { ...SESSION, step: { step: 'dance' } }
    expect(await setup(() => Promise.resolve(reply(200, odd))).api.read('x')).toEqual({ ok: false, problem: 'unreachable' })
  })
})

describe('the page going away', () => {
  it('drops the sign-in on screen at the home, with a request that outlives the page', async () => {
    const fetchMock = vi.fn<typeof fetch>((_url, init) =>
      Promise.resolve(init?.method === 'POST' ? reply(200, SESSION) : reply(200, { providers: [PROVIDER] })),
    )
    vi.stubGlobal('fetch', fetchMock)
    const page = new EventTarget()
    const stop = startLiveAccounts(page)
    try {
      await openFlow(PROVIDER)
      expect(useAccountsStore.getState().flow?.step.step).toBe('ask')
      page.dispatchEvent(new Event('pagehide'))
      const last = fetchMock.mock.calls.at(-1)
      expect(last?.[0]).toBe('/api/v1/account-sessions/abc%2F1')
      expect(last?.[1]).toMatchObject({ method: 'DELETE', keepalive: true })
      expect(useAccountsStore.getState().flow).toBeNull()
    } finally {
      stop()
      vi.unstubAllGlobals()
    }
    // Stopped: the page going away no longer reaches a home.
    const calls = fetchMock.mock.calls.length
    page.dispatchEvent(new Event('pagehide'))
    expect(fetchMock.mock.calls).toHaveLength(calls)
  })
})
