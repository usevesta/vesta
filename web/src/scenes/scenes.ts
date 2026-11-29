/**
 * Scenes, as the screens see them: one button that sets several things at
 * once ("Good night"). The home builds a scene from how the chosen things
 * are right now and sends its commands once when the button is pressed;
 * nothing is kept "expected" afterwards (see `docs/architecture/scenes.md`).
 *
 * Pure logic shared by the live app and demo mode.
 */
import type { CapabilityKind, EndpointType, Target, Widget } from '@/api/generated'
import { extraWidget, groupByRoom, type HomeItem, type RoomGroup } from '@/editor/model'

/** Registry key of the scene tile. */
export const SCENE_WIDGET = 'scene-button'

/** Scene names, in characters (see `vesta-core`'s `scene.rs`). */
export const MAX_SCENE_NAME_CHARS = 64

/** What a screen needs to show a scene's button. */
export interface SceneSummary {
  readonly id: string
  readonly name: string
  readonly icon?: string
}

/** What came of pressing a scene's button. */
export type SceneRunOutcome =
  /**
   * Sent once. `failed` of the `targets` things did not take it; `missing`
   * of them are no longer in the home (removed), so nothing went to them.
   */
  | { readonly ok: true; readonly targets: number; readonly failed: number; readonly missing: number }
  /** The home could not be reached, or the scene is gone. */
  | { readonly ok: false }

export type CaptureOutcome =
  /** Saved. `skipped` of the chosen things were left out (e.g. not responding). */
  | { readonly ok: true; readonly scene: SceneSummary; readonly skipped: number }
  /**
   * `nothing`: none of the chosen things could be saved. `limit`: no room
   * for more scenes. `badName`: the name has characters that cannot be
   * shown (or is too long), by the same rule as every other name.
   */
  | { readonly ok: false; readonly reason: 'nothing' | 'limit' | 'badName' | 'failed' }

/** What the screen editor needs to offer scenes; absent where there are none. */
export interface SceneEditing {
  /** null while the home's scenes are not loaded yet. */
  readonly scenes: readonly SceneSummary[] | null
  /** Save how `targets` are right now as a new scene called `name`. Never throws. */
  readonly capture: (name: string, targets: readonly Target[]) => Promise<CaptureOutcome>
  /**
   * Remove a scene for good. Its buttons stay on the pages (they say the
   * scene no longer exists) until someone removes them. Resolves to whether
   * it is gone. Never throws.
   */
  readonly remove: (id: string) => Promise<boolean>
}

const SCENE_TYPES: readonly EndpointType[] = ['light', 'outlet', 'switch', 'fan', 'window_covering']
const SCENE_CAPABILITIES: readonly CapabilityKind[] = ['on_off', 'level', 'cover', 'fan']

/**
 * Whether a thing can be part of a scene: lights, plugs, fans and blinds.
 * Never what opens the home (doors, gates, garage doors, locks) and never
 * a car charger: the home refuses those too.
 */
export function canBeInScene(item: Pick<HomeItem, 'type' | 'capabilities'>): boolean {
  return SCENE_TYPES.includes(item.type) && item.capabilities.some((kind) => SCENE_CAPABILITIES.includes(kind))
}

/**
 * What "Save how they are now" offers: the lights, plugs, fans and blinds
 * the home has now (one removed from the home is not in `items`), grouped
 * by room under the room's own name.
 */
export function sceneChoices(items: readonly HomeItem[]): RoomGroup[] {
  return groupByRoom(items.filter(canBeInScene))
}

/**
 * The ticked things to save, in the order the home lists them. A thing
 * ticked and then removed from the home while the dialog was open is left
 * out.
 */
export function chosenTargets(items: readonly HomeItem[], chosen: ReadonlySet<Target>): Target[] {
  return items.filter((item) => chosen.has(item.target) && canBeInScene(item)).map((item) => item.target)
}

/** The scene a tile shows (`props.scene`), if it names one. */
export function sceneIdOf(widget: Pick<Widget, 'type' | 'props'>): string | undefined {
  if (widget.type !== SCENE_WIDGET) return undefined
  const id = widget.props?.scene
  return typeof id === 'string' && id !== '' ? id : undefined
}

/** A tile with the button for scene `id`. */
export function sceneButtonWidget(id: string, columns: number): Widget | null {
  const widget = extraWidget(SCENE_WIDGET, columns)
  return widget === null ? null : { ...widget, props: { scene: id } }
}

export type SceneFeedback =
  | { readonly kind: 'done' }
  /** Some things did not respond; the rest did what the scene says. */
  | { readonly kind: 'partial'; readonly failed: number }
  /** Nothing responded. */
  | { readonly kind: 'none' }
  /** Some things are no longer in the home; the rest did what the scene says. */
  | { readonly kind: 'gone'; readonly missing: number }
  /** Nothing the scene names is in the home any more. */
  | { readonly kind: 'allGone' }
  /** Some did not respond and some are no longer in the home. */
  | { readonly kind: 'mixed'; readonly count: number }
  /** The button itself did not work (no connection, scene gone). */
  | { readonly kind: 'failed' }

/** What to tell the person after a scene ran. */
export function sceneFeedback(outcome: SceneRunOutcome): SceneFeedback {
  if (!outcome.ok) return { kind: 'failed' }
  const { targets, failed, missing } = outcome
  if (failed <= 0 && missing <= 0) return { kind: 'done' }
  if (missing <= 0) return failed >= targets ? { kind: 'none' } : { kind: 'partial', failed }
  if (failed <= 0) return missing >= targets ? { kind: 'allGone' } : { kind: 'gone', missing }
  return { kind: 'mixed', count: failed + missing }
}

export type SceneFeedbackKey =
  | 'scene.done'
  | 'scene.oneFailed'
  | 'scene.someFailed'
  | 'scene.noneResponded'
  | 'scene.oneGone'
  | 'scene.someGone'
  | 'scene.allGone'
  | 'scene.mixed'
  | 'scene.failed'

/** Translation key and how many things it is about, for `sceneFeedback`. */
export function sceneFeedbackMessage(feedback: SceneFeedback): { readonly key: SceneFeedbackKey; readonly n: number } {
  switch (feedback.kind) {
    case 'done':
      return { key: 'scene.done', n: 0 }
    case 'partial':
      return { key: feedback.failed === 1 ? 'scene.oneFailed' : 'scene.someFailed', n: feedback.failed }
    case 'none':
      return { key: 'scene.noneResponded', n: 0 }
    case 'gone':
      return { key: feedback.missing === 1 ? 'scene.oneGone' : 'scene.someGone', n: feedback.missing }
    case 'allGone':
      return { key: 'scene.allGone', n: 0 }
    case 'mixed':
      return { key: 'scene.mixed', n: feedback.count }
    case 'failed':
      return { key: 'scene.failed', n: 0 }
  }
}
