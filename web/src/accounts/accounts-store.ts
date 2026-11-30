/**
 * State of "Connect an app": the apps this home offers and the sign-in on
 * screen, if any. The home it talks to is whatever `connectAccounts` was
 * given: the real one or the sample one. Components only read this store
 * and call the functions below.
 */
import { create } from 'zustand'

import type { AccountProviderInfo, AccountSession } from '@/api/generated'
import { isRetryable, type AccountsApi, type RetryableProblem, type SessionResult } from '@/accounts/api'
import {
  cleanAnswer,
  isWaiting,
  POLL_GIVE_UP_AFTER,
  pollDelayMs,
  type FlowProblem,
  type FlowStep,
} from '@/accounts/logic'

export interface AccountFlow {
  readonly provider: AccountProviderInfo
  readonly step: FlowStep
  /** An answer or a choice is on its way to the home. */
  readonly busy: boolean
  /**
   * The last thing sent did not get through (the home did not answer, or
   * was busy); it can be sent again. null: nothing waiting to be resent.
   */
  readonly unsent: RetryableProblem | null
}

export interface AccountsState {
  /** Apps this home can bring things in from. Empty: nothing to offer. */
  readonly providers: readonly AccountProviderInfo[]
  /** null: no sign-in is on screen. */
  readonly flow: AccountFlow | null
}

const INITIAL: AccountsState = { providers: [], flow: null }

export const useAccountsStore = create<AccountsState>()(() => INITIAL)

let api: AccountsApi | null = null
/** The sign-in the home is holding for this screen. */
let sessionId: string | null = null
let pollTimer: ReturnType<typeof setTimeout> | null = null
/** Asks in a row the home did not answer. */
let failures = 0
/** The screen can be seen (not a hidden tab, not a sleeping panel). */
let visible = true
/** Changes whenever the sign-in on screen is replaced or closed. */
let generation = 0
/** Changes with every ask, so a late answer never overwrites a newer one. */
let asked = 0

function stopPolling(): void {
  if (pollTimer !== null) clearTimeout(pollTimer)
  pollTimer = null
}

/**
 * Forget the sign-in on screen and tell the home to drop it. `keepalive`:
 * the page is going away, and the request must outlive it.
 */
function endSession(keepalive = false): void {
  stopPolling()
  generation += 1
  asked += 1
  failures = 0
  const id = sessionId
  sessionId = null
  if (id === null || api === null) return
  void (keepalive ? api.cancel(id, { keepalive }) : api.cancel(id))
}

function setFlow(flow: AccountFlow | null): void {
  useAccountsStore.setState({ flow })
}

function fail(reason: FlowProblem): void {
  stopPolling()
  const { flow } = useAccountsStore.getState()
  if (flow === null) return
  setFlow({ provider: flow.provider, step: { step: 'failed', reason }, busy: false, unsent: null })
}

function schedule(delayMs: number = pollDelayMs(failures)): void {
  stopPolling()
  const { flow } = useAccountsStore.getState()
  if (flow === null || sessionId === null || !visible || !isWaiting(flow.step)) return
  pollTimer = setTimeout(() => {
    void poll()
  }, delayMs)
}

/** Put what the home answered on screen, and keep asking if it will change. */
function show(session: AccountSession): void {
  if (useAccountsStore.getState().flow === null) return
  failures = 0
  setFlow({ provider: session.provider, step: session.step, busy: false, unsent: null })
  schedule()
}

async function poll(): Promise<void> {
  pollTimer = null
  const current = api
  const id = sessionId
  if (current === null || id === null) return
  const mine = generation
  asked += 1
  const ask = asked
  const result = await current.read(id)
  if (generation !== mine || asked !== ask) return
  if (result.ok) {
    show(result.session)
    return
  }
  if (!isRetryable(result.problem)) {
    fail(result.problem)
    return
  }
  // Not answered, or busy with this sign-in: ask again, more slowly.
  failures += 1
  if (failures >= POLL_GIVE_UP_AFTER) {
    fail(result.problem)
    return
  }
  schedule()
}

/**
 * After something was sent: the next step, a way to send it again when
 * that may help, or why it stopped (a refusal that no resend can change).
 */
function settle(before: AccountFlow, result: SessionResult): void {
  if (result.ok) {
    show(result.session)
    return
  }
  if (!isRetryable(result.problem)) {
    fail(result.problem)
    return
  }
  setFlow({ ...before, busy: false, unsent: result.problem })
}

/** Use `next` as the home. Returns a function that disconnects it. */
export function connectAccounts(next: AccountsApi): () => void {
  api = next
  void loadProviders()
  return () => {
    if (api !== next) return
    endSession()
    api = null
    useAccountsStore.setState(INITIAL, true)
  }
}

/** Ask the home which apps it offers. Keeps the last answer when it cannot be asked. */
export async function loadProviders(): Promise<void> {
  const current = api
  if (current === null) return
  const providers = await current.providers()
  if (api !== current || providers === null) return
  useAccountsStore.setState({ providers })
}

/** Open the sign-in screen for one app. */
export async function openFlow(provider: AccountProviderInfo): Promise<void> {
  const current = api
  if (current === null) return
  endSession()
  const mine = generation
  setFlow({ provider, step: { step: 'starting' }, busy: false, unsent: null })
  const result = await current.start(provider.id)
  if (generation !== mine || api !== current) {
    // The person left meanwhile: do not leave a sign-in open behind them.
    if (result.ok) void current.cancel(result.session.id)
    return
  }
  if (!result.ok) {
    fail(result.problem)
    // The list on screen offered an app this home no longer has.
    if (result.problem === 'not_offered') void loadProviders()
    return
  }
  sessionId = result.session.id
  show(result.session)
}

/** Leave the sign-in screen at any point: the home drops the sign-in. */
export function closeFlow(): void {
  endSession()
  setFlow(null)
}

/**
 * The page is going away (a reload, the app's view closing): the home
 * drops the sign-in on screen, by a request that outlives the page.
 */
export function leaveAccountsForGood(): void {
  endSession(true)
  setFlow(null)
}

/** "Try again": a fresh sign-in with the same app. */
export async function retryFlow(): Promise<void> {
  const { flow } = useAccountsStore.getState()
  if (flow === null) return
  await openFlow(flow.provider)
}

/** "Continue": send what the person typed, trimmed and otherwise untouched. */
export async function submitAnswer(value: string): Promise<void> {
  const { flow } = useAccountsStore.getState()
  const current = api
  const id = sessionId
  if (current === null || id === null || flow?.step.step !== 'ask' || flow.busy) return
  const cleaned = cleanAnswer(value)
  if (cleaned === '') return
  const mine = generation
  setFlow({ ...flow, busy: true, unsent: null })
  const result = await current.answer(id, { value: cleaned })
  if (generation !== mine) return
  settle(flow, result)
}

/** "Go on without it": the question is left unanswered, as it offers. */
export async function skipAnswer(): Promise<void> {
  const { flow } = useAccountsStore.getState()
  const current = api
  const id = sessionId
  if (current === null || id === null || flow?.step.step !== 'ask' || flow.step.input.skip === undefined || flow.busy) {
    return
  }
  const mine = generation
  setFlow({ ...flow, busy: true, unsent: null })
  const result = await current.skip(id)
  if (generation !== mine) return
  settle(flow, result)
}

/** "Add N things": the chosen ones become part of the home. */
export async function addThings(things: readonly string[]): Promise<void> {
  const { flow } = useAccountsStore.getState()
  const current = api
  const id = sessionId
  if (current === null || id === null || flow?.step.step !== 'review' || flow.busy || things.length === 0) return
  const mine = generation
  setFlow({ ...flow, busy: true, unsent: null })
  const result = await current.add(id, { things: [...things] })
  if (generation !== mine) return
  settle(flow, result)
}

/**
 * Whether the screen can be seen. While it cannot (hidden tab, sleeping
 * panel) the home is not asked; it is asked at once when it can again.
 */
export function setFlowVisible(next: boolean): void {
  if (visible === next) return
  visible = next
  if (!next) {
    stopPolling()
    return
  }
  failures = 0
  schedule(0)
}
