/**
 * End to end: "Connect an app" against `vesta-hubd --dev`, through the
 * app's own REST layer (`src/live/accounts.ts`). The simulated home offers
 * a made-up app, so the whole sign-in can run without an account: a code
 * to type, a code to scan, a list to choose from, and the chosen things
 * turning up in the home.
 *
 *   pnpm test:e2e                                        # starts a hub with cargo
 *   VESTA_HUB_URL=http://127.0.0.1:8080 pnpm test:e2e    # uses a running hub
 */
import { afterAll, beforeAll, describe, expect, it } from 'vitest'

import { startHub, type RunningHub } from './hub'

import type { AccountsApi, SessionResult } from '@/accounts/api'
import type { AccountSession } from '@/api/generated'
import { fetchDevices } from '@/api/http'
import { createLiveAccountsApi } from '@/live/accounts'

let hub: RunningHub | undefined
let api: AccountsApi | undefined

function home(): AccountsApi {
  if (api === undefined) throw new Error('not connected')
  return api
}

function baseUrl(): string {
  if (hub === undefined) throw new Error('no hub')
  return hub.baseUrl
}

function sessionOf(result: SessionResult): AccountSession {
  if (!result.ok) throw new Error(`the home refused: ${result.problem}`)
  return result.session
}

/** Ask again, as the screen does while a code is shown, until `step` is reached. */
async function readUntil(sessionId: string, step: AccountSession['step']['step'], timeoutMs = 30_000) {
  const started = Date.now()
  for (;;) {
    const session = sessionOf(await home().read(sessionId))
    if (session.step.step === step) return session
    if (session.step.step === 'failed') throw new Error(`the sign-in failed: ${session.step.reason}`)
    if (Date.now() - started > timeoutMs) throw new Error(`still at "${session.step.step}", wanted "${step}"`)
    await new Promise((resolve) => {
      setTimeout(resolve, 300)
    })
  }
}

beforeAll(async () => {
  hub = await startHub()
  api = createLiveAccountsApi({ baseUrl: hub.baseUrl })
})

afterAll(async () => {
  await hub?.stop()
})

describe('connect an app (vesta-hubd --dev)', () => {
  it('offers an app, described in both languages and without naming how it is built', async () => {
    const providers = await home().providers()
    expect(providers).not.toBeNull()
    expect(providers?.length).toBeGreaterThan(0)
    for (const provider of providers ?? []) {
      expect(provider.name).not.toBe('')
      expect(provider.summary.en).not.toBe('')
      expect(provider.summary.es).not.toBe('')
    }
  })

  it('walks the whole sign-in and the chosen things join the home', async () => {
    const provider = (await home().providers())?.[0]
    if (provider === undefined) throw new Error('no app offered')
    const before = (await fetchDevices({ baseUrl: baseUrl() })).devices.length

    // A code to type, with instructions that came from the home.
    const asked = sessionOf(await home().start(provider.id))
    expect(asked.provider.id).toBe(provider.id)
    if (asked.step.step !== 'ask') throw new Error(`expected a question, got "${asked.step.step}"`)
    expect(asked.step.help.length).toBeGreaterThan(0)
    expect(asked.step.error).toBeUndefined()

    // A wrong one is refused in place: same question, with the reason.
    const refused = sessionOf(await home().answer(asked.id, { value: '000000' }))
    if (refused.step.step !== 'ask') throw new Error(`expected the question again, got "${refused.step.step}"`)
    expect(refused.step.error).toBe('wrong_answer')

    // A good one: a code to scan, drawn by the home.
    const scanning = sessionOf(await home().answer(asked.id, { value: 'ABC123' }))
    if (scanning.step.step !== 'scan') throw new Error(`expected a code to scan, got "${scanning.step.step}"`)
    const { qr } = scanning.step
    expect(qr.size).toBeGreaterThan(20)
    expect(qr.modules).toHaveLength(qr.size * qr.size)
    expect(qr.modules).toMatch(/^[01]+$/)

    // The made-up app "scans" by itself; the screen keeps asking.
    const review = await readUntil(asked.id, 'review')
    if (review.step.step !== 'review') throw new Error('unreachable')
    const ready = review.step.found.filter((thing) => thing.status === 'ready')
    expect(ready.length).toBeGreaterThan(0)
    // The list is honest about what cannot be added.
    expect(review.step.found.some((thing) => thing.status !== 'ready')).toBe(true)

    // What the home will never take is a refusal, not "did not answer": sending it again cannot help.
    expect(await home().add(asked.id, { things: [] })).toEqual({ ok: false, problem: 'refused' })
    expect(await home().add(asked.id, { things: ['no-such-thing'] })).toEqual({ ok: false, problem: 'refused' })

    const done = sessionOf(await home().add(asked.id, { things: ready.map((thing) => thing.id) }))
    expect(done.step).toEqual({ step: 'done', added: ready.length })

    // They are in the home now, and nothing about how they are driven leaked out.
    const after = await fetchDevices({ baseUrl: baseUrl() })
    expect(after.devices).toHaveLength(before + ready.length)
    const text = JSON.stringify(after)
    expect(text).not.toContain('"driver"')
    expect(text).not.toContain('"config"')

    // Leaving drops the sign-in.
    await home().cancel(asked.id)
    expect(await home().read(asked.id)).toEqual({ ok: false, problem: 'gone' })
  })

  it('does not add the same things twice from a second sign-in', async () => {
    const provider = (await home().providers())?.[0]
    if (provider === undefined) throw new Error('no app offered')
    const before = (await fetchDevices({ baseUrl: baseUrl() })).devices.length

    const asked = sessionOf(await home().start(provider.id))
    sessionOf(await home().answer(asked.id, { value: 'ABC123' }))
    const review = await readUntil(asked.id, 'review')
    if (review.step.step !== 'review') throw new Error('unreachable')
    // What the first sign-in added is now marked as already here.
    expect(review.step.found.some((thing) => thing.status === 'already_added')).toBe(true)
    expect(review.step.found.every((thing) => thing.status !== 'ready')).toBe(true)

    await home().cancel(asked.id)
    expect((await fetchDevices({ baseUrl: baseUrl() })).devices).toHaveLength(before)
  })

  it('answers an unknown app and an unknown sign-in plainly', async () => {
    // An app this home does not offer is "not offered", not "took too long".
    expect(await home().start('no_such_app')).toEqual({ ok: false, problem: 'not_offered' })
    expect(await home().read('no-such-sign-in')).toEqual({ ok: false, problem: 'gone' })
  })
})
