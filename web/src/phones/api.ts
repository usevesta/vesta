/**
 * What the "Phones" settings need from a home. Two implementations: the
 * real home (`src/live/phones.ts`) and the sample home
 * (`src/demo/demo-phones.ts`). Nothing here throws: every outcome the
 * screen must explain is a value.
 */
import type { OpenPairing, PairingAlertKind, PairingStatus, Phone, SetPin } from '@/api/generated'

/** Why a code could not be shown. */
export type OpenPairingProblem =
  /** No settings PIN has been chosen yet. */
  | 'pin_not_set'
  /** A PIN exists and none was sent. */
  | 'pin_required'
  | 'pin_wrong'
  /** Too many wrong PINs: see `retryAt`. */
  | 'pin_locked'
  /** This home cannot add phones right now. */
  | 'unavailable'
  /** Anything else (the home did not answer, or said something odd). */
  | 'failed'

export type OpenPairingResult =
  | { readonly ok: true; readonly status: PairingStatus }
  | { readonly ok: false; readonly problem: OpenPairingProblem; readonly retryAt?: string }

export type SetPinProblem = 'pin_wrong' | 'pin_invalid' | 'pin_locked' | 'failed'

export type SetPinResult = { readonly ok: true } | { readonly ok: false; readonly problem: SetPinProblem }

/** What the home tells the people at the panel while they add a phone. */
export type PhonesEvent =
  | { readonly type: 'phones_changed'; readonly added?: Phone }
  | { readonly type: 'pairing_alert'; readonly kind: PairingAlertKind; readonly phone?: Phone }

export interface PhonesApi {
  /** Every phone of this home; null when the home could not be asked. */
  list: () => Promise<Phone[] | null>
  /** The phone with its new name; null when it could not be renamed. */
  rename: (id: string, name: string) => Promise<Phone | null>
  /** True once the phone is gone (also when it already was). */
  remove: (id: string) => Promise<boolean>
  /** Whether a code is being shown; null when the home could not be asked. */
  pairingStatus: () => Promise<PairingStatus | null>
  /** Start showing a code for one kind of phone. */
  openPairing: (request: OpenPairing) => Promise<OpenPairingResult>
  /** Stop showing the code (leaving the screen). */
  closePairing: () => Promise<void>
  setPin: (request: SetPin) => Promise<SetPinResult>
  /** Returns an unsubscribe function. */
  subscribe: (listener: (event: PhonesEvent) => void) => () => void
}
