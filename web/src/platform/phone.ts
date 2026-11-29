/**
 * The phone's side of the app shell (the app built without the home inside):
 * the homes this phone was added to, the one on screen, joining a home from
 * the code on the wall panel, and the camera that reads it.
 *
 * Everything here is a call to the shell (`apps/tauri/src-tauri/src/phone`),
 * the only native calls a phone's page may make. The link in the code goes
 * straight from the scanner to `phone_join` and is kept nowhere; keys, the
 * link and its secret stay in Rust. Types are generated from Rust.
 */
import type { JoinOutcome, PhoneState } from '@/api/generated/phone-shell'
import type { Invoke } from '@/platform/platform'

/** Whether the page may use the camera to read the code. */
export type CameraAccess =
  /** Allowed. */
  | 'granted'
  /** Not asked yet, or asked once and refused: the phone's own question can be shown. */
  | 'ask'
  /** Refused for good: only the phone's settings can change it now. */
  | 'refused'

export type ScanResult =
  | { kind: 'read'; text: string }
  | { kind: 'cancelled' }
  | { kind: 'failed' }

export interface Camera {
  access: () => Promise<CameraAccess>
  /** Shows the phone's own question (or nothing, after a "no" for good). */
  ask: () => Promise<CameraAccess>
  /** This app's page in the phone's settings; resolves once the person is back. */
  openSettings: () => Promise<void>
  /**
   * Shows the camera behind the page (which turns see-through meanwhile)
   * until a code is read or `cancel` is called.
   */
  scan: () => Promise<ScanResult>
  cancel: () => Promise<void>
}

export interface PhonePlatform {
  /** The view now, or once its version is no longer `after` (the shell answers within about 25 s). */
  state: (after?: number) => Promise<PhoneState>
  /** Joins the home in `link` (what the scanner read). */
  join: (link: string) => Promise<JoinOutcome>
  /** Puts a home on screen: the shell signs the page in again (it reloads). */
  show: (home: string) => Promise<boolean>
  /** "Remove this home": its key and its entry, on this phone only. */
  remove: (home: string) => Promise<boolean>
  /** The page showed how the last join went. */
  dismiss: () => Promise<void>
  camera: Camera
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

/** The shell's phone commands and the scanner plugin, through Tauri's `invoke`. */
export function shellPhone(invoke: Invoke): PhonePlatform {
  const ok = async (command: string, args?: Record<string, unknown>): Promise<boolean> => {
    try {
      await invoke<null>(command, args)
      return true
    } catch {
      return false
    }
  }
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
    camera: {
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
        await ok('plugin:barcode-scanner|open_app_settings')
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
        await ok('plugin:barcode-scanner|cancel')
      },
    },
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
