/**
 * The home's scenes over HTTP (`crates/vesta-hub/src/scenes.rs`):
 * list them, save how some things are right now as a new one, and send
 * one. The screens never write a scene's commands; the home does.
 *
 * Same base path and request options as `http.ts`. Every request has a
 * time limit, like the panel's other requests to the home (`live/phones.ts`):
 * a connection that stalls (Wi-Fi to mobile data) ends as "the home did not
 * answer", never as a button that stays busy.
 */
import type { CaptureScene, CapturedScene, Scene, SceneResult, Scenes, Target } from '@/api/generated'
import { API_BASE_PATH, UnexpectedResponseError, type RequestOptions } from '@/api/http'

const PATH = '/scenes'

/** How long the home gets to answer one request. */
export const SCENE_REQUEST_TIMEOUT_MS = 15_000
/**
 * Pressing a scene waits for every device in it (each one gets the home's
 * usual few seconds per command), so it gets longer.
 */
export const SCENE_ACTIVATE_TIMEOUT_MS = 30_000

export interface SceneRequestOptions extends RequestOptions {
  /** Instead of the default time limit (tests). */
  timeoutMs?: number
}

/**
 * A signal that ends the request after `timeoutMs`, or when the caller's
 * own signal aborts. `done` stops the clock once the answer has been read.
 * (No `AbortSignal.any`: older wall-panel WebViews do not have it.)
 */
function timed(options: SceneRequestOptions, timeoutMs: number): { signal: AbortSignal; done: () => void } {
  const controller = new AbortController()
  const abort = () => {
    controller.abort()
  }
  const timer = setTimeout(abort, options.timeoutMs ?? timeoutMs)
  const outer = options.signal
  if (outer?.aborted === true) controller.abort()
  else outer?.addEventListener('abort', abort, { once: true })
  return {
    signal: controller.signal,
    done: () => {
      clearTimeout(timer)
      outer?.removeEventListener('abort', abort)
    },
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

/** A scene as far as the screens use it: id, name, icon. Steps are the home's business. */
export function decodeScene(value: unknown): Scene | null {
  if (!isRecord(value)) return null
  const { id, name, icon, steps } = value
  if (typeof id !== 'string' || id === '' || typeof name !== 'string' || !Array.isArray(steps)) return null
  if (icon !== undefined && typeof icon !== 'string') return null
  // Steps are only counted here; their shape is checked by the home.
  return { id, name, steps: steps as Scene['steps'], ...(icon === undefined ? {} : { icon }) }
}

/** `Scenes`; scenes this version cannot read are left out rather than failing the list. */
export function decodeScenes(value: unknown): Scenes | null {
  if (!isRecord(value) || typeof value.schema_version !== 'number' || !Array.isArray(value.scenes)) return null
  const scenes = value.scenes.flatMap((raw: unknown) => {
    const scene = decodeScene(raw)
    return scene === null ? [] : [scene]
  })
  return { schema_version: value.schema_version, scenes }
}

export function decodeCapturedScene(value: unknown): CapturedScene | null {
  if (!isRecord(value) || !Array.isArray(value.skipped)) return null
  const scene = decodeScene(value.scene)
  if (scene === null) return null
  const skipped = value.skipped.filter((target: unknown): target is Target => typeof target === 'string')
  return { scene, skipped }
}

export function decodeSceneResult(value: unknown): SceneResult | null {
  if (!isRecord(value)) return null
  const { scene_id: sceneId, targets, failed, missing } = value
  if (typeof sceneId !== 'string' || typeof targets !== 'number' || !Array.isArray(failed)) return null
  if (missing !== undefined && !Array.isArray(missing)) return null
  return {
    scene_id: sceneId,
    targets,
    failed: failed as SceneResult['failed'],
    missing: (missing ?? []).filter((target: unknown): target is Target => typeof target === 'string'),
  }
}

function url(path: string, options: SceneRequestOptions): string {
  return `${options.baseUrl ?? ''}${API_BASE_PATH}${path}`
}

/**
 * `GET /api/v1/scenes`. Throws when the home cannot be reached, does not
 * answer in time or answers oddly.
 */
export async function fetchScenes(options: SceneRequestOptions = {}): Promise<Scenes> {
  const fetchImpl = options.fetch ?? fetch
  const { signal, done } = timed(options, SCENE_REQUEST_TIMEOUT_MS)
  try {
    const response = await fetchImpl(url(PATH, options), {
      headers: { Accept: 'application/json' },
      signal,
    })
    if (!response.ok) throw new UnexpectedResponseError(PATH, response.status)
    const scenes = decodeScenes(await response.json())
    if (scenes === null) throw new UnexpectedResponseError(PATH, response.status)
    return scenes
  } finally {
    done()
  }
}

export type CaptureSceneResult =
  | { readonly status: 'saved'; readonly captured: CapturedScene }
  /** None of the chosen things has a state the home can save right now. */
  | { readonly status: 'nothing_to_save' }
  /** The home holds as many scenes as it can. */
  | { readonly status: 'too_many' }
  /** The name breaks the rule for every typed name (invisible characters, too long). */
  | { readonly status: 'invalid_name' }
  /** Refused, unreachable, or not stored. */
  | { readonly status: 'failed' }

async function errorCode(response: Response): Promise<string | undefined> {
  try {
    const body: unknown = await response.json()
    return isRecord(body) && typeof body.error === 'string' ? body.error : undefined
  } catch {
    return undefined
  }
}

/**
 * `POST /api/v1/scenes/capture`: save how `targets` are right now as a new
 * scene. Never throws: every outcome is a `CaptureSceneResult`.
 */
export async function captureScene(
  request: CaptureScene,
  options: SceneRequestOptions = {},
): Promise<CaptureSceneResult> {
  const fetchImpl = options.fetch ?? fetch
  const { signal, done } = timed(options, SCENE_REQUEST_TIMEOUT_MS)
  try {
    let response: Response
    try {
      response = await fetchImpl(url(`${PATH}/capture`, options), {
        method: 'POST',
        headers: { Accept: 'application/json', 'Content-Type': 'application/json' },
        body: JSON.stringify(request),
        signal,
      })
    } catch {
      return { status: 'failed' }
    }
    if (response.status === 409) return { status: 'too_many' }
    if (!response.ok) {
      const code = await errorCode(response)
      if (code === 'nothing_to_save') return { status: 'nothing_to_save' }
      if (code === 'invalid_name') return { status: 'invalid_name' }
      return { status: 'failed' }
    }
    let captured: CapturedScene | null
    try {
      captured = decodeCapturedScene(await response.json())
    } catch {
      captured = null
    }
    return captured === null ? { status: 'failed' } : { status: 'saved', captured }
  } finally {
    done()
  }
}

/**
 * `DELETE /api/v1/scenes/{id}`. True when the scene is gone afterwards
 * (removed now, or already removed from another screen). Never throws.
 */
export async function deleteScene(id: string, options: SceneRequestOptions = {}): Promise<boolean> {
  const fetchImpl = options.fetch ?? fetch
  const { signal, done } = timed(options, SCENE_REQUEST_TIMEOUT_MS)
  try {
    const response = await fetchImpl(url(`${PATH}/${encodeURIComponent(id)}`, options), {
      method: 'DELETE',
      headers: { Accept: 'application/json' },
      signal,
    })
    return response.ok || response.status === 404
  } catch {
    return false
  } finally {
    done()
  }
}

/**
 * `POST /api/v1/scenes/{id}/activate`: the home sends the scene's commands
 * once. Null when the home could not be reached, did not answer in time,
 * refused, or the scene is gone. Never throws.
 */
export async function activateScene(id: string, options: SceneRequestOptions = {}): Promise<SceneResult | null> {
  const fetchImpl = options.fetch ?? fetch
  const { signal, done } = timed(options, SCENE_ACTIVATE_TIMEOUT_MS)
  try {
    const response = await fetchImpl(url(`${PATH}/${encodeURIComponent(id)}/activate`, options), {
      method: 'POST',
      headers: { Accept: 'application/json' },
      signal,
    })
    if (!response.ok) return null
    return decodeSceneResult(await response.json())
  } catch {
    return null
  } finally {
    done()
  }
}
