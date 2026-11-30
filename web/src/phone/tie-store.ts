/**
 * The phone's check before a door, tied to the faces and fingerprints set
 * up on it (docs/architecture/away-from-home.md, section 3): whether it is
 * tied for the home on screen, and setting it up (`phone_tie`).
 *
 * - **Not tied yet** (just joined, or joined before this version): "confirm
 *   it's you once", at home; no PIN.
 * - **Changed** (a face or finger added since): the settings PIN first,
 *   then the prompt.
 *
 * The shell decides and keeps everything; this only says how it went.
 */
import { create } from 'zustand'

import type { ConfirmOutcome, TieOutcome, TieState } from '@/api/generated/phone-shell'
import type { PhonePlatform } from '@/platform/phone'
import type { PinProblem } from '@/phones/phones-store'

/** What the last try said, in a key of `phone.tie`. */
export type TieSaid =
  | 'done'
  | 'atHomeOnly'
  | 'notAllowed'
  | 'pinUnknown'
  | 'pinNotSet'
  | 'notSetUp'
  | 'noScreenLock'
  | 'lockedOut'
  | 'notRecognised'
  | 'cannotCheck'
  | 'homeTooOld'
  | 'failed'

export interface TieStore {
  /** The home it is about; null until asked. */
  home: string | null
  /** null: not known yet. */
  state: TieState | null
  /** "Not now": hidden until the home changes or the app opens again. */
  later: boolean
  busy: boolean
  /** Asking for the settings PIN (after a change). */
  pin: { readonly problem: PinProblem | null; readonly retryAt: string | null } | null
  said: TieSaid | null
}

const INITIAL: TieStore = { home: null, state: null, later: false, busy: false, pin: null, said: null }

export const useTieStore = create<TieStore>()(() => INITIAL)

const set = useTieStore.setState
const get = useTieStore.getState

/** The words the system's prompt shows. */
export interface PromptWords {
  readonly prompt: string
  readonly cancel: string
}

/** Asks the shell whether the check is tied for `home` (on screen). */
export async function loadTie(platform: PhonePlatform, home: string): Promise<void> {
  if (get().home !== home) set({ ...INITIAL, home })
  const state = await platform.tieStatus(home)
  if (get().home === home) set({ state })
}

/** Forgets everything about the last home (another one came on screen). */
export function resetTie(): void {
  set(INITIAL)
}

/**
 * A door this phone sent nothing for, because it is not tied yet or its
 * faces or fingerprints changed: the notice shows again, with its button,
 * even after "Not now" (the status alone cannot always tell).
 */
export function noteTieFromDoor(why: 'not_tied' | 'changed'): void {
  if (get().home === null) return
  set({ state: why, later: false })
}

/** "Not now". */
export function tieLater(): void {
  set({ later: true, said: null })
}

/** The words for a prompt that did not confirm; null when nothing needs saying (cancelled). */
export function saidOfPrompt(why: ConfirmOutcome): TieSaid | null {
  switch (why.outcome) {
    case 'cancelled':
      return null
    case 'not_set_up':
      return 'notSetUp'
    case 'no_screen_lock':
      return 'noScreenLock'
    case 'locked_out':
      return 'lockedOut'
    case 'not_recognised':
      return 'notRecognised'
    default:
      return 'cannotCheck'
  }
}

/**
 * What became of a try, for the store: the new state, whether to ask for
 * the PIN (and why again), and what to say. `now` is this screen's clock.
 */
export function afterTie(
  outcome: TieOutcome,
  now: number,
): Pick<TieStore, 'pin' | 'said'> & { state?: TieState } {
  switch (outcome.outcome) {
    case 'tied':
      return { state: 'tied', pin: null, said: 'done' }
    case 'not_needed':
      return { state: 'not_needed', pin: null, said: null }
    case 'home_too_old':
      return { pin: null, said: 'homeTooOld' }
    case 'failed':
      return { pin: null, said: 'failed' }
    case 'not_confirmed':
      // The home took the PIN already: a new try asks for it again.
      return { pin: null, said: saidOfPrompt(outcome.why) }
    case 'refused':
      switch (outcome.error) {
        case 'pin_required':
          return { pin: { problem: null, retryAt: null }, said: null }
        case 'pin_wrong':
          return { pin: { problem: 'wrong', retryAt: null }, said: null }
        case 'pin_invalid':
          return { pin: { problem: 'invalid', retryAt: null }, said: null }
        case 'pin_locked': {
          const wait = outcome.retry_after
          const retryAt = wait === undefined ? null : new Date(now + wait * 1_000).toISOString()
          return { pin: { problem: 'locked', retryAt }, said: null }
        }
        case 'pin_unknown':
          return { pin: null, said: 'pinUnknown' }
        case 'pin_not_set':
          return { pin: null, said: 'pinNotSet' }
        case 'at_home_only':
          return { pin: null, said: 'atHomeOnly' }
        case 'not_allowed':
          return { pin: null, said: 'notAllowed' }
        default:
          return { pin: null, said: 'failed' }
      }
  }
}

async function tryTie(platform: PhonePlatform, pin: string | null, words: PromptWords, now: () => number): Promise<void> {
  const { home, busy } = get()
  if (home === null || busy) return
  set({ busy: true, said: null })
  const outcome = await platform.tie(home, pin, words.prompt, words.cancel)
  if (get().home !== home) return
  set({ busy: false, ...afterTie(outcome, now()) })
}

/**
 * "Confirm it's me": not tied yet, the prompt at once (the home checks the
 * phone is at home); changed, the settings PIN first.
 */
export async function confirmItsMe(
  platform: PhonePlatform,
  words: PromptWords,
  now: () => number = Date.now,
): Promise<void> {
  if (get().state === 'changed') {
    set({ pin: { problem: null, retryAt: null }, said: null })
    return
  }
  await tryTie(platform, null, words, now)
}

/** The settings PIN, typed on the pad: then the prompt. */
export async function submitTiePin(
  platform: PhonePlatform,
  pin: string,
  words: PromptWords,
  now: () => number = Date.now,
): Promise<void> {
  await tryTie(platform, pin, words, now)
}

/** Leaves the PIN pad without doing anything. */
export function closeTiePin(): void {
  set({ pin: null })
}
