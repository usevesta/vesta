/**
 * Pure rules of "Connect an app": which language of a provided text to
 * show, when to keep asking the home, what is selected. No React, no
 * network, no clock of its own.
 */
import type { AccountFailure, AccountStep, FoundThing, LocalizedText } from '@/api/generated'
import type { SessionProblem } from '@/accounts/api'
import { pickLanguage } from '@/i18n/language'
import { isIconName, type IconName } from '@/lib/icons'

// --- Text supplied by the app ------------------------------------------------

/**
 * The text in the screen's language (`es-ES` → `es`). Falls back to the
 * other language rather than showing nothing.
 */
export function localized(text: LocalizedText, language: string): string {
  const wanted = text[pickLanguage([language])]
  if (wanted.trim() !== '') return wanted
  return text.en.trim() !== '' ? text.en : text.es
}

// --- What the screen shows ---------------------------------------------------

/** Why a sign-in stopped: what the home said, or what went wrong on the way. */
export type FlowProblem = AccountFailure | Exclude<SessionProblem, 'gone'>

/** "Try again" (a fresh sign-in) cannot help: the person may not, or the app is not offered. */
export function canRetry(problem: FlowProblem): boolean {
  return problem !== 'not_allowed' && problem !== 'not_offered'
}

/** What the screen shows: the home's step, or one of the screen's own. */
export type FlowStep =
  | Exclude<AccountStep, { step: 'failed' }>
  /** Waiting for the home to start the sign-in. */
  | { readonly step: 'starting' }
  | { readonly step: 'failed'; readonly reason: FlowProblem }

/** Steps that change by themselves: the screen keeps asking the home. */
export function isWaiting(step: FlowStep): boolean {
  return step.step === 'scan' || step.step === 'working'
}

// --- Asking the home again ---------------------------------------------------

/** How often the home is asked while a code is on screen. */
export const POLL_MS = 1_500
/** Slowest pace while the home is not answering. */
export const POLL_MAX_MS = 12_000
/** Unanswered asks in a row before the screen says so. */
export const POLL_GIVE_UP_AFTER = 6

/** Wait before the next ask: doubles with each unanswered one, up to a limit. */
export function pollDelayMs(failures: number): number {
  const steps = Math.max(0, Math.floor(failures))
  return Math.min(POLL_MAX_MS, POLL_MS * 2 ** Math.min(steps, 10))
}

// --- The code's remaining time ----------------------------------------------

/** Whole seconds until `expiresAt`, never negative. null: no (valid) time given. */
export function secondsLeft(expiresAt: string | undefined, now: Date): number | null {
  if (expiresAt === undefined) return null
  const at = new Date(expiresAt).getTime()
  if (Number.isNaN(at)) return null
  return Math.max(0, Math.ceil((at - now.getTime()) / 1_000))
}

/** `95` → `1:35`. */
export function formatCountdown(seconds: number): string {
  const whole = Math.max(0, Math.floor(seconds))
  return `${String(Math.floor(whole / 60))}:${String(whole % 60).padStart(2, '0')}`
}

// --- What the person typed ---------------------------------------------------

/** Sent as typed, without the spaces around it. Never upper-cased or reformatted. */
export function cleanAnswer(value: string): string {
  return value.trim()
}

/** Whether there is something to send that the home's limit allows. */
export function canSendAnswer(value: string, maxChars: number): boolean {
  const cleaned = cleanAnswer(value)
  return cleaned !== '' && cleaned.length <= maxChars
}

// --- Choosing what to add ----------------------------------------------------

/** Icon for a found thing: its kind's own, or the fallback for kinds this version does not know. */
export function foundIcon(kind: string): IconName {
  return isIconName(kind) ? kind : 'unknown'
}

/** The things that can be added now, in the order they are listed. */
export function selectableIds(found: readonly FoundThing[]): string[] {
  return found.filter((thing) => thing.status === 'ready').map((thing) => thing.id)
}

/** Everything that can be added starts selected. */
export function defaultSelection(found: readonly FoundThing[]): ReadonlySet<string> {
  return new Set(selectableIds(found))
}

export function toggleSelected(selection: ReadonlySet<string>, id: string): ReadonlySet<string> {
  const next = new Set(selection)
  if (!next.delete(id)) next.add(id)
  return next
}

/** What to send: selected things that can really be added, in list order. */
export function chosenThings(found: readonly FoundThing[], selection: ReadonlySet<string>): string[] {
  return selectableIds(found).filter((id) => selection.has(id))
}

/** True when everything that can be added is selected (and there is something). */
export function allSelected(found: readonly FoundThing[], selection: ReadonlySet<string>): boolean {
  const ids = selectableIds(found)
  return ids.length > 0 && ids.every((id) => selection.has(id))
}
