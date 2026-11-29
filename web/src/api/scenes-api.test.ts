import { describe, expect, it } from 'vitest'

import { activateScene, captureScene, decodeScenes, deleteScene, fetchScenes } from '@/api/scenes-api'

interface Call {
  url: string
  init: RequestInit | undefined
}

function fakeFetch(respond: () => Response | Promise<Response>) {
  const calls: Call[] = []
  const fetch: typeof globalThis.fetch = (input, init) => {
    calls.push({ url: typeof input === 'string' ? input : input instanceof URL ? input.href : input.url, init })
    return Promise.resolve(respond())
  }
  return { calls, fetch }
}

/** A home that never answers, until the request is given up. */
const silent: typeof globalThis.fetch = (_input, init) =>
  new Promise<Response>((_resolve, reject) => {
    init?.signal?.addEventListener('abort', () => {
      reject(new DOMException('aborted', 'AbortError'))
    })
  })

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
}

const GOOD_NIGHT = {
  id: 'good_night',
  name: 'Good night',
  steps: [{ target: 'living_room_light/main', command: { capability: 'on_off', action: 'off' } }],
}

describe('decoding scenes', () => {
  it('reads the list and leaves out what it cannot read', () => {
    const scenes = decodeScenes({
      schema_version: 1,
      scenes: [GOOD_NIGHT, { id: 'broken' }, 'nonsense', { ...GOOD_NIGHT, id: 'movie', icon: 'living_room' }],
    })
    expect(scenes?.scenes.map((scene) => scene.id)).toEqual(['good_night', 'movie'])
    expect(scenes?.scenes[1]?.icon).toBe('living_room')
  })

  it('refuses something that is not a list of scenes', () => {
    expect(decodeScenes(null)).toBeNull()
    expect(decodeScenes({ scenes: [] })).toBeNull()
    expect(decodeScenes({ schema_version: 1, scenes: 'none' })).toBeNull()
  })
})

describe('the scenes of the home', () => {
  it('are fetched from /api/v1/scenes', async () => {
    const { calls, fetch } = fakeFetch(() => json({ schema_version: 1, scenes: [GOOD_NIGHT] }))
    const scenes = await fetchScenes({ fetch })
    expect(calls[0]?.url).toBe('/api/v1/scenes')
    expect(scenes.scenes).toHaveLength(1)
    await expect(fetchScenes({ fetch: fakeFetch(() => json({}, 401)).fetch })).rejects.toThrow()
  })
})

describe('saving a scene', () => {
  it('sends the name and the things, never commands', async () => {
    const { calls, fetch } = fakeFetch(() => json({ scene: GOOD_NIGHT, skipped: ['porch_light/main'] }, 201))
    const result = await captureScene({ name: 'Good night', targets: ['living_room_light/main', 'porch_light/main'] }, { fetch })
    expect(calls[0]?.url).toBe('/api/v1/scenes/capture')
    expect(calls[0]?.init?.method).toBe('POST')
    const body = calls[0]?.init?.body
    expect(typeof body === 'string' ? JSON.parse(body) : null).toEqual({
      name: 'Good night',
      targets: ['living_room_light/main', 'porch_light/main'],
    })
    expect(result).toEqual({ status: 'saved', captured: { scene: GOOD_NIGHT, skipped: ['porch_light/main'] } })
  })

  it('tells apart nothing to save, no room, and failures', async () => {
    const request = { name: 'Good night', targets: [] }
    const nothing = fakeFetch(() => json({ error: 'nothing_to_save' }, 422))
    expect(await captureScene(request, { fetch: nothing.fetch })).toEqual({ status: 'nothing_to_save' })
    const full = fakeFetch(() => json({ error: 'too_many_scenes' }, 409))
    expect(await captureScene(request, { fetch: full.fetch })).toEqual({ status: 'too_many' })
    const badName = fakeFetch(() => json({ error: 'invalid_name' }, 422))
    expect(await captureScene(request, { fetch: badName.fetch })).toEqual({ status: 'invalid_name' })
    const invalid = fakeFetch(() => json({ error: 'invalid_scene' }, 422))
    expect(await captureScene(request, { fetch: invalid.fetch })).toEqual({ status: 'failed' })
    const forbidden = fakeFetch(() => json({ error: 'not_allowed' }, 403))
    expect(await captureScene(request, { fetch: forbidden.fetch })).toEqual({ status: 'failed' })
    const down: typeof globalThis.fetch = () => Promise.reject(new TypeError('network'))
    expect(await captureScene(request, { fetch: down })).toEqual({ status: 'failed' })
    const odd = fakeFetch(() => json({ unexpected: true }, 201))
    expect(await captureScene(request, { fetch: odd.fetch })).toEqual({ status: 'failed' })
  })
})

describe('removing a scene', () => {
  it('is done when the home removed it, or it was already gone', async () => {
    const { calls, fetch } = fakeFetch(() => new Response(null, { status: 204 }))
    expect(await deleteScene('good_night', { fetch })).toBe(true)
    expect(calls[0]?.url).toBe('/api/v1/scenes/good_night')
    expect(calls[0]?.init?.method).toBe('DELETE')
    expect(await deleteScene('gone', { fetch: fakeFetch(() => json({ error: 'unknown_scene' }, 404)).fetch })).toBe(true)
  })

  it('is not done when the home refused or could not be reached', async () => {
    expect(await deleteScene('good_night', { fetch: fakeFetch(() => json({ error: 'not_allowed' }, 403)).fetch })).toBe(false)
    expect(await deleteScene('good_night', { fetch: fakeFetch(() => json({ error: 'save_failed' }, 500)).fetch })).toBe(false)
    const down: typeof globalThis.fetch = () => Promise.reject(new TypeError('network'))
    expect(await deleteScene('good_night', { fetch: down })).toBe(false)
  })
})

describe('pressing a scene', () => {
  it('asks the home once and returns what did not respond', async () => {
    const answer = {
      scene_id: 'good_night',
      targets: 3,
      failed: [{ target: 'porch_light/main', error: { code: 'offline' } }],
      missing: ['hall_lamp/main'],
    }
    const { calls, fetch } = fakeFetch(() => json(answer))
    expect(await activateScene('good_night', { fetch })).toEqual(answer)
    expect(calls).toHaveLength(1)
    expect(calls[0]?.url).toBe('/api/v1/scenes/good_night/activate')
    expect(calls[0]?.init?.method).toBe('POST')
  })

  it('reads an answer without `missing` as nothing missing', async () => {
    const answer = { scene_id: 'good_night', targets: 1, failed: [] }
    expect(await activateScene('good_night', { fetch: fakeFetch(() => json(answer)).fetch })).toEqual({
      ...answer,
      missing: [],
    })
  })

  it('is null when the scene is gone or the home cannot be reached', async () => {
    expect(await activateScene('gone', { fetch: fakeFetch(() => json({ error: 'unknown_scene' }, 404)).fetch })).toBeNull()
    const down: typeof globalThis.fetch = () => Promise.reject(new TypeError('network'))
    expect(await activateScene('good_night', { fetch: down })).toBeNull()
    expect(await activateScene('good_night', { fetch: fakeFetch(() => json('odd')).fetch })).toBeNull()
  })
})

describe('a home that does not answer', () => {
  it('ends every request instead of keeping a button busy', async () => {
    const options = { fetch: silent, timeoutMs: 5 }
    await expect(fetchScenes(options)).rejects.toThrow()
    expect(await captureScene({ name: 'Good night', targets: [] }, options)).toEqual({ status: 'failed' })
    expect(await deleteScene('good_night', options)).toBe(false)
    expect(await activateScene('good_night', options)).toBeNull()
  })

  it('still lets the caller give up first', async () => {
    const controller = new AbortController()
    const pending = fetchScenes({ fetch: silent, signal: controller.signal })
    controller.abort()
    await expect(pending).rejects.toThrow()
  })

  it('gives every request a time limit by default', async () => {
    const { calls, fetch } = fakeFetch(() => json({ schema_version: 1, scenes: [] }))
    await fetchScenes({ fetch })
    await activateScene('good_night', { fetch })
    for (const call of calls) expect(call.init?.signal).toBeInstanceOf(AbortSignal)
  })
})
