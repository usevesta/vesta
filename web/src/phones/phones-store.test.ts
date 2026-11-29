import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import type { PairingStatus, Phone } from '@/api/generated'
import { createDemoPhonesApi, DEMO_CODES } from '@/demo/demo-phones'
import type { PhonesApi, PhonesEvent } from '@/phones/api'
import {
  chooseGrant,
  closeAddFlow,
  connectPhones,
  loadPhones,
  openAddFlow,
  removePhone,
  renamePhone,
  restartAddFlow,
  showCodeAgain,
  submitPin,
  usePhonesStore,
} from '@/phones/phones-store'

const flow = () => usePhonesStore.getState().flow
const GUEST_UNTIL = '2026-01-11T22:59:00.000Z'

function demo(options: Parameters<typeof createDemoPhonesApi>[0] = {}) {
  return createDemoPhonesApi({ phones: [], ...options })
}

/** A home whose answers the test decides, with a way to send its messages. */
function scripted(overrides: Partial<PhonesApi> = {}) {
  let listener: ((event: PhonesEvent) => void) | null = null
  const status: PairingStatus = { available: true, pin_set: true }
  const api: PhonesApi = {
    list: vi.fn(() => Promise.resolve([])),
    rename: vi.fn(() => Promise.resolve(null)),
    remove: vi.fn(() => Promise.resolve(true)),
    pairingStatus: vi.fn(() => Promise.resolve<PairingStatus | null>(status)),
    openPairing: vi.fn(() => Promise.resolve({ ok: false as const, problem: 'failed' as const })),
    closePairing: vi.fn(() => Promise.resolve()),
    setPin: vi.fn(() => Promise.resolve({ ok: true as const })),
    subscribe: (next) => {
      listener = next
      return () => {
        listener = null
      }
    },
    ...overrides,
  }
  return { api, send: (event: PhonesEvent) => listener?.(event) }
}

const PHONE: Phone = { id: 'p1', name: 'iPhone', role: 'member', added_at: '2026-01-10T12:00:00Z', connected: true }

describe('adding a phone', () => {
  let disconnect: () => void = () => undefined

  beforeEach(() => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date('2026-01-10T12:00:00Z'))
  })

  afterEach(() => {
    disconnect()
    vi.useRealTimers()
  })

  it('walks from "who is it for" through a new PIN to the code and the added phone', async () => {
    disconnect = connectPhones(demo({ joinAfterMs: 5_000 }))
    await openAddFlow()
    expect(flow()).toEqual({ step: 'who', busy: false, failed: false })

    await chooseGrant({ role: 'member' })
    expect(flow()).toMatchObject({ step: 'pin', mode: 'choose', problem: null })

    await submitPin('2468')
    expect(flow()).toMatchObject({ step: 'code', grant: { role: 'member' } })
    expect(usePhonesStore.getState().pinSet).toBe(true)

    await vi.advanceTimersByTimeAsync(5_000)
    expect(flow()).toMatchObject({ step: 'added', phone: { name: 'iPhone', role: 'member' } })
    expect(usePhonesStore.getState().phones.map((phone) => phone.name)).toEqual(['iPhone'])
  })

  it('gives the new phone a friendly name and can undo the addition', async () => {
    disconnect = connectPhones(demo({ joinAfterMs: 1_000 }))
    await openAddFlow()
    await chooseGrant({ role: 'guest', until: GUEST_UNTIL })
    await vi.advanceTimersByTimeAsync(1_000)
    const added = flow()
    if (added?.step !== 'added') throw new Error('expected the added step')
    expect(added.phone).toMatchObject({ role: 'guest', expires_at: GUEST_UNTIL })

    expect(await renamePhone(added.phone.id, "  Sam's phone ")).toBe(true)
    expect(flow()).toMatchObject({ step: 'added', phone: { name: "Sam's phone" } })
    expect(usePhonesStore.getState().phones[0]?.name).toBe("Sam's phone")

    expect(await removePhone(added.phone.id)).toBe(true)
    expect(usePhonesStore.getState().phones).toEqual([])
  })

  it('lets a guest in without any PIN', async () => {
    disconnect = connectPhones(demo())
    await openAddFlow()
    await chooseGrant({ role: 'guest', until: GUEST_UNTIL })
    expect(flow()).toMatchObject({ step: 'code', grant: { role: 'guest' }, window: { guest_until: GUEST_UNTIL } })
  })

  it('says when the PIN is wrong, then when to try again once it is locked', async () => {
    disconnect = connectPhones(demo({ maxWrongPins: 2, lockMs: 30_000 }))
    await openAddFlow()
    await chooseGrant({ role: 'admin' })
    await submitPin('2468')
    restartAddFlow()

    await chooseGrant({ role: 'admin' })
    expect(flow()).toMatchObject({ step: 'pin', mode: 'enter' })
    await submitPin('0000')
    expect(flow()).toMatchObject({ step: 'pin', mode: 'enter', problem: 'wrong' })
    await submitPin('1111')
    expect(flow()).toMatchObject({ step: 'pin', problem: 'locked', retryAt: '2026-01-10T12:00:30.000Z' })

    // Still locked when coming back to the pad.
    restartAddFlow()
    await chooseGrant({ role: 'admin' })
    expect(flow()).toMatchObject({ step: 'pin', problem: 'locked', retryAt: '2026-01-10T12:00:30.000Z' })

    await vi.advanceTimersByTimeAsync(31_000)
    await submitPin('2468')
    expect(flow()).toMatchObject({ step: 'code' })
  })

  it('swaps the code when it rotates and says so when it went away', async () => {
    disconnect = connectPhones(demo({ joinAfterMs: 3_600_000, rotateEveryMs: 30_000, closeAfterMs: 70_000 }))
    await openAddFlow()
    await chooseGrant({ role: 'guest', until: GUEST_UNTIL })
    expect(flow()).toMatchObject({ step: 'code', window: { qr: DEMO_CODES[0] } })

    await vi.advanceTimersByTimeAsync(31_000)
    expect(flow()).toMatchObject({ step: 'code', window: { qr: DEMO_CODES[1] } })

    await vi.advanceTimersByTimeAsync(60_000)
    expect(flow()).toEqual({ step: 'closed', grant: { role: 'guest', until: GUEST_UNTIL } })

    await showCodeAgain()
    expect(flow()).toMatchObject({ step: 'code' })
  })

  it('asks for the PIN again before showing the code again to someone who lives here', async () => {
    const { api, send } = scripted()
    disconnect = connectPhones(api)
    usePhonesStore.setState({ pinSet: true, flow: { step: 'closed', grant: { role: 'member' } } })
    await showCodeAgain()
    expect(flow()).toMatchObject({ step: 'pin', mode: 'enter', grant: { role: 'member' } })
    send({ type: 'pairing_alert', kind: 'window_closed' })
    expect(flow()).toMatchObject({ step: 'pin' })
  })

  it('keeps the code while the home cannot be asked, and tries again', async () => {
    const demoApi = demo({ joinAfterMs: 3_600_000 })
    let down = false
    disconnect = connectPhones({
      ...demoApi,
      pairingStatus: () => (down ? Promise.resolve(null) : demoApi.pairingStatus()),
    })
    await openAddFlow()
    await chooseGrant({ role: 'guest', until: GUEST_UNTIL })
    down = true
    await vi.advanceTimersByTimeAsync(31_000)
    expect(flow()).toMatchObject({ step: 'code', window: { qr: DEMO_CODES[0] } })
    down = false
    await vi.advanceTimersByTimeAsync(3_000)
    expect(flow()).toMatchObject({ step: 'code', window: { qr: DEMO_CODES[1] } })
  })

  it('stops the code when the screen is left', async () => {
    const demoApi = demo()
    const closePairing = vi.fn(demoApi.closePairing)
    disconnect = connectPhones({ ...demoApi, closePairing })
    await openAddFlow()
    await chooseGrant({ role: 'guest', until: GUEST_UNTIL })
    expect(closePairing).not.toHaveBeenCalled()

    closeAddFlow()
    expect(flow()).toBeNull()
    expect(closePairing).toHaveBeenCalledTimes(1)
    expect((await demoApi.pairingStatus())?.window).toBeUndefined()

    // Nobody joins a closed screen.
    await vi.advanceTimersByTimeAsync(60_000)
    expect(flow()).toBeNull()
    expect(await demoApi.list()).toEqual([])
  })

  it('warns when someone else used the code and offers the phone that used it', async () => {
    const window = { role: 'member' as const, qr: DEMO_CODES[0] ?? { size: 1, modules: '1' }, rotates_at: '2026-01-10T12:00:30Z', closes_at: '2026-01-10T12:10:00Z' }
    const { api, send } = scripted({
      openPairing: () => Promise.resolve({ ok: true, status: { available: true, pin_set: true, window } }),
    })
    disconnect = connectPhones(api)
    await openAddFlow()
    await chooseGrant({ role: 'member' })
    await submitPin('2468')
    expect(flow()).toMatchObject({ step: 'code' })

    send({ type: 'phones_changed', added: PHONE })
    expect(flow()).toEqual({ step: 'added', phone: PHONE })
    send({ type: 'pairing_alert', kind: 'code_reused' })
    expect(flow()).toEqual({ step: 'reused', phone: PHONE })

    // The warning shows even when the screen was already closed.
    closeAddFlow()
    send({ type: 'pairing_alert', kind: 'code_reused', phone: PHONE })
    expect(flow()).toEqual({ step: 'reused', phone: PHONE })
  })

  it('says plainly when phones cannot be added from this screen', async () => {
    const unavailable = scripted({ pairingStatus: () => Promise.resolve({ available: false, pin_set: false }) })
    disconnect = connectPhones(unavailable.api)
    await openAddFlow()
    expect(flow()).toEqual({ step: 'unavailable' })
    disconnect()

    const unreachable = scripted({ pairingStatus: () => Promise.resolve(null) })
    disconnect = connectPhones(unreachable.api)
    await openAddFlow()
    expect(flow()).toEqual({ step: 'unavailable' })
    disconnect()

    const noLink = scripted({ openPairing: () => Promise.resolve({ ok: false, problem: 'unavailable' }) })
    disconnect = connectPhones(noLink.api)
    await openAddFlow()
    await chooseGrant({ role: 'guest', until: GUEST_UNTIL })
    expect(flow()).toEqual({ step: 'unavailable' })
  })

  it('lets the person try again when the code could not be shown', async () => {
    const { api } = scripted()
    disconnect = connectPhones(api)
    await openAddFlow()
    await chooseGrant({ role: 'guest', until: GUEST_UNTIL })
    expect(flow()).toEqual({ step: 'who', busy: false, failed: true })
  })
})

describe('the list of phones', () => {
  it('loads, and reloads when the home says it changed', async () => {
    const list = vi.fn(() => Promise.resolve<Phone[] | null>([PHONE]))
    const { api, send } = scripted({ list })
    const disconnect = connectPhones(api)
    expect(usePhonesStore.getState().status).toBe('idle')
    await loadPhones()
    expect(usePhonesStore.getState()).toMatchObject({ status: 'ready', phones: [PHONE] })

    list.mockResolvedValueOnce([])
    send({ type: 'phones_changed' })
    await vi.waitFor(() => {
      expect(usePhonesStore.getState().phones).toEqual([])
    })

    // A failed reload keeps the last list.
    list.mockResolvedValueOnce(null)
    await loadPhones()
    expect(usePhonesStore.getState().status).toBe('ready')
    disconnect()
    expect(usePhonesStore.getState().status).toBe('idle')
  })

  it('says so when it cannot be loaded at all', async () => {
    const { api } = scripted({ list: () => Promise.resolve(null) })
    const disconnect = connectPhones(api)
    await loadPhones()
    expect(usePhonesStore.getState().status).toBe('failed')
    disconnect()
  })
})
