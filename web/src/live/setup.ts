/**
 * The first run against the real home: `GET`/`PATCH /api/v1/home`. The
 * home sends every screen a fresh snapshot when it is renamed or set up
 * (and on every connection), so the first run asks again then: another
 * screen finishing it is noticed.
 */
import type { HomeUpdate, ServerMessage } from '@/api/generated'
import { API_BASE_PATH, type RequestOptions } from '@/api/http'
import { decodeHomeInfo } from '@/api/protocol'
import { liveClient } from '@/live/live'
import type { HomeApi, HomeProblem, HomeResult } from '@/setup/api'
import { connectSetup } from '@/setup/setup-store'

/** Where the home's messages come from: the app's one connection. */
export interface SetupEventSource {
  onMessage: (listener: (message: ServerMessage) => void) => () => void
}

type Options = Omit<RequestOptions, 'signal'>

/** How long the home gets to answer one request. */
const REQUEST_TIMEOUT_MS = 15_000

async function json(response: Response): Promise<unknown> {
  try {
    return await response.json()
  } catch {
    return null
  }
}

async function problemOf(response: Response): Promise<HomeProblem> {
  const body = await json(response)
  const code = typeof body === 'object' && body !== null && 'error' in body ? body.error : null
  if (code === 'invalid_name' || code === 'pin_not_set' || code === 'not_allowed') return code
  return 'failed'
}

export function createLiveHomeApi(source: SetupEventSource, options: Options = {}): HomeApi {
  const request = async (method: string, body?: HomeUpdate): Promise<Response | null> => {
    const fetchImpl = options.fetch ?? fetch
    try {
      return await fetchImpl(`${options.baseUrl ?? ''}${API_BASE_PATH}/home`, {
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

  return {
    async read() {
      const response = await request('GET')
      if (response === null) return null
      // A home from before the first run existed: it was set up by hand.
      if (response.status === 404) return { set_up: true }
      if (!response.ok) return null
      return decodeHomeInfo(await json(response))
    },

    async update(update): Promise<HomeResult> {
      const response = await request('PATCH', update)
      if (response === null) return { ok: false, problem: 'failed' }
      if (!response.ok) return { ok: false, problem: await problemOf(response) }
      const home = decodeHomeInfo(await json(response))
      return home === null ? { ok: false, problem: 'failed' } : { ok: true, home }
    },

    subscribe(listener) {
      return source.onMessage((message) => {
        if (message.type === 'snapshot') listener()
      })
    },
  }
}

/** Use the real home for the first run. Returns a stop function. */
export function startLiveSetup(): () => void {
  return connectSetup(createLiveHomeApi(liveClient()))
}
