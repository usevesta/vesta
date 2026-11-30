/**
 * State of the "Things" settings: the home's things as the home last said,
 * and the changes on their way. The home it talks to is whatever
 * `connectThings` was given: the real one or the sample one. Components
 * only read this store and call the functions below.
 *
 * Changes are optimistic: the list shows the new name or room (and hides a
 * removed thing) at once, marked as being saved, and goes back to what the
 * home says if it refuses.
 */
import { create } from 'zustand'

import type { DeviceId, SettingChange } from '@/api/generated'
import type { ChangeResult, HomeThings, SettingsResult, Thing, ThingsApi } from '@/things/api'
import { shownAfter, updateFor, type PendingChange, type ThingDraft } from '@/things/logic'

export interface ThingsState {
  readonly home: HomeThings
  readonly pending: Readonly<Record<DeviceId, PendingChange>>
}

const INITIAL: ThingsState = { home: { things: [], rooms: [], ready: false }, pending: {} }

export const useThingsStore = create<ThingsState>()(() => INITIAL)

let api: ThingsApi | null = null

const NOT_CONNECTED: ChangeResult = { ok: false, problem: 'failed' }

/** Use `next` as the home. Returns a function that disconnects it. */
export function connectThings(next: ThingsApi): () => void {
  api = next
  const unwatch = next.watch((home) => {
    if (api === next) useThingsStore.setState({ home })
  })
  return () => {
    unwatch()
    if (api !== next) return
    api = null
    useThingsStore.setState(INITIAL, true)
  }
}

function setPending(id: DeviceId, change: PendingChange | null): void {
  useThingsStore.setState((state) => {
    const pending = Object.fromEntries(Object.entries(state.pending).filter(([key]) => key !== id))
    return { pending: change === null ? pending : { ...pending, [id]: change } }
  })
}

/**
 * Save what the sheet shows. Resolves once the home answered; meanwhile
 * the list already shows it. Nothing to change: done at once.
 */
export async function saveThing(thing: Thing, draft: ThingDraft): Promise<ChangeResult> {
  const current = api
  if (current === null) return NOT_CONNECTED
  const update = updateFor(thing, draft)
  if (update === null) return { ok: true }
  const change: PendingChange = { kind: 'update', shown: shownAfter(thing, draft, useThingsStore.getState().home.rooms) }
  setPending(thing.id, change)
  const result = await current.update(thing.id, update)
  // A newer change to the same thing owns the pending entry now.
  if (useThingsStore.getState().pending[thing.id] === change) setPending(thing.id, null)
  return result
}

/** What may be set on a thing from here. */
export async function loadSettings(id: DeviceId): Promise<SettingsResult> {
  const current = api
  if (current === null) return { ok: false, problem: 'failed' }
  return current.settings(id)
}

/**
 * Change some of a thing's settings, with the settings PIN. Nothing is
 * kept here, neither the PIN nor what was typed: they go to the home once.
 */
export async function changeSettings(
  id: DeviceId,
  changes: readonly SettingChange[],
  pin: string | null,
): Promise<SettingsResult> {
  const current = api
  if (current === null) return { ok: false, problem: 'failed' }
  return current.changeSettings(id, { changes: [...changes], ...(pin === null ? {} : { pin }) })
}

/** Take a thing out of the home. It leaves the list at once; it comes back if the home refuses. */
export async function removeThing(thing: Thing): Promise<ChangeResult> {
  const current = api
  if (current === null) return NOT_CONNECTED
  const change: PendingChange = { kind: 'remove' }
  setPending(thing.id, change)
  const result = await current.remove(thing.id)
  if (useThingsStore.getState().pending[thing.id] === change) setPending(thing.id, null)
  return result
}
