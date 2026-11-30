/**
 * "Things" for the sample home: everything lives in this browser tab. The
 * things are the sample home's, named in the language the screen starts
 * in; renaming, moving and removing them changes the tiles and the
 * editor's Add list too, until the page is reloaded.
 */
import type { TFunction } from 'i18next'
import { create } from 'zustand'

import type { DeviceId, DeviceUpdate, Room, RoomChoice, Target } from '@/api/generated'
import { parseTarget } from '@/api/target'
import { demoItems } from '@/demo/demo-home'
import type { HomeItem } from '@/editor/model'
import type { ChangeResult, HomeThings, SettingsResult, Thing, ThingPart, ThingsApi } from '@/things/api'
import { kindChoices, roomNamed } from '@/things/logic'
import { connectThings } from '@/things/things-store'

export interface DemoThingsState {
  /** null: not started yet (the sample home shows its own names). */
  readonly things: readonly Thing[] | null
  /** Every room of the sample home, also ones with nothing in them now. */
  readonly rooms: readonly Room[]
}

export const useDemoThingsStore = create<DemoThingsState>()(() => ({ things: null, rooms: [] }))

/** Pretend saving takes a moment, so "Saving…" is visible. */
const DEMO_SAVE_MS = 400

/** Things not responding in the sample home (its camera outside). */
const OFFLINE: ReadonlySet<DeviceId> = new Set(['garden_camera'])

/** The sample home's things, from what the editor can add. */
export function demoThings(items: readonly HomeItem[]): { things: Thing[]; rooms: Room[] } {
  const things: Thing[] = []
  const rooms: Room[] = []
  for (const item of items) {
    const parsed = parseTarget(item.target)
    if (parsed === null) continue
    const { deviceId, endpointId } = parsed
    if (item.room !== undefined && !rooms.some((room) => room.id === item.room?.id)) rooms.push(item.room)
    const part: ThingPart = { id: endpointId, target: item.target, name: item.name, type: item.type }
    const index = things.findIndex((thing) => thing.id === deviceId)
    const known = things[index]
    if (known === undefined) {
      things.push({
        id: deviceId,
        name: item.partOf ?? item.name,
        room: item.room ?? null,
        online: !OFFLINE.has(deviceId),
        parts: [part],
      })
    } else {
      things[index] = { ...known, name: item.partOf ?? known.name, parts: [...known.parts, part] }
    }
  }
  return { things, rooms }
}

/** Rooms something is in, in the order of the things. */
function usedRooms(things: readonly Thing[]): Room[] {
  const rooms: Room[] = []
  for (const thing of things) {
    if (thing.room !== null && !rooms.some((room) => room.id === thing.room?.id)) rooms.push(thing.room)
  }
  return rooms
}

function chooseRoom(choice: RoomChoice, rooms: readonly Room[]): { room: Room | null; added?: Room } | null {
  switch (choice.kind) {
    case 'none':
      return { room: null }
    case 'existing': {
      const room = rooms.find((known) => known.id === choice.id)
      return room === undefined ? null : { room }
    }
    case 'new': {
      const name = choice.name.trim()
      if (name === '') return null
      const known = roomNamed(name, rooms)
      if (known !== undefined) return { room: known }
      const taken = new Set(rooms.map((room) => room.id))
      let n = rooms.length + 1
      while (taken.has(`room_${String(n)}`)) n += 1
      const added: Room = { id: `room_${String(n)}`, name }
      return { room: added, added }
    }
  }
}

/** `thing` changed as the home would (see `vesta-hub`'s `Runtime::update_device`). */
export function applyDemoUpdate(
  thing: Thing,
  update: DeviceUpdate,
  rooms: readonly Room[],
): { thing: Thing; added?: Room } | null {
  let next: Thing = thing
  let added: Room | undefined
  if (update.name !== undefined) {
    const name = update.name.trim()
    if (name === '') return null
    next = {
      ...next,
      name,
      parts: next.parts.length === 1 ? next.parts.map((part) => ({ ...part, name })) : next.parts,
    }
  }
  if (update.room !== undefined) {
    const chosen = chooseRoom(update.room, rooms)
    if (chosen === null) return null
    next = { ...next, room: chosen.room }
    added = chosen.added
  }
  for (const [id, change] of Object.entries(update.endpoints ?? {})) {
    const part = next.parts.find((known) => known.id === id)
    if (part === undefined) return null
    if (change.type !== undefined && change.type !== part.type && !kindChoices(part).some((kind) => kind === change.type)) {
      return null
    }
    const name = change.name?.trim()
    if (name === '') return null
    next = {
      ...next,
      parts: next.parts.map((known) =>
        known.id === id ? { ...known, name: name ?? known.name, type: change.type ?? known.type } : known,
      ),
    }
  }
  return added === undefined ? { thing: next } : { thing: next, added }
}

function wait(): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, DEMO_SAVE_MS)
  })
}

function homeOf(state: DemoThingsState): HomeThings {
  const things = state.things ?? []
  return { things, rooms: usedRooms(things), ready: state.things !== null }
}

export function createDemoThingsApi(): ThingsApi {
  return {
    watch(listener) {
      listener(homeOf(useDemoThingsStore.getState()))
      return useDemoThingsStore.subscribe((state, previous) => {
        if (state.things !== previous.things) listener(homeOf(state))
      })
    },

    async update(id, update): Promise<ChangeResult> {
      await wait()
      const { things, rooms } = useDemoThingsStore.getState()
      const thing = things?.find((known) => known.id === id)
      if (things === null || thing === undefined) return { ok: false, problem: 'gone' }
      const changed = applyDemoUpdate(thing, update, rooms)
      if (changed === null) return { ok: false, problem: 'refused' }
      useDemoThingsStore.setState({
        things: things.map((known) => (known.id === id ? changed.thing : known)),
        rooms: changed.added === undefined ? rooms : [...rooms, changed.added],
      })
      return { ok: true }
    },

    async remove(id): Promise<ChangeResult> {
      await wait()
      const { things } = useDemoThingsStore.getState()
      if (things !== null) useDemoThingsStore.setState({ things: things.filter((thing) => thing.id !== id) })
      return { ok: true }
    },

    // The sample home's things have nothing to set from here.
    settings(): Promise<SettingsResult> {
      return Promise.resolve({ ok: true, settings: { settings: [] } })
    },

    changeSettings(): Promise<SettingsResult> {
      return Promise.resolve({ ok: false, problem: 'unknown_setting' })
    },
  }
}

/** The sample home's things, in the language the screen starts in. Returns a stop function. */
export function startDemoThings(t: TFunction): () => void {
  if (useDemoThingsStore.getState().things === null) useDemoThingsStore.setState(demoThings(demoItems(t)))
  return connectThings(createDemoThingsApi())
}

/**
 * The editor's Add list for the sample home, with the household's changes:
 * new names, rooms and kinds; removed things left out.
 */
export function demoItemsNow(items: readonly HomeItem[], things: readonly Thing[] | null): HomeItem[] {
  if (things === null) return [...items]
  const out: HomeItem[] = []
  for (const item of items) {
    const thing = things.find((known) => known.parts.some((part) => part.target === item.target))
    const part = thing?.parts.find((known) => known.target === item.target)
    if (thing === undefined || part === undefined) continue
    out.push({
      target: item.target,
      capabilities: item.capabilities,
      name: part.name,
      type: part.type,
      ...(thing.parts.length > 1 ? { partOf: thing.name } : {}),
      ...(thing.room === null ? {} : { room: thing.room }),
    })
  }
  return out
}

/**
 * What the sample home now calls the part at `target`: undefined before
 * the things started, null when it was removed from the home.
 */
export function demoPartName(things: readonly Thing[] | null, target: Target | undefined): string | null | undefined {
  if (things === null || target === undefined) return undefined
  for (const thing of things) {
    const part = thing.parts.find((known) => known.target === target)
    if (part !== undefined) return part.name
  }
  return null
}

