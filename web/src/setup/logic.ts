/**
 * The first run's steps and where to pick it up again: pure functions, no
 * React. See `docs/architecture/first-run.md`.
 *
 * welcome (language, or a sample home) → name → settings PIN → things →
 * the first screen → done (the everyday screen).
 */
import { parseTarget } from '@/api/target'
import type { HomeItem } from '@/editor/model'

export const SETUP_STEPS = ['welcome', 'name', 'pin', 'things', 'screen'] as const
export type SetupStep = (typeof SETUP_STEPS)[number]

/** Longest home name, in characters (as the home counts them: `vesta-core`'s `MAX_HOME_NAME_CHARS`). */
export const MAX_HOME_NAME_CHARS = 40

export function isSetupStep(value: unknown): value is SetupStep {
  return typeof value === 'string' && (SETUP_STEPS as readonly string[]).includes(value)
}

function indexOf(step: SetupStep): number {
  return SETUP_STEPS.indexOf(step)
}

/** The step after `step`; null after the last one (the first run is finished from there). */
export function nextStep(step: SetupStep): SetupStep | null {
  return SETUP_STEPS[indexOf(step) + 1] ?? null
}

/** The step before `step`; null on the first one. */
export function previousStep(step: SetupStep): SetupStep | null {
  const index = indexOf(step)
  return index === 0 ? null : (SETUP_STEPS[index - 1] ?? null)
}

/** "Step 2 of 5" for everything after the welcome. */
export function stepNumber(step: SetupStep): { readonly number: number; readonly of: number } {
  return { number: indexOf(step), of: SETUP_STEPS.length - 1 }
}

/** What the home says is done already. */
export interface SetupFacts {
  /** The home has a name. */
  readonly named: boolean
  /** A settings PIN has been chosen; null while that is not known. */
  readonly pinChosen: boolean | null
  /** Pages on the screen. */
  readonly pages: number
}

/** The furthest step the facts allow: nothing past the name before it has one, nothing past the PIN before there is one. */
function furthest(facts: SetupFacts): SetupStep {
  if (!facts.named) return 'name'
  if (facts.pinChosen !== true) return 'pin'
  return 'screen'
}

/**
 * Where to show the first run from, after leaving it half way or a
 * restart: the step this screen was on, if any, but never past what is not
 * done yet (the name, the PIN). Without one: the first step that is not
 * done.
 */
export function resumeStep(facts: SetupFacts, remembered: SetupStep | null): SetupStep {
  const limit = furthest(facts)
  if (remembered !== null) return indexOf(remembered) <= indexOf(limit) ? remembered : limit
  if (!facts.named) return 'welcome'
  if (facts.pinChosen !== true) return 'pin'
  return facts.pages > 0 ? 'screen' : 'things'
}

/** A home name as typed, trimmed; null when it is empty or too long. The home checks the rest. */
export function cleanHomeName(name: string): string | null {
  const trimmed = name.trim()
  if (trimmed === '' || Array.from(trimmed).length > MAX_HOME_NAME_CHARS) return null
  return trimmed
}

/** How many things (devices, not their parts) `items` belong to. */
export function thingCount(items: readonly HomeItem[]): number {
  return new Set(items.map((item) => parseTarget(item.target)?.deviceId ?? item.target)).size
}
