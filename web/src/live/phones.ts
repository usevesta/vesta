/**
 * "Phones" against the real home: REST for everything the panel asks for,
 * and the two WebSocket messages the home sends to the people at the panel
 * (`phones_changed`, `pairing_alert`).
 */
import type { OpenPairing, ServerMessage, SetPin } from '@/api/generated'
import { API_BASE_PATH, type RequestOptions } from '@/api/http'
import { decodePairingStatus, decodePhone, decodePhoneList } from '@/api/protocol'
import { liveClient } from '@/live/live'
import type { OpenPairingProblem, OpenPairingResult, PhonesApi, SetPinProblem, SetPinResult } from '@/phones/api'
import { connectPhones } from '@/phones/phones-store'

/** Where the home's messages come from: the app's one connection. */
export interface PhonesEventSource {
  onMessage: (listener: (message: ServerMessage) => void) => () => void
}

type Options = Omit<RequestOptions, 'signal'>

const OPEN_PROBLEMS: Readonly<Record<string, OpenPairingProblem>> = {
  pin_not_set: 'pin_not_set',
  pin_required: 'pin_required',
  pin_wrong: 'pin_wrong',
  pin_locked: 'pin_locked',
  unavailable: 'unavailable',
}

const SET_PIN_PROBLEMS: Readonly<Record<string, SetPinProblem>> = {
  pin_wrong: 'pin_wrong',
  pin_invalid: 'pin_invalid',
  pin_locked: 'pin_locked',
}

/** The home's error shape: `{ "error": "<code>" }`. */
async function errorCode(response: Response): Promise<string | null> {
  try {
    const body: unknown = await response.json()
    if (typeof body !== 'object' || body === null || !('error' in body)) return null
    return typeof body.error === 'string' ? body.error : null
  } catch {
    return null
  }
}

async function json(response: Response): Promise<unknown> {
  try {
    return await response.json()
  } catch {
    return null
  }
}

/** How long the home gets to answer one request. */
const REQUEST_TIMEOUT_MS = 15_000

export function createLivePhonesApi(source: PhonesEventSource, options: Options = {}): PhonesApi {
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

  /** `pin_locked` says when to try again only through `GET /pairing`. */
  const retryAt = async (): Promise<string | undefined> => {
    const response = await request('GET', '/pairing')
    if (response?.ok !== true) return undefined
    return decodePairingStatus(await json(response))?.pin_retry_at
  }

  return {
    async list() {
      const response = await request('GET', '/phones')
      if (response?.ok !== true) return null
      return decodePhoneList(await json(response))?.phones ?? null
    },

    async rename(id, name) {
      const response = await request('PATCH', `/phones/${encodeURIComponent(id)}`, { name })
      if (response?.ok !== true) return null
      return decodePhone(await json(response))
    },

    async remove(id) {
      const response = await request('DELETE', `/phones/${encodeURIComponent(id)}`)
      // Already gone is as good as removed.
      return response !== null && (response.ok || response.status === 404)
    },

    async pairingStatus() {
      const response = await request('GET', '/pairing')
      if (response === null) return null
      // A home that cannot add phones (older, or started without the link).
      if (response.status === 404 || response.status === 503) return { available: false, pin_set: false }
      if (!response.ok) return null
      return decodePairingStatus(await json(response))
    },

    async openPairing(open: OpenPairing): Promise<OpenPairingResult> {
      const response = await request('POST', '/pairing', open)
      if (response === null) return { ok: false, problem: 'failed' }
      if (response.ok) {
        const status = decodePairingStatus(await json(response))
        return status === null ? { ok: false, problem: 'failed' } : { ok: true, status }
      }
      if (response.status === 404) return { ok: false, problem: 'unavailable' }
      const code = await errorCode(response)
      const problem = (code !== null && Object.hasOwn(OPEN_PROBLEMS, code) ? OPEN_PROBLEMS[code] : undefined) ?? 'failed'
      if (problem !== 'pin_locked') return { ok: false, problem }
      const at = await retryAt()
      return { ok: false, problem, ...(at === undefined ? {} : { retryAt: at }) }
    },

    async closePairing() {
      await request('DELETE', '/pairing')
    },

    async setPin(pin: SetPin): Promise<SetPinResult> {
      const response = await request('PUT', '/settings-pin', pin)
      if (response === null) return { ok: false, problem: 'failed' }
      if (response.ok) return { ok: true }
      const code = await errorCode(response)
      const problem = (code !== null && Object.hasOwn(SET_PIN_PROBLEMS, code) ? SET_PIN_PROBLEMS[code] : undefined) ?? 'failed'
      return { ok: false, problem }
    },

    subscribe(listener) {
      return source.onMessage((message) => {
        if (message.type === 'phones_changed') {
          listener({ type: 'phones_changed', ...(message.added === undefined ? {} : { added: message.added }) })
        } else if (message.type === 'pairing_alert') {
          listener({
            type: 'pairing_alert',
            kind: message.kind,
            ...(message.phone === undefined ? {} : { phone: message.phone }),
          })
        }
      })
    },
  }
}

/** Use the real home for the "Phones" settings. Returns a stop function. */
export function startLivePhones(): () => void {
  return connectPhones(createLivePhonesApi(liveClient()))
}
