import { describe, expect, it } from 'vitest'

import type { Device } from '@/api/generated'
import { applyAvailability, applySnapshot, applyStateChange, EMPTY_DEVICE_DATA, markUnsynced } from '@/live/device-store'
import { countdown, DRIFT_X, DRIFT_Y, driftOffset, homeGlance, isNight } from '@/live/kiosk/ambient'
import { chargerDevice, sampleDevices } from '@/live/test-fixtures'

function home(extra: Device[] = []) {
  return applySnapshot(EMPTY_DEVICE_DATA, { devices: [...sampleDevices(), ...extra] })
}

const WINDOW_SENSOR: Device = {
  id: 'kitchen_window',
  name: 'Kitchen Window',
  online: true,
  endpoints: [{ id: 'main', name: 'Kitchen Window', type: 'sensor', capabilities: { contact: { state: { open: true } } } }],
}

describe('homeGlance', () => {
  it('says nothing while the home is quiet', () => {
    // Lights off, garage closed, the blind fully open (blinds are not news).
    expect(homeGlance(home())).toEqual([])
  })

  it('counts the lights that are on, by type and not by name', () => {
    let data = home()
    data = applyStateChange(data, { target: 'living_room_light/main', capability: 'on_off', state: { on: true } })
    expect(homeGlance(data)).toEqual([{ kind: 'lights_on', count: 1 }])
    data = applyStateChange(data, { target: 'living_room_fan/light', capability: 'on_off', state: { on: true } })
    // The fan running is not a light.
    data = applyStateChange(data, { target: 'living_room_fan/fan', capability: 'on_off', state: { on: true } })
    expect(homeGlance(data)).toEqual([{ kind: 'lights_on', count: 2 }])
  })

  it('names what is open, then the car, then the lights', () => {
    let data = home([chargerDevice(), WINDOW_SENSOR])
    data = applyStateChange(data, {
      target: 'garage_door/main',
      capability: 'cover',
      state: { motion: 'stopped', open: true },
    })
    data = applyStateChange(data, { target: 'living_room_light/main', capability: 'on_off', state: { on: true } })
    expect(homeGlance(data)).toEqual([
      { kind: 'open', names: ['Garage Door', 'Kitchen Window'] },
      { kind: 'charging' },
      { kind: 'lights_on', count: 1 },
    ])
  })

  it('reads an entrance without an end-stop from its position, and only when it reports one', () => {
    const gate = (state: { position?: number }): Device => ({
      id: 'gate',
      name: 'Gate',
      online: true,
      endpoints: [
        {
          id: 'main',
          name: 'Gate',
          type: 'gate',
          capabilities: { cover: { features: { kind: 'gate', position: true, stop: true }, state: { ...state, motion: 'stopped' } } },
        },
      ],
    })
    expect(homeGlance(home([gate({ position: 40 })]))).toEqual([{ kind: 'open', names: ['Gate'] }])
    expect(homeGlance(home([gate({ position: 0 })]))).toEqual([])
    expect(homeGlance(home([gate({})]))).toEqual([])
  })

  it('leaves out devices that are not responding, and everything while not live', () => {
    let data = home([chargerDevice({ online: false })])
    data = applyStateChange(data, { target: 'living_room_light/main', capability: 'on_off', state: { on: true } })
    expect(homeGlance(data)).toEqual([{ kind: 'lights_on', count: 1 }])
    expect(homeGlance(applyAvailability(data, { device_id: 'living_room_light', online: false }))).toEqual([])
    expect(homeGlance(markUnsynced(data))).toEqual([])
    expect(homeGlance(EMPTY_DEVICE_DATA)).toEqual([])
  })
})

describe('driftOffset', () => {
  it('stays near the centre, moves every minute and takes hours to repeat', () => {
    const seen = new Set<string>()
    let previous = driftOffset(-1)
    for (let minute = 0; minute < 13 * 17; minute += 1) {
      const offset = driftOffset(minute)
      expect(Math.abs(offset.x)).toBeLessThanOrEqual(DRIFT_X)
      expect(Math.abs(offset.y)).toBeLessThanOrEqual(DRIFT_Y)
      expect(offset).not.toEqual(previous)
      // A step is a nudge, never a jump across the screen.
      expect(Math.abs(offset.x - previous.x)).toBeLessThanOrEqual(DRIFT_X / 2)
      expect(Math.abs(offset.y - previous.y)).toBeLessThanOrEqual(DRIFT_Y / 2)
      seen.add(`${String(offset.x)},${String(offset.y)}`)
      previous = offset
    }
    expect(seen.size).toBeGreaterThan(150)
    expect(driftOffset(13 * 17)).toEqual(driftOffset(0))
    expect(driftOffset(0)).toEqual({ x: 0, y: 0 })
  })
})

describe('isNight', () => {
  it('is night from 22:00 until 07:00', () => {
    const at = (hour: number, minute = 0) => isNight(new Date(2026, 0, 15, hour, minute))
    expect(at(21, 59)).toBe(false)
    expect(at(22)).toBe(true)
    expect(at(3)).toBe(true)
    expect(at(6, 59)).toBe(true)
    expect(at(7)).toBe(false)
    expect(at(13)).toBe(false)
  })
})

describe('countdown', () => {
  it('counts whole seconds up and the part left down', () => {
    expect(countdown(46_000, 1_000, 45)).toEqual({ seconds: 45, fraction: 1 })
    expect(countdown(46_000, 23_500, 45)).toEqual({ seconds: 23, fraction: 0.5 })
    expect(countdown(46_000, 45_100, 45)).toMatchObject({ seconds: 1 })
    expect(countdown(46_000, 50_000, 45)).toEqual({ seconds: 0, fraction: 0 })
    // A restarted or odd wait never overflows the bar.
    expect(countdown(100_000, 0, 45).fraction).toBe(1)
    expect(countdown(10_000, 0, 0).fraction).toBe(0)
  })
})
