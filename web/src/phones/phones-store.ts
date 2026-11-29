/**
 * State of the "Phones" settings and of the "Add a phone" screen. The home
 * it talks to is whatever `connectPhones` was given: the real one or the
 * sample one. Components only read this store and call the functions below.
 */
import i18n from 'i18next'
import { toast } from 'sonner'
import { create } from 'zustand'

import type { PairingWindow, Phone } from '@/api/generated'
import type { OpenPairingResult, PhonesApi, PhonesEvent } from '@/phones/api'
import { rotationDelayMs } from '@/phones/logic'

/** Who the phone being added is for. */
export type Grant =
  | { readonly role: 'admin' | 'member' }
  /** `until`: when the guest's access ends (ISO 8601). */
  | { readonly role: 'guest'; readonly until: string }

export type PinProblem = 'wrong' | 'locked' | 'invalid' | 'failed'

export type AddFlow =
  | { readonly step: 'loading' }
  /** Phones cannot be added from this screen right now. */
  | { readonly step: 'unavailable' }
  | { readonly step: 'who'; readonly busy: boolean; readonly failed: boolean }
  | {
      readonly step: 'pin'
      readonly grant: Grant
      /** `choose`: no settings PIN yet, pick one (typed twice). */
      readonly mode: 'enter' | 'choose'
      readonly busy: boolean
      readonly problem: PinProblem | null
      /** `locked`: no PIN is accepted before this time. */
      readonly retryAt: string | null
    }
  | { readonly step: 'code'; readonly grant: Grant; readonly window: PairingWindow }
  /** The code went away by itself (it only stays for a few minutes). */
  | { readonly step: 'closed'; readonly grant: Grant }
  | { readonly step: 'added'; readonly phone: Phone }
  /** A second phone tried a code that was already used. */
  | { readonly step: 'reused'; readonly phone: Phone | null }

export interface PhonesState {
  readonly phones: readonly Phone[]
  /** `failed`: the list could not be loaded and there is nothing to show. */
  readonly status: 'idle' | 'loading' | 'ready' | 'failed'
  /** null: the "Add a phone" screen is not open. */
  readonly flow: AddFlow | null
  /** A settings PIN has been chosen (as of the last answer from the home). */
  readonly pinSet: boolean
  readonly pinRetryAt: string | null
}

const INITIAL: PhonesState = { phones: [], status: 'idle', flow: null, pinSet: false, pinRetryAt: null }

export const usePhonesStore = create<PhonesState>()(() => INITIAL)

/** Ask again this soon when the next code could not be fetched. */
const REFRESH_RETRY_MS = 3_000

let api: PhonesApi | null = null
let rotationTimer: ReturnType<typeof setTimeout> | null = null
/** The home may still be showing a code for this screen. */
let windowOpen = false

function setFlow(flow: AddFlow | null): void {
  usePhonesStore.setState({ flow })
}

function stopRotation(): void {
  if (rotationTimer !== null) clearTimeout(rotationTimer)
  rotationTimer = null
}

function closeWindow(): void {
  stopRotation()
  if (!windowOpen) return
  windowOpen = false
  void api?.closePairing()
}

function lockedFlow(grant: Grant, retryAt: string | null): AddFlow {
  return { step: 'pin', grant, mode: 'enter', busy: false, problem: 'locked', retryAt }
}

function isFuture(iso: string | null): iso is string {
  return iso !== null && new Date(iso).getTime() > Date.now()
}

/** Use `next` as the home. Returns a function that disconnects it. */
export function connectPhones(next: PhonesApi): () => void {
  api = next
  const unsubscribe = next.subscribe(onEvent)
  return () => {
    unsubscribe()
    if (api !== next) return
    closeWindow()
    api = null
    usePhonesStore.setState(INITIAL, true)
  }
}

export async function loadPhones(): Promise<void> {
  if (api === null) return
  if (usePhonesStore.getState().status === 'idle') usePhonesStore.setState({ status: 'loading' })
  const phones = await api.list()
  if (phones === null) {
    // Keep showing the last list, if there is one.
    usePhonesStore.setState((state) => ({ status: state.status === 'ready' ? 'ready' : 'failed' }))
    return
  }
  usePhonesStore.setState({ phones, status: 'ready' })
}

function replacePhone(phone: Phone): void {
  usePhonesStore.setState((state) => ({
    phones: state.phones.map((other) => (other.id === phone.id ? phone : other)),
    flow: state.flow?.step === 'added' && state.flow.phone.id === phone.id ? { step: 'added', phone } : state.flow,
  }))
}

/** False when the name could not be changed. */
export async function renamePhone(id: string, name: string): Promise<boolean> {
  const renamed = (await api?.rename(id, name.trim())) ?? null
  if (renamed === null) return false
  replacePhone(renamed)
  return true
}

/** False when the phone could not be removed. Removal is immediate. */
export async function removePhone(id: string): Promise<boolean> {
  const removed = (await api?.remove(id)) ?? false
  if (!removed) return false
  usePhonesStore.setState((state) => ({ phones: state.phones.filter((phone) => phone.id !== id) }))
  return true
}

/** Open the "Add a phone" screen. */
export async function openAddFlow(): Promise<void> {
  if (api === null) {
    setFlow({ step: 'unavailable' })
    return
  }
  const loading: AddFlow = { step: 'loading' }
  setFlow(loading)
  const status = await api.pairingStatus()
  if (usePhonesStore.getState().flow !== loading) return
  if (status?.available !== true) {
    setFlow({ step: 'unavailable' })
    return
  }
  // A code that is already open (another screen of this home) is left
  // alone: showing one from here replaces it, and it closes by itself.
  usePhonesStore.setState({
    pinSet: status.pin_set,
    pinRetryAt: status.pin_retry_at ?? null,
    flow: { step: 'who', busy: false, failed: false },
  })
}

/** Leave the "Add a phone" screen: the code stops working. */
export function closeAddFlow(): void {
  closeWindow()
  setFlow(null)
}

/** Back to "Who is it for?" (also "Add another"). */
export function restartAddFlow(): void {
  closeWindow()
  setFlow({ step: 'who', busy: false, failed: false })
}

function scheduleRotation(window: PairingWindow): void {
  stopRotation()
  rotationTimer = setTimeout(() => {
    void refreshCode()
  }, rotationDelayMs(window.rotates_at, new Date()))
}

/** The code changes every little while: fetch the one to show now. */
async function refreshCode(): Promise<void> {
  const before = usePhonesStore.getState().flow
  if (api === null || before?.step !== 'code') return
  const status = await api.pairingStatus()
  if (usePhonesStore.getState().flow !== before) return
  if (status === null) {
    // Could not ask: the code on screen still works for a while.
    if (new Date(before.window.closes_at).getTime() <= Date.now()) {
      windowOpen = false
      setFlow({ step: 'closed', grant: before.grant })
      return
    }
    rotationTimer = setTimeout(() => {
      void refreshCode()
    }, REFRESH_RETRY_MS)
    return
  }
  if (status.window === undefined) {
    windowOpen = false
    setFlow({ step: 'closed', grant: before.grant })
    return
  }
  setFlow({ step: 'code', grant: before.grant, window: status.window })
  scheduleRotation(status.window)
}

function applyOpenResult(grant: Grant, result: OpenPairingResult, fromPin: boolean): void {
  if (result.ok) {
    const { window, pin_set: pinSet } = result.status
    usePhonesStore.setState({ pinSet })
    if (!result.status.available || window === undefined) {
      setFlow({ step: 'unavailable' })
      return
    }
    windowOpen = true
    setFlow({ step: 'code', grant, window })
    scheduleRotation(window)
    return
  }
  switch (result.problem) {
    case 'unavailable':
      setFlow({ step: 'unavailable' })
      return
    case 'pin_not_set':
      usePhonesStore.setState({ pinSet: false })
      setFlow({ step: 'pin', grant, mode: 'choose', busy: false, problem: null, retryAt: null })
      return
    case 'pin_required':
      usePhonesStore.setState({ pinSet: true })
      setFlow({ step: 'pin', grant, mode: 'enter', busy: false, problem: null, retryAt: null })
      return
    case 'pin_wrong':
      setFlow({ step: 'pin', grant, mode: 'enter', busy: false, problem: 'wrong', retryAt: null })
      return
    case 'pin_locked':
      usePhonesStore.setState({ pinRetryAt: result.retryAt ?? null })
      setFlow(lockedFlow(grant, result.retryAt ?? null))
      return
    case 'failed':
      setFlow(
        fromPin
          ? { step: 'pin', grant, mode: 'enter', busy: false, problem: 'failed', retryAt: null }
          : { step: 'who', busy: false, failed: true },
      )
  }
}

async function showCode(grant: Grant, pin: string | undefined, busy: AddFlow): Promise<void> {
  if (api === null) return
  setFlow(busy)
  const result = await api.openPairing({
    role: grant.role,
    ...(grant.role === 'guest' ? { guest_until: grant.until } : {}),
    ...(pin === undefined ? {} : { pin }),
  })
  if (usePhonesStore.getState().flow !== busy) {
    // The person left meanwhile: do not leave a code open behind them.
    if (result.ok && usePhonesStore.getState().flow?.step !== 'code') void api.closePairing()
    return
  }
  applyOpenResult(grant, result, pin !== undefined)
}

function pinFlow(grant: Grant): AddFlow {
  const { pinSet, pinRetryAt } = usePhonesStore.getState()
  if (pinSet && isFuture(pinRetryAt)) return lockedFlow(grant, pinRetryAt)
  return { step: 'pin', grant, mode: pinSet ? 'enter' : 'choose', busy: false, problem: null, retryAt: null }
}

/** "Who is it for?" was answered. Guests need no PIN. */
export async function chooseGrant(grant: Grant): Promise<void> {
  const flow = usePhonesStore.getState().flow
  if (flow?.step !== 'who' || flow.busy) return
  if (grant.role === 'guest') {
    await showCode(grant, undefined, { step: 'who', busy: true, failed: false })
    return
  }
  setFlow(pinFlow(grant))
}

/** The PIN pad's OK: the settings PIN (or the new one, already typed twice). */
export async function submitPin(pin: string): Promise<void> {
  const flow = usePhonesStore.getState().flow
  if (api === null || flow?.step !== 'pin' || flow.busy) return
  const busy: AddFlow = { ...flow, busy: true, problem: null }
  if (flow.mode === 'choose') {
    setFlow(busy)
    const result = await api.setPin({ new: pin })
    if (usePhonesStore.getState().flow !== busy) return
    if (!result.ok) {
      if (result.problem === 'pin_wrong') {
        // Someone chose a PIN in the meantime: ask for that one.
        usePhonesStore.setState({ pinSet: true })
        setFlow({ ...flow, mode: 'enter', problem: null })
        return
      }
      const problem: PinProblem =
        result.problem === 'pin_invalid' ? 'invalid' : result.problem === 'pin_locked' ? 'locked' : 'failed'
      setFlow({ ...flow, problem })
      return
    }
    usePhonesStore.setState({ pinSet: true })
  }
  await showCode(flow.grant, pin, { ...busy, mode: 'enter' })
}

/** After the code went away by itself. Anyone who is not a guest needs the PIN again. */
export async function showCodeAgain(): Promise<void> {
  const flow = usePhonesStore.getState().flow
  if (flow?.step !== 'closed') return
  if (flow.grant.role === 'guest') {
    await showCode(flow.grant, undefined, { step: 'who', busy: true, failed: false })
    return
  }
  setFlow(pinFlow(flow.grant))
}

function onEvent(event: PhonesEvent): void {
  const { flow } = usePhonesStore.getState()
  if (event.type === 'phones_changed') {
    void loadPhones()
    const { added } = event
    if (added === undefined) return
    if (flow?.step === 'code' || flow?.step === 'closed') {
      // The code stays valid for this screen until it is left, so a
      // second phone trying the same code is still noticed.
      stopRotation()
      setFlow({ step: 'added', phone: added })
      return
    }
    if (flow?.step === 'added' || flow?.step === 'reused') return
    // Added from somewhere else: every addition is announced.
    toast(i18n.t('phones.added.title', { name: added.name }), {
      id: `phone-added:${added.id}`,
      action: {
        label: i18n.t('phones.remove'),
        onClick: () => {
          // Someone is removing a phone they did not expect: say plainly
          // whether it worked.
          void removePhone(added.id).then((ok) => {
            if (ok) toast.success(i18n.t('phones.removed', { name: added.name }))
            else toast.error(i18n.t('phones.removeFailed', { name: added.name }))
          })
        },
      },
    })
    return
  }
  if (event.kind === 'code_reused') {
    stopRotation()
    setFlow({ step: 'reused', phone: event.phone ?? (flow?.step === 'added' ? flow.phone : null) })
    return
  }
  if (flow?.step === 'code') {
    stopRotation()
    windowOpen = false
    setFlow({ step: 'closed', grant: flow.grant })
  }
}
