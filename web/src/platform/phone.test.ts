import { describe, expect, it } from 'vitest'

import type { PhoneState } from '@/api/generated/phone-shell'
import { probePhone, shellPhone } from '@/platform/phone'
import type { Invoke } from '@/platform/platform'

const STATE: PhoneState = {
  version: 3,
  homes: [{ id: 'h1', name: 'Casa', role: 'admin' }],
  showing: 'h1',
  link: { state: 'connected' },
  join: { status: 'idle' },
  camera: true,
  dev_join: false,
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

  it('reads the camera permission and one code through the scanner', async () => {
    let permission: unknown = { camera: 'prompt' }
    let scan: () => unknown = () => ({ content: 'https://pair.usevesta.com/p#y', format: 'QR_CODE' })
    const shell = fakeInvoke((command) => {
      if (command.endsWith('check_permissions') || command.endsWith('request_permissions')) return permission
      if (command.endsWith('|scan')) return scan()
      return null
    })
    const { camera } = shellPhone(shell.invoke)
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

  it('a failed join is "that did not work", never a hang', async () => {
    const shell = fakeInvoke(() => {
      return refuse('failed')
    })
    expect(await shellPhone(shell.invoke).join('x')).toEqual({ outcome: 'failed' })
    await expect(shellPhone(shell.invoke).state()).rejects.toBeDefined()
  })
})
