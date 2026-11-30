import { describe, expect, it } from 'vitest'

import {
  decodeDashboard,
  decodePairingStatus,
  decodePhone,
  decodePhoneList,
  decodeQrMatrix,
  decodeServerMessage,
} from '@/api/protocol'
import { makeTarget, parseTarget } from '@/api/target'
import { sampleDevices } from '@/live/test-fixtures'

describe('decodeServerMessage', () => {
  it('accepts every message type the home sends', () => {
    const snapshot = { type: 'snapshot', devices: sampleDevices() }
    expect(decodeServerMessage(snapshot)).toEqual(snapshot)

    const state = { type: 'state', target: 'living_room_fan/light', capability: 'level', state: { level: 80 } }
    expect(decodeServerMessage(state)).toEqual(state)

    const event = { type: 'event', target: 'front_doorbell/main', event: 'doorbell.pressed', at: '2026-01-01T12:00:00Z' }
    expect(decodeServerMessage(event)).toEqual(event)

    const availability = { type: 'availability', device_id: 'living_room_fan', online: false }
    expect(decodeServerMessage(availability)).toEqual(availability)

    const changed = { type: 'dashboard_changed', revision: '5f2c9a0e7b1d4c38' }
    expect(decodeServerMessage(changed)).toEqual(changed)

    expect(decodeServerMessage({ type: 'command_result', request_id: 'c-1', ok: true })).toEqual({
      type: 'command_result',
      request_id: 'c-1',
      ok: true,
    })
    expect(
      decodeServerMessage({
        type: 'command_result',
        request_id: 'c-2',
        ok: false,
        error: { code: 'rejected', reason: 'confirmation_required' },
      }),
    ).toEqual({
      type: 'command_result',
      request_id: 'c-2',
      ok: false,
      error: { code: 'rejected', reason: 'confirmation_required' },
    })
  })

  it('drops unknown or malformed messages', () => {
    for (const bad of [
      null,
      'snapshot',
      [],
      {},
      { type: 'hello' },
      { type: 'snapshot' },
      { type: 'state', target: 'a/main', capability: 'teleport', state: {} },
      { type: 'state', target: 'a/main', capability: 'trigger', state: {} },
      { type: 'state', target: 'a/main', capability: 'level', state: 80 },
      { type: 'event', target: 'a/main', event: 'doorbell.exploded', at: 'now' },
      { type: 'availability', device_id: 'a', online: 'yes' },
      { type: 'command_result', ok: true },
      { type: 'dashboard_changed' },
      { type: 'dashboard_changed', revision: '' },
      { type: 'dashboard_changed', revision: 7 },
    ]) {
      expect(decodeServerMessage(bad), JSON.stringify(bad)).toBeNull()
    }
  })

  it('keeps what it understands from a newer home', () => {
    const decoded = decodeServerMessage({
      type: 'snapshot',
      devices: [
        {
          id: 'kitchen',
          name: 'Kitchen',
          online: true,
          endpoints: [
            { id: 'main', name: 'Kitchen Light', type: 'light', capabilities: { on_off: { state: { on: true } }, sparkle: {} } },
            { id: 'robot', name: 'Robot', type: 'robot_arm', capabilities: {} },
          ],
        },
        { id: 'broken' },
      ],
    })
    expect(decoded).toEqual({
      type: 'snapshot',
      devices: [
        {
          id: 'kitchen',
          name: 'Kitchen',
          online: true,
          endpoints: [{ id: 'main', name: 'Kitchen Light', type: 'light', capabilities: { on_off: { state: { on: true } } } }],
        },
      ],
    })
  })

  it('rejects capabilities that miss their features', () => {
    const decoded = decodeServerMessage({
      type: 'snapshot',
      devices: [
        {
          id: 'fan',
          name: 'Fan',
          online: true,
          endpoints: [{ id: 'main', name: 'Fan', type: 'fan', capabilities: { fan: { state: { speed: 1 } } } }],
        },
      ],
    })
    expect(decoded).toEqual({ type: 'snapshot', devices: [{ id: 'fan', name: 'Fan', online: true, endpoints: [] }] })
  })

  it('keeps the names of rooms, and skips rooms it cannot read', () => {
    const decoded = decodeServerMessage({
      type: 'snapshot',
      devices: [],
      rooms: [{ id: 'guest_room', name: 'Habitación de invitados' }, { id: 3 }, 'kitchen'],
    })
    expect(decoded).toEqual({ type: 'snapshot', devices: [], rooms: [{ id: 'guest_room', name: 'Habitación de invitados' }] })
    // An older home sends none.
    expect(decodeServerMessage({ type: 'snapshot', devices: [] })).toEqual({ type: 'snapshot', devices: [] })
  })

  it('turns unknown failures into a generic device error and never keeps raw messages', () => {
    expect(
      decodeServerMessage({ type: 'command_result', request_id: 'c-3', ok: false, error: { code: 'meltdown' } }),
    ).toEqual({ type: 'command_result', request_id: 'c-3', ok: false, error: { code: 'device' } })
    expect(
      decodeServerMessage({
        type: 'command_result',
        request_id: 'c-4',
        ok: false,
        error: { code: 'device', message: 'relay 192.0.2.1 refused' },
      }),
    ).toEqual({ type: 'command_result', request_id: 'c-4', ok: false, error: { code: 'device' } })
  })
})

describe('decodeDashboard', () => {
  const dashboard = {
    schema_version: 1,
    theme: { preset: 'glass-dark', auto_dark_mode: true, touch_scale: 'large' },
    kiosk: {
      screensaver_timeout_sec: 120,
      wake_on: [
        { target: 'front_doorbell/main', event: 'doorbell.pressed' },
        { target: 'front_doorbell/main', event: 'occupancy.detected' },
      ],
    },
    doorbell_overlay: {
      doorbell_target: 'front_doorbell/main',
      camera_target: 'front_doorbell/main',
      open_target: 'front_door_strike/main',
      auto_dismiss_sec: 45,
    },
    pages: [
      {
        id: 'home',
        title: 'Home',
        icon: 'home',
        grid_columns: 4,
        widgets: [
          { type: 'clock-weather', col_span: 2, row_span: 1 },
          { type: 'door-button', target: 'front_door_strike/main', col_span: 2, row_span: 1, props: { label: 'Front Door' } },
          { type: 'camera-preview', target: 'front_doorbell/main', col_span: 2, row_span: 2, props: { live_webrtc: true } },
        ],
      },
    ],
  }

  it('accepts a dashboard as the home sends it', () => {
    expect(decodeDashboard(dashboard)).toEqual(dashboard)
  })

  it('skips wake events this version does not know', () => {
    const decoded = decodeDashboard({
      ...dashboard,
      kiosk: { screensaver_timeout_sec: 60, wake_on: [{ target: 'a/main', event: 'garden.gnome' }] },
    })
    expect(decoded?.kiosk).toEqual({ screensaver_timeout_sec: 60, wake_on: [] })
  })

  it('rejects broken dashboards', () => {
    expect(decodeDashboard(null)).toBeNull()
    expect(decodeDashboard({ ...dashboard, pages: 'home' })).toBeNull()
    expect(decodeDashboard({ ...dashboard, kiosk: {} })).toBeNull()
    expect(decodeDashboard({ ...dashboard, pages: [{ id: 'x', title: 'X', grid_columns: 2, widgets: [{}] }] })).toBeNull()
    expect(decodeDashboard({ ...dashboard, doorbell_overlay: { auto_dismiss_sec: 5 } })).toBeNull()
  })
})

describe('phones', () => {
  const phone = {
    id: 'p1',
    name: 'Kitchen tablet',
    role: 'member',
    added_at: '2026-01-10T12:00:00Z',
    last_seen_at: '2026-01-10T12:30:00Z',
    connected: true,
  }
  const guest = { id: 'p2', name: 'iPhone', role: 'guest', added_at: '2026-01-10T12:00:00Z', expires_at: '2026-01-11T22:59:00Z', connected: false }
  const window = {
    role: 'guest',
    guest_until: '2026-01-11T22:59:00Z',
    qr: { size: 2, modules: '1001' },
    rotates_at: '2026-01-10T12:00:30Z',
    closes_at: '2026-01-10T12:10:00Z',
  }

  it('accepts phones and drops what does not belong', () => {
    expect(decodePhone(phone)).toEqual(phone)
    expect(decodePhone(guest)).toEqual(guest)
    // Nothing the home should never send reaches the screen.
    expect(decodePhone({ ...phone, key: 'abc' })).toEqual(phone)
    for (const bad of [null, {}, { ...phone, id: '' }, { ...phone, role: 'owner' }, { ...phone, connected: 'yes' }]) {
      expect(decodePhone(bad)).toBeNull()
    }
  })

  it('skips phones it cannot read in the list', () => {
    expect(decodePhoneList({ phones: [phone, { id: 3 }, guest] })).toEqual({ phones: [phone, guest] })
    expect(decodePhoneList({ phones: [] })).toEqual({ phones: [] })
    expect(decodePhoneList({})).toBeNull()
    expect(decodePhoneList([phone])).toBeNull()
  })

  it('accepts the two messages about phones', () => {
    expect(decodeServerMessage({ type: 'phones_changed' })).toEqual({ type: 'phones_changed' })
    expect(decodeServerMessage({ type: 'phones_changed', added: guest })).toEqual({ type: 'phones_changed', added: guest })
    // Still a reason to reload the list.
    expect(decodeServerMessage({ type: 'phones_changed', added: { id: 3 } })).toEqual({ type: 'phones_changed' })

    expect(decodeServerMessage({ type: 'pairing_alert', kind: 'code_reused', phone })).toEqual({
      type: 'pairing_alert',
      kind: 'code_reused',
      phone,
    })
    expect(decodeServerMessage({ type: 'pairing_alert', kind: 'window_closed' })).toEqual({
      type: 'pairing_alert',
      kind: 'window_closed',
    })
    for (const kind of ['pin_chosen', 'pin_changed'] as const) {
      expect(decodeServerMessage({ type: 'pairing_alert', kind })).toEqual({ type: 'pairing_alert', kind })
    }
    expect(decodeServerMessage({ type: 'pairing_alert', kind: 'something_new' })).toBeNull()
    expect(decodeServerMessage({ type: 'pairing_alert' })).toBeNull()
    // Invitations' alerts say which invitation; one that does not is dropped.
    const invitation = { id: 'inv-1', name: 'Sam', reason: 'wrong_numbers' }
    expect(decodeServerMessage({ type: 'pairing_alert', kind: 'invitation_not_let_in', invitation })).toEqual({
      type: 'pairing_alert',
      kind: 'invitation_not_let_in',
      invitation,
    })
    expect(decodeServerMessage({ type: 'pairing_alert', kind: 'invitation_answered' })).toBeNull()
    expect(decodeServerMessage({ type: 'pairing_alert', kind: 'invitations_lost' })).toEqual({
      type: 'pairing_alert',
      kind: 'invitations_lost',
    })
    // A reason this version does not know is left out, not a reason to drop the alert.
    expect(
      decodeServerMessage({ type: 'pairing_alert', kind: 'invitation_ended', invitation: { id: 'i', name: 'Sam', reason: 'new' } }),
    ).toEqual({ type: 'pairing_alert', kind: 'invitation_ended', invitation: { id: 'i', name: 'Sam' } })
  })

  it('accepts only codes that can be drawn', () => {
    expect(decodeQrMatrix({ size: 2, modules: '1001' })).toEqual({ size: 2, modules: '1001' })
    for (const bad of [{ size: 2, modules: '100' }, { size: 2, modules: '10a1' }, { size: 0, modules: '' }, { size: '2', modules: '1001' }]) {
      expect(decodeQrMatrix(bad)).toBeNull()
    }
  })

  it('reads whether a code is being shown', () => {
    // An older home does not say whether it can check its PIN: it always can.
    expect(decodePairingStatus({ available: true, pin_set: false })).toEqual({
      available: true,
      pin_set: false,
      pin_unknown: false,
    })
    expect(decodePairingStatus({ available: true, pin_set: true, pin_unknown: true })).toEqual({
      available: true,
      pin_set: true,
      pin_unknown: true,
    })
    expect(decodePairingStatus({ available: true, pin_set: true, pin_unknown: 'yes' })).toBeNull()
    expect(
      decodePairingStatus({ available: true, pin_set: true, pin_unknown: false, window, pin_retry_at: '2026-01-10T12:05:00Z' }),
    ).toEqual({
      available: true,
      pin_set: true,
      pin_unknown: false,
      window,
      pin_retry_at: '2026-01-10T12:05:00Z',
    })
    // `null` for "no code" is as good as leaving it out.
    expect(decodePairingStatus({ available: false, pin_set: true, window: null })).toEqual({
      available: false,
      pin_set: true,
      pin_unknown: false,
    })
    expect(decodePairingStatus({ available: true, pin_set: true, window: { ...window, qr: { size: 3, modules: '1' } } })).toBeNull()
    expect(decodePairingStatus({ available: true })).toBeNull()
    expect(decodePairingStatus(null)).toBeNull()
  })
})

describe('targets', () => {
  it('round-trips device and endpoint ids', () => {
    expect(makeTarget('living_room_fan', 'light')).toBe('living_room_fan/light')
    expect(parseTarget('living_room_fan/light')).toEqual({ deviceId: 'living_room_fan', endpointId: 'light' })
  })

  it('rejects malformed targets', () => {
    for (const bad of ['', 'fan', '/light', 'fan/', 'a/b/c']) expect(parseTarget(bad), bad).toBeNull()
  })
})
