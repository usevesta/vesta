import { describe, expect, it } from 'vitest'

import type { PhoneState } from '@/api/generated/phone-shell'
import {
  confirmOnThisDevice,
  decodeConfirmOutcome,
  decodeTieOutcome,
  decodeTieState,
  probePhone,
  shellPhone,
} from '@/platform/phone'
import type { Invoke } from '@/platform/platform'

const STATE: PhoneState = {
  version: 3,
  homes: [{ id: 'h1', name: 'Casa', role: 'admin', reach: 'anywhere' }],
  showing: 'h1',
  link: { state: 'connected' },
  join: { status: 'idle' },
  camera: 'app',
  dev_join: false,
  long_way: false,
}

/** Tauri rejects a command with whatever it returned as its error (often a string). */
function refuse(reason: unknown): never {
  throw reason
}

function fakeInvoke(reply: (command: string, args?: Record<string, unknown>) => unknown) {
  const calls: [string, Record<string, unknown> | undefined][] = []
  const invoke: Invoke = <T>(command: string, args?: Record<string, unknown>) => {
    calls.push([command, args])
    try {
      return Promise.resolve(reply(command, args) as T)
    } catch (error) {
      // Tauri rejects with whatever the command returned as its error.
      // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors
      return Promise.reject(error)
    }
  }
  return { invoke, calls }
}

describe('the phone shell', () => {
  it('is found only where its commands answer', async () => {
    const phone = fakeInvoke((command) => (command === 'phone_state' ? STATE : null))
    const found = await probePhone(phone.invoke)
    expect(found?.state).toEqual(STATE)
    expect(phone.calls).toEqual([['phone_state', { after: null }]])

    // The wall panel's shell has no such command; a browser has no shell.
    const panel = fakeInvoke(() => {
      throw new Error('command phone_state not found')
    })
    expect(await probePhone(panel.invoke)).toBeNull()
    const odd = fakeInvoke(() => ({ hello: 'world' }))
    expect(await probePhone(odd.invoke)).toBeNull()
  })

  it('calls the phone commands with what they take', async () => {
    const shell = fakeInvoke((command) => {
      switch (command) {
        case 'phone_state':
          return STATE
        case 'phone_join':
          return { outcome: 'code_used' }
        case 'phone_remove':
          return refuse('not_found')
        default:
          return null
      }
    })
    const phone = shellPhone(shell.invoke)
    await phone.state(3)
    expect(await phone.join('https://pair.usevesta.com/p#x')).toEqual({ outcome: 'code_used' })
    expect(await phone.show('h1')).toBe(true)
    expect(await phone.remove('h1')).toBe(false)
    await phone.dismiss()
    const expected: [string, Record<string, unknown> | undefined][] = [
      ['phone_state', { after: 3 }],
      ['phone_join', { link: 'https://pair.usevesta.com/p#x' }],
      ['phone_show', { home: 'h1' }],
      ['phone_remove', { home: 'h1' }],
      ['phone_dismiss', undefined],
    ]
    expect(shell.calls).toEqual(expected)
  })

  it("reads the camera permission and one code through the system's scanner", async () => {
    let permission: unknown = { camera: 'prompt' }
    let scan: () => unknown = () => ({ content: 'https://pair.usevesta.com/p#y', format: 'QR_CODE' })
    const shell = fakeInvoke((command) => {
      if (command.endsWith('check_permissions') || command.endsWith('request_permissions')) return permission
      if (command.endsWith('|scan')) return scan()
      return null
    })
    const camera = shellPhone(shell.invoke).cameras.system
    expect(await camera.access()).toBe('ask')
    permission = { camera: 'prompt-with-rationale' }
    expect(await camera.ask()).toBe('ask')
    permission = { camera: 'denied' }
    expect(await camera.access()).toBe('refused')
    permission = { camera: 'granted' }
    expect(await camera.access()).toBe('granted')

    expect(await camera.scan()).toEqual({ kind: 'read', text: 'https://pair.usevesta.com/p#y' })
    expect(shell.calls.at(-1)).toEqual(['plugin:barcode-scanner|scan', { windowed: true, formats: ['QR_CODE'] }])
    scan = () => {
      return refuse('cancelled')
    }
    expect(await camera.scan()).toEqual({ kind: 'cancelled' })
    scan = () => {
      return refuse('No permission to use camera')
    }
    expect(await camera.scan()).toEqual({ kind: 'failed' })
    scan = () => ({ format: 'QR_CODE' })
    expect(await camera.scan()).toEqual({ kind: 'failed' })
  })

  it("on Android, asks the app for the camera, and its own scanner reads into the join", async () => {
    let access: unknown = 'ask'
    let scans: unknown[] = []
    const shell = fakeInvoke((command) => {
      if (command === 'phone_camera') return access
      if (command === 'phone_scan') return scans.shift()
      if (command === 'plugin:barcode-scanner|scan') return { content: 'https://pair.usevesta.com/p#z' }
      return null
    })
    const camera = shellPhone(shell.invoke).cameras.app
    expect(await camera.access()).toBe('ask')
    access = 'granted'
    expect(await camera.ask()).toBe('granted')
    access = 'something new'
    expect(await camera.access()).toBe('refused')
    await camera.openSettings()

    // The app's own scanner read a code and the shell joined: the page gets no link.
    scans = [{ result: 'read', outcome: { outcome: 'code_used' } }]
    expect(await camera.scan()).toEqual({ kind: 'handed' })
    scans = [{ result: 'cancelled' }]
    expect(await camera.scan()).toEqual({ kind: 'cancelled' })
    scans = [{ result: 'refused' }]
    expect(await camera.scan()).toEqual({ kind: 'refused' })
    scans = [{ result: 'failed' }]
    expect(await camera.scan()).toEqual({ kind: 'failed' })
    expect(shell.calls.filter(([command]) => command.startsWith('plugin:'))).toEqual([])
    expect(shell.calls.slice(0, 4)).toEqual([
      ['phone_camera', { ask: false }],
      ['phone_camera', { ask: true }],
      ['phone_camera', { ask: false }],
      ['phone_camera_settings', undefined],
    ])
    await camera.cancel()
    expect(shell.calls.at(-1)).toEqual(['phone_scan_cancel', undefined])
  })

  it("on Android, Google's scanner reads only when the app says so, and the app's reads if it fails", async () => {
    let plugin: () => unknown = () => ({ content: 'https://pair.usevesta.com/p#z' })
    let scans: unknown[] = [{ result: 'use_system' }]
    const shell = fakeInvoke((command) => {
      if (command === 'phone_scan') return scans.shift()
      if (command === 'plugin:barcode-scanner|scan') return plugin()
      return null
    })
    const camera = shellPhone(shell.invoke).cameras.app
    expect(await camera.scan()).toEqual({ kind: 'read', text: 'https://pair.usevesta.com/p#z' })
    expect(shell.calls.map(([command]) => command)).toEqual(['phone_scan', 'plugin:barcode-scanner|scan'])
    expect(shell.calls[0]).toEqual(['phone_scan', { systemFailed: false }])

    // Google's did not start: the app's own reads at once.
    shell.calls.length = 0
    plugin = () => refuse('the camera is not available')
    scans = [{ result: 'use_system' }, { result: 'read', outcome: { outcome: 'joined', home: 'h', name: 'Casa' } }]
    expect(await camera.scan()).toEqual({ kind: 'handed' })
    expect(shell.calls).toEqual([
      ['phone_scan', { systemFailed: false }],
      ['plugin:barcode-scanner|scan', { windowed: true, formats: ['QR_CODE'] }],
      ['phone_scan', { systemFailed: true }],
    ])

    // A cancel goes to whichever scanner is reading.
    shell.calls.length = 0
    const gate: { release?: () => void } = {}
    const pending = new Promise<unknown>((resolve) => {
      gate.release = () => {
        resolve({ content: 'x' })
      }
    })
    plugin = () => pending
    scans = [{ result: 'use_system' }]
    const scanning = camera.scan()
    await Promise.resolve()
    await Promise.resolve()
    await camera.cancel()
    expect(shell.calls.at(-1)).toEqual(['plugin:barcode-scanner|cancel', undefined])
    gate.release?.()
    await scanning
  })

  it('a failed join is "that did not work", never a hang', async () => {
    const shell = fakeInvoke(() => {
      return refuse('failed')
    })
    expect(await shellPhone(shell.invoke).join('x')).toEqual({ outcome: 'failed' })
    await expect(shellPhone(shell.invoke).state()).rejects.toBeDefined()
  })
})

describe('the phone’s own check before a sensitive command', () => {
  const REQUEST = {
    request_id: 'c-1',
    target: 'garage_door/main',
    command: { capability: 'cover', action: 'open' },
    confirmed: true,
  } as const

  it('hands the app the sentence, its cancel button and the command, and returns its answer', async () => {
    const answer = { outcome: 'sent', result: { request_id: 'c-1', ok: true } }
    const phone = fakeInvoke(() => answer)
    const outcome = await shellPhone(phone.invoke).confirmCommand('Confirm it’s you to open Garage', 'Cancel', REQUEST)
    expect(outcome).toEqual(answer)
    expect(phone.calls).toEqual([
      ['phone_confirm_command', { prompt: 'Confirm it’s you to open Garage', cancel: 'Cancel', request: REQUEST }],
    ])
  })

  it('fails closed: an error, or anything it does not know, confirms nothing', async () => {
    const failing = fakeInvoke(() => refuse('this phone could not do that'))
    expect(await shellPhone(failing.invoke).confirmCommand('x', 'Cancel', REQUEST)).toEqual({ outcome: 'cannot_check' })
    for (const odd of [null, 'sent', {}, { outcome: 'sent' }, { outcome: 'sent', result: { ok: 'yes' } }, { outcome: 'ok' }]) {
      expect(decodeConfirmOutcome(odd)).toEqual({ outcome: 'cannot_check' })
    }
  })

  it('reads every answer the app gives', () => {
    for (const outcome of [
      'unavailable',
      'cancelled',
      'not_set_up',
      'no_screen_lock',
      'locked_out',
      'not_recognised',
      'cannot_check',
      'not_tied',
      'changed',
      'not_allowed',
      'not_sent',
      'home_too_old',
      'unanswered',
    ] as const) {
      expect(decodeConfirmOutcome({ outcome })).toEqual({ outcome })
    }
  })

  it('asks the app whether the check is tied for a home, and ties it with what it takes', async () => {
    const phone = fakeInvoke((command) =>
      command === 'phone_tie_status' ? 'changed' : { outcome: 'refused', error: 'pin_locked', retry_after: 30 },
    )
    const shell = shellPhone(phone.invoke)
    expect(await shell.tieStatus('h1')).toBe('changed')
    expect(await shell.tie('h1', '2468', 'Confirm it’s you to open doors from this phone', 'Cancel')).toEqual({
      outcome: 'refused',
      error: 'pin_locked',
      retry_after: 30,
    })
    expect(phone.calls).toEqual([
      ['phone_tie_status', { id: 'h1' }],
      ['phone_tie', { id: 'h1', pin: '2468', prompt: 'Confirm it’s you to open doors from this phone', cancel: 'Cancel' }],
    ])
    const failing = shellPhone(fakeInvoke(() => refuse('no')).invoke)
    expect(await failing.tieStatus('h1')).toBe('tied')
    expect(await failing.tie('h1', null, 'x', 'Cancel')).toEqual({ outcome: 'failed' })
  })

  it('asks the app for a vibration, and never fails where there is none', async () => {
    const phone = fakeInvoke(() => null)
    await shellPhone(phone.invoke).vibrate()
    expect(phone.calls).toEqual([['phone_vibrate', undefined]])
    await expect(shellPhone(fakeInvoke(() => refuse('not allowed')).invoke).vibrate()).resolves.toBeUndefined()
  })

  it('reads the tie strictly: nothing it does not know shows a notice or counts as tied', () => {
    for (const state of ['tied', 'not_tied', 'changed', 'not_needed', 'unavailable'] as const) {
      expect(decodeTieState(state)).toBe(state)
    }
    for (const odd of [null, 'maybe', 3, {}]) expect(decodeTieState(odd)).toBe('tied')
    for (const outcome of ['tied', 'not_needed', 'home_too_old', 'failed'] as const) {
      expect(decodeTieOutcome({ outcome })).toEqual({ outcome })
    }
    expect(decodeTieOutcome({ outcome: 'not_confirmed', why: { outcome: 'cancelled' } })).toEqual({
      outcome: 'not_confirmed',
      why: { outcome: 'cancelled' },
    })
    expect(decodeTieOutcome({ outcome: 'not_confirmed', why: 'odd' })).toEqual({
      outcome: 'not_confirmed',
      why: { outcome: 'cannot_check' },
    })
    expect(decodeTieOutcome({ outcome: 'refused', error: 'at_home_only' })).toEqual({
      outcome: 'refused',
      error: 'at_home_only',
    })
    expect(decodeTieOutcome({ outcome: 'refused', error: 'pin_locked', retry_after: -1 })).toEqual({
      outcome: 'refused',
      error: 'pin_locked',
    })
    for (const odd of [null, 'tied', {}, { outcome: 'refused' }, { outcome: 'odd' }]) {
      expect(decodeTieOutcome(odd)).toEqual({ outcome: 'failed' })
    }
  })

  it('asks the phone wherever it may be one, and confirms on screen only in a browser or on the wall panel', async () => {
    // A browser: no app at all.
    const browser = fakeInvoke(() => refuse('no app'))
    expect(await confirmOnThisDevice(browser.invoke, false, 'x', 'Cancel', REQUEST)).toEqual({ outcome: 'unavailable' })
    expect(browser.calls).toEqual([])

    // The phone: its answer, whatever the page thought it was.
    const phone = fakeInvoke((command) => (command === 'phone_confirm_command' ? { outcome: 'not_recognised' } : refuse('not allowed')))
    expect(await confirmOnThisDevice(phone.invoke, true, 'x', 'Cancel', REQUEST)).toEqual({ outcome: 'not_recognised' })

    // The phone that cannot check stays "cannot check": its page may not
    // use the wall panel's commands.
    const cannot = fakeInvoke((command) => (command === 'phone_confirm_command' ? { outcome: 'cannot_check' } : refuse('not allowed')))
    expect(await confirmOnThisDevice(cannot.invoke, true, 'x', 'Cancel', REQUEST)).toEqual({ outcome: 'cannot_check' })

    // The app with the home inside (the wall panel): no phone commands, the
    // panel's answer.
    const panel = fakeInvoke((command) => (command === 'kiosk_capabilities' ? { keep_awake: true } : refuse('not allowed')))
    expect(await confirmOnThisDevice(panel.invoke, true, 'x', 'Cancel', REQUEST)).toEqual({ outcome: 'unavailable' })

    // Neither answers: nothing is sent.
    const neither = fakeInvoke(() => refuse('not allowed'))
    expect(await confirmOnThisDevice(neither.invoke, true, 'x', 'Cancel', REQUEST)).toEqual({ outcome: 'cannot_check' })
  })
})
