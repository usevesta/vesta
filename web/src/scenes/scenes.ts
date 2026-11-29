/**
 * Scenes, as the screens see them: one button that sets several things at
 * once ("Good night"). The home builds a scene from how the chosen things
 * are right now and sends its commands once when the button is pressed;
 * nothing is kept "expected" afterwards (see `docs/architecture/scenes.md`).
 *
 * Pure logic shared by the live app and demo mode.
 */
import type { CapabilityKind, EndpointType, Target, Widget } from '@/api/generated'
import { extraWidget, type HomeItem } from '@/editor/model'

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
  /** Sent once. `failed` of the `targets` things did not take it. */
  | { readonly ok: true; readonly targets: number; readonly failed: number }
  /** The home could not be reached, or the scene is gone. */
  | { readonly ok: false }

export type CaptureOutcome =
  /** Saved. `skipped` of the chosen things were left out (e.g. not responding). */
  | { readonly ok: true; readonly scene: SceneSummary; readonly skipped: number }
  /** `nothing`: none of the chosen things could be saved. `limit`: no room for more scenes. */
  | { readonly ok: false; readonly reason: 'nothing' | 'limit' | 'failed' }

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
  /** The button itself did not work (no connection, scene gone). */
  | { readonly kind: 'failed' }

/** What to tell the person after a scene ran. */
export function sceneFeedback(outcome: SceneRunOutcome): SceneFeedback {
  if (!outcome.ok) return { kind: 'failed' }
  if (outcome.failed <= 0) return { kind: 'done' }
  if (outcome.failed >= outcome.targets) return { kind: 'none' }
  return { kind: 'partial', failed: outcome.failed }
}

export type SceneFeedbackKey =
  | 'scene.done'
  | 'scene.oneFailed'
  | 'scene.someFailed'
  | 'scene.noneResponded'
  | 'scene.failed'

/** Translation key and how many things did not respond, for `sceneFeedback`. */
export function sceneFeedbackMessage(feedback: SceneFeedback): { readonly key: SceneFeedbackKey; readonly n: number } {
  switch (feedback.kind) {
    case 'done':
      return { key: 'scene.done', n: 0 }
    case 'partial':
      return { key: feedback.failed === 1 ? 'scene.oneFailed' : 'scene.someFailed', n: feedback.failed }
    case 'none':
      return { key: 'scene.noneResponded', n: 0 }
    case 'failed':
      return { key: 'scene.failed', n: 0 }
  }
}
