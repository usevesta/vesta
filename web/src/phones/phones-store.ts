/**
 * State of the "Phones" settings and of the "Add a phone" screen. The home
 * it talks to is whatever `connectPhones` was given: the real one or the
 * sample one. Components only read this store and call the functions below.
 */
import i18n from 'i18next'
import { toast } from 'sonner'
import { create } from 'zustand'

import type { PairingWindow, Phone, UseAway, UseAwayChange } from '@/api/generated'
import {
  isPinRefusal,
  type OpenPairingResult,
  type PhonesApi,
  type PhonesEvent,
  type PinRefusal,
  type RemoveResult,
  type RenameResult,
  type SetPinResult,
  type UseAwayResult,
} from '@/phones/api'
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
  /** The home cannot check its settings PIN: only guests can be added. */
  | { readonly step: 'pin_unknown'; readonly grant: Grant }
  | { readonly step: 'code'; readonly grant: Grant; readonly window: PairingWindow }
  /** The code went away by itself (it only stays for a few minutes). */
  | { readonly step: 'closed'; readonly grant: Grant }
  | { readonly step: 'added'; readonly phone: Phone }
  /** A second phone tried a code that was already used. */
  | { readonly step: 'reused'; readonly phone: Phone | null }

/** Renaming or removing a phone of someone who lives here, or switching away from home, waiting for the settings PIN. */
export type PinAction =
  /** `invitedToo`: also the phones it invited or let in ("Remove them too?"). */
  | { readonly kind: 'remove'; readonly phone: Phone; readonly invitedToo?: boolean }
  | { readonly kind: 'rename'; readonly phone: Phone; readonly name: string }
  | { readonly kind: 'away'; readonly change: Readonly<Omit<UseAwayChange, 'pin'>> }

export interface PinPrompt {
  readonly action: PinAction
  /** `choose`: no settings PIN yet, pick one (typed twice), then go on. */
  readonly mode: 'enter' | 'choose'
  readonly busy: boolean
  readonly problem: PinProblem | null
  readonly retryAt: string | null
  /** The home cannot check its PIN: say so instead of asking. */
  readonly unknown: boolean
}

export interface PhonesState {
  readonly phones: readonly Phone[]
  /** `failed`: the list could not be loaded and there is nothing to show. */
  readonly status: 'idle' | 'loading' | 'ready' | 'failed'
  /** null: the "Add a phone" screen is not open. */
  readonly flow: AddFlow | null
  /** A settings PIN has been chosen (as of the last answer from the home). */
  readonly pinSet: boolean
  /** The home cannot check its settings PIN (as of the last answer). */
  readonly pinUnknown: boolean
  /** The home said the PIN is locked; how long is only known after a try. */
  readonly pinLocked: boolean
  /** When the PIN unlocks, on this screen's clock (from the home's `Retry-After`). */
  readonly pinRetryAt: string | null
  /** null: no PIN is being asked for outside "Add a phone". */
  readonly pinPrompt: PinPrompt | null
  /** "Use it away from home" and "Open doors only at home"; null until asked (or an older home). */
  readonly away: UseAway | null
}

const INITIAL: PhonesState = {
  phones: [],
  status: 'idle',
  flow: null,
  pinSet: false,
  pinUnknown: false,
  pinLocked: false,
  pinRetryAt: null,
  pinPrompt: null,
  away: null,
}

export const usePhonesStore = create<PhonesState>()(() => INITIAL)

/** Ask again this soon when the next code could not be fetched. */
const REFRESH_RETRY_MS = 3_000

let api: PhonesApi | null = null
let rotationTimer: ReturnType<typeof setTimeout> | null = null
/** The home may still be showing a code for this screen. */
let windowOpen = false
/**
 * The PIN typed in this "Add a phone" flow, and the phones that joined
 * through the code it opened: "Undo" and "Whose phone is this?" for them
 * do not ask again. Forgotten as soon as the flow is left or restarted.
 */
let flowPin: string | null = null
const flowPhones = new Set<string>()
/**
 * The phones there were when this screen's code appeared: a phone that
 * joined while the panel was away from the home (no message reached it)
 * is told apart by not being among them. null: not known.
 */
let phonesBefore: ReadonlySet<string> | null = null
/** "Show the code" requests on their way to the home. */
let codeRequests = 0
/**
 * A request the screen had stopped waiting for opened a code anyway, while
 * a newer one was on its way: the newer one decides what to do with it
 * (closing it then could close the newer code instead).
 */
let strayCode = false

function forgetFlowPin(): void {
  flowPin = null
  flowPhones.clear()
}

function pinFor(phone: Phone): string | undefined {
  return flowPin !== null && flowPhones.has(phone.id) ? flowPin : undefined
}

function setFlow(flow: AddFlow | null): void {
  usePhonesStore.setState({ flow })
}

function stopRotation(): void {
  if (rotationTimer !== null) clearTimeout(rotationTimer)
  rotationTimer = null
}

/** Stop showing this screen's code. `keepalive`: the page is going away, the request must outlive it. */
function closeWindow(keepalive = false): void {
  stopRotation()
  phonesBefore = null
  if (!windowOpen || api === null) return
  windowOpen = false
  void (keepalive ? api.closePairing({ keepalive }) : api.closePairing())
}

function problemOf(refusal: PinRefusal): PinProblem | null {
  switch (refusal) {
    case 'pin_wrong':
      return 'wrong'
    case 'pin_locked':
      return 'locked'
    case 'pin_invalid':
      return 'invalid'
    default:
      return null
  }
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
    forgetFlowPin()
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

/**
 * `asking`: the phone is someone's who lives here, so the settings PIN
 * prompt took over; it says itself how it went. `at_home_only`: a phone
 * away from home cannot make this change (the switches for away).
 */
export type ChangeOutcome = 'done' | 'failed' | 'asking' | 'at_home_only'

async function perform(
  action: PinAction,
  pin: string | undefined,
): Promise<RenameResult | RemoveResult | UseAwayResult | null> {
  if (api === null) return null
  switch (action.kind) {
    case 'remove':
      return action.invitedToo === true ? api.remove(action.phone.id, pin, true) : api.remove(action.phone.id, pin)
    case 'rename':
      return api.rename(action.phone.id, action.name, pin)
    case 'away':
      return api.changeAway({ ...action.change, ...(pin === undefined ? {} : { pin }) })
  }
}

function performed(action: PinAction, result: RenameResult | RemoveResult | UseAwayResult): void {
  usePhonesStore.setState({ pinLocked: false, pinRetryAt: null })
  if ('away' in result) {
    usePhonesStore.setState({ away: result.away })
  } else if (action.kind === 'remove') {
    usePhonesStore.setState((state) => ({ phones: state.phones.filter((phone) => phone.id !== action.phone.id) }))
    // The others went with it: the home says which.
    if (action.invitedToo === true) void loadPhones()
  } else if ('phone' in result) {
    replacePhone(result.phone)
  }
}

function promptFor(action: PinAction, refusal: PinRefusal, retryAt: string | null): PinPrompt {
  return {
    action,
    mode: refusal === 'pin_not_set' ? 'choose' : 'enter',
    busy: false,
    problem: problemOf(refusal),
    retryAt: refusal === 'pin_locked' ? retryAt : null,
    unknown: refusal === 'pin_unknown',
  }
}

function noteRefusal(refusal: PinRefusal, retryAt: string | null): void {
  if (refusal === 'pin_unknown') usePhonesStore.setState({ pinSet: true, pinUnknown: true })
  else if (refusal === 'pin_not_set') usePhonesStore.setState({ pinSet: false, pinUnknown: false })
  else if (refusal === 'pin_locked') usePhonesStore.setState({ pinLocked: true, pinRetryAt: retryAt })
}

async function change(action: PinAction): Promise<ChangeOutcome> {
  const result = await perform(action, action.kind === 'away' ? undefined : pinFor(action.phone))
  if (result === null) return 'failed'
  if (result.ok) {
    performed(action, result)
    return 'done'
  }
  if (result.problem === 'at_home_only') return 'at_home_only'
  if (!isPinRefusal(result.problem)) return 'failed'
  // A guest's phone never gets here; an older home never says this.
  noteRefusal(result.problem, result.retryAt ?? null)
  usePhonesStore.setState({ pinPrompt: promptFor(action, result.problem, result.retryAt ?? null) })
  return 'asking'
}

/** Give a phone a new name. Anyone who is not a guest takes the settings PIN. */
export function renamePhone(phone: Phone, name: string): Promise<ChangeOutcome> {
  return change({ kind: 'rename', phone, name: name.trim() })
}

/**
 * Remove a phone; immediate. Anyone who is not a guest takes the settings
 * PIN. `invitedToo`: also every phone it invited or let in, and then the
 * PIN is needed if any of them is not a guest.
 */
export function removePhone(phone: Phone, invitedToo = false): Promise<ChangeOutcome> {
  return change(invitedToo ? { kind: 'remove', phone, invitedToo } : { kind: 'remove', phone })
}

function toastOutcome(action: PinAction, done: boolean): void {
  if (action.kind === 'away') {
    if (!done) toast.error(i18n.t('phones.away.failed'))
    return
  }
  const { name } = action.phone
  if (action.kind === 'remove') {
    if (done) toast.success(i18n.t('phones.removed', { name }))
    else toast.error(i18n.t('phones.removeFailed', { name }))
  } else if (done) toast.success(i18n.t('phones.added.nameSaved'))
  else toast.error(i18n.t('phones.renameFailed'))
}

/** The PIN prompt's OK: the settings PIN (or a new one, already typed twice). */
export async function submitPromptPin(pin: string): Promise<void> {
  const prompt = usePhonesStore.getState().pinPrompt
  if (api === null || prompt === null || prompt.busy || prompt.unknown) return
  const busy: PinPrompt = { ...prompt, busy: true, problem: null }
  const still = () => usePhonesStore.getState().pinPrompt === busy
  usePhonesStore.setState({ pinPrompt: busy })
  if (prompt.mode === 'choose') {
    const chosen = await api.setPin({ new: pin })
    if (!still()) return
    if (!chosen.ok) {
      if (chosen.problem === 'failed') {
        usePhonesStore.setState({ pinPrompt: { ...prompt, problem: 'failed' } })
        return
      }
      // `pin_wrong`: someone chose one meanwhile; ask for that one.
      const refusal: PinRefusal = chosen.problem === 'pin_wrong' ? 'pin_required' : chosen.problem
      noteRefusal(refusal, chosen.retryAt ?? null)
      if (refusal === 'pin_required') usePhonesStore.setState({ pinSet: true })
      usePhonesStore.setState({ pinPrompt: promptFor(prompt.action, refusal, chosen.retryAt ?? null) })
      return
    }
    usePhonesStore.setState({ pinSet: true, pinUnknown: false })
  }
  const result = await perform(prompt.action, pin)
  if (!still()) return
  if (result?.ok === true) {
    performed(prompt.action, result)
    usePhonesStore.setState({ pinPrompt: null })
    toastOutcome(prompt.action, true)
    const { flow } = usePhonesStore.getState()
    // The phone this screen was about is gone.
    const { action } = prompt
    if (action.kind === 'remove' && (flow?.step === 'added' || flow?.step === 'reused') && flow.phone?.id === action.phone.id) {
      closeAddFlow()
    }
    return
  }
  if (result !== null && isPinRefusal(result.problem)) {
    noteRefusal(result.problem, result.retryAt ?? null)
    usePhonesStore.setState({ pinPrompt: { ...promptFor(prompt.action, result.problem, result.retryAt ?? null), mode: 'enter' } })
    return
  }
  usePhonesStore.setState({ pinPrompt: null })
  toastOutcome(prompt.action, false)
}

/** Leave the PIN prompt without doing anything. */
export function closePinPrompt(): void {
  usePhonesStore.setState({ pinPrompt: null })
}

/** Read the two switches for away from home (the "Phones" settings opening). */
export async function loadAway(): Promise<void> {
  if (api === null) return
  const away = await api.away()
  usePhonesStore.setState({ away })
}

/**
 * Switch "Use it away from home" or "Open doors only at home". Takes the
 * settings PIN: the prompt takes over and says itself how it went.
 */
export function changeAway(next: Omit<UseAwayChange, 'pin'>): Promise<ChangeOutcome> {
  return change({ kind: 'away', change: next })
}

/**
 * Ask the home whether a settings PIN has been chosen (the first run's
 * PIN step). False when it could not be asked: the last answer stays.
 */
export async function loadPinStatus(): Promise<boolean> {
  if (api === null) return false
  const status = await api.pairingStatus()
  if (status === null) return false
  usePhonesStore.setState({ pinSet: status.pin_set, pinUnknown: status.pin_unknown })
  return true
}

/**
 * The first run: choose the home's first settings PIN (already typed
 * twice on the pad). Someone choosing one meanwhile (`pin_wrong`) leaves
 * the home with a PIN all the same, as the store then says.
 */
export async function chooseFirstPin(pin: string): Promise<SetPinResult> {
  if (api === null) return { ok: false, problem: 'failed' }
  const result = await api.setPin({ new: pin })
  if (result.ok) {
    usePhonesStore.setState({ pinSet: true, pinUnknown: false, pinLocked: false, pinRetryAt: null })
  } else if (result.problem === 'pin_wrong') {
    usePhonesStore.setState({ pinSet: true })
  } else if (result.problem === 'pin_unknown') {
    noteRefusal('pin_unknown', null)
  } else if (result.problem === 'pin_locked') {
    noteRefusal('pin_locked', result.retryAt ?? null)
  }
  return result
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
  const locked = status.pin_retry_at !== undefined
  usePhonesStore.setState((state) => ({
    pinSet: status.pin_set,
    pinUnknown: status.pin_unknown,
    pinLocked: locked,
    // Only this screen's own clock counts down; the home's time only says "locked".
    pinRetryAt: locked ? state.pinRetryAt : null,
    flow: { step: 'who', busy: false, failed: false },
  }))
}

/** Leave the "Add a phone" screen: the code stops working. */
export function closeAddFlow(): void {
  closeWindow()
  forgetFlowPin()
  setFlow(null)
}

/**
 * The page is going away (a reload, the app's view closing): the code on
 * screen stops working, by a request that outlives the page.
 */
export function leavePhonesForGood(): void {
  closeWindow(true)
  forgetFlowPin()
  setFlow(null)
  usePhonesStore.setState({ pinPrompt: null })
}

/** Back to "Who is it for?" (also "Add another"). */
export function restartAddFlow(): void {
  closeWindow()
  forgetFlowPin()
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
  // Gone, or not the code this screen asked for (another screen's, or one an
  // older request of this screen opened last): never show it under these words.
  if (status.window?.role !== before.grant.role) {
    windowOpen = false
    setFlow({ step: 'closed', grant: before.grant })
    return
  }
  setFlow({ step: 'code', grant: before.grant, window: status.window })
  scheduleRotation(status.window)
}

function applyOpenResult(grant: Grant, result: OpenPairingResult, pin: string | undefined): void {
  const fromPin = pin !== undefined
  if (result.ok) {
    const { window, pin_set: pinSet, pin_unknown: pinUnknown } = result.status
    usePhonesStore.setState(fromPin ? { pinSet, pinUnknown, pinLocked: false, pinRetryAt: null } : { pinSet, pinUnknown })
    if (!result.status.available || window === undefined) {
      setFlow({ step: 'unavailable' })
      return
    }
    windowOpen = true
    forgetFlowPin()
    if (pin !== undefined) flowPin = pin
    const { phones, status } = usePhonesStore.getState()
    phonesBefore = status === 'ready' ? new Set(phones.map((phone) => phone.id)) : null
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
    case 'pin_invalid':
      setFlow({ step: 'pin', grant, mode: 'enter', busy: false, problem: problemOf(result.problem), retryAt: null })
      return
    case 'pin_locked':
      noteRefusal('pin_locked', result.retryAt ?? null)
      setFlow(lockedFlow(grant, result.retryAt ?? null))
      return
    case 'pin_unknown':
      noteRefusal('pin_unknown', null)
      setFlow({ step: 'pin_unknown', grant })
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
  const current = api
  if (current === null) return
  setFlow(busy)
  codeRequests += 1
  const result = await current
    .openPairing({
      role: grant.role,
      ...(grant.role === 'guest' ? { guest_until: grant.until } : {}),
      ...(pin === undefined ? {} : { pin }),
    })
    .finally(() => {
      codeRequests -= 1
    })
  if (api !== current) return
  if (usePhonesStore.getState().flow !== busy) {
    // The person went back or left meanwhile, so this code is shown to nobody.
    if (result.ok) leftBehind()
    return
  }
  const stray = strayCode
  strayCode = false
  applyOpenResult(grant, result, pin)
  if (!stray) return
  // An older request opened a code too, and the home may have opened it last.
  if (usePhonesStore.getState().flow?.step === 'code') void refreshCode()
  else void current.closePairing()
}

/** A code was opened for a screen that has moved on. */
function leftBehind(): void {
  // A newer code is on screen: make sure it is the one the home holds now.
  if (usePhonesStore.getState().flow?.step === 'code') {
    void refreshCode()
    return
  }
  // A newer "Show the code" is on its way: it replaces this one at the home,
  // and closing now could close that one instead. It decides.
  if (codeRequests > 0) {
    strayCode = true
    return
  }
  // Do not leave a code open behind the person.
  void api?.closePairing()
}

function pinFlow(grant: Grant): AddFlow {
  const { pinSet, pinUnknown, pinLocked, pinRetryAt } = usePhonesStore.getState()
  if (pinUnknown) return { step: 'pin_unknown', grant }
  if (pinSet && isFuture(pinRetryAt)) return lockedFlow(grant, pinRetryAt)
  // Locked, for how long unknown: let them try; the home answers with the wait.
  if (pinSet && pinLocked) return lockedFlow(grant, null)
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
      switch (result.problem) {
        case 'pin_wrong':
          // Someone chose a PIN in the meantime: ask for that one.
          usePhonesStore.setState({ pinSet: true })
          setFlow({ ...flow, mode: 'enter', problem: null })
          return
        case 'pin_unknown':
          noteRefusal('pin_unknown', null)
          setFlow({ step: 'pin_unknown', grant: flow.grant })
          return
        case 'pin_locked':
          noteRefusal('pin_locked', result.retryAt ?? null)
          setFlow({ ...flow, problem: 'locked', retryAt: result.retryAt ?? null })
          return
        default:
          setFlow({ ...flow, problem: result.problem === 'pin_invalid' ? 'invalid' : 'failed' })
          return
      }
    }
    usePhonesStore.setState({ pinSet: true, pinUnknown: false })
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

/**
 * The panel is connected again: read the list again, and if a phone joined
 * through this screen's code meanwhile (its message was missed), say so as
 * if it had just arrived.
 */
async function resync(): Promise<void> {
  const { status, flow } = usePhonesStore.getState()
  const waiting = flow?.step === 'code' || flow?.step === 'closed'
  // Nobody has looked at the list yet: nothing to bring up to date.
  if (status === 'idle' && !waiting) return
  await loadPhones()
  const before = phonesBefore
  const now = usePhonesStore.getState().flow
  if (before === null || (now?.step !== 'code' && now?.step !== 'closed')) return
  const joined = usePhonesStore
    .getState()
    .phones.filter((phone) => !before.has(phone.id) && phone.role === now.grant.role)
    .sort((a, b) => Date.parse(b.added_at) - Date.parse(a.added_at))[0]
  if (joined === undefined) return
  stopRotation()
  // Not added to `flowPhones`: told apart only by the list, it might have
  // joined through another screen's code, so "Undo" asks for the PIN.
  setFlow({ step: 'added', phone: joined })
}

function onEvent(event: PhonesEvent): void {
  const { flow } = usePhonesStore.getState()
  if (event.type === 'resync') {
    void resync()
    return
  }
  if (event.type === 'phones_changed') {
    void loadPhones()
    const { added } = event
    if (added === undefined) return
    if (flow?.step === 'code' || flow?.step === 'closed') {
      // The code stays valid for this screen until it is left, so a
      // second phone trying the same code is still noticed.
      stopRotation()
      if (flowPin !== null) flowPhones.add(added.id)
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
          // whether it worked (the PIN prompt says so itself).
          void removePhone(added).then((outcome) => {
            if (outcome === 'done') toast.success(i18n.t('phones.removed', { name: added.name }))
            else if (outcome === 'failed') toast.error(i18n.t('phones.removeFailed', { name: added.name }))
          })
        },
      },
    })
    return
  }
  if (event.kind === 'pin_chosen' || event.kind === 'pin_changed') {
    // Every admin hears this, so a PIN chosen behind their back is noticed.
    usePhonesStore.setState({ pinSet: true, pinUnknown: false })
    toast(i18n.t(event.kind === 'pin_chosen' ? 'phones.pinAlert.chosen' : 'phones.pinAlert.changed'), {
      id: `pin-alert:${event.kind}`,
    })
    return
  }
  if (event.kind === 'used_away') {
    // Every admin hears the first time each phone is used from away.
    if (event.phone !== undefined) {
      toast(i18n.t('phones.usedAway', { name: event.phone.name }), { id: `used-away:${event.phone.id}` })
    }
    return
  }
  if (event.kind === 'phone_check_again') {
    // The settings PIN set a phone up to open doors again, after its faces
    // or fingerprints changed: every admin hears it.
    if (event.phone !== undefined) {
      toast(i18n.t('phones.phoneCheckAgain', { name: event.phone.name }), {
        id: `phone-check-again:${event.phone.id}`,
      })
    }
    return
  }
  if (event.kind === 'phone_check_wrong_pin') {
    // A wrong settings PIN on a phone, setting up its check: every admin
    // hears it, so guessing from a stolen phone is noticed.
    if (event.phone !== undefined) {
      toast(i18n.t('phones.phoneCheckWrongPin', { name: event.phone.name }))
    }
    return
  }
  if (event.kind === 'code_reused') {
    stopRotation()
    setFlow({ step: 'reused', phone: event.phone ?? (flow?.step === 'added' ? flow.phone : null) })
    return
  }
  // Invitations and notices are `invitations-store.ts`'s; only the code's own end is left.
  if (event.kind !== 'window_closed') return
  if (flow?.step === 'code') {
    stopRotation()
    windowOpen = false
    setFlow({ step: 'closed', grant: flow.grant })
  }
}
