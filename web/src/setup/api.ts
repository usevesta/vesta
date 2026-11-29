/**
 * What the first run needs from a home: its name and whether it is set up
 * (`GET`/`PATCH /api/v1/home`). Two implementations: the real home
 * (`src/live/setup.ts`) and an in-memory one for demo mode
 * (`src/demo/demo-setup.ts`). Nothing here throws: every outcome the
 * screen must explain is a value.
 */
import type { HomeInfo, HomeUpdate } from '@/api/generated'

/** Why the home did not take a change. */
export type HomeProblem =
  /** Empty, too long, or with characters nobody can see. */
  | 'invalid_name'
  /** Finishing needs a settings PIN first. */
  | 'pin_not_set'
  /** This screen may not change how the home is set up. */
  | 'not_allowed'
  /** The home did not answer, or said something this screen does not understand. */
  | 'failed'

export type HomeResult = { readonly ok: true; readonly home: HomeInfo } | { readonly ok: false; readonly problem: HomeProblem }

export interface HomeApi {
  /** The home as it is now; null when it could not be asked. A home too old to know about the first run is set up. */
  read: () => Promise<HomeInfo | null>
  update: (update: HomeUpdate) => Promise<HomeResult>
  /** The home told every screen to look again (a fresh snapshot). Returns an unsubscribe function. */
  subscribe: (listener: () => void) => () => void
}
