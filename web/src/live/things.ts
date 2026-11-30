/**
 * "Things" against the real home: the list comes from the device store
 * (the app's one connection), changes go over REST. Once the home answers,
 * the change is applied to the device store at once, so tiles show the new
 * name without waiting; the home also sends every screen a fresh snapshot.
 */
import type { Device, DeviceId, DeviceUpdate, Endpoint, SettingsChange } from '@/api/generated'
import { API_BASE_PATH, type RequestOptions } from '@/api/http'
import { decodeDevice } from '@/api/protocol'
import { makeTarget, parseTarget } from '@/api/target'
import { useDeviceStore, type DeviceData, type DeviceStore, type DeviceSummary } from '@/live/device-store'
import { retryAt } from '@/live/phones'
import type { ChangeResult, HomeThings, SettingsResult, ThingsApi } from '@/things/api'
import { thingsOf } from '@/things/logic'
import { decodeDeviceSettings, settingsProblemOf } from '@/things/settings'
import { connectThings } from '@/things/things-store'

type Options = Omit<RequestOptions, 'signal'> & { now?: () => number }

/** How long the home gets to answer one request. */
const REQUEST_TIMEOUT_MS = 15_000

/** The things of the home as the device store has them. */
export function homeThings(data: Pick<DeviceData, 'synced' | 'devices' | 'endpoints' | 'rooms'>): HomeThings {
  const home = thingsOf(data.devices, data.endpoints, data.rooms)
  // Once a snapshot arrived, the list stays usable while reconnecting.
  return { ...home, ready: data.synced || Object.keys(data.devices).length > 0 }
}

/**
 * `data` with what the home answered about one device: its name, room and
 * the names, kinds and rooms of its parts. State is kept as the store has
 * it (it may be newer than the answer). `newRoom` names a room the person
 * just typed, until the next snapshot names it.
 */
export function withDevice(data: DeviceData, device: Device, newRoom?: string): DeviceData {
  const current = data.devices[device.id]
  if (current === undefined) return data
  const { endpoints: parts, ...summary } = device
  const endpoints = { ...data.endpoints }
  for (const part of parts) {
    const target = makeTarget(device.id, part.id)
    const known = endpoints[target]
    if (known === undefined) continue
    const next: Endpoint = { ...known, name: part.name, type: part.type }
    if (part.room === undefined) delete next.room
    else next.room = part.room
    endpoints[target] = next
  }
  const renamed: DeviceSummary = { ...current, name: summary.name }
  if (summary.room === undefined) delete renamed.room
  else renamed.room = summary.room
  const devices = { ...data.devices, [device.id]: renamed }
  const room = summary.room
  const rooms =
    room !== undefined && newRoom !== undefined && data.rooms[room] === undefined
      ? { ...data.rooms, [room]: newRoom }
      : data.rooms
  return { ...data, devices, endpoints, rooms }
}

/** `data` without device `id`: it is no longer in the home. */
export function withoutDevice(data: DeviceData, id: DeviceId): DeviceData {
  if (data.devices[id] === undefined) return data
  const devices = Object.fromEntries(Object.entries(data.devices).filter(([key]) => key !== id))
  const gone = (target: string) => parseTarget(target)?.deviceId === id
  const endpoints = Object.fromEntries(Object.entries(data.endpoints).filter(([target]) => !gone(target)))
  const pending = Object.fromEntries(Object.entries(data.pending).filter(([target]) => !gone(target)))
  return { ...data, devices, endpoints, pending }
}

async function json(response: Response): Promise<unknown> {
  try {
    return await response.json()
  } catch {
    return null
  }
}

/** The home's error shape: `{ "error": "<code>" }`. */
async function errorCode(response: Response): Promise<string | null> {
  const body = await json(response)
  if (typeof body !== 'object' || body === null || !('error' in body)) return null
  return typeof body.error === 'string' ? body.error : null
}

/** The thing is not in the home (a home without these changes says 404 too, without the code). */
async function isGone(response: Response): Promise<boolean> {
  return response.status === 404 && (await errorCode(response)) === 'unknown_device'
}

async function problemOf(response: Response | null): Promise<ChangeResult> {
  if (response === null) return { ok: false, problem: 'failed' }
  if (await isGone(response)) return { ok: false, problem: 'gone' }
  switch (response.status) {
    case 403:
      return { ok: false, problem: 'not_allowed' }
    case 422:
      return { ok: false, problem: 'refused' }
    default:
      return { ok: false, problem: 'failed' }
  }
}

/** What the home answered about a thing's settings. Never holds what was typed. */
async function settingsOf(response: Response | null, now: () => number): Promise<SettingsResult> {
  if (response === null) return { ok: false, problem: 'failed' }
  if (response.ok) {
    const settings = decodeDeviceSettings(await json(response))
    return settings === null ? { ok: false, problem: 'failed' } : { ok: true, settings }
  }
  const problem = settingsProblemOf(await errorCode(response))
  const at = problem === 'pin_locked' ? retryAt(response, now) : undefined
  return { ok: false, problem, ...(at === undefined ? {} : { retryAt: at }) }
}

export function createLiveThingsApi(options: Options = {}, store: DeviceStore = useDeviceStore): ThingsApi {
  const now = options.now ?? Date.now
  const request = async (method: string, path: string, body?: unknown): Promise<Response | null> => {
    const fetchImpl = options.fetch ?? fetch
    try {
      return await fetchImpl(`${options.baseUrl ?? ''}${API_BASE_PATH}${path}`, {
        method,
        // A connection that stalls (Wi-Fi to mobile data) must end as "the
        // home did not answer", not as a spinner that never stops.
        signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
        headers: { Accept: 'application/json', ...(body === undefined ? {} : { 'Content-Type': 'application/json' }) },
        ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      })
    } catch {
      return null
    }
  }
  const path = (id: DeviceId) => `/devices/${encodeURIComponent(id)}`

  return {
    watch(listener) {
      let last = ''
      const emit = () => {
        const home = homeThings(store.getState())
        // State changes many times a second; the list only when it changes.
        const key = JSON.stringify(home)
        if (key === last) return
        last = key
        listener(home)
      }
      emit()
      return store.subscribe(emit)
    },

    async update(id, update: DeviceUpdate) {
      const response = await request('PATCH', path(id), update)
      if (response?.ok !== true) return problemOf(response)
      const device = decodeDevice(await json(response))
      if (device?.id !== id) return { ok: false, problem: 'failed' }
      const typed = update.room?.kind === 'new' ? update.room.name : undefined
      store.setState((data) => withDevice(data, device, typed))
      return { ok: true }
    },

    async remove(id) {
      const response = await request('DELETE', path(id))
      if (response === null) return problemOf(response)
      // Not in the home: it is gone either way.
      if (!response.ok && !(await isGone(response))) return problemOf(response)
      store.setState((data) => withoutDevice(data, id))
      return { ok: true }
    },

    async settings(id) {
      return settingsOf(await request('GET', `${path(id)}/settings`), now)
    },

    async changeSettings(id, change: SettingsChange) {
      return settingsOf(await request('PUT', `${path(id)}/settings`, change), now)
    },
  }
}

/** Use the real home for "Things". Returns a stop function. */
export function startLiveThings(): () => void {
  return connectThings(createLiveThingsApi())
}
