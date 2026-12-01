/**
 * The doorbell on a phone, with VESTA on screen. The wall panel's
 * full-screen overlay (`live/kiosk/kiosk.ts`) is not for a phone, so the
 * phone's own shell (`PhoneApp.tsx`, only ever loaded in the app built for
 * a phone) shows a notice of its own instead: on a `doorbell.pressed` from the
 * dashboard's doorbell (`doorbell_overlay.doorbell_target`), while the page
 * is visible. It says when it rang and closes by itself after the overlay's
 * `auto_dismiss_sec`, when tapped, or as soon as VESTA leaves the screen
 * (another app, the phone locked). It never wakes the screen or keeps it
 * on: that is the wall panel's. With VESTA off screen nothing shows here:
 * that waits for notifications (`docs/architecture/notifications.md`).
 *
 * Its state lives in its own store, apart from the wall panel's, so the
 * React part only renders it; the timer lives here and is testable.
 */
import { create } from 'zustand'

import type { Command, Dashboard, DoorbellOverlay, EndpointEvent, HomeInfo, Target } from '@/api/generated'
import type { EventSource } from '@/live/kiosk/kiosk'
import type { CommandOutcome, LiveClient } from '@/live/live-client'

export interface PhoneRing {
  /**
   * One visit to the door: it stays the same while the notice shows and
   * the bell is pressed again, and changes for a ring after the notice
   * closed or ran out. The card starts afresh for each visit, so a new one
   * never opens on a question left from the last ("Open the door?").
   */
  visit: number
  /** When the home says the doorbell rang (epoch ms). */
  at: number
  /** When the notice closes by itself (epoch ms); `null`: only when tapped. */
  until: number | null
}

export interface PhoneDoorbellState {
  /** The ring the notice shows, if any. */
  ring: PhoneRing | null
}

export const usePhoneDoorbellStore = create<PhoneDoorbellState>()(() => ({ ring: null }))

/** What the phone's notice follows from the dashboard's doorbell settings. */
export type PhoneDoorbellSettings = Pick<DoorbellOverlay, 'doorbell_target' | 'auto_dismiss_sec'>

/**
 * What the phone's notice follows: the dashboard's doorbell settings, once
 * the home is known and set up (a home still being set up shows only that
 * on a phone). `undefined`: no notice.
 */
export function doorbellToShow(dashboard: Dashboard | null, home: HomeInfo | null): DoorbellOverlay | undefined {
  return home?.set_up === true ? dashboard?.doorbell_overlay : undefined
}

/**
 * Whether the notice is on screen at `now`. A ring past its time is not,
 * even before its timer has run (timers wait while the app is in the
 * background).
 */
export function ringShowing(ring: PhoneRing | null, now: number): ring is PhoneRing {
  return ring !== null && (ring.until === null || now < ring.until)
}

/** How much of the time before it closes by itself is left, from 1 to 0. */
export function timeLeft(ring: PhoneRing, now: number, totalSec: number): number {
  if (ring.until === null || totalSec <= 0) return 1
  return Math.min(1, Math.max(0, (ring.until - now) / (totalSec * 1_000)))
}

/** "18:42", "6:42 PM": when it rang, in the language of the screen. */
export function formatRingTime(at: number, language: string): string {
  return new Intl.DateTimeFormat(language, { hour: 'numeric', minute: '2-digit' }).format(at)
}

/** At most one vibration in this long, however often the bell is pressed. */
export const RING_ATTENTION_GAP_MS = 4_000

let dismissTimer: ReturnType<typeof setTimeout> | null = null
let lastVisit = 0

function clearDismissTimer(): void {
  if (dismissTimer !== null) clearTimeout(dismissTimer)
  dismissTimer = null
}

/** Close the notice (tapped, time over, door opened, VESTA off screen). */
export function dismissPhoneDoorbell(): void {
  clearDismissTimer()
  if (usePhoneDoorbellStore.getState().ring !== null) usePhoneDoorbellStore.setState({ ring: null })
}

/** Whether the page is on screen, and when it leaves it. */
export interface PageVisibility {
  visible: () => boolean
  /** Calls `listener` each time the page leaves the screen; returns a stop function. */
  onHidden: (listener: () => void) => () => void
}

/** The page's own (`document.visibilityState`): hidden behind another app or a locked screen. */
const documentVisibility: PageVisibility = {
  visible: () => typeof document === 'undefined' || document.visibilityState !== 'hidden',
  onHidden: (listener) => {
    if (typeof document === 'undefined') return () => undefined
    const changed = () => {
      if (document.visibilityState === 'hidden') listener()
    }
    document.addEventListener('visibilitychange', changed)
    return () => {
      document.removeEventListener('visibilitychange', changed)
    }
  },
}

/** The home's time of the ring; when it arrived, if that cannot be read. */
function rangAt(event: EndpointEvent, arrived: number): number {
  const at = Date.parse(event.at)
  return Number.isFinite(at) ? at : arrived
}

export interface PhoneDoorbellOptions {
  now?: () => number
  visibility?: PageVisibility
  /**
   * Called as the notice shows, to get the person's attention (the phone
   * vibrates); at most once every `RING_ATTENTION_GAP_MS`.
   */
  onRing?: () => void
}

/**
 * Show the notice on `doorbell.pressed` from `settings.doorbell_target`
 * while the page is visible; close it after `auto_dismiss_sec` (never by
 * itself with 0), and whenever the page leaves the screen. Another press
 * while it shows restarts the countdown. A ring that reaches the page as
 * VESTA comes back on screen (held while it was away) shows with the
 * home's time of it. Returns a stop function.
 */
export function startPhoneDoorbell(
  settings: PhoneDoorbellSettings,
  events: EventSource,
  { now = Date.now, visibility = documentVisibility, onRing }: PhoneDoorbellOptions = {},
): () => void {
  let lastAttention = Number.NEGATIVE_INFINITY
  const stopEvents = events.onEvent((event) => {
    if (event.event !== 'doorbell.pressed' || event.target !== settings.doorbell_target) return
    // Off screen nothing could be seen: no notice to find later.
    if (!visibility.visible()) return
    clearDismissTimer()
    const arrived = now()
    const previous = usePhoneDoorbellStore.getState().ring
    const visit = ringShowing(previous, arrived) ? previous.visit : ++lastVisit
    const durationMs = settings.auto_dismiss_sec * 1_000
    usePhoneDoorbellStore.setState({
      ring: { visit, at: rangAt(event, arrived), until: durationMs > 0 ? arrived + durationMs : null },
    })
    if (durationMs > 0) dismissTimer = setTimeout(dismissPhoneDoorbell, durationMs)
    if (arrived - lastAttention >= RING_ATTENTION_GAP_MS) {
      lastAttention = arrived
      onRing?.()
    }
  })
  // Off screen, the notice goes, and its question with it.
  const stopHidden = visibility.onHidden(dismissPhoneDoorbell)
  return () => {
    stopEvents()
    stopHidden()
    dismissPhoneDoorbell()
  }
}

/** The door linked to the doorbell, as the notice's button opens it. */
export interface LinkedDoor {
  target: Target
  command: Command
  /** Its name, for the messages. */
  name: string
}

/**
 * Opens the door linked to the doorbell, once the person said yes on
 * screen: sent as confirmed, so on a phone its own face or fingerprint
 * check comes next (`live.ts`), and the home applies its rules ("Open doors
 * only at home" from away). The notice closes once the door answered yes;
 * after a refusal it stays, and the refusal says why.
 */
export async function openLinkedDoor(client: Pick<LiveClient, 'sendCommand'>, door: LinkedDoor): Promise<CommandOutcome> {
  const outcome = await client.sendCommand(door.target, door.command, { label: door.name, confirmed: true })
  if (outcome.ok) dismissPhoneDoorbell()
  return outcome
}
