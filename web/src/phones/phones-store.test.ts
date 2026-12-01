import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

/** What the panel says in passing (sonner's toasts), as translation keys. */
const toasts = vi.hoisted(() => {
  const said: string[] = []
  const say = (message: string) => {
    said.push(message)
  }
  return { said, toast: Object.assign(say, { success: say, error: say }) }
})
vi.mock('sonner', () => ({ toast: toasts.toast }))
// Keys instead of words: what is said, not how.
vi.mock('i18next', () => ({ default: { t: (key: string) => key } }))

import type { PairingStatus, Phone, UseAway } from '@/api/generated'
import { createDemoPhonesApi, DEMO_CODES } from '@/demo/demo-phones'
import type { OpenPairingResult, PhonesApi, PhonesEvent } from '@/phones/api'
import {
  chooseGrant,
  closeAddFlow,
  connectPhones,
  leavePhonesForGood,
  loadPhones,
  openAddFlow,
  closePinPrompt,
  removePhone,
  renamePhone,
  restartAddFlow,
  showCodeAgain,
  submitPin,
  submitPromptPin,
  changeAway as changeAwaySetting,
  loadAway,
  usePhonesStore,
  type AddFlow,
} from '@/phones/phones-store'

const flow = () => usePhonesStore.getState().flow
const GUEST_UNTIL = '2026-01-11T22:59:00.000Z'

function demo(options: Parameters<typeof createDemoPhonesApi>[0] = {}) {
  return createDemoPhonesApi({ phones: [], ...options })
}

/** A home whose answers the test decides, with a way to send its messages. */
function scripted(overrides: Partial<PhonesApi> = {}) {
  let listener: ((event: PhonesEvent) => void) | null = null
  const status: PairingStatus = { available: true, pin_set: true, pin_unknown: false }
  const api: PhonesApi = {
    list: vi.fn(() => Promise.resolve([])),
    rename: vi.fn(() => Promise.resolve({ ok: false as const, problem: 'failed' as const })),
    remove: vi.fn(() => Promise.resolve({ ok: true as const })),
    pairingStatus: vi.fn(() => Promise.resolve<PairingStatus | null>(status)),
    openPairing: vi.fn(() => Promise.resolve({ ok: false as const, problem: 'failed' as const })),
    closePairing: vi.fn(() => Promise.resolve()),
    setPin: vi.fn(() => Promise.resolve({ ok: true as const })),
    away: vi.fn(() => Promise.resolve<UseAway | null>({ offered: true, on: true, doors_only_at_home: false })),
    changeAway: vi.fn(() => Promise.resolve({ ok: false as const, problem: 'failed' as const })),
    invitations: vi.fn(() => Promise.resolve({ offered: false as const })),
    invite: vi.fn(() => Promise.resolve({ ok: false as const, problem: 'failed' as const })),
    cancelInvitation: vi.fn(() => Promise.resolve(true)),
    letIn: vi.fn(() => Promise.resolve({ ok: false as const, problem: 'failed' as const })),
    refuseInvitation: vi.fn(() => Promise.resolve('done' as const)),
    notices: vi.fn(() => Promise.resolve([])),
    seeNotices: vi.fn(() => Promise.resolve(true)),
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

    expect(await renamePhone(added.phone, "  Sam's phone ")).toBe('done')
    expect(flow()).toMatchObject({ step: 'added', phone: { name: "Sam's phone" } })
    expect(usePhonesStore.getState().phones[0]?.name).toBe("Sam's phone")

    // A guest's phone takes no PIN.
    expect(await removePhone(added.phone)).toBe('done')
    expect(usePhonesStore.getState().phones).toEqual([])
    expect(usePhonesStore.getState().pinPrompt).toBeNull()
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

  it('never takes an alert about invitations for the end of the code on screen', () => {
    const { api, send } = scripted()
    disconnect = connectPhones(api)
    const code: AddFlow = {
      step: 'code',
      grant: { role: 'member' },
      window: { role: 'member', qr: DEMO_CODES[0] ?? { size: 0, modules: '' }, rotates_at: '2026-01-10T12:00:30Z', closes_at: '2026-01-10T12:10:00Z' },
    }
    usePhonesStore.setState({ flow: code })
    for (const kind of ['invitation_answered', 'invitation_let_in', 'notices_missed', 'invitations_lost'] as const) {
      send({ type: 'pairing_alert', kind, invitation: { id: 'i', name: 'Sam' } })
    }
    expect(flow()).toBe(code)
    send({ type: 'pairing_alert', kind: 'window_closed' })
    expect(flow()).toEqual({ step: 'closed', grant: { role: 'member' } })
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
      openPairing: () => Promise.resolve({ ok: true, status: { available: true, pin_set: true, pin_unknown: false, window } }),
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
    const unavailable = scripted({
      pairingStatus: () => Promise.resolve({ available: false, pin_set: false, pin_unknown: false }),
    })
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

  it('undoes a phone it just let in without asking for the PIN again, and only that one', async () => {
    const api = demo({ joinAfterMs: 1_000 })
    const remove = vi.fn(api.remove)
    disconnect = connectPhones({ ...api, remove })
    await openAddFlow()
    await chooseGrant({ role: 'admin' })
    await submitPin('2468')
    await vi.advanceTimersByTimeAsync(1_000)
    const added = flow()
    if (added?.step !== 'added') throw new Error('expected the added step')
    expect(added.phone.role).toBe('admin')

    // "Whose phone is this?" and "Undo": the PIN typed for this code.
    expect(await renamePhone(added.phone, "Robin's phone")).toBe('done')
    expect(await removePhone(added.phone)).toBe('done')
    expect(remove).toHaveBeenLastCalledWith(added.phone.id, '2468')
    expect(usePhonesStore.getState().pinPrompt).toBeNull()

    // Once the flow moved on, the PIN is forgotten.
    restartAddFlow()
    await chooseGrant({ role: 'member' })
    await submitPin('2468')
    await vi.advanceTimersByTimeAsync(1_000)
    const second = flow()
    if (second?.step !== 'added') throw new Error('expected the added step')
    closeAddFlow()
    expect(await removePhone(second.phone)).toBe('asking')
    expect(remove).toHaveBeenLastCalledWith(second.phone.id, undefined)
  })

  it('lets the person try again when the code could not be shown', async () => {
    const { api } = scripted()
    disconnect = connectPhones(api)
    await openAddFlow()
    await chooseGrant({ role: 'guest', until: GUEST_UNTIL })
    expect(flow()).toEqual({ step: 'who', busy: false, failed: true })
  })

  it('switches away from home with the settings PIN, through the same prompt', async () => {
    const off = { offered: true, on: false, doors_only_at_home: false }
    const changeAway = vi
      .fn<PhonesApi['changeAway']>()
      .mockResolvedValueOnce({ ok: false, problem: 'pin_required' })
      .mockResolvedValueOnce({ ok: true, away: off })
    const { api } = scripted({ changeAway })
    disconnect = connectPhones(api)
    await loadAway()
    expect(usePhonesStore.getState().away).toEqual({ offered: true, on: true, doors_only_at_home: false })

    expect(await changeAwaySetting({ on: false })).toBe('asking')
    expect(usePhonesStore.getState().pinPrompt?.action).toEqual({ kind: 'away', change: { on: false } })
    await submitPromptPin('2468')
    expect(changeAway).toHaveBeenLastCalledWith({ on: false, pin: '2468' })
    expect(usePhonesStore.getState().away).toEqual(off)
    expect(usePhonesStore.getState().pinPrompt).toBeNull()
  })

  it('says a change that can only be made at home, without asking for the PIN', async () => {
    const changeAway = vi.fn<PhonesApi['changeAway']>().mockResolvedValueOnce({ ok: false, problem: 'at_home_only' })
    const { api } = scripted({ changeAway })
    disconnect = connectPhones(api)
    await loadAway()
    expect(await changeAwaySetting({ on: false })).toBe('at_home_only')
    expect(usePhonesStore.getState().pinPrompt).toBeNull()
    expect(usePhonesStore.getState().away).toEqual({ offered: true, on: true, doors_only_at_home: false })
  })

})

describe('renaming and removing the phones of people who live here', () => {
  let disconnect: () => void = () => undefined
  const MEMBER: Phone = { ...PHONE, id: 'kitchen', name: 'Kitchen tablet' }
  const GUEST: Phone = { ...PHONE, id: 'visitor', name: 'Visitor', role: 'guest', expires_at: '2026-01-11T12:00:00Z' }

  beforeEach(() => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date('2026-01-10T12:00:00Z'))
    toasts.said.length = 0
  })

  afterEach(() => {
    disconnect()
    vi.useRealTimers()
  })

  async function homeWithPin(options: Parameters<typeof createDemoPhonesApi>[0] = {}) {
    const api = createDemoPhonesApi({ phones: [MEMBER, GUEST], ...options })
    expect(await api.setPin({ new: '2468' })).toEqual({ ok: true })
    disconnect = connectPhones(api)
    await loadPhones()
    return api
  }

  it('asks for the settings PIN with the pad, says when it is wrong, then removes', async () => {
    await homeWithPin()
    expect(await removePhone(MEMBER)).toBe('asking')
    expect(usePhonesStore.getState().pinPrompt).toMatchObject({
      action: { kind: 'remove', phone: { id: 'kitchen' } },
      mode: 'enter',
      problem: null,
      unknown: false,
    })
    expect(usePhonesStore.getState().phones).toHaveLength(2)

    await submitPromptPin('0000')
    expect(usePhonesStore.getState().pinPrompt).toMatchObject({ problem: 'wrong', busy: false })
    await submitPromptPin('2468')
    expect(usePhonesStore.getState().pinPrompt).toBeNull()
    expect(usePhonesStore.getState().phones.map((phone) => phone.id)).toEqual(['visitor'])
    expect(toasts.said).toContain('phones.removed')
  })

  it('removes the phones it invited too, asking the PIN once for all of them, and reads the list again', async () => {
    const remove = vi.fn<PhonesApi['remove']>((_id, pin) =>
      Promise.resolve(pin === '2468' ? { ok: true as const } : { ok: false as const, problem: 'pin_required' as const }),
    )
    const list = vi.fn(() => Promise.resolve([MEMBER]))
    disconnect = connectPhones(scripted({ remove, list }).api)
    // A guest's phone that invited someone who lives here: the PIN is needed after all.
    expect(await removePhone(GUEST, true)).toBe('asking')
    expect(remove).toHaveBeenLastCalledWith('visitor', undefined, true)
    await submitPromptPin('2468')
    expect(remove).toHaveBeenLastCalledWith('visitor', '2468', true)
    expect(list).toHaveBeenCalled()

    // Without "Remove them too?", nothing else is asked for.
    await removePhone(MEMBER)
    expect(remove).toHaveBeenLastCalledWith('kitchen', undefined)
  })

  it('renames with the PIN, and a guest without it', async () => {
    await homeWithPin()
    expect(await renamePhone(GUEST, 'Grandma')).toBe('done')
    expect(await renamePhone(MEMBER, 'Hall tablet')).toBe('asking')
    await submitPromptPin('2468')
    expect(usePhonesStore.getState().phones.find((phone) => phone.id === 'kitchen')?.name).toBe('Hall tablet')
    expect(toasts.said).toContain('phones.added.nameSaved')
  })

  it('counts down once the PIN is locked, and can be left', async () => {
    await homeWithPin({ maxWrongPins: 1, lockMs: 30_000 })
    expect(await removePhone(MEMBER)).toBe('asking')
    await submitPromptPin('0000')
    expect(usePhonesStore.getState().pinPrompt).toMatchObject({ problem: 'locked', retryAt: '2026-01-10T12:00:30.000Z' })
    expect(usePhonesStore.getState().pinRetryAt).toBe('2026-01-10T12:00:30.000Z')
    closePinPrompt()
    expect(usePhonesStore.getState().pinPrompt).toBeNull()
    expect(usePhonesStore.getState().phones).toHaveLength(2)
  })

  it('has the first PIN chosen first when there is none yet', async () => {
    const api = createDemoPhonesApi({ phones: [MEMBER] })
    disconnect = connectPhones(api)
    expect(await removePhone(MEMBER)).toBe('asking')
    expect(usePhonesStore.getState().pinPrompt).toMatchObject({ mode: 'choose' })
    await submitPromptPin('2468')
    expect(usePhonesStore.getState().pinPrompt).toBeNull()
    expect(await api.list()).toEqual([])
    expect(usePhonesStore.getState().pinSet).toBe(true)
  })

  it('says plainly when the home cannot check its PIN, and still adds guests', async () => {
    const remove = vi.fn(() => Promise.resolve({ ok: false as const, problem: 'pin_unknown' as const }))
    const { api } = scripted({
      pairingStatus: () => Promise.resolve({ available: true, pin_set: true, pin_unknown: true }),
      remove,
      openPairing: () => Promise.resolve({ ok: false, problem: 'pin_unknown' }),
    })
    disconnect = connectPhones(api)
    expect(await removePhone(MEMBER)).toBe('asking')
    expect(usePhonesStore.getState().pinPrompt).toMatchObject({ unknown: true })
    // Nothing to type: no PIN is sent.
    await submitPromptPin('2468')
    expect(remove).toHaveBeenCalledTimes(1)
    closePinPrompt()

    await openAddFlow()
    expect(usePhonesStore.getState().pinUnknown).toBe(true)
    await chooseGrant({ role: 'member' })
    expect(flow()).toEqual({ step: 'pin_unknown', grant: { role: 'member' } })
    restartAddFlow()
    expect(flow()).toMatchObject({ step: 'who' })
  })

  it('tells the admins when the settings PIN set a phone up to open doors again', () => {
    toasts.said.length = 0
    const { api, send } = scripted({})
    disconnect = connectPhones(api)
    send({ type: 'pairing_alert', kind: 'phone_check_again', phone: PHONE })
    send({ type: 'pairing_alert', kind: 'phone_check_wrong_pin', phone: PHONE })
    expect(toasts.said).toEqual(['phones.phoneCheckAgain', 'phones.phoneCheckWrongPin'])
  })

  it('tells the admins the first time each phone is used from away', () => {
    toasts.said.length = 0
    const { api, send } = scripted({})
    disconnect = connectPhones(api)
    send({ type: 'pairing_alert', kind: 'used_away', phone: PHONE })
    // Without the phone there is nobody to name.
    send({ type: 'pairing_alert', kind: 'used_away' })
    expect(toasts.said).toEqual(['phones.usedAway'])
  })

  it('tells the people at the panel when the PIN was chosen or changed', async () => {
    const window = { role: 'guest' as const, qr: DEMO_CODES[0] ?? { size: 1, modules: '1' }, rotates_at: '2026-01-10T12:00:30Z', closes_at: '2026-01-10T12:10:00Z' }
    const { api, send } = scripted({
      openPairing: () => Promise.resolve({ ok: true, status: { available: true, pin_set: false, pin_unknown: false, window } }),
    })
    disconnect = connectPhones(api)
    await openAddFlow()
    await chooseGrant({ role: 'guest', until: GUEST_UNTIL })
    expect(flow()).toMatchObject({ step: 'code' })
    usePhonesStore.setState({ pinSet: false })

    send({ type: 'pairing_alert', kind: 'pin_chosen' })
    send({ type: 'pairing_alert', kind: 'pin_changed' })
    expect(toasts.said).toEqual(['phones.pinAlert.chosen', 'phones.pinAlert.changed'])
    expect(usePhonesStore.getState().pinSet).toBe(true)
    // Not a closed window: the code stays.
    expect(flow()).toMatchObject({ step: 'code' })
  })

  it('shows the pad locked, without guessing how long, when the home says it is locked', async () => {
    const { api } = scripted({
      pairingStatus: () => Promise.resolve({ available: true, pin_set: true, pin_unknown: false, pin_retry_at: '2030-01-01T00:00:00Z' }),
    })
    disconnect = connectPhones(api)
    await openAddFlow()
    await chooseGrant({ role: 'admin' })
    // The home's clock is not this screen's: "in a moment", and a try gets the real wait.
    expect(flow()).toMatchObject({ step: 'pin', problem: 'locked', retryAt: null })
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

describe('a code on screen when the page goes away', () => {
  it('is closed by a request that outlives the page; nothing else is', async () => {
    const window = { role: 'guest' as const, qr: { size: 1, modules: '1' }, rotates_at: '2026-01-10T12:00:30Z', closes_at: '2026-01-10T12:10:00Z' }
    const { api } = scripted({
      openPairing: () => Promise.resolve({ ok: true, status: { available: true, pin_set: true, pin_unknown: false, window } }),
    })
    const disconnect = connectPhones(api)
    leavePhonesForGood()
    // No code of this screen's: another screen's code is left alone.
    expect(api.closePairing).not.toHaveBeenCalled()

    await openAddFlow()
    await chooseGrant({ role: 'guest', until: GUEST_UNTIL })
    expect(flow()).toMatchObject({ step: 'code' })
    leavePhonesForGood()
    expect(api.closePairing).toHaveBeenCalledWith({ keepalive: true })
    expect(flow()).toBeNull()
    disconnect()
    expect(api.closePairing).toHaveBeenCalledTimes(1)
  })
})

describe('after the panel was away from the home', () => {
  const MEMBER_WINDOW = { role: 'member' as const, qr: { size: 1, modules: '1' }, rotates_at: '2026-01-10T12:00:30Z', closes_at: '2026-01-10T12:10:00Z' }
  const OLD: Phone = { ...PHONE, id: 'old', name: 'Old phone', added_at: '2026-01-01T12:00:00Z' }
  const NEW: Phone = { ...PHONE, id: 'new', name: 'Kitchen tablet', added_at: '2026-01-10T12:01:00Z' }
  const GUEST: Phone = { ...PHONE, id: 'guest', name: 'Visitor', role: 'guest', added_at: '2026-01-10T12:01:00Z' }

  async function showMemberCode(list: () => Promise<Phone[] | null>) {
    const home = scripted({
      list: vi.fn(list),
      openPairing: () =>
        Promise.resolve({ ok: true, status: { available: true, pin_set: true, pin_unknown: false, window: MEMBER_WINDOW } }),
    })
    const disconnect = connectPhones(home.api)
    await loadPhones()
    await openAddFlow()
    await chooseGrant({ role: 'member' })
    await submitPin('2468')
    expect(flow()).toMatchObject({ step: 'code' })
    return { ...home, disconnect }
  }

  it('shows a phone that joined through the code meanwhile as added', async () => {
    let phones: Phone[] = [OLD]
    const { send, disconnect } = await showMemberCode(() => Promise.resolve(phones))
    // Joined while the message about it could not reach the panel; a guest
    // added from elsewhere is not this code's.
    phones = [OLD, GUEST, NEW]
    send({ type: 'resync' })
    await vi.waitFor(() => {
      expect(flow()).toEqual({ step: 'added', phone: NEW })
    })
    expect(usePhonesStore.getState().phones).toEqual([OLD, GUEST, NEW])
    disconnect()
  })

  it('only reads the list again when nobody joined', async () => {
    const { send, api, disconnect } = await showMemberCode(() => Promise.resolve([OLD]))
    const asked = vi.mocked(api.list).mock.calls.length
    send({ type: 'resync' })
    await vi.waitFor(() => {
      expect(api.list).toHaveBeenCalledTimes(asked + 1)
    })
    expect(flow()).toMatchObject({ step: 'code' })
    disconnect()
  })

  it('does not ask for a list nobody has looked at', () => {
    const { api, send } = scripted()
    const disconnect = connectPhones(api)
    send({ type: 'resync' })
    expect(api.list).not.toHaveBeenCalled()
    disconnect()
  })
})

describe('"Show the code" asked for twice', () => {
  const window = (role: 'member' | 'guest') => ({
    role,
    qr: { size: 1, modules: '1' },
    rotates_at: '2026-01-10T12:00:30Z',
    closes_at: '2026-01-10T12:10:00Z',
  })
  const opened = (role: 'member' | 'guest') =>
    ({ ok: true, status: { available: true, pin_set: true, pin_unknown: false, window: window(role) } }) as const

  /** A home whose answers to "Show the code" come when the test says. */
  function slowHome() {
    const answers: ((role: 'member' | 'guest') => void)[] = []
    const home = scripted({
      openPairing: vi.fn(
        () =>
          new Promise<OpenPairingResult>((resolve) => {
            answers.push((role) => {
              resolve(opened(role))
            })
          }),
      ),
    })
    return { ...home, answer: (index: number, role: 'member' | 'guest') => answers[index]?.(role) }
  }

  beforeEach(() => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date('2026-01-10T12:00:00Z'))
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('never lets the first, late answer close the second code', async () => {
    const { api, answer } = slowHome()
    vi.mocked(api.pairingStatus).mockResolvedValue({ available: true, pin_set: true, pin_unknown: false, window: window('guest') })
    const disconnect = connectPhones(api)
    await openAddFlow()
    const first = chooseGrant({ role: 'guest', until: GUEST_UNTIL })
    restartAddFlow()
    const second = chooseGrant({ role: 'guest', until: GUEST_UNTIL })

    // The first answer arrives while the second is still on its way.
    answer(0, 'guest')
    await first
    expect(api.closePairing).not.toHaveBeenCalled()
    answer(1, 'guest')
    await second
    // It asks the home which code it holds now, and keeps showing it.
    await vi.advanceTimersByTimeAsync(0)
    expect(api.pairingStatus).toHaveBeenCalledTimes(2)
    expect(flow()).toMatchObject({ step: 'code' })
    expect(api.closePairing).not.toHaveBeenCalled()
    disconnect()
  })

  it('never shows a code the home opened for someone else under "for a guest"', async () => {
    const { api, answer } = slowHome()
    // The home finished the first request (for someone who lives here) last.
    vi.mocked(api.pairingStatus).mockResolvedValue({ available: true, pin_set: true, pin_unknown: false, window: window('member') })
    const disconnect = connectPhones(api)
    await openAddFlow()
    const first = chooseGrant({ role: 'guest', until: GUEST_UNTIL })
    restartAddFlow()
    const second = chooseGrant({ role: 'guest', until: GUEST_UNTIL })
    answer(1, 'guest')
    await second
    expect(flow()).toMatchObject({ step: 'code', grant: { role: 'guest' } })
    answer(0, 'member')
    await first
    await vi.waitFor(() => {
      expect(flow()).toMatchObject({ step: 'closed', grant: { role: 'guest' } })
    })
    disconnect()
  })

  it('still closes a code nobody is shown when no newer one is coming', async () => {
    const { api, answer } = slowHome()
    const disconnect = connectPhones(api)
    await openAddFlow()
    const first = chooseGrant({ role: 'guest', until: GUEST_UNTIL })
    closeAddFlow()
    answer(0, 'guest')
    await first
    expect(api.closePairing).toHaveBeenCalledTimes(1)
    disconnect()
  })
})
