/**
 * What the "Phones" settings need from a home. Two implementations: the
 * real home (`src/live/phones.ts`) and the sample home
 * (`src/demo/demo-phones.ts`). Nothing here throws: every outcome the
 * screen must explain is a value.
 */
import type {
  Invitation,
  InvitationAlert,
  InvitationMade,
  LetInResult,
  MakeInvitation,
  Notice,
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

/** Why an invitation could not be made. */
export type InviteProblem =
  | PinRefusal
  /** A name that cannot be shown as typed. */
  | 'invalid_name'
  /** Never an admin; a guest needs an end within 31 days. */
  | 'invalid_grant'
  /** 4 are open already. */
  | 'too_many_invitations'
  /** The home cannot be used away from home now (switched off, or its relay unreachable). */
  | 'invitations_unavailable'
  /** This home keeps guests at home. */
  | 'guests_at_home_only'
  /** This home does not offer invitations yet. */
  | 'invitations_off'
  | 'failed'

export type InviteResult = { readonly ok: true; readonly made: InvitationMade } | Refused<InviteProblem>

/** Why a typed number was not taken. */
export type LetInProblem =
  | PinRefusal
  /** Not six digits (never counted). */
  | 'number_invalid'
  /** Nobody has answered it yet. */
  | 'not_answered'
  /** Let in or not let in already. */
  | 'invitation_decided'
  | 'invitation_ended'
  | 'unknown_invitation'
  | 'failed'

export type LetInAnswer = { readonly ok: true; readonly result: LetInResult } | Refused<LetInProblem>

/** "Don't let in": `gone` when it was decided or ended meanwhile (nobody left to refuse). */
export type RefuseResult = 'done' | 'gone' | 'failed'

/** The open invitations, or that this home does not offer them; null when the home could not be asked. */
export type InvitationsAnswer =
  | { readonly offered: true; readonly invitations: readonly Invitation[] }
  | { readonly offered: false }

/** What the home tells the people at the panel while they add a phone. */
export type PhonesEvent =
  | { readonly type: 'phones_changed'; readonly added?: Phone }
  | {
      readonly type: 'pairing_alert'
      readonly kind: PairingAlertKind
      readonly phone?: Phone
      /** The invitation an `invitation_*` alert is about. */
      readonly invitation?: InvitationAlert
    }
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
  /**
   * Done once the phone is gone (also when it already was). Anyone who is
   * not a guest takes the settings PIN. `invitedToo`: also the phones it
   * invited or let in ("Remove them too?").
   */
  remove: (id: string, pin?: string, invitedToo?: boolean) => Promise<RemoveResult>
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
  /** The open invitations; null when the home could not be asked. */
  invitations: () => Promise<InvitationsAnswer | null>
  /** Invite someone who isn't here; always takes the settings PIN. The link is in the answer only. */
  invite: (request: MakeInvitation) => Promise<InviteResult>
  /**
   * Cancel an invitation (no PIN). True once it is gone (also when it
   * already was, or when the home cancelled it but could not save that).
   */
  cancelInvitation: (id: string) => Promise<boolean>
  /** The settings PIN, then the number on the phone that answered. */
  letIn: (id: string, number: string, pin: string) => Promise<LetInAnswer>
  /** Don't let in the phone that answered (no PIN). */
  refuseInvitation: (id: string) => Promise<RefuseResult>
  /** What the household must see, newest first, with this viewer's "seen"; null when it could not be asked. */
  notices: () => Promise<Notice[] | null>
  /** Mark these notices (all when absent) seen, for this viewer only. */
  seeNotices: (ids?: readonly string[]) => Promise<boolean>
  /** Returns an unsubscribe function. */
  subscribe: (listener: (event: PhonesEvent) => void) => () => void
}
