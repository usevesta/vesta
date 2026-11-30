import { afterEach, describe, expect, it } from 'vitest'

import type { DeviceUpdate } from '@/api/generated'
import type { ChangeResult, HomeThings, Thing, ThingsApi } from '@/things/api'
import { draftOf } from '@/things/logic'
import { connectThings, removeThing, saveThing, useThingsStore } from '@/things/things-store'

const LAMP: Thing = {
  id: 'desk_lamp',
  name: 'Desk lamp',
  room: { id: 'study', name: 'Study' },
  online: true,
  parts: [{ id: 'main', target: 'desk_lamp/main', name: 'Desk lamp', type: 'light' }],
}

const HOME: HomeThings = { things: [LAMP], rooms: [{ id: 'study', name: 'Study' }], ready: true }

/** A home whose answers the test releases by hand. */
function fakeHome() {
  let listener: ((home: HomeThings) => void) | null = null
  const updates: DeviceUpdate[] = []
  const answers: ((result: ChangeResult) => void)[] = []
  const answer = () =>
    new Promise<ChangeResult>((resolve) => {
      answers.push(resolve)
    })
  const api: ThingsApi = {
    watch: (next) => {
      listener = next
      next(HOME)
      return () => {
        listener = null
      }
    },
    update: (_id, update) => {
      updates.push(update)
      return answer()
    },
    remove: () => answer(),
    settings: () => Promise.resolve({ ok: true, settings: { settings: [] } }),
    changeSettings: () => Promise.resolve({ ok: false, problem: 'unknown_setting' }),
  }
  return {
    api,
    updates,
    push: (home: HomeThings) => listener?.(home),
    answer: (result: ChangeResult) => answers.shift()?.(result),
    watching: () => listener !== null,
  }
}

let stop: (() => void) | null = null

afterEach(() => {
  stop?.()
  stop = null
})

describe('things store', () => {
  it('follows the home while connected, and forgets it after', () => {
    const home = fakeHome()
    stop = connectThings(home.api)
    expect(useThingsStore.getState().home).toEqual(HOME)
    home.push({ ...HOME, things: [] })
    expect(useThingsStore.getState().home.things).toEqual([])
    stop()
    stop = null
    expect(home.watching()).toBe(false)
    expect(useThingsStore.getState().home.ready).toBe(false)
  })

  it('shows a change at once and keeps it once the home took it', async () => {
    const home = fakeHome()
    stop = connectThings(home.api)
    const saving = saveThing(LAMP, { ...draftOf(LAMP), name: 'Reading lamp' })
    expect(home.updates).toEqual([{ name: 'Reading lamp' }])
    const pending = useThingsStore.getState().pending.desk_lamp
    expect(pending?.kind === 'update' && pending.shown.name).toBe('Reading lamp')

    // The home applied it (its list says so) and answered.
    home.push({ ...HOME, things: [{ ...LAMP, name: 'Reading lamp' }] })
    home.answer({ ok: true })
    expect(await saving).toEqual({ ok: true })
    expect(useThingsStore.getState().pending).toEqual({})
    expect(useThingsStore.getState().home.things[0]?.name).toBe('Reading lamp')
  })

  it('goes back to what the home says when it refuses', async () => {
    const home = fakeHome()
    stop = connectThings(home.api)
    const saving = saveThing(LAMP, { ...draftOf(LAMP), room: { kind: 'new', name: 'Attic' } })
    home.answer({ ok: false, problem: 'failed' })
    expect(await saving).toEqual({ ok: false, problem: 'failed' })
    expect(useThingsStore.getState().pending).toEqual({})
    expect(useThingsStore.getState().home.things[0]?.room?.name).toBe('Study')

    const removing = removeThing(LAMP)
    expect(useThingsStore.getState().pending.desk_lamp).toEqual({ kind: 'remove' })
    home.answer({ ok: false, problem: 'not_allowed' })
    expect(await removing).toEqual({ ok: false, problem: 'not_allowed' })
    expect(useThingsStore.getState().pending).toEqual({})
  })

  it('sends nothing when nothing changed, and nothing without a home', async () => {
    const home = fakeHome()
    stop = connectThings(home.api)
    expect(await saveThing(LAMP, draftOf(LAMP))).toEqual({ ok: true })
    expect(home.updates).toEqual([])
    stop()
    stop = null
    expect(await saveThing(LAMP, { ...draftOf(LAMP), name: 'X' })).toEqual({ ok: false, problem: 'failed' })
    expect(await removeThing(LAMP)).toEqual({ ok: false, problem: 'failed' })
  })
})
