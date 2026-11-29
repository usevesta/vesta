/**
 * The "Things" settings without React: the home's things in plain words,
 * grouped by room, and what a change in the sheet asks of the home.
 * Pure functions, tested on their own.
 */
import type {
  DeviceId,
  DeviceUpdate,
  Endpoint,
  EndpointId,
  EndpointType,
  EndpointUpdate,
  Room,
  RoomChoice,
  RoomId,
  Target,
} from '@/api/generated'
import { parseTarget } from '@/api/target'
import { roomNameFromId } from '@/editor/model'
import { isIconName, type IconName } from '@/lib/icons'
import type { ChangeProblem, HomeThings, Thing, ThingPart } from '@/things/api'

/** Limits the home enforces (`vesta-core`: `MAX_DEVICE_NAME_CHARS`, `MAX_ROOM_NAME_CHARS`). */
export const MAX_THING_NAME_CHARS = 64
export const MAX_ROOM_NAME_CHARS = 40

/**
 * The kinds a part may be shown as, from the panel: plain on/off things
 * (`EndpointType::is_plain_on_off` in `vesta-core`). A door, gate or lock
 * is the installer's to set, never the panel's.
 */
export const PLAIN_ON_OFF = ['light', 'outlet', 'switch'] as const satisfies readonly EndpointType[]

export type PlainKind = (typeof PLAIN_ON_OFF)[number]

function isPlain(type: EndpointType): type is PlainKind {
  return (PLAIN_ON_OFF as readonly EndpointType[]).includes(type)
}

interface DeviceLike {
  readonly id: DeviceId
  readonly name: string
  readonly room?: RoomId
  readonly online: boolean
}

/** What the household calls room `id`. */
export function roomName(id: RoomId, names: Readonly<Record<RoomId, string>>): string {
  return names[id] ?? roomNameFromId(id)
}

/**
 * The home's things, in the home's order, from its devices and their
 * endpoints (by target, in the home's order too).
 */
export function thingsOf(
  devices: Readonly<Record<DeviceId, DeviceLike>>,
  endpoints: Readonly<Record<Target, Endpoint>>,
  names: Readonly<Record<RoomId, string>>,
): HomeThings {
  const parts = new Map<DeviceId, ThingPart[]>()
  const partRooms = new Map<DeviceId, (RoomId | undefined)[]>()
  for (const [target, endpoint] of Object.entries(endpoints)) {
    const deviceId = parseTarget(target)?.deviceId
    if (deviceId === undefined) continue
    const list = parts.get(deviceId) ?? []
    list.push({ id: endpoint.id, target, name: endpoint.name, type: endpoint.type })
    parts.set(deviceId, list)
    const rooms = partRooms.get(deviceId) ?? []
    rooms.push(endpoint.room)
    partRooms.set(deviceId, rooms)
  }

  const room = (id: RoomId | undefined): Room | null => (id === undefined ? null : { id, name: roomName(id, names) })
  const rooms: Room[] = []
  const seen = (id: RoomId | undefined) => {
    if (id !== undefined && !rooms.some((known) => known.id === id)) rooms.push({ id, name: roomName(id, names) })
  }
  const things: Thing[] = []
  for (const device of Object.values(devices)) {
    const own = parts.get(device.id) ?? []
    const ownRooms = partRooms.get(device.id) ?? []
    seen(device.room)
    for (const id of ownRooms) seen(id)
    const [only] = own
    const single = own.length === 1 && only !== undefined
    things.push({
      id: device.id,
      // A thing with one part *is* that part: its name is the one on its tile.
      name: single ? only.name : device.name,
      room: room(single ? (ownRooms[0] ?? device.room) : device.room),
      online: device.online,
      parts: own,
    })
  }
  return { things, rooms, ready: true }
}

export interface ThingGroup<T extends Thing = Thing> {
  /** null: things in no room. */
  readonly room: Room | null
  readonly things: readonly T[]
}

/** Things by room: rooms in the order they first appear, things in no room last. */
export function groupThings<T extends Thing>(things: readonly T[]): ThingGroup<T>[] {
  const groups = new Map<RoomId | null, { room: Room | null; things: T[] }>()
  for (const thing of things) {
    const key = thing.room?.id ?? null
    let group = groups.get(key)
    if (group === undefined) {
      group = { room: thing.room, things: [] }
      groups.set(key, group)
    }
    group.things.push(thing)
  }
  const ordered = [...groups.values()]
  return [...ordered.filter((group) => group.room !== null), ...ordered.filter((group) => group.room === null)]
}

/** The icon of a thing: its first part's kind. */
export function thingIcon(thing: Thing): IconName {
  const type = thing.parts[0]?.type
  return type !== undefined && isIconName(type) ? type : 'unknown'
}

/** The kinds `part` may be shown as; empty when it is not the panel's to choose. */
export function kindChoices(part: ThingPart): readonly PlainKind[] {
  return isPlain(part.type) ? PLAIN_ON_OFF : []
}

/** May `part` be shown as `type`? (Saying what it already is, is always fine.) */
function canShowAs(part: ThingPart, type: EndpointType): boolean {
  return type === part.type || (isPlain(part.type) && isPlain(type))
}

// ---------------------------------------------------------------------------
// The sheet
// ---------------------------------------------------------------------------

export interface PartDraft {
  readonly name: string
  readonly type: EndpointType
}

/** What the sheet shows while the person changes it. */
export interface ThingDraft {
  readonly name: string
  readonly room: RoomChoice
  readonly parts: Readonly<Record<EndpointId, PartDraft>>
}

export function draftOf(thing: Thing): ThingDraft {
  return {
    name: thing.name,
    room: thing.room === null ? { kind: 'none' } : { kind: 'existing', id: thing.room.id },
    parts: Object.fromEntries(thing.parts.map((part) => [part.id, { name: part.name, type: part.type }])),
  }
}

/** Code points, as the home counts them (Rust `chars()`). */
function length(text: string): number {
  return Array.from(text).length
}

function usableName(name: string, max: number): boolean {
  const trimmed = name.trim()
  // Control characters are refused by the home; nobody types them on a panel.
  // eslint-disable-next-line no-control-regex
  return trimmed !== '' && length(trimmed) <= max && !/[\u0000-\u001f\u007f-\u009f]/.test(trimmed)
}

/** Whether two room names name the same room (the home's rule: case and spaces aside). */
export function sameRoomName(a: string, b: string): boolean {
  return a.trim().toLocaleLowerCase() === b.trim().toLocaleLowerCase()
}

/** The room the home already has by that name, if any. */
export function roomNamed(name: string, rooms: readonly Room[]): Room | undefined {
  return rooms.find((room) => sameRoomName(room.name, name))
}

/** What is wrong with the draft, if anything: a name to fix, or the new room's name. */
export function draftProblem(thing: Thing, draft: ThingDraft): 'name' | 'room' | null {
  const multi = thing.parts.length > 1
  if (!usableName(draft.name, MAX_THING_NAME_CHARS)) return 'name'
  if (multi && Object.values(draft.parts).some((part) => !usableName(part.name, MAX_THING_NAME_CHARS))) {
    return 'name'
  }
  if (draft.room.kind === 'new' && !usableName(draft.room.name, MAX_ROOM_NAME_CHARS)) return 'room'
  return null
}

function sameRoom(choice: RoomChoice, room: Room | null): boolean {
  switch (choice.kind) {
    case 'none':
      return room === null
    case 'existing':
      return room?.id === choice.id
    case 'new':
      return room !== null && sameRoomName(room.name, choice.name)
  }
}

/** What to ask of the home for `draft`; null when nothing changed. Names are sent trimmed. */
export function updateFor(thing: Thing, draft: ThingDraft): DeviceUpdate | null {
  const update: { -readonly [K in keyof DeviceUpdate]: DeviceUpdate[K] } = {}
  const name = draft.name.trim()
  if (name !== thing.name) update.name = name
  if (!sameRoom(draft.room, thing.room)) {
    update.room = draft.room.kind === 'new' ? { kind: 'new', name: draft.room.name.trim() } : draft.room
  }
  const multi = thing.parts.length > 1
  const endpoints: Record<EndpointId, EndpointUpdate> = {}
  for (const part of thing.parts) {
    const drafted = draft.parts[part.id]
    if (drafted === undefined) continue
    const change: { name?: string; type?: EndpointType } = {}
    // A single part is named with the thing.
    if (multi && drafted.name.trim() !== part.name) change.name = drafted.name.trim()
    if (drafted.type !== part.type && canShowAs(part, drafted.type)) change.type = drafted.type
    if (Object.keys(change).length > 0) endpoints[part.id] = change
  }
  if (Object.keys(endpoints).length > 0) update.endpoints = endpoints
  return Object.keys(update).length === 0 ? null : update
}

/**
 * The thing as it will look once the home made the change, to show at once
 * (the sheet closes and the list says it is being saved).
 */
export function shownAfter(thing: Thing, draft: ThingDraft, rooms: readonly Room[]): Thing {
  const room = ((): Room | null => {
    switch (draft.room.kind) {
      case 'none':
        return null
      case 'existing': {
        const { id } = draft.room
        return rooms.find((known) => known.id === id) ?? thing.room
      }
      case 'new': {
        const name = draft.room.name.trim()
        // Not an id the home uses: only to group it until the home answers.
        return roomNamed(name, rooms) ?? { id: `new:${name}`, name }
      }
    }
  })()
  const single = thing.parts.length === 1
  return {
    ...thing,
    name: draft.name.trim(),
    room,
    parts: thing.parts.map((part) => {
      const drafted = draft.parts[part.id]
      return {
        ...part,
        name: single ? draft.name.trim() : (drafted?.name.trim() ?? part.name),
        type: drafted !== undefined && canShowAs(part, drafted.type) ? drafted.type : part.type,
      }
    }),
  }
}

// ---------------------------------------------------------------------------
// Changes on their way
// ---------------------------------------------------------------------------

export type PendingChange = { readonly kind: 'update'; readonly shown: Thing } | { readonly kind: 'remove' }

export interface ThingView extends Thing {
  /** A change to it is on its way to the home. */
  readonly saving: boolean
}

/** The things as the list shows them: changes on their way already applied, removals gone. */
export function visibleThings(
  things: readonly Thing[],
  pending: Readonly<Record<DeviceId, PendingChange>>,
): ThingView[] {
  const views: ThingView[] = []
  for (const thing of things) {
    const change = pending[thing.id]
    if (change?.kind === 'remove') continue
    views.push(change === undefined ? { ...thing, saving: false } : { ...change.shown, saving: true })
  }
  return views
}

/** What to tell the person when the home did not make a change. */
export function problemKey(
  problem: ChangeProblem,
  failed: 'things.saveFailed' | 'things.removeFailed',
): 'things.gone' | 'things.notAllowed' | 'things.saveFailed' | 'things.removeFailed' {
  switch (problem) {
    case 'gone':
      return 'things.gone'
    case 'not_allowed':
      return 'things.notAllowed'
    case 'refused':
    case 'failed':
      return failed
  }
}
