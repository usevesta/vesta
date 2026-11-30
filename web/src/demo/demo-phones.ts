/**
 * "Phones" for the sample home: everything lives in this browser tab. A
 * phone "joins" a few seconds after a code is shown, so the whole "Add a
 * phone" screen can be tried without a home or a phone.
 */
import i18n from 'i18next'

import type { OpenPairing, PairingStatus, PairingWindow, Phone, QrMatrix, SetPin, UseAway } from '@/api/generated'
import type {
  OpenPairingResult,
  PhonesApi,
  PhonesEvent,
  PinRefusal,
  RemoveResult,
  RenameResult,
  SetPinResult,
  UseAwayResult,
} from '@/phones/api'
import { PIN_MAX_DIGITS, PIN_MIN_DIGITS } from '@/phones/logic'
import { connectInvitations } from '@/phones/invitations-store'
import { connectPhones } from '@/phones/phones-store'

/**
 * Two real codes, made once with a standard encoder. They only say
 * `https://example.com/vesta/demo-a` and `…/demo-b`: scanning them is
 * harmless and joins nothing.
 */
const ROWS_A = [
  '11111110010010011011101111111',
  '10000010111110000100101000001',
  '10111010111000110011101011101',
  '10111010010001010100001011101',
  '10111010000010010101001011101',
  '10000010010111000011001000001',
  '11111110101010101010101111111',
  '00000000000110111110100000000',
  '01110110001010100110000000110',
  '01001100010100010111101111101',
  '10001010110011101110001001010',
  '00110001110011001010100100001',
  '01000010110011001101110100111',
  '11100000100010110011001101101',
  '11101111110110011011101111011',
  '10010000100001110000101011001',
  '01010010001011100010110111000',
  '00000000101000101000010100100',
  '10011011110111011010101001000',
  '00100000101010000100111000100',
  '01111011100010001111111111101',
  '00000000100000100110100011011',
  '11111110010011101011101010110',
  '10000010111110100010100010000',
  '10111010011100110110111111101',
  '10111010110111011001000011001',
  '10111010110011000010100100101',
  '10000010100100011010100011010',
  '11111110001101110011100101010',
]
const ROWS_B = [
  '11111110010010110011101111111',
  '10000010111100011100101000001',
  '10111010111010110011101011101',
  '10111010010101010100001011101',
  '10111010010011010101001011101',
  '10000010011111100011001000001',
  '11111110101010101010101111111',
  '00000000000111011110100000000',
  '01110110011010000110000000110',
  '00101000011010000111101111101',
  '10011010010111110110001001010',
  '00010001010011010010100100001',
  '01000010110011011101110100111',
  '11100000100011110011001101101',
  '00101011100110111011101111011',
  '10011000101001110000101011001',
  '11011110001001000010110111000',
  '00010001000000001000010100100',
  '10111011110011010010101001000',
  '00110000101110010100111000100',
  '01011011100010001111111111101',
  '00000000110001100110100011011',
  '11111110011010001011101010110',
  '10000010100110000010100010000',
  '10111010001101110110111111101',
  '10111010111001011001000011001',
  '10111010110011000010100100101',
  '10000010100010011010100011010',
  '11111110001101110011100101010',
]

function matrix(rows: readonly string[]): QrMatrix {
  return { size: rows.length, modules: rows.join('') }
}

export const DEMO_CODES: readonly QrMatrix[] = [matrix(ROWS_A), matrix(ROWS_B)]

export interface DemoPhonesOptions {
  /** A phone "scans the code" this long after it is shown. */
  joinAfterMs?: number
  rotateEveryMs?: number
  closeAfterMs?: number
  /** Wrong PINs before the pad locks, and for how long. */
  maxWrongPins?: number
  lockMs?: number
  now?: () => number
  /** The phones the sample home starts with. */
  phones?: Phone[]
}

function ago(now: number, ms: number): string {
  return new Date(now - ms).toISOString()
}

const MINUTE = 60_000
const DAY = 24 * 60 * MINUTE

function samplePhones(now: number): Phone[] {
  return [
    {
      id: 'demo-phone-1',
      name: i18n.t('phones.demo.owner'),
      role: 'admin',
      added_at: ago(now, 40 * DAY),
      last_seen_at: ago(now, 0),
      connected: true,
    },
    {
      id: 'demo-phone-2',
      name: i18n.t('phones.demo.tablet'),
      role: 'member',
      added_at: ago(now, 12 * DAY),
      last_seen_at: ago(now, 26 * 60 * MINUTE),
      connected: false,
    },
    {
      id: 'demo-phone-3',
      name: i18n.t('phones.demo.guest'),
      role: 'guest',
      added_at: ago(now, 3 * 60 * MINUTE),
      expires_at: new Date(now + 2 * DAY).toISOString(),
      last_seen_at: ago(now, 25 * MINUTE),
      connected: false,
    },
  ]
}

export function createDemoPhonesApi(options: DemoPhonesOptions = {}): PhonesApi {
  const {
    joinAfterMs = 7_000,
    rotateEveryMs = 30_000,
    closeAfterMs = 10 * MINUTE,
    maxWrongPins = 3,
    lockMs = 30_000,
    now = Date.now,
  } = options
  let phones: Phone[] = options.phones ?? samplePhones(now())
  let pin: string | null = null
  // As a new home: on, doors from away too.
  let away: UseAway = { offered: true, on: true, doors_only_at_home: false }
  let wrongPins = 0
  let lockedUntil = 0
  let joined = 0
  let open: { request: OpenPairing; openedAt: number; closesAt: number } | null = null
  let joinTimer: ReturnType<typeof setTimeout> | null = null
  const listeners = new Set<(event: PhonesEvent) => void>()

  const emit = (event: PhonesEvent) => {
    for (const listener of [...listeners]) listener(event)
  }

  const close = () => {
    if (joinTimer !== null) clearTimeout(joinTimer)
    joinTimer = null
    open = null
  }

  const currentWindow = (): PairingWindow | undefined => {
    if (open === null) return undefined
    if (now() >= open.closesAt) {
      close()
      return undefined
    }
    const rotation = Math.floor((now() - open.openedAt) / rotateEveryMs)
    const { role, guest_until: guestUntil } = open.request
    return {
      role,
      qr: DEMO_CODES[rotation % DEMO_CODES.length] ?? matrix(ROWS_A),
      rotates_at: new Date(open.openedAt + (rotation + 1) * rotateEveryMs).toISOString(),
      closes_at: new Date(open.closesAt).toISOString(),
      ...(guestUntil === undefined ? {} : { guest_until: guestUntil }),
    }
  }

  const status = (): PairingStatus => {
    const window = currentWindow()
    return {
      available: true,
      pin_set: pin !== null,
      pin_unknown: false,
      ...(window === undefined ? {} : { window }),
      ...(lockedUntil > now() ? { pin_retry_at: new Date(lockedUntil).toISOString() } : {}),
    }
  }

  /** null: the PIN is right. */
  const checkPin = (given: string | undefined): 'pin_wrong' | 'pin_locked' | null => {
    if (lockedUntil > now()) return 'pin_locked'
    if (given === pin) {
      wrongPins = 0
      return null
    }
    wrongPins += 1
    if (wrongPins < maxWrongPins) return 'pin_wrong'
    wrongPins = 0
    lockedUntil = now() + lockMs
    return 'pin_locked'
  }

  const lockedUntilIso = () => new Date(lockedUntil).toISOString()

  /** null: anyone may change `phone` with `given` (a guest, or the right PIN). */
  const pinFor = (phone: Phone, given: string | undefined): { problem: PinRefusal; retryAt?: string } | null => {
    if (phone.role === 'guest') return null
    if (pin === null) return { problem: 'pin_not_set' }
    if (given === undefined) return { problem: 'pin_required' }
    const problem = checkPin(given)
    if (problem === 'pin_locked') return { problem, retryAt: lockedUntilIso() }
    return problem === null ? null : { problem }
  }

  const join = () => {
    joinTimer = null
    if (open === null) return
    joined += 1
    const { role, guest_until: guestUntil } = open.request
    const phone: Phone = {
      id: `demo-joined-${String(joined)}`,
      // Phones introduce themselves like this; the panel asks whose it is.
      name: 'iPhone',
      role,
      added_at: new Date(now()).toISOString(),
      last_seen_at: new Date(now()).toISOString(),
      connected: true,
      ...(guestUntil === undefined ? {} : { expires_at: guestUntil }),
    }
    phones = [...phones, phone]
    emit({ type: 'phones_changed', added: phone })
  }

  return {
    list: () => Promise.resolve([...phones]),

    rename(id, name, given): Promise<RenameResult> {
      const phone = phones.find((other) => other.id === id)
      if (phone === undefined) return Promise.resolve({ ok: false, problem: 'failed' })
      if (name.trim() === '') return Promise.resolve({ ok: false, problem: 'invalid_name' })
      const refused = pinFor(phone, given)
      if (refused !== null) return Promise.resolve({ ok: false, ...refused })
      const renamed = { ...phone, name: name.trim() }
      phones = phones.map((other) => (other.id === id ? renamed : other))
      return Promise.resolve({ ok: true, phone: renamed })
    },

    remove(id, given): Promise<RemoveResult> {
      const phone = phones.find((other) => other.id === id)
      if (phone === undefined) return Promise.resolve({ ok: true })
      const refused = pinFor(phone, given)
      if (refused !== null) return Promise.resolve({ ok: false, ...refused })
      phones = phones.filter((other) => other.id !== id)
      return Promise.resolve({ ok: true })
    },

    pairingStatus: () => Promise.resolve(status()),

    openPairing(request): Promise<OpenPairingResult> {
      if (request.role === 'guest') {
        const until = request.guest_until === undefined ? Number.NaN : new Date(request.guest_until).getTime()
        if (!(until > now())) return Promise.resolve({ ok: false, problem: 'failed' })
      } else {
        if (pin === null) return Promise.resolve({ ok: false, problem: 'pin_not_set' })
        if (request.pin === undefined) return Promise.resolve({ ok: false, problem: 'pin_required' })
        const problem = checkPin(request.pin)
        if (problem === 'pin_locked') return Promise.resolve({ ok: false, problem, retryAt: lockedUntilIso() })
        if (problem !== null) return Promise.resolve({ ok: false, problem })
      }
      close()
      // The PIN is checked, never kept with the open code.
      const kept: OpenPairing = {
        role: request.role,
        ...(request.guest_until === undefined ? {} : { guest_until: request.guest_until }),
      }
      open = { request: kept, openedAt: now(), closesAt: now() + closeAfterMs }
      joinTimer = setTimeout(join, joinAfterMs)
      return Promise.resolve({ ok: true, status: status() })
    },

    closePairing() {
      close()
      return Promise.resolve()
    },

    setPin(request: SetPin): Promise<SetPinResult> {
      const digits = new RegExp(`^[0-9]{${String(PIN_MIN_DIGITS)},${String(PIN_MAX_DIGITS)}}$`)
      if (!digits.test(request.new)) return Promise.resolve({ ok: false, problem: 'pin_invalid' })
      const first = pin === null
      if (!first) {
        const problem = checkPin(request.current)
        if (problem === 'pin_locked') return Promise.resolve({ ok: false, problem, retryAt: lockedUntilIso() })
        if (problem !== null) return Promise.resolve({ ok: false, problem })
      }
      pin = request.new
      // Like the real home: every admin hears about it.
      emit({ type: 'pairing_alert', kind: first ? 'pin_chosen' : 'pin_changed' })
      return Promise.resolve({ ok: true })
    },

    away: () => Promise.resolve(away),

    changeAway(change): Promise<UseAwayResult> {
      if (pin === null) return Promise.resolve({ ok: false, problem: 'pin_not_set' })
      if (change.pin === undefined) return Promise.resolve({ ok: false, problem: 'pin_required' })
      const problem = checkPin(change.pin)
      if (problem === 'pin_locked') return Promise.resolve({ ok: false, problem, retryAt: lockedUntilIso() })
      if (problem !== null) return Promise.resolve({ ok: false, problem })
      away = {
        ...away,
        on: change.on ?? away.on,
        doors_only_at_home: change.doors_only_at_home ?? away.doors_only_at_home,
      }
      return Promise.resolve({ ok: true, away })
    },

    // The sample home does not offer invitations: there is nobody away to invite.
    invitations: () => Promise.resolve({ offered: false }),
    invite: () => Promise.resolve({ ok: false, problem: 'invitations_off' }),
    cancelInvitation: () => Promise.resolve(true),
    letIn: () => Promise.resolve({ ok: false, problem: 'unknown_invitation' }),
    refuseInvitation: () => Promise.resolve('gone' as const),
    notices: () => Promise.resolve([]),
    seeNotices: () => Promise.resolve(true),

    subscribe(listener) {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
  }
}

/** Use the sample home for the "Phones" settings. Returns a stop function. */
export function startDemoPhones(): () => void {
  const home = createDemoPhonesApi()
  const stop = connectPhones(home)
  const stopInvitations = connectInvitations(home)
  return () => {
    stopInvitations()
    stop()
  }
}
