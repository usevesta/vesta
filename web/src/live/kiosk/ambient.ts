/**
 * What the idle panel shows around the clock. Pure functions: the
 * screensaver and the doorbell overlay only render their results.
 *
 * Everything about the home is read by capability and endpoint type, never
 * by brand, and only from confirmed state: a line on the wall that might be
 * wrong is worse than no line.
 */
import type { Endpoint, EndpointType } from '@/api/generated'
import { parseTarget } from '@/api/target'
import type { DeviceData } from '@/live/device-store'

/** One thing worth knowing at a glance, most important first. */
export type GlanceItem =
  | { readonly kind: 'open'; readonly names: readonly string[] }
  | { readonly kind: 'charging' }
  | { readonly kind: 'lights_on'; readonly count: number }

/** Ways in: an open one is worth a line. Blinds and curtains are not. */
const ENTRANCES: ReadonlySet<EndpointType> = new Set<EndpointType>(['garage_door', 'gate', 'door'])

/** True only when the endpoint itself says it is open. */
function isOpen(endpoint: Endpoint): boolean {
  if (endpoint.capabilities.contact?.state?.open === true) return true
  if (!ENTRANCES.has(endpoint.type)) return false
  const cover = endpoint.capabilities.cover?.state
  if (cover === undefined) return false
  if (cover.open !== undefined) return cover.open
  return cover.position !== undefined && cover.position > 0
}

/**
 * The quiet line under the screensaver's clock. Empty while the data is
 * not live; devices that are not responding are left out.
 */
export function homeGlance(data: Pick<DeviceData, 'synced' | 'devices' | 'endpoints'>): GlanceItem[] {
  if (!data.synced) return []
  const open: string[] = []
  let charging = false
  let lightsOn = 0
  for (const [target, endpoint] of Object.entries(data.endpoints)) {
    const deviceId = parseTarget(target)?.deviceId
    if (deviceId === undefined || data.devices[deviceId]?.online !== true) continue
    if (isOpen(endpoint)) open.push(endpoint.name)
    if (endpoint.capabilities.ev_charger?.state?.status === 'charging') charging = true
    if (endpoint.type === 'light' && endpoint.capabilities.on_off?.state?.on === true) lightsOn += 1
  }
  const items: GlanceItem[] = []
  if (open.length > 0) items.push({ kind: 'open', names: open.sort((a, b) => a.localeCompare(b)) })
  if (charging) items.push({ kind: 'charging' })
  if (lightsOn > 0) items.push({ kind: 'lights_on', count: lightsOn })
  return items
}

export interface Offset {
  readonly x: number
  readonly y: number
}

/** Furthest the screensaver's content moves from the centre, in px. */
export const DRIFT_X = 32
export const DRIFT_Y = 24

/**
 * Where the screensaver's content sits during `minute` (minutes since the
 * epoch). It wanders a little every minute so no pixel shows the same thing
 * all night; the path only repeats after 13 × 17 minutes.
 */
export function driftOffset(minute: number): Offset {
  const turn = 2 * Math.PI * minute
  return {
    x: Math.round(DRIFT_X * Math.sin(turn / 13)),
    y: Math.round(DRIFT_Y * Math.sin(turn / 17)),
  }
}

/**
 * Opacity of the screensaver's clock and words at night. Dimmer, and still
 * readable (4.5:1 on the scrim: `src/theme/tokens.test.ts` checks it).
 */
export const NIGHT_DIM = 0.75

/** Late evening and night: the screensaver shows even dimmer. */
export function isNight(date: Date): boolean {
  const hour = date.getHours()
  return hour >= 22 || hour < 7
}

export interface Countdown {
  /** Whole seconds left, rounded up (never negative). */
  readonly seconds: number
  /** Part of the wait still left, 1 → 0. */
  readonly fraction: number
}

/** How much of a `totalSec` wait is left at `nowMs` when it ends at `untilMs`. */
export function countdown(untilMs: number, nowMs: number, totalSec: number): Countdown {
  const leftMs = Math.max(0, untilMs - nowMs)
  const totalMs = totalSec * 1_000
  return {
    seconds: Math.ceil(leftMs / 1_000),
    fraction: totalMs > 0 ? Math.min(1, leftMs / totalMs) : 0,
  }
}
