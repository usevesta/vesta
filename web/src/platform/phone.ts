/**
 * The phone's side of the app shell (the app built without the home inside):
 * the homes this phone was added to, the one on screen, joining a home from
 * the code on the wall panel, and the camera that reads it.
 *
 * Everything here is a call to the shell (`apps/tauri/src-tauri/src/phone`),
 * the only native calls a phone's page may make. Keys, the link and its
 * secret stay in Rust: the app's own scanner (Android) hands the link to the
 * join without the page ever seeing it; the system's scanner hands it to the
 * page, which passes it straight to `phone_join` and keeps nothing. Types are
 * generated from Rust.
 */
import type { CameraAccess, JoinOutcome, PhoneState, Scan } from '@/api/generated/phone-shell'
import type { Invoke } from '@/platform/platform'

export type { CameraAccess }

export type ScanResult =
  /** The system's scanner read this: hand it to `join`. */
  | { kind: 'read'; text: string }
  /** The app's own scanner read a code and the shell joined its home: its view says how it went. */
  | { kind: 'handed' }
  | { kind: 'cancelled' }
  /** The camera may not be used (after all). */
  | { kind: 'refused' }
  /** The camera did not start. */
  | { kind: 'failed' }

export interface Camera {
  access: () => Promise<CameraAccess>
  /** Shows the phone's own question (or nothing, after a "no" for good). */
  ask: () => Promise<CameraAccess>
  /** This app's page in the phone's settings; resolves once the person is back (Android: at once). */
  openSettings: () => Promise<void>
  /**
   * Shows the camera behind the page (which turns see-through meanwhile)
   * until a code is read or `cancel` is called.
   */
  scan: () => Promise<ScanResult>
  cancel: () => Promise<void>
}

/** How this phone's camera is reached, as the shell says it (`PhoneState.camera`). */
export interface Cameras {
  /** The system's scanner, through its own commands (iOS). */
  system: Camera
  /** The app's commands, which pick who reads (Android). */
  app: Camera
}

export interface PhonePlatform {
  /** The view now, or once its version is no longer `after` (the shell answers within about 25 s). */
  state: (after?: number) => Promise<PhoneState>
  /** Joins the home in `link` (what the system's scanner read). */
  join: (link: string) => Promise<JoinOutcome>
  /** Puts a home on screen: the shell signs the page in again (it reloads). */
  show: (home: string) => Promise<boolean>
  /** "Remove this home": its key and its entry, on this phone only. */
  remove: (home: string) => Promise<boolean>
  /** The page showed how the last join went. */
  dismiss: () => Promise<void>
  cameras: Cameras
}

function isPhoneState(value: unknown): value is PhoneState {
  if (typeof value !== 'object' || value === null) return false
  const record = value as Record<string, unknown>
  return typeof record.version === 'number' && Array.isArray(record.homes) && typeof record.link === 'object'
}

/** The scanner plugin's permission states. */
function decodeAccess(value: unknown): CameraAccess {
  const state = typeof value === 'object' && value !== null ? (value as Record<string, unknown>).camera : value
  switch (state) {
    case 'granted':
      return 'granted'
    case 'prompt':
    case 'prompt-with-rationale':
      return 'ask'
    default:
      return 'refused'
  }
}

async function succeeds(invoke: Invoke, command: string, args?: Record<string, unknown>): Promise<boolean> {
  try {
    await invoke<null>(command, args)
    return true
  } catch {
    return false
  }
}

/** The system's scanner: Tauri's barcode-scanner plugin, camera permission included. */
function systemCamera(invoke: Invoke): Camera {
  return {
    access: async () => {
      try {
        return decodeAccess(await invoke<unknown>('plugin:barcode-scanner|check_permissions'))
      } catch {
        return 'refused'
      }
    },
    ask: async () => {
      try {
        return decodeAccess(await invoke<unknown>('plugin:barcode-scanner|request_permissions'))
      } catch {
        return 'refused'
      }
    },
    openSettings: async () => {
      await succeeds(invoke, 'plugin:barcode-scanner|open_app_settings')
    },
    scan: async () => {
      try {
        const read = await invoke<unknown>('plugin:barcode-scanner|scan', { windowed: true, formats: ['QR_CODE'] })
        const content = typeof read === 'object' && read !== null ? (read as Record<string, unknown>).content : null
        return typeof content === 'string' ? { kind: 'read', text: content } : { kind: 'failed' }
      } catch (error) {
        // `cancel` rejects the scan with "cancelled".
        return String(error).includes('cancel') ? { kind: 'cancelled' } : { kind: 'failed' }
      }
    },
    cancel: async () => {
      await succeeds(invoke, 'plugin:barcode-scanner|cancel')
    },
  }
}

const CAMERA_ACCESS: readonly CameraAccess[] = ['granted', 'ask', 'refused']

function resultOf(answer: Scan): ScanResult {
  switch (answer.result) {
    case 'read':
      return { kind: 'handed' }
    case 'cancelled':
      return { kind: 'cancelled' }
    case 'refused':
      return { kind: 'refused' }
    case 'failed':
    case 'use_system':
      return { kind: 'failed' }
  }
}

/**
 * The app's commands (Android): they ask for the camera and pick who reads.
 * The app's own scanner reads and joins in the shell; only when Google's
 * scanner can read right now does the shell say "use the system's", and if
 * that one does not start, the app's own reads at once. Same screen and
 * words either way.
 */
function appCamera(invoke: Invoke, system: Camera): Camera {
  // Which scanner a cancel is for, and whether the person cancelled while
  // the shell was still choosing.
  const scan = { system: false, cancelled: false }
  // Read through a function: a cancel lands while a scan awaits.
  const cancelled = () => scan.cancelled
  const access = async (ask: boolean): Promise<CameraAccess> => {
    try {
      const answer = await invoke<unknown>('phone_camera', { ask })
      return CAMERA_ACCESS.find((known) => known === answer) ?? 'refused'
    } catch {
      return 'refused'
    }
  }
  const scanned = async (systemFailed: boolean): Promise<Scan> => {
    try {
      return await invoke<Scan>('phone_scan', { systemFailed })
    } catch {
      return { result: 'failed' }
    }
  }
  return {
    access: () => access(false),
    ask: () => access(true),
    openSettings: async () => {
      await succeeds(invoke, 'phone_camera_settings')
    },
    scan: async () => {
      scan.cancelled = false
      const first = await scanned(false)
      if (first.result !== 'use_system') return resultOf(first)
      if (cancelled()) return { kind: 'cancelled' }
      scan.system = true
      const read = await system.scan()
      scan.system = false
      if (read.kind !== 'failed' || cancelled()) return read
      // Google's scanner did not start: the app's own reads, at once.
      return resultOf(await scanned(true))
    },
    cancel: async () => {
      scan.cancelled = true
      if (scan.system) await system.cancel()
      else await succeeds(invoke, 'phone_scan_cancel')
    },
  }
}

/** The shell's phone commands and the scanners, through Tauri's `invoke`. */
export function shellPhone(invoke: Invoke): PhonePlatform {
  const ok = (command: string, args?: Record<string, unknown>) => succeeds(invoke, command, args)
  const system = systemCamera(invoke)
  return {
    state: async (after) => {
      const state = await invoke<unknown>('phone_state', { after: after ?? null })
      if (!isPhoneState(state)) throw new Error('unexpected answer from the app')
      return state
    },
    join: async (link) => {
      try {
        return await invoke<JoinOutcome>('phone_join', { link })
      } catch {
        return { outcome: 'failed' }
      }
    },
    show: (home) => ok('phone_show', { home }),
    remove: (home) => ok('phone_remove', { home }),
    dismiss: async () => {
      await ok('phone_dismiss')
    },
    cameras: { system, app: appCamera(invoke, system) },
  }
}

/**
 * The phone's shell, if this page runs in it, with the view as it is now;
 * `null` on the wall panel, in the app built with the home inside, and in a
 * browser (none of them has these commands).
 */
export async function probePhone(invoke: Invoke): Promise<{ phone: PhonePlatform; state: PhoneState } | null> {
  const phone = shellPhone(invoke)
  try {
    return { phone, state: await phone.state() }
  } catch {
    return null
  }
}
