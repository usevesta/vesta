/**
 * The app's single connection to the home. Everything live (widgets, the
 * connection banner, the doorbell, the screensaver) goes through this one
 * client; nothing else opens a WebSocket.
 */
import i18n from 'i18next'
import { toast } from 'sonner'

import type { Command, CommandRequest } from '@/api/generated'
import type { ConfirmOutcome } from '@/api/generated/phone-shell'
import { commandErrorKey } from '@/live/command-errors'
import { startDashboardSync } from '@/live/dashboard-store'
import { useDeviceStore } from '@/live/device-store'
import { createLiveClient, type CommandFailure, type LiveClient } from '@/live/live-client'
import { bindConnectionStore } from '@/lib/ws/connection-store'
import { sameOriginSocketUrl } from '@/lib/ws/url'
import { invoke, isTauri } from '@tauri-apps/api/core'

import { noteTieFromDoor } from '@/phone/tie-store'
import { confirmOnThisDevice } from '@/platform/phone'

function showCommandFailure(failure: CommandFailure): void {
  const name = failure.label ?? i18n.t('widget.unknownDevice')
  // One message per device: repeated taps replace it instead of stacking.
  toast.error(i18n.t(commandErrorKey(failure), { name }), { id: `command:${failure.target}` })
}

/** Unlocking (a lock, a charger) or opening (a door, a gate, a garage). */
function unlocks(command: Command): boolean {
  return (command.capability === 'lock' && command.action === 'unlock') || command.capability === 'ev_charger'
}

/**
 * In the app on a phone, the phone's own face or fingerprint check before a
 * sensitive command, in the person's language; elsewhere (a browser, the
 * wall panel, a computer) `unavailable`: the "yes" on screen confirms.
 */
async function confirmWithPhone(request: CommandRequest, label: string | undefined): Promise<ConfirmOutcome> {
  const name = label ?? i18n.t('widget.unknownDevice')
  const prompt = i18n.t(unlocks(request.command) ? 'phoneConfirm.unlock' : 'phoneConfirm.open', { name })
  const outcome = await confirmOnThisDevice(invoke, isTauri(), prompt, i18n.t('phoneConfirm.cancel'), request)
  // The phone's own notice, with its button, shows what to do next.
  if (outcome.outcome === 'not_tied' || outcome.outcome === 'changed') noteTieFromDoor(outcome.outcome)
  return outcome
}

let client: LiveClient | null = null

/** The app-wide client (created on first use). */
export function liveClient(): LiveClient {
  client ??= createLiveClient({
    url: () => sameOriginSocketUrl(window.location),
    store: useDeviceStore,
    onCommandFailed: showCommandFailure,
    confirmWithPhone,
  })
  return client
}

/** Connect, keep the dashboard and connection state in sync. Returns a stop function. */
export function startLive(): () => void {
  const live = liveClient()
  const unbindConnection = bindConnectionStore(live.socket)
  const stopDashboard = startDashboardSync(live)
  live.start()
  return () => {
    stopDashboard()
    unbindConnection()
    live.stop()
  }
}
