/**
 * What the device lets the home do with the screen off (an Android wall
 * tablet): its quiet notice, being left out of battery saving, and opening
 * by itself when the tablet starts. Each is the device's own question, so
 * this module only asks the platform and keeps what is true now; the React
 * parts render it. Elsewhere (a browser, a desktop) there is nothing to
 * show.
 *
 * The notice and the battery exemption are offered once per screen
 * (`KeepRunningOffer`); after that they live in Settings, This screen.
 */
import { create } from 'zustand'

import type { Allowance, KeepRunning } from '@/api/generated/shell'
import { NOTHING_TO_KEEP_RUNNING, type Platform } from '@/platform'

export type Ask = 'notice' | 'battery'

export interface KeepRunningState {
  status: KeepRunning
  /** One of the device's dialogs is open: the buttons wait for it. */
  busy: boolean
  /** The one-time offer was shown on this screen. */
  offered: boolean
  /**
   * The questions of the offer while it shows (empty otherwise), fixed
   * when it opens so the answers stay in view.
   */
  offer: Ask[]
  /** The last request failed (the device refused to show its screen). */
  failed: boolean
}

const OFFERED_KEY = 'vesta.keepRunning.offered'

function readOffered(): boolean {
  try {
    return localStorage.getItem(OFFERED_KEY) === 'yes'
  } catch {
    return false
  }
}

export const useKeepRunningStore = create<KeepRunningState>()(() => ({
  status: NOTHING_TO_KEEP_RUNNING,
  busy: false,
  offered: readOffered(),
  offer: [],
  failed: false,
}))

/** Something to show at all: only where the home runs on this device. */
export function hasKeepRunning(status: KeepRunning): boolean {
  return status.notice !== 'not_needed' || status.battery !== 'not_needed' || status.open_on_start !== null
}

/** What the one-time offer asks for: the questions never asked yet. */
export function offerFor(status: KeepRunning): Ask[] {
  const asks: Ask[] = []
  if (status.notice === 'ask') asks.push('notice')
  if (status.battery === 'ask') asks.push('battery')
  return asks
}

/** Once per screen, and only while something was never asked. */
export function shouldOffer(state: Pick<KeepRunningState, 'status' | 'offered'>): boolean {
  return !state.offered && offerFor(state.status).length > 0
}

/** The offer was seen and closed: never again on this screen. */
export function closeOffer(): void {
  try {
    localStorage.setItem(OFFERED_KEY, 'yes')
  } catch {
    // Storage unavailable: it shows again next time, at most.
  }
  useKeepRunningStore.setState({ offered: true, offer: [] })
}

/** What one allowance currently is. */
export function allowanceOf(status: KeepRunning, ask: Ask): Allowance {
  return ask === 'notice' ? status.notice : status.battery
}

/** Reads what is true now (also after a change in the device's settings). */
export async function refreshKeepRunning(platform: Platform): Promise<void> {
  const status = await platform.keepRunning()
  const state = useKeepRunningStore.getState()
  const opens = state.offer.length === 0 && shouldOffer({ status, offered: state.offered })
  useKeepRunningStore.setState(opens ? { status, offer: offerFor(status) } : { status })
}

/** One request at a time; the store always ends with what is true now. */
async function request(run: () => Promise<KeepRunning | string>): Promise<void> {
  if (useKeepRunningStore.getState().busy) return
  useKeepRunningStore.setState({ busy: true, failed: false })
  try {
    const result = await run()
    if (typeof result === 'string') useKeepRunningStore.setState({ failed: true })
    else useKeepRunningStore.setState({ status: result })
  } finally {
    useKeepRunningStore.setState({ busy: false })
  }
}

/**
 * The device's own question the first time, its settings screen after a
 * "no" (the clear path back).
 */
export function allow(platform: Platform, ask: Ask): Promise<void> {
  return request(() => (ask === 'notice' ? platform.allowNotice() : platform.allowBattery()))
}

/** "Open VESTA when this tablet starts". */
export function setOpenOnStart(platform: Platform, on: boolean): Promise<void> {
  return request(() => platform.setOpenOnStart(on))
}

/**
 * Loads the status now and whenever the panel shows again (the person may
 * have changed something in the device's settings meanwhile). Returns a
 * stop function.
 */
export function startKeepRunning(platform: Platform, target: Document = document): () => void {
  const refresh = () => {
    if (target.visibilityState === 'visible' && !useKeepRunningStore.getState().busy) {
      void refreshKeepRunning(platform)
    }
  }
  refresh()
  target.addEventListener('visibilitychange', refresh)
  return () => {
    target.removeEventListener('visibilitychange', refresh)
  }
}
