/**
 * What the "Phones" settings need from a home. Two implementations: the
 * real home (`src/live/phones.ts`) and the sample home
 * (`src/demo/demo-phones.ts`). Nothing here throws: every outcome the
 * screen must explain is a value.
 */
import type {
  OpenPairing,
  PairingAlertKind,
  PairingStatus,
  Phone,
  SetPin,
  UseAway,
  UseAwayChange,
} from '@/api/generated'

/** Why the home did not do something that takes the settings PIN. */
export type PinRefusal =
  /** No settings PIN has been chosen yet. */
  | 'pin_not_set'
  /** A PIN exists and none was sent. */
  | 'pin_required'
  | 'pin_wrong'
  /** Too many wrong PINs: see `retryAt`. */
  | 'pin_locked'
  /** Not 4 to 8 digits. */
  | 'pin_invalid'
  /** The home cannot check its PIN right now: nothing that needs it can be done. */
  | 'pin_unknown'

export const PIN_REFUSALS: readonly PinRefusal[] = [
  'pin_not_set',
  'pin_required',
  'pin_wrong',
  'pin_locked',
  'pin_invalid',
  'pin_unknown',
]

export function isPinRefusal(problem: string): problem is PinRefusal {
  return (PIN_REFUSALS as readonly string[]).includes(problem)
}

/** A refusal, and when to try again (this screen's clock) once the PIN is locked. */
interface Refused<Problem> {
  readonly ok: false
  readonly problem: Problem
  readonly retryAt?: string
}

/** Why a code could not be shown. */
export type OpenPairingProblem =
  | PinRefusal
  /** This home cannot add phones right now. */
  | 'unavailable'
  /** Anything else (the home did not answer, or said something odd). */
  | 'failed'

export type OpenPairingResult = { readonly ok: true; readonly status: PairingStatus } | Refused<OpenPairingProblem>

export type SetPinProblem = 'pin_wrong' | 'pin_invalid' | 'pin_locked' | 'pin_unknown' | 'failed'

export type SetPinResult = { readonly ok: true } | Refused<SetPinProblem>

/** Why a phone could not be renamed or removed. */
export type ChangePhoneProblem = PinRefusal | 'invalid_name' | 'failed'

export type RenameResult = { readonly ok: true; readonly phone: Phone } | Refused<ChangePhoneProblem>

export type RemoveResult = { readonly ok: true } | Refused<ChangePhoneProblem>

/** Why "Use it away from home" or "Open doors only at home" could not be changed. */
export type UseAwayProblem =
  | PinRefusal
  /** This build offers no relay: there is nothing to switch on. */
  | 'away_not_offered'
  /**
   * From away, a phone can only make them stricter: switching use away
   * from home off, or doors from away back on, is done at home.
   */
  | 'at_home_only'
  | 'failed'

export type UseAwayResult = { readonly ok: true; readonly away: UseAway } | Refused<UseAwayProblem>

/** What the home tells the people at the panel while they add a phone. */
export type PhonesEvent =
  | { readonly type: 'phones_changed'; readonly added?: Phone }
  | { readonly type: 'pairing_alert'; readonly kind: PairingAlertKind; readonly phone?: Phone }
  /**
   * The panel is connected again (or caught up after falling behind): what
   * the home said meanwhile was missed, so what is on screen is read again.
   */
  | { readonly type: 'resync' }

export interface ClosePairingOptions {
  /** The page is going away (reload, the app closing): the request must outlive it. */
  readonly keepalive?: boolean
}

export interface PhonesApi {
  /** Every phone of this home; null when the home could not be asked. */
  list: () => Promise<Phone[] | null>
  /** Anyone who is not a guest takes the settings PIN. */
  rename: (id: string, name: string, pin?: string) => Promise<RenameResult>
  /** Done once the phone is gone (also when it already was). Anyone who is not a guest takes the settings PIN. */
  remove: (id: string, pin?: string) => Promise<RemoveResult>
  /** Whether a code is being shown; null when the home could not be asked. */
  pairingStatus: () => Promise<PairingStatus | null>
  /** Start showing a code for one kind of phone. */
  openPairing: (request: OpenPairing) => Promise<OpenPairingResult>
  /** Stop showing the code (leaving the screen). */
  closePairing: (options?: ClosePairingOptions) => Promise<void>
  setPin: (request: SetPin) => Promise<SetPinResult>
  /** The two switches for away from home; null when the home could not be asked (or is older). */
  away: () => Promise<UseAway | null>
  /** Changes either switch; takes the settings PIN. */
  changeAway: (change: UseAwayChange) => Promise<UseAwayResult>
  /** Returns an unsubscribe function. */
  subscribe: (listener: (event: PhonesEvent) => void) => () => void
}
