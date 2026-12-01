import { describe, expect, it, vi } from 'vitest'

import { decodeArrival, shellInvitations } from '@/platform/invitations'
import type { Invoke } from '@/platform/platform'

describe('invitations on a phone', () => {
  it('reads what became of a pasted invitation strictly', () => {
    expect(decodeArrival({ result: 'arrived', id: 'a1' })).toEqual({ result: 'arrived', id: 'a1' })
    expect(decodeArrival({ result: 'arrived' })).toEqual({ result: 'not_vesta' })
    for (const result of ['damaged', 'outdated', 'code', 'not_vesta'] as const) {
      expect(decodeArrival({ result })).toEqual({ result })
    }
    expect(decodeArrival({ result: 'new' })).toEqual({ result: 'not_vesta' })
    expect(decodeArrival(null)).toEqual({ result: 'not_vesta' })
  })

  it('calls the shell with the id, and says when it did not', async () => {
    const calls: [string, unknown][] = []
    const invoke = vi.fn((command: string, args?: Record<string, unknown>) => {
      calls.push([command, args])
      if (command === 'phone_invitation_paste') return Promise.resolve({ result: 'arrived', id: 'a1' })
      if (command === 'phone_invitation_join') return Promise.reject(new Error('failed'))
      return Promise.resolve(null)
    }) as unknown as Invoke
    const invitations = shellInvitations(invoke)
    expect(await invitations.paste('https://pair.usevesta.org/p#Ag')).toEqual({ result: 'arrived', id: 'a1' })
    expect(await invitations.open('a1')).toBe(true)
    expect(await invitations.join('a1')).toBe(false)
    expect(await invitations.dismiss('a1')).toBe(true)
    expect(JSON.stringify(calls)).toBe(
      JSON.stringify([
        ['phone_invitation_paste', Object.fromEntries([['link', 'https://pair.usevesta.org/p#Ag']])],
        ['phone_invitation_open', { id: 'a1' }],
        ['phone_invitation_join', { id: 'a1' }],
        ['phone_invitation_dismiss', { id: 'a1' }],
      ]),
    )
  })
})
