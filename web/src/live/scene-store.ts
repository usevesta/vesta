/**
 * The home's scenes on this screen: loaded when the connection (re)opens
 * and whenever the dashboard changes (a new scene button is saved with the
 * dashboard, so other screens learn about the scene at that moment).
 */
import { create } from 'zustand'

import type { ServerMessage, Target } from '@/api/generated'
import {
  activateScene,
  captureScene,
  deleteScene,
  fetchScenes,
  type SceneRequestOptions as RequestOptions,
} from '@/api/scenes-api'
import { liveClient } from '@/live/live'
import type { ReconnectingSocket } from '@/lib/ws/reconnecting-socket'
import type { CaptureOutcome, SceneRunOutcome, SceneSummary } from '@/scenes/scenes'

export interface SceneState {
  /** null until the home's scenes arrived; kept while the connection is down. */
  scenes: readonly SceneSummary[] | null
}

export const useSceneStore = create<SceneState>()(() => ({ scenes: null }))

function summary(scene: { id: string; name: string; icon?: string }): SceneSummary {
  return { id: scene.id, name: scene.name, ...(scene.icon === undefined ? {} : { icon: scene.icon }) }
}

/** Load the scenes once. Never throws: on failure the last list stays. */
export async function loadScenes(options: RequestOptions = {}): Promise<void> {
  try {
    const { scenes } = await fetchScenes(options)
    useSceneStore.setState({ scenes: scenes.map(summary) })
  } catch {
    // The next reconnect loads them.
  }
}

/** Where the scene sync listens: the app's connection to the home. */
export interface SceneSyncSource {
  readonly socket: ReconnectingSocket
  onMessage: (listener: (message: ServerMessage) => void) => () => void
}

/** Keep the scenes fresh while connected. Returns a stop function. */
export function startSceneSync(source: SceneSyncSource, options: Omit<RequestOptions, 'signal'> = {}): () => void {
  const { socket } = source
  let controller: AbortController | null = null
  const load = () => {
    controller?.abort()
    controller = new AbortController()
    void loadScenes({ ...options, signal: controller.signal })
  }
  const unsubscribeOpen = socket.onOpen(load)
  const unsubscribeMessages = source.onMessage((message) => {
    if (message.type === 'dashboard_changed') load()
  })
  if (socket.snapshot.status === 'open') load()
  return () => {
    unsubscribeOpen()
    unsubscribeMessages()
    controller?.abort()
  }
}

/** Keep this screen's list of scenes in step with the home, over the app's one connection. */
export function startLiveScenes(): () => void {
  return startSceneSync(liveClient())
}

/** Press a scene's button: the home sends its commands once. Never throws. */
export async function runLiveScene(id: string, options: RequestOptions = {}): Promise<SceneRunOutcome> {
  const result = await activateScene(id, options)
  if (result === null) return { ok: false }
  return { ok: true, targets: result.targets, failed: result.failed.length, missing: result.missing.length }
}

/** Remove a scene from the home. Resolves to whether it is gone. Never throws. */
export async function removeLiveScene(id: string, options: RequestOptions = {}): Promise<boolean> {
  const gone = await deleteScene(id, options)
  if (gone) {
    useSceneStore.setState((state) => ({
      scenes: state.scenes === null ? null : state.scenes.filter((known) => known.id !== id),
    }))
  }
  return gone
}

/** Save how `targets` are right now as a new scene on the home. Never throws. */
export async function captureLiveScene(
  name: string,
  targets: readonly Target[],
  options: RequestOptions = {},
): Promise<CaptureOutcome> {
  const result = await captureScene({ name, targets: [...targets] }, options)
  switch (result.status) {
    case 'saved': {
      const scene = summary(result.captured.scene)
      useSceneStore.setState((state) => ({
        scenes: [...(state.scenes ?? []).filter((known) => known.id !== scene.id), scene],
      }))
      return { ok: true, scene, skipped: result.captured.skipped.length }
    }
    case 'nothing_to_save':
      return { ok: false, reason: 'nothing' }
    case 'too_many':
      return { ok: false, reason: 'limit' }
    case 'invalid_name':
      return { ok: false, reason: 'badName' }
    case 'failed':
      return { ok: false, reason: 'failed' }
  }
}
