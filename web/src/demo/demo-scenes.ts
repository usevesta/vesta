/**
 * Scenes in demo mode (`?demo=1`): kept in this browser tab, built from the
 * mock state and applied to it. Same rule as the real home: pressing a
 * scene sets everything once and then forgets about it.
 */
import { create } from 'zustand'

import type { Target } from '@/api/generated'
import { DEMO_ENTRY_BY_TARGET } from '@/demo/demo-home'
import { demoPartName, useDemoThingsStore } from '@/demo/demo-things'
import {
  useDemoStore,
  type DemoCoverId,
  type DemoFanId,
  type DemoLightId,
  type DemoState,
} from '@/demo/demo-store'
import type { CaptureOutcome, SceneRunOutcome, SceneSummary } from '@/scenes/scenes'
import type { FanDirection } from '@/widgets/fan-control/FanControl'

export type DemoSceneStep =
  | { readonly kind: 'light'; readonly id: DemoLightId; readonly on: boolean; readonly brightness?: number }
  | {
      readonly kind: 'fan'
      readonly id: DemoFanId
      readonly on: boolean
      readonly speed: number
      readonly direction?: FanDirection
    }
  | { readonly kind: 'cover'; readonly id: DemoCoverId; readonly position: number }

export interface DemoScene extends SceneSummary {
  readonly steps: readonly DemoSceneStep[]
}

export interface DemoSceneState {
  readonly scenes: readonly DemoScene[]
}

export const DEMO_GOOD_NIGHT = 'good_night'

/** The sample scene: lights off, bedroom blind down. */
export function demoGoodNight(name: string): DemoScene {
  return {
    id: DEMO_GOOD_NIGHT,
    name,
    steps: [
      { kind: 'light', id: 'livingRoom', on: false },
      { kind: 'light', id: 'fanLight', on: false },
      { kind: 'light', id: 'kitchen', on: false },
      { kind: 'cover', id: 'bedroomBlind', position: 0 },
    ],
  }
}

export const useDemoSceneStore = create<DemoSceneState>()(() => ({ scenes: [] }))

/** A sample thing removed from the home ("Things in your home"). */
function removed(target: Target): boolean {
  return demoPartName(useDemoThingsStore.getState().things, target) === null
}

/** The target each step is for. */
export function demoStepTarget(step: DemoSceneStep): Target | undefined {
  for (const [target, entry] of DEMO_ENTRY_BY_TARGET) {
    const { thing } = entry
    if (thing.kind === step.kind && 'id' in thing && thing.id === step.id) return target
  }
  return undefined
}

type DemoDevices = Pick<DemoState, 'lights' | 'fans' | 'covers'>

/**
 * How `targets` are right now, as steps. Left out (`skipped`): things that
 * are not responding or no longer in the home (`gone`), and everything a
 * scene never touches (doors, the garage door, cameras, the car charger,
 * the robot).
 */
export function captureDemoSteps(
  devices: DemoDevices,
  targets: readonly Target[],
  gone: (target: Target) => boolean = () => false,
): { steps: DemoSceneStep[]; skipped: number } {
  const steps: DemoSceneStep[] = []
  let skipped = 0
  for (const target of new Set(targets)) {
    const thing = gone(target) ? undefined : DEMO_ENTRY_BY_TARGET.get(target)?.thing
    if (thing?.kind === 'light' && !devices.lights[thing.id].unavailable) {
      const { on, brightness } = devices.lights[thing.id]
      // Off is the whole state: a brightness would switch it back on.
      steps.push({ kind: 'light', id: thing.id, on, ...(on && brightness !== undefined ? { brightness } : {}) })
    } else if (thing?.kind === 'fan') {
      const { on, speed, direction } = devices.fans[thing.id]
      steps.push({ kind: 'fan', id: thing.id, on, speed, ...(direction === undefined ? {} : { direction }) })
    } else if (thing?.kind === 'cover' && !thing.sensitive && devices.covers[thing.id].position !== undefined) {
      steps.push({ kind: 'cover', id: thing.id, position: devices.covers[thing.id].position ?? 0 })
    } else {
      skipped += 1
    }
  }
  return { steps, skipped }
}

let nextId = 1

/** Save how `targets` are right now as a new sample scene. */
export function captureDemoScene(name: string, targets: readonly Target[]): Promise<CaptureOutcome> {
  const { steps, skipped } = captureDemoSteps(useDemoStore.getState(), targets, removed)
  if (steps.length === 0) return Promise.resolve({ ok: false, reason: 'nothing' })
  const scene: DemoScene = { id: `demo_scene_${String(nextId++)}`, name, steps }
  useDemoSceneStore.setState((state) => ({ scenes: [...state.scenes, scene] }))
  return Promise.resolve({ ok: true, scene: { id: scene.id, name: scene.name }, skipped })
}

/** Remove a sample scene. */
export function removeDemoScene(id: string): Promise<boolean> {
  useDemoSceneStore.setState((state) => ({ scenes: state.scenes.filter((known) => known.id !== id) }))
  return Promise.resolve(true)
}

function runStep(demo: DemoState, step: DemoSceneStep): Promise<boolean> {
  switch (step.kind) {
    case 'light':
      return demo.setLight(
        step.id,
        step.on ? { on: true, ...(step.brightness === undefined ? {} : { brightness: step.brightness }) } : { on: false },
      )
    case 'fan':
      return demo.setFan(step.id, {
        on: step.on,
        ...(step.on ? { speed: step.speed, ...(step.direction === undefined ? {} : { direction: step.direction }) } : {}),
      })
    case 'cover':
      demo.moveCover(step.id, step.position)
      return Promise.resolve(true)
  }
}

/**
 * Press a sample scene's button: every step once, side by side. Steps for
 * things removed from the home are not run, and counted as missing.
 */
export async function runDemoScene(id: string): Promise<SceneRunOutcome> {
  const scene = useDemoSceneStore.getState().scenes.find((known) => known.id === id)
  if (scene === undefined) return { ok: false }
  const demo = useDemoStore.getState()
  const isGone = (step: DemoSceneStep) => {
    const target = demoStepTarget(step)
    return target !== undefined && removed(target)
  }
  const missing = scene.steps.filter(isGone).length
  const results = await Promise.all(scene.steps.filter((step) => !isGone(step)).map((step) => runStep(demo, step)))
  return { ok: true, targets: scene.steps.length, failed: results.filter((ok) => !ok).length, missing }
}
