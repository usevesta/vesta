/**
 * What the "Things" settings need from a home. Two implementations: the
 * real home (`src/live/things.ts`) and the sample home
 * (`src/demo/demo-things.ts`). Nothing here throws: every outcome the
 * screen must explain is a value.
 *
 * A "thing" is one device of the home, in the household's words: a name,
 * a room, and its parts when it has several (a fan and its light).
 */
import type { DeviceId, DeviceUpdate, EndpointId, EndpointType, Room, Target } from '@/api/generated'

/** One part of a thing: the whole thing when it has only one. */
export interface ThingPart {
  readonly id: EndpointId
  readonly target: Target
  readonly name: string
  /** What it is: decides its icon, and the kinds it may be shown as. */
  readonly type: EndpointType
}

export interface Thing {
  readonly id: DeviceId
  readonly name: string
  /** Where it is; for a thing with one part, where that part is. */
  readonly room: Room | null
  /** It answers. A thing that does not is shown as "Not responding". */
  readonly online: boolean
  readonly parts: readonly ThingPart[]
}

export interface HomeThings {
  readonly things: readonly Thing[]
  /** Every room something is in, in the home's order. */
  readonly rooms: readonly Room[]
  /** The list reflects the home (false while it was never reached). */
  readonly ready: boolean
}

/** Why the home did not make a change. */
export type ChangeProblem =
  /** The thing is not in the home (any more). */
  | 'gone'
  /** Only someone who can change settings may do this. */
  | 'not_allowed'
  /** The home refused what was asked (a name it does not take, a room it does not have). */
  | 'refused'
  /** The home did not answer, could not save, or said something odd. Worth trying again. */
  | 'failed'

export type ChangeResult = { readonly ok: true } | { readonly ok: false; readonly problem: ChangeProblem }

export interface ThingsApi {
  /** The home's things now and whenever they change. Returns an unsubscribe function. */
  watch: (listener: (home: HomeThings) => void) => () => void
  /** Rename a thing or its parts, choose its room, the kind a part is shown as. */
  update: (id: DeviceId, update: DeviceUpdate) => Promise<ChangeResult>
  /** Take a thing out of the home. The thing itself keeps working on its own. */
  remove: (id: DeviceId) => Promise<ChangeResult>
}
