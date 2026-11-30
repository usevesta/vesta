/**
 * What the "Things" settings need from a home. Two implementations: the
 * real home (`src/live/things.ts`) and the sample home
 * (`src/demo/demo-things.ts`). Nothing here throws: every outcome the
 * screen must explain is a value.
 *
 * A "thing" is one device of the home, in the household's words: a name,
 * a room, and its parts when it has several (a fan and its light).
 */
import type {
  DeviceId,
  DeviceSettings,
  DeviceUpdate,
  EndpointId,
  EndpointType,
  Room,
  SettingsChange,
  Target,
} from '@/api/generated'
import type { PinRefusal } from '@/phones/api'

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

/**
 * Why the home did not change a thing's settings. Nothing was changed.
 * The PIN's refusals are those of `src/phones/api.ts`.
 */
export type SettingsProblem =
  | PinRefusal
  /** The thing is not in the home (any more). */
  | 'gone'
  /** Only someone who can change settings may do this. */
  | 'not_allowed'
  /** The thing has no such setting (any more). */
  | 'unknown_setting'
  /** Not something this setting takes (empty, too long, the wrong kind). */
  | 'invalid_setting'
  /** The thing's service did not accept it (a key that is wrong, or not for this thing). */
  | 'not_accepted'
  /** It could not be checked: no internet, or the service or the thing did not answer. */
  | 'not_checked'
  /** The service takes no more requests for now. */
  | 'try_later'
  /** The home did not answer, could not save, or said something odd. */
  | 'failed'

export type SettingsResult =
  | { readonly ok: true; readonly settings: DeviceSettings }
  | { readonly ok: false; readonly problem: SettingsProblem; readonly retryAt?: string }

export interface ThingsApi {
  /** The home's things now and whenever they change. Returns an unsubscribe function. */
  watch: (listener: (home: HomeThings) => void) => () => void
  /** Rename a thing or its parts, choose its room, the kind a part is shown as. */
  update: (id: DeviceId, update: DeviceUpdate) => Promise<ChangeResult>
  /** Take a thing out of the home. The thing itself keeps working on its own. */
  remove: (id: DeviceId) => Promise<ChangeResult>
  /** What may be set on a thing from here (a secret only as whether it is set). */
  settings: (id: DeviceId) => Promise<SettingsResult>
  /** Change some of a thing's settings, with the settings PIN. */
  changeSettings: (id: DeviceId, change: SettingsChange) => Promise<SettingsResult>
}
