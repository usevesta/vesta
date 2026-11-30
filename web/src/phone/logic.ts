/**
 * What the phone shows, worked out from the shell's view. Pure: no React,
 * no shell, no clock of its own.
 */
import type { HomeLink, JoinOutcome, PhoneHome, PhoneState } from '@/api/generated/phone-shell'

/** How the link with a home on screen can end for this phone. */
export type GoneReason = Extract<HomeLink['state'], 'removed' | 'guest_time_over' | 'add_again'>

export type FailedJoin = Exclude<JoinOutcome['outcome'], 'joined'>

export type PhoneScreen =
  /** The shell has not answered yet. */
  | { kind: 'starting' }
  /** "Scan the code on your wall panel": no home yet, or adding another. */
  | { kind: 'scan' }
  /** A code (or a link from the camera app) is being used. */
  | { kind: 'joining' }
  /** "<name> is ready". */
  | { kind: 'joined'; home: string; name: string }
  | { kind: 'join_failed'; outcome: FailedJoin }
  /** The home on screen let this phone go. */
  | { kind: 'gone'; reason: GoneReason; home: PhoneHome }
  /** The home's own screens. */
  | { kind: 'home'; home: PhoneHome }

const GONE: readonly GoneReason[] = ['removed', 'guest_time_over', 'add_again']

function isGone(state: HomeLink['state']): state is GoneReason {
  return (GONE as readonly string[]).includes(state)
}

/** The home on screen, if it is still one of this phone's. */
export function showingHome(state: PhoneState): PhoneHome | null {
  return state.homes.find((home) => home.id === state.showing) ?? null
}

/**
 * Which screen to show. A join in progress or just finished comes first
 * (also when it came from the phone's camera app while a home was on
 * screen); then "adding another home"; then the home on screen and how its
 * link is going.
 */
export function screenOf(state: PhoneState | null, adding: boolean): PhoneScreen {
  if (state === null) return { kind: 'starting' }
  if (state.join.status === 'joining') return { kind: 'joining' }
  if (state.join.status === 'done') {
    const { outcome } = state.join
    return outcome.outcome === 'joined'
      ? { kind: 'joined', home: outcome.home, name: outcome.name }
      : { kind: 'join_failed', outcome: outcome.outcome }
  }
  const home = showingHome(state)
  if (adding || home === null) return { kind: 'scan' }
  if (isGone(state.link.state)) return { kind: 'gone', reason: state.link.state, home }
  return { kind: 'home', home }
}

/**
 * How long a home may not answer before the phone says so. Moving between
 * Wi-Fi and mobile data, or a moment out of range, is normal: the phone
 * keeps trying quietly meanwhile.
 */
export const QUIET_MS = 20_000

/**
 * Since when the home on screen has not been answering, by whichever
 * notices first: the link (it tries again and again) or the page's own
 * live connection to the home (down while the link still waits for a
 * connection that went quiet). Kept while it lasts, `null` once both are
 * fine again.
 */
export function notAnsweringSince(link: HomeLink, socketOpen: boolean, previous: number | null, now: number): number | null {
  const answering = link.state !== 'unreachable' && socketOpen
  if (answering) return null
  return previous ?? now
}

/** Say "can't reach <home> right now" only after a while of not answering. */
export function sayNotAnswering(since: number | null, now: number): boolean {
  return since !== null && now - since >= QUIET_MS
}

/**
 * How long the home must be reached the long way (through one of its
 * relays) before the phone says so: a connection that becomes direct
 * within moments needs no word.
 */
export const LONG_WAY_MS = 10_000

/** Say "reaching <home> the long way" only once it has lasted a while. */
export function sayLongWay(since: number | null, now: number): boolean {
  return since !== null && now - since >= LONG_WAY_MS
}

/**
 * What to say under "can't reach <home> right now", from whether the home
 * can be reached away from home (as it last told this phone): check the
 * internet when it can; "only at home" when it cannot; and, on an admin's
 * phone, how to turn it on again when an admin switched it off.
 */
export function unreachableWords(home: Pick<PhoneHome, 'reach' | 'role'>): {
  readonly body: 'body' | 'homeOnly'
  readonly adminHint: boolean
} {
  switch (home.reach) {
    case 'anywhere':
      return { body: 'body', adminHint: false }
    case 'switched_off':
      return { body: 'homeOnly', adminHint: home.role === 'admin' }
    case 'home_only':
      return { body: 'homeOnly', adminHint: false }
  }
}

/** What to call a home: its name, or the words for "your home" when it sent none. */
export function homeName(home: Pick<PhoneHome, 'name'> | null | undefined, yourHome: string): string {
  const name = home?.name.trim() ?? ''
  return name === '' ? yourHome : name
}

/** After a failed join, scanning again is the way on, except where trying again cannot help. */
export function canScanAgain(outcome: FailedJoin): boolean {
  return outcome !== 'outdated'
}
