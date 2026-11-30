/**
 * A thing's settings as the home describes them (`vesta_core::settings`):
 * the few its driver lets the household change from here, with the words
 * the home supplies. A secret, such as a key, is only ever "set" or "not
 * set" here: what was typed goes to the home once and is never kept.
 */
import type { DeviceSetting, DeviceSettings, LocalizedText, SettingValue } from '@/api/generated'
import type { SettingsProblem } from '@/things/api'
import { isPinRefusal } from '@/phones/api'
import type { PinProblem } from '@/phones/phones-store'

type UnknownRecord = Readonly<Record<string, unknown>>

function isRecord(value: unknown): value is UnknownRecord {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function isText(value: unknown): value is LocalizedText {
  return isRecord(value) && typeof value.en === 'string' && typeof value.es === 'string'
}

function decodeValue(value: unknown): SettingValue | null {
  if (!isRecord(value)) return null
  if (value.kind === 'switch' && typeof value.on === 'boolean') return { kind: 'switch', on: value.on }
  if (
    value.kind === 'secret' &&
    typeof value.set === 'boolean' &&
    typeof value.max_chars === 'number' &&
    Number.isInteger(value.max_chars) &&
    value.max_chars > 0
  ) {
    return { kind: 'secret', set: value.set, max_chars: value.max_chars }
  }
  return null
}

function decodeSetting(value: unknown): DeviceSetting | null {
  if (!isRecord(value) || typeof value.key !== 'string' || value.key === '' || !isText(value.label)) return null
  const setting = decodeValue(value.value)
  if (setting === null) return null
  const help = Array.isArray(value.help) ? value.help : []
  // Instructions with a step missing would mislead: all or none.
  const steps = help.every(isText) ? help : []
  return { key: value.key, label: value.label, help: steps, value: setting }
}

/** `GET`/`PUT /devices/{id}/settings`. A setting this version cannot show is left out. */
export function decodeDeviceSettings(value: unknown): DeviceSettings | null {
  if (!isRecord(value) || !Array.isArray(value.settings)) return null
  return { settings: value.settings.map(decodeSetting).filter((setting) => setting !== null) }
}

const CODES: Readonly<Record<string, SettingsProblem>> = {
  unknown_device: 'gone',
  not_allowed: 'not_allowed',
  unknown_setting: 'unknown_setting',
  invalid_setting: 'invalid_setting',
  not_accepted: 'not_accepted',
  not_checked: 'not_checked',
  try_later: 'try_later',
}

/** What the home's error code means here. A code this version does not know: `failed`. */
export function settingsProblemOf(code: string | null): SettingsProblem {
  if (code === null) return 'failed'
  if (isPinRefusal(code)) return code
  return CODES[code] ?? 'failed'
}

/** The PIN pad of a change: asking for the PIN, or choosing the home's first one. */
export interface PinStep {
  readonly mode: 'enter' | 'choose'
  readonly problem: PinProblem | null
  /** `locked`: when to try again, on this screen's clock. */
  readonly retryAt: string | null
}

/**
 * The pad after the home refused for the PIN's sake. null: not about the
 * PIN, or a PIN the home cannot check (`pin_unknown`), which no pad helps.
 */
export function pinStepAfter(current: PinStep, problem: string, retryAt: string | null): PinStep | null {
  switch (problem) {
    case 'pin_not_set':
      return { mode: 'choose', problem: null, retryAt: null }
    case 'pin_required':
      return { mode: 'enter', problem: null, retryAt: null }
    case 'pin_wrong':
      return { mode: 'enter', problem: 'wrong', retryAt: null }
    case 'pin_locked':
      return { mode: 'enter', problem: 'locked', retryAt }
    case 'pin_invalid':
      return { mode: current.mode, problem: 'invalid', retryAt: null }
    default:
      return null
  }
}
