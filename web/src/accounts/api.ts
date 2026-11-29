/**
 * What "Connect an app" needs from a home. Two implementations: the real
 * home (`src/live/accounts.ts`) and the sample home
 * (`src/demo/demo-accounts.ts`). Nothing here throws: every outcome the
 * screen must explain is a value.
 *
 * Nothing here knows an app by name: its name and its instructions arrive
 * as text from the home.
 */
import type { AccountAnswer, AccountChoice, AccountProviderInfo, AccountSession } from '@/api/generated'

/** Why the home did not hand back the sign-in. */
export type SessionProblem =
  /** There is no such sign-in (any more). */
  | 'gone'
  /** Only someone who can change settings may do this. */
  | 'not_allowed'
  /** The home did not answer, or said something odd. Worth asking again. */
  | 'unreachable'

export type SessionResult =
  | { readonly ok: true; readonly session: AccountSession }
  | { readonly ok: false; readonly problem: SessionProblem }

export interface AccountsApi {
  /**
   * The apps this home can bring things in from. Empty: nothing to offer.
   * null: the home could not be asked (keep what was known).
   */
  providers: () => Promise<readonly AccountProviderInfo[] | null>
  /** Start signing in to one app. */
  start: (providerId: string) => Promise<SessionResult>
  /** What to show now. Asked again and again while a code is on screen. */
  read: (sessionId: string) => Promise<SessionResult>
  /** What the person typed. A refused answer comes back as the same question with an `error`. */
  answer: (sessionId: string, answer: AccountAnswer) => Promise<SessionResult>
  /** The things the person chose to add. */
  add: (sessionId: string, choice: AccountChoice) => Promise<SessionResult>
  /** Leave: the sign-in and everything it learned are dropped. */
  cancel: (sessionId: string) => Promise<void>
}
