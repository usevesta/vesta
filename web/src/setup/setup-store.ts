/**
 * State of the first run: what the home says (its name, whether it is set
 * up) and the step on screen. The home it talks to is whatever
 * `connectSetup` was given: the real one or the sample one. Components
 * only read this store and call the functions below.
 *
 * The step this screen is on is remembered (per screen, like the
 * language), so leaving the first run half way or a restart comes back to
 * it, never past what is not done yet (`resumeStep`).
 */
import { create } from 'zustand'

import type { Dashboard, HomeInfo } from '@/api/generated'
import type { SaveDashboard } from '@/editor/editor-store'
import type { HomeItem } from '@/editor/model'
import type { HomeApi, HomeProblem } from '@/setup/api'
import { cleanHomeName, isSetupStep, nextStep, previousStep, resumeStep, type SetupFacts, type SetupStep } from '@/setup/logic'
import { makeScreen, type ScreenTitles } from '@/setup/make-screen'

export type SetupProblem = HomeProblem | 'conflict'

export interface SetupState {
  /** What the home said last; null until it answered once. */
  readonly home: HomeInfo | null
  /** The step on screen while the home is not set up. */
  readonly step: SetupStep
  /** The step was chosen from what is done (it is not shown before). */
  readonly resumed: boolean
  /** Something is on its way to the home. */
  readonly busy: boolean
  /** Why the last thing sent did not work. */
  readonly problem: SetupProblem | null
  /** The first run was just finished on this screen: say where the settings are. */
  readonly justFinished: boolean
}

const INITIAL: SetupState = {
  home: null,
  step: 'welcome',
  resumed: false,
  busy: false,
  problem: null,
  justFinished: false,
}

export const useSetupStore = create<SetupState>()(() => INITIAL)

/** Where this screen remembers its step (demo mode keeps its own). */
export const SETUP_STEP_KEY = 'vesta.firstRun.step'
/** Ask again this soon when the home could not be asked. */
const RETRY_MS = 3_000

let api: HomeApi | null = null
let storageKey = SETUP_STEP_KEY
let retryTimer: ReturnType<typeof setTimeout> | null = null

function rememberedStep(): SetupStep | null {
  try {
    const stored = localStorage.getItem(storageKey)
    return isSetupStep(stored) ? stored : null
  } catch {
    return null
  }
}

function remember(step: SetupStep | null): void {
  try {
    if (step === null) localStorage.removeItem(storageKey)
    else localStorage.setItem(storageKey, step)
  } catch {
    // Storage unavailable (private mode): the step lasts for this session.
  }
}

function stopRetry(): void {
  if (retryTimer !== null) clearTimeout(retryTimer)
  retryTimer = null
}

/** Use `next` as the home, remembering the step under `key`. Returns a function that disconnects it. */
export function connectSetup(next: HomeApi, key: string = SETUP_STEP_KEY): () => void {
  api = next
  storageKey = key
  const unsubscribe = next.subscribe(() => {
    void loadHome()
  })
  void loadHome()
  return () => {
    unsubscribe()
    if (api !== next) return
    stopRetry()
    api = null
    useSetupStore.setState(INITIAL, true)
  }
}

/** Ask the home how it is. Keeps the last answer when it cannot be asked, and asks again soon. */
export async function loadHome(): Promise<void> {
  const current = api
  if (current === null) return
  stopRetry()
  const home = await current.read()
  if (api !== current) return
  if (home === null) {
    retryTimer = setTimeout(() => {
      void loadHome()
    }, RETRY_MS)
    return
  }
  const before = useSetupStore.getState().home
  useSetupStore.setState({ home })
  // Set up somewhere else (another screen finished): nothing to resume.
  if (home.set_up && before !== null && !before.set_up) remember(null)
}

/** Choose where the first run starts on this screen, once the home and its PIN are known. */
export function resume(facts: SetupFacts): void {
  if (useSetupStore.getState().resumed) return
  useSetupStore.setState({ step: resumeStep(facts, rememberedStep()), resumed: true })
}

export function goTo(step: SetupStep): void {
  remember(step)
  useSetupStore.setState({ step, problem: null, busy: false })
}

export function goNext(): void {
  const next = nextStep(useSetupStore.getState().step)
  if (next !== null) goTo(next)
}

export function goBack(): void {
  const previous = previousStep(useSetupStore.getState().step)
  if (previous !== null) goTo(previous)
}

/** "What do you call this home?": save the name, then on to the settings PIN. */
export async function saveName(typed: string): Promise<void> {
  const current = api
  const state = useSetupStore.getState()
  if (current === null || state.busy) return
  const name = cleanHomeName(typed)
  if (name === null) {
    useSetupStore.setState({ problem: 'invalid_name' })
    return
  }
  if (state.home?.name === name) {
    goNext()
    return
  }
  useSetupStore.setState({ busy: true, problem: null })
  const result = await current.update({ name })
  if (api !== current) return
  if (!result.ok) {
    useSetupStore.setState({ busy: false, problem: result.problem })
    return
  }
  useSetupStore.setState({ home: result.home, busy: false })
  goNext()
}

/** The last step: the home is set up, and this screen shows it from now on. */
export async function finishSetup(): Promise<boolean> {
  const current = api
  if (current === null || useSetupStore.getState().busy) return false
  useSetupStore.setState({ busy: true, problem: null })
  return finishWith(current)
}

async function finishWith(current: HomeApi): Promise<boolean> {
  const result = await current.update({ set_up: true })
  if (api !== current) return false
  if (!result.ok) {
    // Without a PIN the home will not be handed over: back to that step.
    if (result.problem === 'pin_not_set') {
      goTo('pin')
      useSetupStore.setState({ problem: 'pin_not_set' })
    } else {
      useSetupStore.setState({ busy: false, problem: result.problem })
    }
    return false
  }
  remember(null)
  useSetupStore.setState({ home: result.home, busy: false, justFinished: true })
  return true
}

/** "Make my screen for me": pages and tiles from the home's things, saved, then the first run is over. */
export async function makeMyScreen(
  dashboard: Dashboard,
  revision: string | null,
  items: readonly HomeItem[],
  titles: ScreenTitles,
  save: SaveDashboard,
): Promise<boolean> {
  const current = api
  if (current === null || useSetupStore.getState().busy) return false
  useSetupStore.setState({ busy: true, problem: null })
  const saved = await save(makeScreen(dashboard, items, titles), revision)
  if (api !== current) return false
  if (!saved.ok) {
    // Someone else saved first: the screen now shows theirs; ask again.
    useSetupStore.setState({ busy: false, problem: saved.reason === 'conflict' ? 'conflict' : 'failed' })
    return false
  }
  return finishWith(current)
}

/** The line that says where the settings are, put away. */
export function dismissFinishedHint(): void {
  useSetupStore.setState({ justFinished: false })
}
