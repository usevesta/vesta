/**
 * The device the panel runs on: keep the screen awake, dim it, kiosk mode,
 * and what it lets the home do with the screen off (Android tablets).
 *
 * Inside the VESTA app these are the shell's kiosk commands (the only
 * native calls the page is allowed to make). In a plain browser nothing can
 * be controlled, so every call reports `unsupported` and the panel falls
 * back to what a web page can do. Types are generated from Rust.
 */
import type {
  Allowance,
  BrightnessRequest,
  KeepAwakeRequest,
  KeepRunning,
  KioskCapabilities,
  KioskError,
  OpenOnStartRequest,
} from '@/api/generated/shell'

/** `ok`, or why nothing happened. */
export type PlatformResult = 'ok' | KioskError

export interface Platform {
  capabilities: () => Promise<KioskCapabilities>
  setKeepAwake: (on: boolean) => Promise<PlatformResult>
  /** 0 (darkest) to 100. */
  setBrightness: (percent: number) => Promise<PlatformResult>
  /** Give brightness back to the system and the user's own setting. */
  restoreBrightness: () => Promise<PlatformResult>
  enterKiosk: () => Promise<PlatformResult>
  exitKiosk: () => Promise<PlatformResult>
  /** What the device lets the home do with the screen off. */
  keepRunning: () => Promise<KeepRunning>
  /**
   * These may show one of the device's own dialogs or settings screens,
   * and resolve once the person is back: with what is true now, or why
   * nothing happened.
   */
  allowNotice: () => Promise<KeepRunning | KioskError>
  allowBattery: () => Promise<KeepRunning | KioskError>
  setOpenOnStart: (on: boolean) => Promise<KeepRunning | KioskError>
}

export const NO_CAPABILITIES: KioskCapabilities = Object.freeze({
  brightness: false,
  keep_awake: false,
  kiosk: false,
  locks_device: false,
})

/** Nothing to allow: the home does not run on this device. */
export const NOTHING_TO_KEEP_RUNNING: KeepRunning = Object.freeze({
  notice: 'not_needed',
  battery: 'not_needed',
  open_on_start: null,
})

const unsupported = (): Promise<'unsupported'> => Promise.resolve('unsupported')

/** A plain browser: nothing to control. */
export const browserPlatform: Platform = Object.freeze({
  capabilities: () => Promise.resolve(NO_CAPABILITIES),
  setKeepAwake: unsupported,
  setBrightness: unsupported,
  restoreBrightness: unsupported,
  enterKiosk: unsupported,
  exitKiosk: unsupported,
  keepRunning: () => Promise.resolve(NOTHING_TO_KEEP_RUNNING),
  allowNotice: unsupported,
  allowBattery: unsupported,
  setOpenOnStart: unsupported,
})

/** Tauri's `invoke`, narrowed to what this module needs. */
export type Invoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>

function isKioskError(value: unknown): value is KioskError {
  return value === 'unsupported' || value === 'failed'
}

function decodeCapabilities(value: unknown): KioskCapabilities {
  if (typeof value !== 'object' || value === null) return NO_CAPABILITIES
  const flag = (key: keyof KioskCapabilities) => (value as Record<string, unknown>)[key] === true
  return {
    brightness: flag('brightness'),
    keep_awake: flag('keep_awake'),
    kiosk: flag('kiosk'),
    locks_device: flag('locks_device'),
  }
}

const ALLOWANCES: readonly Allowance[] = ['not_needed', 'allowed', 'ask', 'refused']

function decodeAllowance(value: unknown): Allowance {
  return ALLOWANCES.find((allowance) => allowance === value) ?? 'not_needed'
}

/** Anything unexpected reads as "nothing to allow", so nothing is shown. */
export function decodeKeepRunning(value: unknown): KeepRunning {
  if (typeof value !== 'object' || value === null) return NOTHING_TO_KEEP_RUNNING
  const record = value as Record<string, unknown>
  const openOnStart = record.open_on_start
  return {
    notice: decodeAllowance(record.notice),
    battery: decodeAllowance(record.battery),
    open_on_start: typeof openOnStart === 'boolean' ? openOnStart : null,
  }
}

function clampPercent(percent: number): number {
  return Number.isFinite(percent) ? Math.min(100, Math.max(0, Math.round(percent))) : 100
}

/** The VESTA app shell, through its kiosk commands. */
export function shellPlatform(invoke: Invoke): Platform {
  const run = async (command: string, args?: Record<string, unknown>): Promise<PlatformResult> => {
    try {
      await invoke<null>(command, args)
      return 'ok'
    } catch (error) {
      return isKioskError(error) ? error : 'failed'
    }
  }
  const ask = async (command: string, args?: Record<string, unknown>): Promise<KeepRunning | KioskError> => {
    try {
      return decodeKeepRunning(await invoke<unknown>(command, args))
    } catch (error) {
      return isKioskError(error) ? error : 'failed'
    }
  }
  return {
    capabilities: async () => {
      try {
        return decodeCapabilities(await invoke<unknown>('kiosk_capabilities'))
      } catch {
        return NO_CAPABILITIES
      }
    },
    setKeepAwake: (on) => {
      const request: KeepAwakeRequest = { on }
      return run('kiosk_set_keep_awake', { request })
    },
    setBrightness: (percent) => {
      const request: BrightnessRequest = { percent: clampPercent(percent) }
      return run('kiosk_set_brightness', { request })
    },
    restoreBrightness: () => run('kiosk_restore_brightness'),
    enterKiosk: () => run('kiosk_enter'),
    exitKiosk: () => run('kiosk_exit'),
    keepRunning: async () => {
      const status = await ask('kiosk_keep_running')
      return typeof status === 'string' ? NOTHING_TO_KEEP_RUNNING : status
    },
    allowNotice: () => ask('kiosk_allow_notice'),
    allowBattery: () => ask('kiosk_allow_battery'),
    setOpenOnStart: (on) => {
      const request: OpenOnStartRequest = { on }
      return ask('kiosk_set_open_on_start', { request })
    },
  }
}
