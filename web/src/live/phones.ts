/**
 * "Phones" against the real home: REST for everything the panel asks for,
 * and the two WebSocket messages the home sends to the people at the panel
 * (`phones_changed`, `pairing_alert`).
 */
import type {
  LetInRequest,
  MakeInvitation,
  OpenPairing,
  RemovePhone,
  SeenNotices,
  ServerMessage,
  SetPin,
  UseAway,
  UseAwayChange,
} from '@/api/generated'
import { API_BASE_PATH, type RequestOptions } from '@/api/http'
import {
  decodeInvitationMade,
  decodeInvitations,
  decodeLetInResult,
  decodeNotices,
  decodePairingStatus,
  decodePhone,
  decodePhoneList,
} from '@/api/protocol'
import { liveClient } from '@/live/live'
import {
  isPinRefusal,
  type ChangePhoneProblem,
  type InviteProblem,
  type InviteResult,
  type LetInAnswer,
  type LetInProblem,
  type OpenPairingProblem,
  type RefuseResult,
  type OpenPairingResult,
  type PhonesApi,
  type RemoveResult,
  type RenameResult,
  type SetPinProblem,
  type SetPinResult,
  type UseAwayProblem,
  type UseAwayResult,
} from '@/phones/api'
import { connectInvitations } from '@/phones/invitations-store'
import { connectPhones, leavePhonesForGood } from '@/phones/phones-store'

/** Where the home's messages come from: the app's one connection. */
export interface PhonesEventSource {
  onMessage: (listener: (message: ServerMessage) => void) => () => void
}

type Options = Omit<RequestOptions, 'signal'>

const SET_PIN_PROBLEMS: readonly SetPinProblem[] = ['pin_wrong', 'pin_invalid', 'pin_locked', 'pin_unknown']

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

/**
 * When to try again after `429 pin_locked`, from the home's `Retry-After`
 * (seconds), on this screen's own clock: the two clocks never have to
 * agree. Undefined when the home did not say.
 */
export function retryAt(response: Response, now: () => number): string | undefined {
  const header = response.headers.get('Retry-After')
  if (header === null || !/^\d{1,6}$/.test(header.trim())) return undefined
  return new Date(now() + Number(header.trim()) * 1_000).toISOString()
}

/** A refusal, with when to try again if the PIN is locked. */
async function refused<Problem extends string>(
  response: Response,
  known: (code: string) => code is Problem,
  now: () => number,
): Promise<{ ok: false; problem: Problem | 'failed'; retryAt?: string }> {
  const code = await errorCode(response)
  const problem = code !== null && known(code) ? code : 'failed'
  const at = problem === 'pin_locked' ? retryAt(response, now) : undefined
  return { ok: false, problem, ...(at === undefined ? {} : { retryAt: at }) }
}

const isOpenProblem = (code: string): code is OpenPairingProblem => code === 'unavailable' || isPinRefusal(code)
const isAwayProblem = (code: string): code is UseAwayProblem =>
  code === 'away_not_offered' || code === 'at_home_only' || isPinRefusal(code)

/** The home's answer about away from home, read strictly. */
export function decodeUseAway(value: unknown): UseAway | null {
  if (typeof value !== 'object' || value === null) return null
  const { offered, on, doors_only_at_home: doorsOnlyAtHome } = value as Record<string, unknown>
  if (typeof offered !== 'boolean' || typeof on !== 'boolean' || typeof doorsOnlyAtHome !== 'boolean') return null
  return { offered, on, doors_only_at_home: doorsOnlyAtHome }
}
const isSetPinProblem = (code: string): code is SetPinProblem => (SET_PIN_PROBLEMS as readonly string[]).includes(code)
const INVITE_PROBLEMS: readonly string[] = [
  'invalid_name',
  'invalid_grant',
  'too_many_invitations',
  'invitations_unavailable',
  'guests_at_home_only',
  'invitations_off',
]
const isInviteProblem = (code: string): code is InviteProblem => INVITE_PROBLEMS.includes(code) || isPinRefusal(code)
const LET_IN_PROBLEMS: readonly string[] = [
  'number_invalid',
  'not_answered',
  'invitation_decided',
  'invitation_ended',
  'unknown_invitation',
]
const isLetInProblem = (code: string): code is LetInProblem => LET_IN_PROBLEMS.includes(code) || isPinRefusal(code)
const isChangeProblem = (code: string): code is ChangePhoneProblem => code === 'invalid_name' || isPinRefusal(code)

/** How long the home gets to answer one request. */
const REQUEST_TIMEOUT_MS = 15_000

export function createLivePhonesApi(source: PhonesEventSource, options: Options & { now?: () => number } = {}): PhonesApi {
  const now = options.now ?? Date.now
  const request = async (method: string, path: string, body?: unknown, keepalive = false): Promise<Response | null> => {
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

  return {
    async list() {
      const response = await request('GET', '/phones')
      if (response?.ok !== true) return null
      return decodePhoneList(await json(response))?.phones ?? null
    },

    async rename(id, name, pin): Promise<RenameResult> {
      // The PIN travels in the body, never in the address.
      const response = await request('PATCH', `/phones/${encodeURIComponent(id)}`, { name, ...(pin === undefined ? {} : { pin }) })
      if (response === null) return { ok: false, problem: 'failed' }
      if (!response.ok) return refused(response, isChangeProblem, now)
      const phone = decodePhone(await json(response))
      return phone === null ? { ok: false, problem: 'failed' } : { ok: true, phone }
    },

    async remove(id, pin, invitedToo): Promise<RemoveResult> {
      const fields: RemovePhone = {
        ...(pin === undefined ? {} : { pin }),
        ...(invitedToo === true ? { invited_too: true } : {}),
      }
      const body: RemovePhone | undefined = Object.keys(fields).length === 0 ? undefined : fields
      const response = await request('DELETE', `/phones/${encodeURIComponent(id)}`, body)
      if (response === null) return { ok: false, problem: 'failed' }
      // Already gone is as good as removed.
      if (response.ok || response.status === 404) return { ok: true }
      return refused(response, isChangeProblem, now)
    },

    async pairingStatus() {
      const response = await request('GET', '/pairing')
      if (response === null) return null
      // A home that cannot add phones (older, or started without the link).
      if (response.status === 404 || response.status === 503) return { available: false, pin_set: false, pin_unknown: false }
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
      return refused(response, isOpenProblem, now)
    },

    async closePairing({ keepalive = false } = {}) {
      await request('DELETE', '/pairing', undefined, keepalive)
    },

    async setPin(pin: SetPin): Promise<SetPinResult> {
      const response = await request('PUT', '/settings-pin', pin)
      if (response === null) return { ok: false, problem: 'failed' }
      if (response.ok) return { ok: true }
      return refused(response, isSetPinProblem, now)
    },

    async away() {
      const response = await request('GET', '/away')
      if (response?.ok !== true) return null
      return decodeUseAway(await json(response))
    },

    async changeAway(change: UseAwayChange): Promise<UseAwayResult> {
      // The PIN travels in the body, never in the address.
      const response = await request('PUT', '/away', change)
      if (response === null) return { ok: false, problem: 'failed' }
      if (!response.ok) return refused(response, isAwayProblem, now)
      const away = decodeUseAway(await json(response))
      return away === null ? { ok: false, problem: 'failed' } : { ok: true, away }
    },

    async invitations() {
      const response = await request('GET', '/invitations')
      if (response === null) return null
      // Off for this home (until the household may use them), or an older home.
      if (response.status === 404) return { offered: false }
      if (!response.ok) return null
      const invitations = decodeInvitations(await json(response))
      return invitations === null ? null : { offered: true, invitations }
    },

    async invite(make: MakeInvitation): Promise<InviteResult> {
      // The PIN travels in the body, never in the address.
      const response = await request('POST', '/invitations', make)
      if (response === null) return { ok: false, problem: 'failed' }
      if (response.ok) {
        const made = decodeInvitationMade(await json(response))
        return made === null ? { ok: false, problem: 'failed' } : { ok: true, made }
      }
      return refused(response, isInviteProblem, now)
    },

    async cancelInvitation(id) {
      const response = await request('DELETE', `/invitations/${encodeURIComponent(id)}`)
      if (response === null) return false
      // Already gone is as good as cancelled.
      if (response.ok || response.status === 404) return true
      // Cancelled at once even when it could not be saved (the home tries again).
      return response.status === 500 && (await errorCode(response)) === 'save_failed'
    },

    async letIn(id, number, pin): Promise<LetInAnswer> {
      const body: LetInRequest = { number, pin }
      const response = await request('POST', `/invitations/${encodeURIComponent(id)}/let-in`, body)
      if (response === null) return { ok: false, problem: 'failed' }
      if (response.ok) {
        const result = decodeLetInResult(await json(response))
        return result === null ? { ok: false, problem: 'failed' } : { ok: true, result }
      }
      return refused(response, isLetInProblem, now)
    },

    async refuseInvitation(id): Promise<RefuseResult> {
      const response = await request('POST', `/invitations/${encodeURIComponent(id)}/refuse`)
      if (response === null) return 'failed'
      if (response.ok) return 'done'
      const code = await errorCode(response)
      // Refused at once even when it could not be saved (the home tries again).
      if (response.status === 500 && code === 'save_failed') return 'done'
      // Let in, refused, cancelled or ended meanwhile: nobody left to refuse.
      if (response.status === 404 || response.status === 409) return 'gone'
      return 'failed'
    },

    async notices() {
      const response = await request('GET', '/notices')
      if (response?.ok !== true) return null
      return decodeNotices(await json(response))
    },

    async seeNotices(ids) {
      const body: SeenNotices = ids === undefined ? {} : { ids: [...ids] }
      const response = await request('POST', '/notices/seen', body)
      return response?.ok === true
    },

    subscribe(listener) {
      return source.onMessage((message) => {
        if (message.type === 'phones_changed') {
          listener({ type: 'phones_changed', ...(message.added === undefined ? {} : { added: message.added }) })
        } else if (message.type === 'snapshot') {
          // Sent first on every connection: anything said while the panel
          // was away from the home was missed.
          listener({ type: 'resync' })
        } else if (message.type === 'pairing_alert') {
          listener({
            type: 'pairing_alert',
            kind: message.kind,
            ...(message.phone === undefined ? {} : { phone: message.phone }),
            ...(message.invitation === undefined ? {} : { invitation: message.invitation }),
          })
        }
      })
    },
  }
}

/**
 * Use the real home for the "Phones" settings. Returns a stop function.
 * When the page goes away (a reload, the app's view closing), the code on
 * screen is closed at the home too, by a request that outlives the page.
 */
export function startLivePhones(page: EventTarget = window): () => void {
  const home = createLivePhonesApi(liveClient())
  const stop = connectPhones(home)
  const stopInvitations = connectInvitations(home)
  page.addEventListener('pagehide', leavePhonesForGood)
  return () => {
    page.removeEventListener('pagehide', leavePhonesForGood)
    stopInvitations()
    stop()
  }
}
