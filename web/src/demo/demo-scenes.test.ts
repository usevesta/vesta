import { describe, expect, it } from 'vitest'

import { captureDemoSteps, demoGoodNight } from '@/demo/demo-scenes'
import { useDemoStore } from '@/demo/demo-store'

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

  it('ship with a good-night scene that only switches off and closes', () => {
    const scene = demoGoodNight('Good night')
    expect(scene.name).toBe('Good night')
    for (const step of scene.steps) {
      if (step.kind === 'cover') expect(step.position).toBe(0)
      else expect(step.on).toBe(false)
    }
  })
})
