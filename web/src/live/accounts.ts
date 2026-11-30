/**
 * "Connect an app" against the real home: plain REST. The home sends a
 * fresh snapshot over the app's one connection once things were added, so
 * there is nothing to listen for here.
 */
import type { AccountAnswer, AccountChoice } from '@/api/generated'
import { API_BASE_PATH, type RequestOptions } from '@/api/http'
import type { AccountsApi, SessionProblem, SessionResult } from '@/accounts/api'
import { connectAccounts, leaveAccountsForGood } from '@/accounts/accounts-store'
import { decodeProviders, decodeSession } from '@/accounts/decode'

type Options = Omit<RequestOptions, 'signal'>

async function json(response: Response): Promise<unknown> {
  try {
    return await response.json()
  } catch {
    return null
  }
}

/** How long the home gets to answer one request. */
const REQUEST_TIMEOUT_MS = 15_000

/**
 * What a refusal of the home means for the screen (`src/accounts/api.ts`):
 * `409 busy` and `503` may pass, a `422` (`invalid_request`,
 * `nothing_chosen`, `unknown_thing`, `nothing_to_skip`) never will, whatever is sent again.
 */
export function problemOf(status: number, notFound: SessionProblem = 'gone'): SessionProblem {
  switch (status) {
    case 404:
      return notFound
    case 403:
      return 'not_allowed'
    case 409:
    case 503:
      return 'busy'
    case 422:
      return 'refused'
    default:
      return 'unreachable'
  }
}

export function createLiveAccountsApi(options: Options = {}): AccountsApi {
  const request = async (
    method: string,
    path: string,
    body?: unknown,
    keepalive = false,
  ): Promise<Response | null> => {
    const fetchImpl = options.fetch ?? fetch
    try {
      return await fetchImpl(`${options.baseUrl ?? ''}${API_BASE_PATH}${path}`, {
        method,
        // A connection that stalls (Wi-Fi to mobile data) must end as "the
        // home did not answer", not as a spinner that never stops.
        signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
        headers: { Accept: 'application/json', ...(body === undefined ? {} : { 'Content-Type': 'application/json' }) },
        ...(body === undefined ? {} : { body: JSON.stringify(body) }),
        ...(keepalive ? { keepalive: true } : {}),
      })
    } catch {
      return null
    }
  }

  const session = async (
    method: string,
    path: string,
    body?: unknown,
    notFound: SessionProblem = 'gone',
  ): Promise<SessionResult> => {
    const response = await request(method, path, body)
    if (response === null) return { ok: false, problem: 'unreachable' }
    if (!response.ok) return { ok: false, problem: problemOf(response.status, notFound) }
    const decoded = decodeSession(await json(response))
    return decoded === null ? { ok: false, problem: 'unreachable' } : { ok: true, session: decoded }
  }

  const sessionPath = (id: string, rest = ''): string => `/account-sessions/${encodeURIComponent(id)}${rest}`

  return {
    async providers() {
      const response = await request('GET', '/accounts')
      if (response === null) return null
      // A home that offers no apps (older, started without them), or a
      // person who may not connect one: nothing to show, and no fuss.
      if (response.status === 404 || response.status === 503 || response.status === 403) return []
      if (!response.ok) return null
      return decodeProviders(await json(response))?.providers ?? null
    },

    start(providerId) {
      // Here a 404 is an app this home does not offer (any more), not a sign-in that went away.
      return session('POST', `/accounts/${encodeURIComponent(providerId)}/sessions`, undefined, 'not_offered')
    },

    read(sessionId) {
      return session('GET', sessionPath(sessionId))
    },

    answer(sessionId, answer: AccountAnswer) {
      return session('POST', sessionPath(sessionId, '/answer'), answer)
    },

    skip(sessionId) {
      return session('POST', sessionPath(sessionId, '/skip'))
    },

    add(sessionId, choice: AccountChoice) {
      return session('POST', sessionPath(sessionId, '/add'), choice)
    },

    async cancel(sessionId, { keepalive = false } = {}) {
      await request('DELETE', sessionPath(sessionId), undefined, keepalive)
    },
  }
}

/**
 * Use the real home for "Connect an app". Returns a stop function. When
 * the page goes away (a reload, the app's view closing), the sign-in on
 * screen is dropped at the home too, by a request that outlives the page.
 */
export function startLiveAccounts(page: EventTarget = window): () => void {
  const stop = connectAccounts(createLiveAccountsApi())
  page.addEventListener('pagehide', leaveAccountsForGood)
  return () => {
    page.removeEventListener('pagehide', leaveAccountsForGood)
    stop()
  }
}
