import { afterEach, describe, expect, it } from 'vitest'

import { captureDemoSteps, demoGoodNight, demoStepTarget, runDemoScene, useDemoSceneStore } from '@/demo/demo-scenes'
import { useDemoStore } from '@/demo/demo-store'
import { useDemoThingsStore } from '@/demo/demo-things'

describe('sample scenes', () => {
  const devices = useDemoStore.getState()

  it('save how lights, fans and blinds are', () => {
    const { steps, skipped } = captureDemoSteps(devices, [
      'living_room_light/main',
      'ceiling_fan/light',
      'ceiling_fan/fan',
      'bedroom_blind/main',
    ])
    expect(skipped).toBe(0)
    expect(steps).toEqual([
      { kind: 'light', id: 'livingRoom', on: true, brightness: 80 },
      // Off is the whole state: no brightness, it would switch it back on.
      { kind: 'light', id: 'fanLight', on: false },
      { kind: 'fan', id: 'ceiling', on: true, speed: 3, direction: 'forward' },
      { kind: 'cover', id: 'bedroomBlind', position: 40 },
    ])
  })

  it('leave out what a scene never touches and what is not responding', () => {
    const { steps, skipped } = captureDemoSteps(devices, [
      'garage_door/main',
      'front_door/main',
      'car_charger/charger',
      'robot_vacuum/main',
      'hallway_light/main',
      'nowhere/main',
      'kitchen_light/main',
      'kitchen_light/main',
    ])
    expect(steps).toEqual([{ kind: 'light', id: 'kitchen', on: true }])
    expect(skipped).toBe(6)
  })

  it('leave out a thing removed from the home', () => {
    const gone = (target: string) => target === 'ceiling_fan/light'
    const { steps, skipped } = captureDemoSteps(devices, ['ceiling_fan/light', 'kitchen_light/main'], gone)
    expect(steps).toEqual([{ kind: 'light', id: 'kitchen', on: true }])
    expect(skipped).toBe(1)
  })

  it('know which thing each step is for', () => {
    expect(demoStepTarget({ kind: 'light', id: 'fanLight', on: false })).toBe('ceiling_fan/light')
    expect(demoStepTarget({ kind: 'cover', id: 'bedroomBlind', position: 0 })).toBe('bedroom_blind/main')
  })

  it('ship with a good-night scene that only switches off and closes', () => {
    const scene = demoGoodNight('Good night')
    expect(scene.name).toBe('Good night')
    for (const step of scene.steps) {
      if (step.kind === 'cover') expect(step.position).toBe(0)
      else expect(step.on).toBe(false)
    }
  })
})

describe('pressing a sample scene', () => {
  afterEach(() => {
    useDemoThingsStore.setState({ things: null, rooms: [] })
    useDemoSceneStore.setState({ scenes: [] })
  })

  it('skips a thing removed from the home and says how many', async () => {
    useDemoSceneStore.setState({ scenes: [demoGoodNight('Good night')] })
    // The sample home without the ceiling fan (and its light).
    useDemoThingsStore.setState({
      things: [
        {
          id: 'living_room_light',
          name: 'Living room',
          room: null,
          online: true,
          parts: [{ id: 'main', target: 'living_room_light/main', name: 'Living room', type: 'light' }],
        },
        {
          id: 'kitchen_light',
          name: 'Kitchen',
          room: null,
          online: true,
          parts: [{ id: 'main', target: 'kitchen_light/main', name: 'Kitchen', type: 'light' }],
        },
        {
          id: 'bedroom_blind',
          name: 'Bedroom blind',
          room: null,
          online: true,
          parts: [{ id: 'main', target: 'bedroom_blind/main', name: 'Bedroom blind', type: 'window_covering' }],
        },
      ],
    })
    const outcome = await runDemoScene('good_night')
    expect(outcome).toEqual({ ok: true, targets: 4, failed: 0, missing: 1 })
  })
})
