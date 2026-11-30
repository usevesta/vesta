/**
 * The parts of "Add a phone" that are plain logic: entering a PIN, how
 * long a guest stays, how to say when a phone was last seen, and turning
 * the home's code into something to draw. No React, no clock of its own.
 */
import type { Phone, QrMatrix } from '@/api/generated'

// --- Settings PIN ---------------------------------------------------------

export const PIN_MIN_DIGITS = 4
export const PIN_MAX_DIGITS = 8

export interface PinEntry {
  /** `enter`: type the PIN once. `choose`: type a new one twice. */
  readonly mode: 'enter' | 'choose'
  /** `choose` only: the second time. */
  readonly repeating: boolean
  readonly digits: string
  /** `choose` only: what was typed the first time. */
  readonly first: string | null
  /** The two tries of `choose` were different: start again. */
  readonly mismatch: boolean
}

export type PinAction =
  | { readonly type: 'digit'; readonly digit: string }
  | { readonly type: 'backspace' }
  | { readonly type: 'submit' }
  | { readonly type: 'clear' }

export interface PinStep {
  readonly entry: PinEntry
  /** The PIN to send to the home, once the person is done typing. */
  readonly pin: string | null
}

export function newPinEntry(mode: PinEntry['mode']): PinEntry {
  return { mode, repeating: false, digits: '', first: null, mismatch: false }
}

/** Enough digits to press OK. */
export function pinComplete(entry: PinEntry): boolean {
  return entry.digits.length >= PIN_MIN_DIGITS && entry.digits.length <= PIN_MAX_DIGITS
}

export function pinStep(entry: PinEntry, action: PinAction): PinStep {
  switch (action.type) {
    case 'digit': {
      if (!/^[0-9]$/.test(action.digit) || entry.digits.length >= PIN_MAX_DIGITS) return { entry, pin: null }
      return { entry: { ...entry, digits: entry.digits + action.digit, mismatch: false }, pin: null }
    }
    case 'backspace':
      return { entry: { ...entry, digits: entry.digits.slice(0, -1) }, pin: null }
    case 'clear':
      return { entry: newPinEntry(entry.mode), pin: null }
    case 'submit': {
      if (!pinComplete(entry)) return { entry, pin: null }
      if (entry.mode === 'enter') return { entry: { ...entry, digits: '' }, pin: entry.digits }
      if (!entry.repeating) {
        return { entry: { ...entry, repeating: true, first: entry.digits, digits: '' }, pin: null }
      }
      if (entry.digits !== entry.first) return { entry: { ...newPinEntry('choose'), mismatch: true }, pin: null }
      return { entry: newPinEntry('choose'), pin: entry.digits }
    }
  }
}

// --- How long a guest stays -----------------------------------------------

export const GUEST_STAYS = ['tonight', 'tomorrow', 'week'] as const
export type GuestStay = (typeof GUEST_STAYS)[number]

function atTime(day: Date, addDays: number, hours: number, minutes: number): Date {
  return new Date(day.getFullYear(), day.getMonth(), day.getDate() + addDays, hours, minutes, 0, 0)
}

/**
 * When a guest's access ends, in the panel's local time. Always at least
 * an hour away: late at night "tonight" runs until the morning.
 */
export function guestUntil(stay: GuestStay, now: Date): Date {
  switch (stay) {
    case 'tonight': {
      const hour = now.getHours()
      if (hour < 5) return atTime(now, 0, 6, 0)
      if (hour >= 23) return atTime(now, 1, 6, 0)
      return atTime(now, 0, 23, 59)
    }
    case 'tomorrow':
      return atTime(now, 1, 23, 59)
    case 'week':
      return atTime(now, 7, 23, 59)
  }
}

// --- What a phone may do, and when it was last seen ------------------------

/** Longest name a phone can be given. */
export const MAX_PHONE_NAME_CHARS = 40

/** Translation key (under `phones.role`) for what a phone may do. */
export type RoleWording =
  | { readonly key: 'admin' | 'member' | 'guest' | 'guestEnded' }
  | { readonly key: 'guestUntil'; readonly until: Date }

export function roleWording(phone: Pick<Phone, 'role' | 'expires_at'>, now: Date): RoleWording {
  if (phone.role !== 'guest') return { key: phone.role }
  if (phone.expires_at === undefined) return { key: 'guest' }
  const until = new Date(phone.expires_at)
  if (Number.isNaN(until.getTime())) return { key: 'guest' }
  return until.getTime() <= now.getTime() ? { key: 'guestEnded' } : { key: 'guestUntil', until }
}

/** Translation key (under `phones.seen`) for when a phone was last around. */
export type SeenWording =
  | { readonly key: 'now' | 'never' | 'justNow' | 'yesterday' }
  | { readonly key: 'minutes' | 'hours' | 'days'; readonly count: number }
  | { readonly key: 'date'; readonly date: Date }

const MINUTE_MS = 60_000
const HOUR_MS = 60 * MINUTE_MS
const DAY_MS = 24 * HOUR_MS

function startOfDay(date: Date): number {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime()
}

export function seenWording(phone: Pick<Phone, 'connected' | 'last_seen_at'>, now: Date): SeenWording {
  if (phone.connected) return { key: 'now' }
  if (phone.last_seen_at === undefined) return { key: 'never' }
  const seen = new Date(phone.last_seen_at)
  if (Number.isNaN(seen.getTime())) return { key: 'never' }
  // A clock that is a little off must not say "in the future".
  const ago = Math.max(0, now.getTime() - seen.getTime())
  if (ago < 2 * MINUTE_MS) return { key: 'justNow' }
  if (ago < HOUR_MS) return { key: 'minutes', count: Math.floor(ago / MINUTE_MS) }
  const days = Math.round((startOfDay(now) - startOfDay(seen)) / DAY_MS)
  if (days === 0 || ago < 6 * HOUR_MS) return { key: 'hours', count: Math.floor(ago / HOUR_MS) }
  if (days === 1) return { key: 'yesterday' }
  if (days < 30) return { key: 'days', count: days }
  return { key: 'date', date: seen }
}

/** Whole minutes left (rounded up) until `iso`; 0 once it has passed or cannot be read. */
export function minutesUntil(iso: string, now: Date): number {
  const at = new Date(iso).getTime()
  if (Number.isNaN(at)) return 0
  return Math.max(0, Math.ceil((at - now.getTime()) / MINUTE_MS))
}

/** Whole seconds left (rounded up) until `iso`; 0 once it has passed or cannot be read. */
export function secondsUntil(iso: string, now: Date): number {
  const at = new Date(iso).getTime()
  if (Number.isNaN(at)) return 0
  return Math.max(0, Math.ceil((at - now.getTime()) / 1_000))
}

/**
 * How long to wait before asking the home for the next code. Follows
 * `rotatesAt`, but never hammers the home and never waits longer than a
 * code stays valid, even when this screen's clock is wrong.
 */
export function rotationDelayMs(rotatesAt: string, now: Date): number {
  const at = new Date(rotatesAt).getTime()
  const wait = Number.isNaN(at) ? ROTATION_MAX_WAIT_MS : at - now.getTime() + ROTATION_SLACK_MS
  return Math.min(ROTATION_MAX_WAIT_MS, Math.max(ROTATION_MIN_WAIT_MS, wait))
}

const ROTATION_SLACK_MS = 300
export const ROTATION_MIN_WAIT_MS = 2_000
export const ROTATION_MAX_WAIT_MS = 35_000

// --- Drawing the code ------------------------------------------------------

/** Light margin every scanner expects around a code, in modules. */
export const QR_QUIET_ZONE = 4

export interface QrDrawing {
  /** Side of the square to draw in, in modules, quiet zone included. */
  readonly side: number
  /** SVG path of every dark module (runs in a row are merged). */
  readonly path: string
}

/** null when the matrix is not a well-formed square of `1`/`0`. */
export function qrDrawing(matrix: QrMatrix, quietZone: number = QR_QUIET_ZONE): QrDrawing | null {
  const { size, modules } = matrix
  if (!Number.isInteger(size) || size <= 0 || modules.length !== size * size || !/^[01]+$/.test(modules)) return null
  const parts: string[] = []
  for (let row = 0; row < size; row += 1) {
    let column = 0
    while (column < size) {
      if (modules[row * size + column] !== '1') {
        column += 1
        continue
      }
      let end = column
      while (end < size && modules[row * size + end] === '1') end += 1
      parts.push(`M${String(column + quietZone)} ${String(row + quietZone)}h${String(end - column)}v1h-${String(end - column)}z`)
      column = end
    }
  }
  return { side: size + 2 * quietZone, path: parts.join('') }
}

// --- Invitations ------------------------------------------------------------

/** The phones `phone` invited or let in: "Remove them too?" covers both. */
export function invitedThrough(phone: Phone, phones: readonly Phone[]): Phone[] {
  const through = (by: Phone['invited_by']) => by?.by === 'phone' && by.id === phone.id
  return phones.filter((other) => other.id !== phone.id && (through(other.invited_by) || through(other.let_in_by)))
}
