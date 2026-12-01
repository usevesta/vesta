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
import type { CommandRequest } from '@/api/generated'
import type {
  CameraAccess,
  ConfirmOutcome,
  JoinOutcome,
  PhoneState,
  Scan,
  TieOutcome,
  TieState,
} from '@/api/generated/phone-shell'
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
  /**
   * A sensitive command the person asked for: the app asks the phone
   * whether it is the person (the system's face or fingerprint prompt,
   * showing `prompt`, with `cancel` on its cancel button) and only then
   * sends `request` itself. Anything but `sent` means nothing was sent;
   * `unavailable` means this app has no prompt (a computer).
   */
  confirmCommand: (prompt: string, cancel: string, request: CommandRequest) => Promise<ConfirmOutcome>
  /**
   * Whether this phone's check before a door is tied to the faces and
   * fingerprints set up on it, for `home`, as far as it can tell without a
   * prompt.
   */
  tieStatus: (home: string) => Promise<TieState>
  /**
   * Ties it to the faces and fingerprints set up now, for `home` (on
   * screen): the home is asked first (at home only; with the settings PIN,
   * `pin`, once the phone has a tie for it), then the system's prompt
   * showing `prompt`.
   */
  tie: (home: string, pin: string | null, prompt: string, cancel: string) => Promise<TieOutcome>
  /**
   * A short vibration, as the doorbell's notice shows with VESTA on screen: the
   * phone's own (Android: its settings for a notification's vibration
   * apply; iOS: Apple's brief vibration). Nothing where it has none (a
   * computer), and never an error.
   */
  vibrate: () => Promise<void>
  cameras: Cameras
}

function isPhoneState(value: unknown): value is PhoneState {
  if (typeof value !== 'object' || value === null) return false
  const record = value as Record<string, unknown>
  return typeof record.version === 'number' && Array.isArray(record.homes) && typeof record.link === 'object'
}

const REFUSALS = [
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
] as const

/**
 * The app's answer to `phone_confirm_command`, read strictly: anything this
 * page does not know is `cannot_check` (nothing was confirmed), never a
 * result and never `unavailable`.
 */
export function decodeConfirmOutcome(value: unknown): ConfirmOutcome {
  if (typeof value !== 'object' || value === null) return { outcome: 'cannot_check' }
  const record = value as Record<string, unknown>
  if (record.outcome === 'sent') {
    const result = record.result
    if (typeof result !== 'object' || result === null) return { outcome: 'cannot_check' }
    const fields = result as Record<string, unknown>
    if (typeof fields.request_id !== 'string' || typeof fields.ok !== 'boolean') return { outcome: 'cannot_check' }
    return { outcome: 'sent', result: result as Extract<ConfirmOutcome, { outcome: 'sent' }>['result'] }
  }
  const refusal = REFUSALS.find((known) => known === record.outcome)
  return refusal === undefined ? { outcome: 'cannot_check' } : { outcome: refusal }
}

const TIE_STATES: readonly TieState[] = ['tied', 'not_tied', 'changed', 'not_needed', 'unavailable']

/**
 * The app's answer to `phone_tie_status`, read strictly: anything this
 * page does not know is `tied`, which shows nothing; the check itself says
 * what is wrong before any door.
 */
export function decodeTieState(value: unknown): TieState {
  return TIE_STATES.find((known) => known === value) ?? 'tied'
}

/**
 * The app's answer to `phone_tie`, read strictly: anything this page does
 * not know is `failed` (nothing was kept, as far as it can tell).
 */
export function decodeTieOutcome(value: unknown): TieOutcome {
  if (typeof value !== 'object' || value === null) return { outcome: 'failed' }
  const record = value as Record<string, unknown>
  switch (record.outcome) {
    case 'tied':
    case 'not_needed':
    case 'home_too_old':
    case 'failed':
      return { outcome: record.outcome }
    case 'not_confirmed':
      return { outcome: 'not_confirmed', why: decodeConfirmOutcome(record.why) }
    case 'refused': {
      if (typeof record.error !== 'string') return { outcome: 'failed' }
      const wait = record.retry_after
      return typeof wait === 'number' && Number.isFinite(wait) && wait >= 0
        ? { outcome: 'refused', error: record.error, retry_after: wait }
        : { outcome: 'refused', error: record.error }
    }
    default:
      return { outcome: 'failed' }
  }
}

/**
 * The phone's own check of a sensitive command, from whatever page this is
 * (`inApp`: running inside the app shell). It never relies on knowing in
 * advance that this is a phone, so a phone whose first question to the app
 * failed still asks the phone:
 * - in a browser there is no app: `unavailable`, the "yes" on screen;
 * - in the app, the phone's check (`phone_confirm_command`); where the page
 *   may not ask it and the wall panel's commands answer instead, this is
 *   the wall panel: `unavailable` too;
 * - anything else that fails is `cannot_check`: nothing is sent.
 */
export async function confirmOnThisDevice(
  invoke: Invoke,
  inApp: boolean,
  prompt: string,
  cancel: string,
  request: CommandRequest,
): Promise<ConfirmOutcome> {
  if (!inApp) return { outcome: 'unavailable' }
  const answer = await shellPhone(invoke).confirmCommand(prompt, cancel, request)
  if (answer.outcome !== 'cannot_check') return answer
  try {
    await invoke<unknown>('kiosk_capabilities')
    return { outcome: 'unavailable' }
  } catch {
    return answer
  }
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
    confirmCommand: async (prompt, cancel, request) => {
      try {
        return decodeConfirmOutcome(await invoke<unknown>('phone_confirm_command', { prompt, cancel, request }))
      } catch {
        // The app did not answer: nothing was confirmed.
        return { outcome: 'cannot_check' }
      }
    },
    tieStatus: async (home) => {
      try {
        return decodeTieState(await invoke<unknown>('phone_tie_status', { id: home }))
      } catch {
        return 'tied'
      }
    },
    tie: async (home, pin, prompt, cancel) => {
      try {
        return decodeTieOutcome(await invoke<unknown>('phone_tie', { id: home, pin, prompt, cancel }))
      } catch {
        return { outcome: 'failed' }
      }
    },
    vibrate: async () => {
      await ok('phone_vibrate')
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
