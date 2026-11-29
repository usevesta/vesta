/**
 * "Connect an app" against the real home: plain REST. The home sends a
 * fresh snapshot over the app's one connection once things were added, so
 * there is nothing to listen for here.
 */
import type { AccountAnswer, AccountChoice } from '@/api/generated'
import { API_BASE_PATH, type RequestOptions } from '@/api/http'
import type { AccountsApi, SessionResult } from '@/accounts/api'
import { connectAccounts } from '@/accounts/accounts-store'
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

export function createLiveAccountsApi(options: Options = {}): AccountsApi {
  const request = async (method: string, path: string, body?: unknown): Promise<Response | null> => {
    const fetchImpl = options.fetch ?? fetch
    try {
      return await fetchImpl(`${options.baseUrl ?? ''}${API_BASE_PATH}${path}`, {
        method,
        // A connection that stalls (Wi-Fi to mobile data) must end as "the
        // home did not answer", not as a spinner that never stops.
        signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
        headers: { Accept: 'application/json', ...(body === undefined ? {} : { 'Content-Type': 'application/json' }) },
        ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      })
    } catch {
      return null
    }
  }

  const session = async (method: string, path: string, body?: unknown): Promise<SessionResult> => {
    const response = await request(method, path, body)
    if (response === null) return { ok: false, problem: 'unreachable' }
    if (response.status === 404) return { ok: false, problem: 'gone' }
    if (response.status === 403) return { ok: false, problem: 'not_allowed' }
    if (!response.ok) return { ok: false, problem: 'unreachable' }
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
      return session('POST', `/accounts/${encodeURIComponent(providerId)}/sessions`)
    },

    read(sessionId) {
      return session('GET', sessionPath(sessionId))
    },

    answer(sessionId, answer: AccountAnswer) {
      return session('POST', sessionPath(sessionId, '/answer'), answer)
    },

    add(sessionId, choice: AccountChoice) {
      return session('POST', sessionPath(sessionId, '/add'), choice)
    },

    async cancel(sessionId) {
      await request('DELETE', sessionPath(sessionId))
    },
  }
}

/** Use the real home for "Connect an app". Returns a stop function. */
export function startLiveAccounts(): () => void {
  return connectAccounts(createLiveAccountsApi())
}
