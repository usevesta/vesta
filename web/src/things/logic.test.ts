import { describe, expect, it } from 'vitest'

import type { Room } from '@/api/generated'
import { applySnapshot, EMPTY_DEVICE_DATA } from '@/live/device-store'
import { sampleDevices } from '@/live/test-fixtures'
import type { Thing } from '@/things/api'
import {
  draftOf,
  draftProblem,
  groupThings,
  kindChoices,
  problemKey,
  roomNamed,
  shownAfter,
  thingIcon,
  thingsOf,
  updateFor,
  visibleThings,
  type ThingDraft,
} from '@/things/logic'

function sampleHome() {
  const devices = sampleDevices()
  // The fan's light is in another room; the light is in the guest room,
  // which the household named in its own words.
  const fan = devices[1]
  const light = fan?.endpoints[1]
  if (light !== undefined) light.room = 'guest_room'
  const data = applySnapshot(EMPTY_DEVICE_DATA, {
    devices,
    rooms: [{ id: 'living_room', name: 'Salón' }],
  })
  return thingsOf(data.devices, data.endpoints, data.rooms)
}

function thing(id: string): Thing {
  const found = sampleHome().things.find((candidate) => candidate.id === id)
  if (found === undefined) throw new Error(`no ${id}`)
  return found
}

describe('thingsOf', () => {
  it('lists every device as a thing, in the home order, with its parts', () => {
    const { things, rooms, ready } = sampleHome()
    expect(ready).toBe(true)
    expect(things.map((one) => one.name)).toEqual([
      'Living Room Light',
      'Living Room Fan',
      'Bedroom Blind',
      'Garage Door',
      'Front Door',
      'Front Doorbell',
    ])
    expect(thing('living_room_fan').parts.map((part) => [part.id, part.name, part.target])).toEqual([
      ['fan', 'Ceiling Fan', 'living_room_fan/fan'],
      ['light', 'Fan Light', 'living_room_fan/light'],
    ])
    // Rooms carry the household's names; ones it never named, their id in words.
    expect(rooms).toEqual([
      { id: 'living_room', name: 'Salón' },
      { id: 'guest_room', name: 'Guest room' },
    ])
  })

  it('takes a single part as the thing: its name and its room', () => {
    const data = applySnapshot(EMPTY_DEVICE_DATA, {
      devices: [
        {
          id: 'desk_lamp',
          name: 'Desk lamp',
          online: false,
          room: 'study',
          endpoints: [{ id: 'main', name: 'Reading light', type: 'light', room: 'bedroom', capabilities: {} }],
        },
      ],
    })
    const [lamp] = thingsOf(data.devices, data.endpoints, data.rooms).things
    expect(lamp).toMatchObject({ name: 'Reading light', online: false, room: { id: 'bedroom', name: 'Bedroom' } })
  })
})

describe('groupThings', () => {
  it('groups by room, rooms in first-seen order, no room last', () => {
    const groups = groupThings(sampleHome().things)
    expect(groups.map((group) => [group.room?.name ?? null, group.things.map((one) => one.id)])).toEqual([
      ['Salón', ['living_room_light']],
      [null, ['living_room_fan', 'bedroom_blind', 'garage_door', 'front_door_strike', 'front_doorbell']],
    ])
  })
})

describe('kinds', () => {
  it('offers light, plug and switch only for plain on/off parts', () => {
    expect(kindChoices(thing('living_room_light').parts[0] ?? fail())).toEqual(['light', 'outlet', 'switch'])
    for (const id of ['bedroom_blind', 'garage_door', 'front_door_strike', 'front_doorbell']) {
      expect(kindChoices(thing(id).parts[0] ?? fail()), id).toEqual([])
    }
    expect(thing('living_room_fan').parts.map(kindChoices)).toEqual([[], ['light', 'outlet', 'switch']])
    expect(thingIcon(thing('garage_door'))).toBe('garage_door')
  })
})

function fail(): never {
  throw new Error('missing')
}

describe('updateFor', () => {
  it('asks for nothing when nothing changed, also with spaces around', () => {
    const lamp = thing('living_room_light')
    expect(updateFor(lamp, draftOf(lamp))).toBeNull()
    expect(updateFor(lamp, { ...draftOf(lamp), name: '  Living Room Light ' })).toBeNull()
    // Typing the name of the room it is already in is no change either.
    expect(updateFor(lamp, { ...draftOf(lamp), room: { kind: 'new', name: 'salón' } })).toBeNull()
  })

  it('renames a single-part thing by its name, and its kind through its part', () => {
    const lamp = thing('living_room_light')
    const draft: ThingDraft = {
      name: ' Luz del sofá ',
      room: { kind: 'new', name: ' Habitación de invitados ' },
      parts: { main: { name: 'ignored for one part', type: 'outlet' } },
    }
    expect(updateFor(lamp, draft)).toEqual({
      name: 'Luz del sofá',
      room: { kind: 'new', name: 'Habitación de invitados' },
      endpoints: { main: { type: 'outlet' } },
    })
  })

  it('renames the parts of a thing with several; never asks for a kind the home refuses', () => {
    const fan = thing('living_room_fan')
    const draft = draftOf(fan)
    const changed: ThingDraft = {
      ...draft,
      room: { kind: 'existing', id: 'living_room' },
      parts: { fan: { name: 'Ventilador', type: 'light' }, light: { name: 'Fan Light', type: 'switch' } },
    }
    expect(updateFor(fan, changed)).toEqual({
      room: { kind: 'existing', id: 'living_room' },
      endpoints: { fan: { name: 'Ventilador' }, light: { type: 'switch' } },
    })
    expect(updateFor(thing('living_room_light'), { ...draftOf(thing('living_room_light')), room: { kind: 'none' } })).toEqual({
      room: { kind: 'none' },
    })
  })
})

describe('draftProblem', () => {
  it('needs a name for the thing, each part, and a new room', () => {
    const fan = thing('living_room_fan')
    const draft = draftOf(fan)
    expect(draftProblem(fan, draft)).toBeNull()
    expect(draftProblem(fan, { ...draft, name: '   ' })).toBe('name')
    expect(draftProblem(fan, { ...draft, name: 'ñ'.repeat(65) })).toBe('name')
    expect(draftProblem(fan, { ...draft, name: 'ñ'.repeat(64) })).toBeNull()
    expect(draftProblem(fan, { ...draft, parts: { ...draft.parts, light: { name: '', type: 'light' } } })).toBe('name')
    expect(draftProblem(fan, { ...draft, room: { kind: 'new', name: ' ' } })).toBe('room')
    expect(draftProblem(fan, { ...draft, room: { kind: 'new', name: 'x'.repeat(41) } })).toBe('room')
    // A single part is named with the thing: its own field does not count.
    const lamp = thing('living_room_light')
    expect(draftProblem(lamp, { ...draftOf(lamp), parts: { main: { name: '', type: 'light' } } })).toBeNull()
  })
})

describe('shownAfter and visibleThings', () => {
  const rooms: Room[] = [
    { id: 'living_room', name: 'Salón' },
    { id: 'guest_room', name: 'Guest room' },
  ]

  it('shows the change at once, a typed room by its name', () => {
    const lamp = thing('living_room_light')
    const shown = shownAfter(lamp, { ...draftOf(lamp), name: 'Luz', room: { kind: 'new', name: 'Desván' } }, rooms)
    expect(shown.name).toBe('Luz')
    expect(shown.parts[0]?.name).toBe('Luz')
    expect(shown.room?.name).toBe('Desván')
    // A typed name the home has is that room.
    const known = shownAfter(lamp, { ...draftOf(lamp), room: { kind: 'new', name: 'GUEST ROOM' } }, rooms)
    expect(known.room).toEqual(rooms[1])
    expect(roomNamed(' salón', rooms)).toEqual(rooms[0])
  })

  it('applies changes on their way and hides removals', () => {
    const { things } = sampleHome()
    const lamp = thing('living_room_light')
    const views = visibleThings(things, {
      living_room_light: { kind: 'update', shown: { ...lamp, name: 'Luz' } },
      garage_door: { kind: 'remove' },
    })
    expect(views.map((view) => [view.id, view.name, view.saving])).toEqual([
      ['living_room_light', 'Luz', true],
      ['living_room_fan', 'Living Room Fan', false],
      ['bedroom_blind', 'Bedroom Blind', false],
      ['front_door_strike', 'Front Door', false],
      ['front_doorbell', 'Front Doorbell', false],
    ])
  })
})

describe('problemKey', () => {
  it('says plainly why a change did not happen', () => {
    expect(problemKey('gone', 'things.saveFailed')).toBe('things.gone')
    expect(problemKey('not_allowed', 'things.removeFailed')).toBe('things.notAllowed')
    expect(problemKey('refused', 'things.saveFailed')).toBe('things.saveFailed')
    expect(problemKey('failed', 'things.removeFailed')).toBe('things.removeFailed')
  })
})
