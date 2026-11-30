import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import type { AccountProviderInfo, AccountSession, AccountStep } from '@/api/generated'
import type { AccountsApi, SessionResult } from '@/accounts/api'
import {
  addThings,
  closeFlow,
  connectAccounts,
  leaveAccountsForGood,
  loadProviders,
  openFlow,
  retryFlow,
  setFlowVisible,
  skipAnswer,
  submitAnswer,
  useAccountsStore,
} from '@/accounts/accounts-store'
import { POLL_GIVE_UP_AFTER, POLL_MS } from '@/accounts/logic'

const PROVIDER: AccountProviderInfo = { id: 'sample', name: 'Sample', summary: { en: 'Things', es: 'Cosas' } }
const TEXT = { en: 'Text', es: 'Texto' }

const ASK: AccountStep = { step: 'ask', title: TEXT, help: [TEXT], input: { kind: 'code', label: TEXT, max_chars: 8 } }
const SCAN: AccountStep = { step: 'scan', title: TEXT, help: [], qr: { size: 1, modules: '1' } }
const WORKING: AccountStep = { step: 'working', title: TEXT }
const REVIEW: AccountStep = {
  step: 'review',
  found: [{ id: 'a', name: 'Lamp', kind: 'light', status: 'ready' }],
}

function ok(step: AccountStep, id = 's1'): SessionResult {
  const session: AccountSession = { id, provider: PROVIDER, step }
  return { ok: true, session }
}

const UNREACHABLE: SessionResult = { ok: false, problem: 'unreachable' }
const BUSY: SessionResult = { ok: false, problem: 'busy' }
const REFUSED: SessionResult = { ok: false, problem: 'refused' }

function fakeApi() {
  return {
    providers: vi.fn<AccountsApi['providers']>(() => Promise.resolve([PROVIDER])),
    start: vi.fn<AccountsApi['start']>(() => Promise.resolve(ok(ASK))),
    read: vi.fn<AccountsApi['read']>(() => Promise.resolve(ok(SCAN))),
    answer: vi.fn<AccountsApi['answer']>(() => Promise.resolve(ok(SCAN))),
    add: vi.fn<AccountsApi['add']>(() => Promise.resolve(ok({ step: 'done', added: 1 }))),
    skip: vi.fn<AccountsApi['skip']>(() => Promise.resolve(ok({ step: 'done', added: 1 }))),
    cancel: vi.fn<AccountsApi['cancel']>(() => Promise.resolve()),
  }
}

function step(): string | undefined {
  return useAccountsStore.getState().flow?.step.step
}

let api: ReturnType<typeof fakeApi>
let disconnect: () => void

beforeEach(async () => {
  vi.useFakeTimers()
  api = fakeApi()
  disconnect = connectAccounts(api)
  await vi.advanceTimersByTimeAsync(0)
})

afterEach(() => {
  disconnect()
  setFlowVisible(true)
  vi.useRealTimers()
})

describe('the apps a home offers', () => {
  it('are loaded when the home is connected', () => {
    expect(useAccountsStore.getState().providers).toEqual([PROVIDER])
  })

  it('keep the last answer when the home cannot be asked', async () => {
    api.providers.mockResolvedValueOnce(null)
    await loadProviders()
    expect(useAccountsStore.getState().providers).toEqual([PROVIDER])
  })

  it('can become none', async () => {
    api.providers.mockResolvedValueOnce([])
    await loadProviders()
    expect(useAccountsStore.getState().providers).toEqual([])
  })
})

describe('a sign-in', () => {
  it('shows "starting", then what the home says', async () => {
    const opening = openFlow(PROVIDER)
    expect(step()).toBe('starting')
    await opening
    expect(api.start).toHaveBeenCalledWith('sample')
    expect(step()).toBe('ask')
    expect(useAccountsStore.getState().flow?.provider).toEqual(PROVIDER)
  })

  it('says so when the home does not start it', async () => {
    api.start.mockResolvedValueOnce(UNREACHABLE)
    await openFlow(PROVIDER)
    expect(useAccountsStore.getState().flow?.step).toEqual({ step: 'failed', reason: 'unreachable' })
    expect(api.read).not.toHaveBeenCalled()
  })

  it('sends what was typed trimmed, and never twice at once', async () => {
    await openFlow(PROVIDER)
    const first = submitAnswer('  aB3x ')
    expect(useAccountsStore.getState().flow?.busy).toBe(true)
    await submitAnswer('other')
    await first
    expect(api.answer).toHaveBeenCalledTimes(1)
    expect(api.answer).toHaveBeenCalledWith('s1', { value: 'aB3x' })
    expect(step()).toBe('scan')
  })

  it('does not send an empty answer', async () => {
    await openFlow(PROVIDER)
    await submitAnswer('   ')
    expect(api.answer).not.toHaveBeenCalled()
  })

  it('shows a refused answer on the same question', async () => {
    await openFlow(PROVIDER)
    api.answer.mockResolvedValueOnce(ok({ ...ASK, error: 'wrong_answer' }))
    await submitAnswer('nope')
    expect(useAccountsStore.getState().flow).toMatchObject({ busy: false, unsent: null, step: { step: 'ask', error: 'wrong_answer' } })
  })

  it('lets the answer be sent again when the home did not hear it', async () => {
    await openFlow(PROVIDER)
    api.answer.mockResolvedValueOnce(UNREACHABLE)
    await submitAnswer('code')
    expect(useAccountsStore.getState().flow).toMatchObject({ busy: false, unsent: 'unreachable', step: { step: 'ask' } })
    await submitAnswer('code')
    expect(step()).toBe('scan')
    expect(useAccountsStore.getState().flow?.unsent).toBeNull()
  })

  it('lets the answer be sent again when the home was busy', async () => {
    await openFlow(PROVIDER)
    api.answer.mockResolvedValueOnce(BUSY)
    await submitAnswer('code')
    expect(useAccountsStore.getState().flow).toMatchObject({ busy: false, unsent: 'busy', step: { step: 'ask' } })
  })

  it('does not offer to send again what the home will never take', async () => {
    api.start.mockResolvedValueOnce(ok(REVIEW))
    await openFlow(PROVIDER)
    api.add.mockResolvedValueOnce(REFUSED)
    await addThings(['a'])
    expect(useAccountsStore.getState().flow).toMatchObject({ unsent: null, step: { step: 'failed', reason: 'refused' } })
  })

  it('says an app is not offered (and reads the list again), not that it took too long', async () => {
    api.start.mockResolvedValueOnce({ ok: false, problem: 'not_offered' })
    api.providers.mockResolvedValueOnce([])
    await openFlow(PROVIDER)
    expect(useAccountsStore.getState().flow?.step).toEqual({ step: 'failed', reason: 'not_offered' })
    await vi.advanceTimersByTimeAsync(0)
    expect(api.providers).toHaveBeenCalledTimes(2)
    expect(useAccountsStore.getState().providers).toEqual([])
  })

  it('adds the chosen things', async () => {
    api.start.mockResolvedValueOnce(ok(REVIEW))
    await openFlow(PROVIDER)
    await addThings([])
    expect(api.add).not.toHaveBeenCalled()
    await addThings(['a'])
    expect(api.add).toHaveBeenCalledWith('s1', { things: ['a'] })
    expect(useAccountsStore.getState().flow?.step).toEqual({ step: 'done', added: 1 })
  })

  it('asks about what was chosen, and can go on without an answer', async () => {
    const optional: AccountStep = {
      step: 'ask',
      title: TEXT,
      help: [TEXT],
      input: { kind: 'secret', label: TEXT, max_chars: 512, skip: { en: 'Go on without it', es: 'Seguir sin ella' } },
    }
    api.start.mockResolvedValueOnce(ok(REVIEW))
    api.add.mockResolvedValueOnce(ok(optional))
    await openFlow(PROVIDER)
    await addThings(['a'])
    expect(useAccountsStore.getState().flow?.step).toEqual(optional)
    await skipAnswer()
    expect(api.skip).toHaveBeenCalledWith('s1')
    expect(useAccountsStore.getState().flow?.step).toEqual({ step: 'done', added: 1 })
  })

  it('does not skip a question that must be answered', async () => {
    await openFlow(PROVIDER)
    expect(useAccountsStore.getState().flow?.step).toEqual(ASK)
    await skipAnswer()
    expect(api.skip).not.toHaveBeenCalled()
  })

  it('says when the sign-in is gone', async () => {
    api.start.mockResolvedValueOnce(ok(REVIEW))
    await openFlow(PROVIDER)
    api.add.mockResolvedValueOnce({ ok: false, problem: 'gone' })
    await addThings(['a'])
    expect(useAccountsStore.getState().flow?.step).toEqual({ step: 'failed', reason: 'gone' })
  })
})

describe('asking the home while a code is on screen', () => {
  it('asks every second and a half until there is something to choose', async () => {
    api.start.mockResolvedValueOnce(ok(SCAN))
    await openFlow(PROVIDER)
    expect(api.read).not.toHaveBeenCalled()

    await vi.advanceTimersByTimeAsync(POLL_MS - 1)
    expect(api.read).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(api.read).toHaveBeenCalledTimes(1)
    expect(api.read).toHaveBeenCalledWith('s1')

    api.read.mockResolvedValueOnce(ok(WORKING))
    await vi.advanceTimersByTimeAsync(POLL_MS)
    expect(step()).toBe('working')

    api.read.mockResolvedValueOnce(ok(REVIEW))
    await vi.advanceTimersByTimeAsync(POLL_MS)
    expect(step()).toBe('review')
    expect(api.read).toHaveBeenCalledTimes(3)

    await vi.advanceTimersByTimeAsync(POLL_MS * 20)
    expect(api.read).toHaveBeenCalledTimes(3)
  })

  it('does not ask while a question is on screen', async () => {
    await openFlow(PROVIDER)
    await vi.advanceTimersByTimeAsync(POLL_MS * 10)
    expect(api.read).not.toHaveBeenCalled()
  })

  it('shows why the home stopped it', async () => {
    api.start.mockResolvedValueOnce(ok(SCAN))
    await openFlow(PROVIDER)
    api.read.mockResolvedValueOnce(ok({ step: 'failed', reason: 'expired' }))
    await vi.advanceTimersByTimeAsync(POLL_MS)
    expect(useAccountsStore.getState().flow?.step).toEqual({ step: 'failed', reason: 'expired' })
    await vi.advanceTimersByTimeAsync(POLL_MS * 10)
    expect(api.read).toHaveBeenCalledTimes(1)
  })

  it('slows down while the home does not answer, and recovers', async () => {
    api.start.mockResolvedValueOnce(ok(SCAN))
    await openFlow(PROVIDER)
    api.read.mockResolvedValue(UNREACHABLE)

    await vi.advanceTimersByTimeAsync(POLL_MS)
    expect(api.read).toHaveBeenCalledTimes(1)
    // The second ask waits twice as long.
    await vi.advanceTimersByTimeAsync(POLL_MS * 2 - 1)
    expect(api.read).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1)
    expect(api.read).toHaveBeenCalledTimes(2)
    expect(step()).toBe('scan')

    api.read.mockResolvedValue(ok(SCAN))
    await vi.advanceTimersByTimeAsync(POLL_MS * 4)
    expect(api.read).toHaveBeenCalledTimes(3)
    // Answered: back to the normal pace.
    await vi.advanceTimersByTimeAsync(POLL_MS)
    expect(api.read).toHaveBeenCalledTimes(4)
  })

  it('gives up after too many unanswered asks', async () => {
    api.start.mockResolvedValueOnce(ok(SCAN))
    await openFlow(PROVIDER)
    api.read.mockResolvedValue(UNREACHABLE)
    await vi.advanceTimersByTimeAsync(10 * 60_000)
    expect(api.read).toHaveBeenCalledTimes(POLL_GIVE_UP_AFTER)
    expect(useAccountsStore.getState().flow?.step).toEqual({ step: 'failed', reason: 'unreachable' })
  })

  it('keeps asking while the home is busy, and gives up the same way', async () => {
    api.start.mockResolvedValueOnce(ok(SCAN))
    await openFlow(PROVIDER)
    api.read.mockResolvedValue(BUSY)
    await vi.advanceTimersByTimeAsync(10 * 60_000)
    expect(api.read).toHaveBeenCalledTimes(POLL_GIVE_UP_AFTER)
    expect(useAccountsStore.getState().flow?.step).toEqual({ step: 'failed', reason: 'busy' })
  })

  it('says the sign-in is gone when the home no longer has it', async () => {
    api.start.mockResolvedValueOnce(ok(SCAN))
    await openFlow(PROVIDER)
    api.read.mockResolvedValueOnce({ ok: false, problem: 'gone' })
    await vi.advanceTimersByTimeAsync(POLL_MS)
    expect(useAccountsStore.getState().flow?.step).toEqual({ step: 'failed', reason: 'gone' })
  })

  it('stops while the screen cannot be seen and asks at once when it can', async () => {
    api.start.mockResolvedValueOnce(ok(SCAN))
    await openFlow(PROVIDER)
    setFlowVisible(false)
    await vi.advanceTimersByTimeAsync(POLL_MS * 10)
    expect(api.read).not.toHaveBeenCalled()

    setFlowVisible(true)
    await vi.advanceTimersByTimeAsync(0)
    expect(api.read).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(POLL_MS)
    expect(api.read).toHaveBeenCalledTimes(2)
  })

  it('ignores an answer that arrives after a newer ask', async () => {
    api.start.mockResolvedValueOnce(ok(SCAN))
    await openFlow(PROVIDER)
    let answerLate: (result: SessionResult) => void = () => undefined
    api.read.mockReturnValueOnce(
      new Promise<SessionResult>((resolve) => {
        answerLate = resolve
      }),
    )
    await vi.advanceTimersByTimeAsync(POLL_MS)
    // Hidden and shown again while that ask is still on its way.
    setFlowVisible(false)
    setFlowVisible(true)
    api.read.mockResolvedValueOnce(ok(REVIEW))
    await vi.advanceTimersByTimeAsync(0)
    expect(step()).toBe('review')
    answerLate(ok(SCAN))
    await vi.advanceTimersByTimeAsync(0)
    expect(step()).toBe('review')
  })
})

describe('leaving', () => {
  it('tells the home to drop the sign-in and stops asking', async () => {
    api.start.mockResolvedValueOnce(ok(SCAN))
    await openFlow(PROVIDER)
    closeFlow()
    expect(api.cancel).toHaveBeenCalledWith('s1')
    expect(useAccountsStore.getState().flow).toBeNull()
    await vi.advanceTimersByTimeAsync(POLL_MS * 10)
    expect(api.read).not.toHaveBeenCalled()
  })

  it('does not leave a sign-in open when the person left before it started', async () => {
    let started: (result: SessionResult) => void = () => undefined
    api.start.mockReturnValueOnce(
      new Promise<SessionResult>((resolve) => {
        started = resolve
      }),
    )
    const opening = openFlow(PROVIDER)
    closeFlow()
    expect(api.cancel).not.toHaveBeenCalled()
    started(ok(SCAN, 'late'))
    await opening
    expect(api.cancel).toHaveBeenCalledWith('late')
    expect(useAccountsStore.getState().flow).toBeNull()
  })

  it('ignores an answer that arrives after leaving', async () => {
    await openFlow(PROVIDER)
    const sending = submitAnswer('code')
    closeFlow()
    await sending
    expect(useAccountsStore.getState().flow).toBeNull()
  })

  it('"Try again" drops the old sign-in and starts a new one', async () => {
    api.start.mockResolvedValueOnce(ok({ step: 'failed', reason: 'expired' }))
    await openFlow(PROVIDER)
    api.start.mockResolvedValueOnce(ok(ASK, 's2'))
    await retryFlow()
    expect(api.cancel).toHaveBeenCalledWith('s1')
    expect(api.start).toHaveBeenCalledTimes(2)
    expect(step()).toBe('ask')
    closeFlow()
    expect(api.cancel).toHaveBeenLastCalledWith('s2')
  })

  it('drops the sign-in with a request that outlives the page when the page goes away', async () => {
    api.start.mockResolvedValueOnce(ok(SCAN))
    await openFlow(PROVIDER)
    leaveAccountsForGood()
    expect(api.cancel).toHaveBeenCalledWith('s1', { keepalive: true })
    expect(useAccountsStore.getState().flow).toBeNull()
    await vi.advanceTimersByTimeAsync(POLL_MS * 10)
    expect(api.read).not.toHaveBeenCalled()
    leaveAccountsForGood()
    expect(api.cancel).toHaveBeenCalledTimes(1)
  })

  it('disconnecting the home drops the sign-in and forgets everything', async () => {
    api.start.mockResolvedValueOnce(ok(SCAN))
    await openFlow(PROVIDER)
    disconnect()
    expect(api.cancel).toHaveBeenCalledWith('s1')
    expect(useAccountsStore.getState()).toEqual({ providers: [], flow: null })
  })
})
