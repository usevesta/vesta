/**
 * The phone's state on the page: the shell's view (waited on, one request
 * at a time), plus what only the page knows (the camera's permission, a scan
 * in progress, "adding another home").
 *
 * The link the app's own scanner reads never reaches the page; the one the
 * system's scanner reads is handed to the shell at once and never kept here.
 */
import { create } from 'zustand'

import type { PhoneState } from '@/api/generated/phone-shell'
import { useConnectionStore } from '@/lib/ws/connection-store'
import type { Camera, CameraAccess, PhonePlatform } from '@/platform/phone'
import { notAnsweringSince } from '@/phone/logic'

export interface PhoneStore {
  platform: PhonePlatform | null
  /** The shell's view; null until it answered. */
  state: PhoneState | null
  /** The person asked to add another home while one is on screen. */
  adding: boolean
  /** null: not checked yet. */
  camera: CameraAccess | null
  /** The camera is showing, reading the code. */
  scanning: boolean
  /** Showing or removing a home. */
  busy: boolean
  /** The last action did not work (the camera, or the shell). */
  problem: 'scan_failed' | 'failed' | null
  /** Since when the home on screen has not answered (`watchNotAnswering`). */
  notAnsweringSince: number | null
  /** Since when the home on screen has been reached the long way (through a relay); null while not. */
  longWaySince: number | null
}

const INITIAL: PhoneStore = {
  platform: null,
  state: null,
  adding: false,
  camera: null,
  scanning: false,
  busy: false,
  problem: null,
  notAnsweringSince: null,
  longWaySince: null,
}

export const usePhoneStore = create<PhoneStore>()(() => INITIAL)

const set = usePhoneStore.setState
const get = usePhoneStore.getState

/** After a failed wait, the next one starts this much later. */
const RETRY_MS = 1_000

function apply(state: PhoneState, now: () => number = Date.now) {
  const joined = state.join.status === 'done' && state.join.outcome.outcome === 'joined'
  // Since when the long way: kept while it lasts, gone once it ends.
  const previous = get().longWaySince
  const longWaySince = state.long_way ? (previous ?? now()) : null
  // A new home joined: "adding another" is over.
  set({ state, adding: joined ? false : get().adding, longWaySince })
}

/** Follows the shell's view until the returned function is called. */
export function startPhone(platform: PhonePlatform, initial: PhoneState): () => void {
  const run = { stopped: false }
  const stopped = () => run.stopped
  set({ ...INITIAL, platform })
  apply(initial)
  void (async () => {
    let after = initial.version
    while (!stopped()) {
      try {
        const next = await platform.state(after)
        if (stopped()) return
        apply(next)
        after = next.version
      } catch {
        await new Promise((resolve) => setTimeout(resolve, RETRY_MS))
      }
    }
  })()
  return () => {
    run.stopped = true
    set(INITIAL)
  }
}

/** This phone's camera as the shell says it is reached; null when it has none (a computer). */
function cameraOf(platform: PhonePlatform | null, state: PhoneState | null): Camera | null {
  if (platform === null || state === null || state.camera === 'none') return null
  return platform.cameras[state.camera]
}

/** Whether the camera may be used, as it is now (shown before asking). */
export async function checkCamera(): Promise<void> {
  const camera = cameraOf(get().platform, get().state)
  if (camera === null) return
  set({ camera: await camera.access() })
}

/**
 * "Scan the code": asks for the camera first if needed (the screen has said
 * why in plain words already), then reads one code; its home is joined in
 * the shell (the app's own scanner) or its link handed to the shell at once
 * (the system's).
 */
export async function scanCode(): Promise<void> {
  const { platform, state, scanning } = get()
  const camera = cameraOf(platform, state)
  if (platform === null || camera === null || scanning) return
  set({ problem: null })
  let access = await camera.access()
  if (access === 'ask') access = await camera.ask()
  set({ camera: access })
  if (access !== 'granted') return
  set({ scanning: true })
  const result = await camera.scan()
  set({ scanning: false })
  switch (result.kind) {
    case 'read':
      // The shell's view says how it went; nothing of the link stays here.
      await platform.join(result.text)
      return
    case 'handed':
    case 'cancelled':
      return
    case 'refused':
      set({ camera: 'refused' })
      return
    case 'failed':
      set({ problem: 'scan_failed' })
  }
}

export async function cancelScan(): Promise<void> {
  await cameraOf(get().platform, get().state)?.cancel()
  set({ scanning: false })
}

/**
 * After a "no" for good: this app's page in the phone's settings, then
 * look again. (Android answers as soon as its settings open, so the scan
 * screen also looks again when the person comes back.)
 */
export async function openCameraSettings(): Promise<void> {
  const camera = cameraOf(get().platform, get().state)
  if (camera === null) return
  await camera.openSettings()
  set({ camera: await camera.access() })
}

/** Shows a home; the shell then signs the page in again, which reloads it. */
export async function showHome(home: string): Promise<void> {
  const { platform, busy } = get()
  if (platform === null || busy) return
  set({ busy: true, problem: null })
  const shown = await platform.show(home)
  set({ busy: false, problem: shown ? null : 'failed', adding: false })
}

/** "Remove this home", on this phone only. */
export async function removeHome(home: string): Promise<boolean> {
  const { platform, busy } = get()
  if (platform === null || busy) return false
  set({ busy: true, problem: null })
  const removed = await platform.remove(home)
  set({ busy: false, problem: removed ? null : 'failed' })
  return removed
}

/** The person read how the last join went. */
export async function dismissJoin(): Promise<void> {
  await get().platform?.dismiss()
}

/** "Add another home" (true) or back to the one on screen (false). */
export function setAdding(adding: boolean): void {
  set({ adding, problem: null })
}

/**
 * While a home is on screen: keeps `notAnsweringSince` from the link and
 * the page's own live connection to the home, whichever notices first.
 * `now` is the page's clock (tests pass their own).
 */
export function watchNotAnswering(now: () => number = Date.now): () => void {
  const update = () => {
    const link = get().state?.link
    if (link === undefined) return
    const socketOpen = useConnectionStore.getState().status === 'open'
    const previous = get().notAnsweringSince
    const next = notAnsweringSince(link, socketOpen, previous, now())
    if (next !== previous) set({ notAnsweringSince: next })
  }
  set({ notAnsweringSince: null })
  update()
  const unwatchPhone = usePhoneStore.subscribe(update)
  const unwatchSocket = useConnectionStore.subscribe(update)
  return () => {
    unwatchPhone()
    unwatchSocket()
    set({ notAnsweringSince: null })
  }
}
