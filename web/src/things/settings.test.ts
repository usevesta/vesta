import { describe, expect, it } from 'vitest'

import { decodeDeviceSettings, pinStepAfter, settingsProblemOf, type PinStep } from '@/things/settings'

const TEXT = { en: 'Key', es: 'Clave' }

describe("a thing's settings as the home describes them", () => {
  it('reads switches and secrets', () => {
    expect(
      decodeDeviceSettings({
        settings: [
          { key: 'solar', label: TEXT, help: [TEXT], value: { kind: 'switch', on: true } },
          { key: 'cloud_key', label: TEXT, help: [], value: { kind: 'secret', set: false, max_chars: 512 } },
        ],
      }),
    ).toEqual({
      settings: [
        { key: 'solar', label: TEXT, help: [TEXT], value: { kind: 'switch', on: true } },
        { key: 'cloud_key', label: TEXT, help: [], value: { kind: 'secret', set: false, max_chars: 512 } },
      ],
    })
  })

  it('leaves out what it cannot show, and never a value of a secret', () => {
    const decoded = decodeDeviceSettings({
      settings: [
        { key: 'later', label: TEXT, value: { kind: 'slider', at: 3 } },
        { key: '', label: TEXT, value: { kind: 'switch', on: true } },
        { key: 'bad_label', label: 'Key', value: { kind: 'switch', on: true } },
        { key: 'bad_secret', label: TEXT, value: { kind: 'secret', set: true, max_chars: 0 } },
        // A home that sent a secret's value would still not get it shown.
        { key: 'cloud_key', label: TEXT, help: [TEXT, 'oops'], value: { kind: 'secret', set: true, max_chars: 64, value: 'SECRET' } },
      ],
    })
    expect(decoded).toEqual({
      settings: [{ key: 'cloud_key', label: TEXT, help: [], value: { kind: 'secret', set: true, max_chars: 64 } }],
    })
    expect(JSON.stringify(decoded)).not.toContain('SECRET')
    expect(decodeDeviceSettings({ settings: 'none' })).toBeNull()
    expect(decodeDeviceSettings(null)).toBeNull()
  })

  it("says what the home's refusals mean", () => {
    expect(settingsProblemOf('pin_wrong')).toBe('pin_wrong')
    expect(settingsProblemOf('unknown_device')).toBe('gone')
    expect(settingsProblemOf('not_accepted')).toBe('not_accepted')
    expect(settingsProblemOf('not_checked')).toBe('not_checked')
    expect(settingsProblemOf('try_later')).toBe('try_later')
    expect(settingsProblemOf('save_failed')).toBe('failed')
    expect(settingsProblemOf('something_new')).toBe('failed')
    expect(settingsProblemOf(null)).toBe('failed')
  })

  it('turns the PIN refusals into what the pad shows', () => {
    const asking: PinStep = { mode: 'enter', problem: null, retryAt: null }
    expect(pinStepAfter(asking, 'pin_not_set', null)).toEqual({ mode: 'choose', problem: null, retryAt: null })
    expect(pinStepAfter(asking, 'pin_wrong', null)).toEqual({ mode: 'enter', problem: 'wrong', retryAt: null })
    expect(pinStepAfter(asking, 'pin_locked', '2026-11-30T10:00:00Z')).toEqual({
      mode: 'enter',
      problem: 'locked',
      retryAt: '2026-11-30T10:00:00Z',
    })
    expect(pinStepAfter({ ...asking, mode: 'choose' }, 'pin_invalid', null)).toEqual({
      mode: 'choose',
      problem: 'invalid',
      retryAt: null,
    })
    expect(pinStepAfter(asking, 'pin_unknown', null)).toBeNull()
    expect(pinStepAfter(asking, 'not_accepted', null)).toBeNull()
  })
})
