import { describe, expect, it, vi } from 'vitest'

import type { CapabilityKind, EndpointType, Widget } from '@/api/generated'
import { bindWidget, type BindingContext } from '@/live/bindings'
import {
  canBeInScene,
  sceneButtonWidget,
  sceneFeedback,
  sceneFeedbackMessage,
  sceneIdOf,
  type SceneSummary,
} from '@/scenes/scenes'
import type { WidgetPropsMap } from '@/widgets/registry'

function thing(type: EndpointType, ...capabilities: CapabilityKind[]) {
  return { type, capabilities }
}

describe('what a scene can hold', () => {
  it('takes lights, plugs, fans and blinds', () => {
    expect(canBeInScene(thing('light', 'on_off', 'level'))).toBe(true)
    expect(canBeInScene(thing('outlet', 'on_off', 'power_meter'))).toBe(true)
    expect(canBeInScene(thing('switch', 'on_off'))).toBe(true)
    expect(canBeInScene(thing('fan', 'on_off', 'fan'))).toBe(true)
    expect(canBeInScene(thing('window_covering', 'cover'))).toBe(true)
  })

  it('never takes what opens the home, chargers, robots or things that only report', () => {
    expect(canBeInScene(thing('garage_door', 'cover'))).toBe(false)
    expect(canBeInScene(thing('gate', 'cover'))).toBe(false)
    expect(canBeInScene(thing('door', 'trigger'))).toBe(false)
    expect(canBeInScene(thing('lock', 'lock'))).toBe(false)
    expect(canBeInScene(thing('ev_charger', 'ev_charger', 'on_off'))).toBe(false)
    expect(canBeInScene(thing('robot_vacuum', 'robot_vacuum'))).toBe(false)
    expect(canBeInScene(thing('camera', 'camera'))).toBe(false)
    expect(canBeInScene(thing('outlet', 'power_meter'))).toBe(false)
    expect(canBeInScene(thing('sensor', 'temperature'))).toBe(false)
  })
})

describe('scene tiles', () => {
  it('name their scene in props', () => {
    const widget = sceneButtonWidget('good_night', 4)
    expect(widget).toMatchObject({ type: 'scene-button', props: { scene: 'good_night' } })
    expect(widget?.target).toBeUndefined()
    expect(widget === null ? undefined : sceneIdOf(widget)).toBe('good_night')
  })

  it('read no scene from other tiles or broken props', () => {
    expect(sceneIdOf({ type: 'light-control', props: { scene: 'good_night' } })).toBeUndefined()
    expect(sceneIdOf({ type: 'scene-button' })).toBeUndefined()
    expect(sceneIdOf({ type: 'scene-button', props: { scene: '' } })).toBeUndefined()
    expect(sceneIdOf({ type: 'scene-button', props: { scene: 7 } })).toBeUndefined()
  })
})

describe('what to say after a scene ran', () => {
  it('says done when everything responded', () => {
    expect(sceneFeedback({ ok: true, targets: 5, failed: 0 })).toEqual({ kind: 'done' })
    expect(sceneFeedbackMessage({ kind: 'done' })).toEqual({ key: 'scene.done', n: 0 })
  })

  it('counts the things that did not respond', () => {
    const one = sceneFeedback({ ok: true, targets: 5, failed: 1 })
    expect(one).toEqual({ kind: 'partial', failed: 1 })
    expect(sceneFeedbackMessage(one)).toEqual({ key: 'scene.oneFailed', n: 1 })

    const two = sceneFeedback({ ok: true, targets: 5, failed: 2 })
    expect(sceneFeedbackMessage(two)).toEqual({ key: 'scene.someFailed', n: 2 })
  })

  it('tells nothing responding apart from the button not working', () => {
    expect(sceneFeedback({ ok: true, targets: 2, failed: 2 })).toEqual({ kind: 'none' })
    expect(sceneFeedbackMessage({ kind: 'none' }).key).toBe('scene.noneResponded')
    expect(sceneFeedback({ ok: false })).toEqual({ kind: 'failed' })
    expect(sceneFeedbackMessage({ kind: 'failed' }).key).toBe('scene.failed')
  })
})

describe('binding a scene tile', () => {
  const SCENES: readonly SceneSummary[] = [{ id: 'good_night', name: 'Good night', icon: 'bedroom' }]
  const TILE: Widget = { type: 'scene-button', col_span: 2, row_span: 1, props: { scene: 'good_night' } }

  function bind(widget: Widget, scenes: readonly SceneSummary[] | null | undefined) {
    const runScene = vi.fn<NonNullable<BindingContext['runScene']>>(() => Promise.resolve({ ok: true }))
    const ctx: BindingContext = {
      send: () => Promise.reject(new Error('a scene tile sends no command of its own')),
      fallbackLabel: 'Unknown',
      scenes,
      runScene,
    }
    const spec = bindWidget(widget, undefined, ctx)
    expect(spec.type).toBe('scene-button')
    return { props: spec.props as WidgetPropsMap['scene-button'], runScene }
  }

  it('shows the scene and runs it by id', async () => {
    const { props, runScene } = bind(TILE, SCENES)
    expect(props).toMatchObject({ label: 'Good night', icon: 'bedroom', unavailable: false, missing: false })
    await props.onActivate()
    expect(runScene).toHaveBeenCalledExactlyOnceWith('good_night', 'Good night')
  })

  it('keeps a custom name and falls back to the scene icon', () => {
    const { props } = bind({ ...TILE, props: { scene: 'good_night', label: 'Bedtime' } }, [
      { id: 'good_night', name: 'Good night', icon: 'not-an-icon' },
    ])
    expect(props).toMatchObject({ label: 'Bedtime', icon: 'scene' })
  })

  it('waits while the scenes are not loaded, and says so when the scene is gone', () => {
    const waiting = bind(TILE, null)
    expect(waiting.props).toMatchObject({ unavailable: true, missing: false })

    const gone = bind(TILE, [])
    expect(gone.props).toMatchObject({ label: 'Unknown', unavailable: true, missing: true })
  })
})
