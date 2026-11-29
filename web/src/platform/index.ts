import { invoke, isTauri } from '@tauri-apps/api/core'

import type { PhoneState } from '@/api/generated/phone-shell'
import { probePhone, type PhonePlatform } from '@/platform/phone'
import { browserPlatform, shellPlatform, type Platform } from '@/platform/platform'

export {
  browserPlatform,
  NO_CAPABILITIES,
  NOTHING_TO_KEEP_RUNNING,
  shellPlatform,
  type Platform,
  type PlatformResult,
} from '@/platform/platform'

let current: Platform | null = null

/** This device: the app shell when running inside it, a plain browser otherwise. */
export function platform(): Platform {
  current ??= isTauri() ? shellPlatform(invoke) : browserPlatform
  return current
}

export type { CameraAccess, PhonePlatform, ScanResult } from '@/platform/phone'

let phone: Promise<{ phone: PhonePlatform; state: PhoneState } | null> | null = null

/**
 * The phone's side of the app shell and its view now, when this page runs
 * in the app built for a phone; `null` on the wall panel and in a browser.
 */
export function phonePlatform(): Promise<{ phone: PhonePlatform; state: PhoneState } | null> {
  phone ??= isTauri() ? probePhone(invoke) : Promise.resolve(null)
  return phone
}
