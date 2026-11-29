import { describe, expect, it } from 'vitest'

import type { AccountsApi, SessionResult } from '@/accounts/api'
import type { AccountSession } from '@/api/generated'
import { decodeSession } from '@/accounts/decode'
import {
  createDemoAccountsApi,
  DEMO_PROVIDER,
  DEMO_QR,
  DEMO_UNSCANNED_CODE,
  DEMO_WRONG_CODE,
} from '@/demo/demo-accounts'
import { en } from '@/i18n/locales/en'
import { es } from '@/i18n/locales/es'
import { qrDrawing } from '@/phones/logic'

const SCAN_AFTER = 6_000
const WORK = 2_500
const EXPIRE_AFTER = 20_000

function setup(language = 'en') {
  let time = Date.parse('2026-01-01T10:00:00Z')
  const api = createDemoAccountsApi({
    now: () => time,
    language: () => language,
    scanAfterMs: SCAN_AFTER,
    workMs: WORK,
    expireAfterMs: EXPIRE_AFTER,
  })
  return {
    api,
    pass: (ms: number) => {
      time += ms
    },
    now: () => time,
  }
}

function sessionOf(result: SessionResult): AccountSession {
  if (!result.ok) throw new Error(`no session: ${result.problem}`)
  return result.session
}

async function start(api: AccountsApi): Promise<AccountSession> {
  return sessionOf(await api.start(DEMO_PROVIDER.id))
}

describe('the sample app', () => {
  it('is one made-up app with a code that can really be drawn', async () => {
    expect(await setup().api.providers()).toEqual([DEMO_PROVIDER])
    expect(DEMO_QR.size).toBe(29)
    expect(qrDrawing(DEMO_QR)?.side).toBe(29 + 8)
  })

  it('walks from a typed code to things added', async () => {
    const { api, pass, now } = setup()
    const session = await start(api)
    expect(session.step).toMatchObject({ step: 'ask', input: { kind: 'code' } })
    expect(session.step).not.toHaveProperty('error')

    const scan = sessionOf(await api.answer(session.id, { value: 'AB12' })).step
    expect(scan).toMatchObject({ step: 'scan', qr: DEMO_QR })
    expect(scan.step === 'scan' && scan.expires_at).toBe(new Date(now() + EXPIRE_AFTER).toISOString())

    pass(SCAN_AFTER - 1)
    expect(sessionOf(await api.read(session.id)).step.step).toBe('scan')
    pass(1)
    expect(sessionOf(await api.read(session.id)).step.step).toBe('working')
    pass(WORK)
    const review = sessionOf(await api.read(session.id)).step
    if (review.step !== 'review') throw new Error('expected the things found')
    expect(new Set(review.found.map((thing) => thing.status))).toEqual(
      new Set(['ready', 'already_added', 'unsupported', 'not_found']),
    )

    // Only what can be added counts, once each.
    const ready = review.found.filter((thing) => thing.status === 'ready').map((thing) => thing.id)
    const done = sessionOf(await api.add(session.id, { things: [...ready, ready[0] ?? '', 'fan', 'nope'] })).step
    expect(done).toEqual({ step: 'done', added: ready.length })
  })

  it('goes straight to the things found when the panel was away for a while', async () => {
    const { api, pass } = setup()
    const session = await start(api)
    await api.answer(session.id, { value: 'AB12' })
    pass(SCAN_AFTER + WORK)
    expect(sessionOf(await api.read(session.id)).step.step).toBe('review')
  })

  it('refuses the wrong code and asks again', async () => {
    const { api } = setup()
    const session = await start(api)
    const refused = sessionOf(await api.answer(session.id, { value: DEMO_WRONG_CODE })).step
    expect(refused).toMatchObject({ step: 'ask', error: 'wrong_answer' })
    expect(sessionOf(await api.answer(session.id, { value: 'AB12' })).step.step).toBe('scan')
  })

  it('lets a code nobody scans run out', async () => {
    const { api, pass } = setup()
    const session = await start(api)
    await api.answer(session.id, { value: DEMO_UNSCANNED_CODE })
    pass(EXPIRE_AFTER - 1)
    expect(sessionOf(await api.read(session.id)).step.step).toBe('scan')
    pass(1)
    expect(sessionOf(await api.read(session.id)).step).toEqual({ step: 'failed', reason: 'expired' })
  })

  it('forgets a sign-in that was left or replaced', async () => {
    const { api } = setup()
    const first = await start(api)
    const second = await start(api)
    expect(await api.read(first.id)).toEqual({ ok: false, problem: 'gone' })
    await api.cancel(second.id)
    expect(await api.read(second.id)).toEqual({ ok: false, problem: 'gone' })
  })

  it('says an app it does not offer is not offered', async () => {
    const { api } = setup()
    expect(await api.start('another_app')).toEqual({ ok: false, problem: 'not_offered' })
  })

  it('names its things in the language of the screen', async () => {
    const names = async (language: string) => {
      const { api, pass } = setup(language)
      const session = await start(api)
      await api.answer(session.id, { value: 'AB12' })
      pass(SCAN_AFTER + WORK)
      const { step } = sessionOf(await api.read(session.id))
      return step.step === 'review' ? step.found.map((thing) => thing.name) : []
    }
    const english = await names('en')
    const spanish = await names('es-ES')
    expect(english).toHaveLength(6)
    expect(spanish).toHaveLength(6)
    expect(spanish).not.toEqual(english)
  })

  it('only ever says what the real home could say', async () => {
    const { api, pass } = setup()
    const session = await start(api)
    const seen = [session, sessionOf(await api.answer(session.id, { value: 'AB12' }))]
    pass(SCAN_AFTER)
    seen.push(sessionOf(await api.read(session.id)))
    pass(WORK)
    seen.push(sessionOf(await api.read(session.id)))
    seen.push(sessionOf(await api.add(session.id, { things: ['lamp'] })))
    for (const shown of seen) {
      expect(decodeSession(JSON.parse(JSON.stringify(shown))), shown.step.step).toEqual(shown)
    }
  })
})

describe('the screen itself', () => {
  it('never names the sample app: its name is data', () => {
    const texts = JSON.stringify([en.accounts, es.accounts])
    expect(texts).not.toContain(DEMO_PROVIDER.name)
  })
})
