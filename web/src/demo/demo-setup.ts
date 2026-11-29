/**
 * The first run in demo mode (`?demo=1&first_run=1`): a home in this
 * browser tab's memory that starts without a name and not set up, with the
 * same rules as the real one (a name of at most 40 characters; finishing
 * needs a settings PIN, asked of the sample "Phones"). Reloading the page
 * starts over.
 */
import type { HomeInfo, HomeUpdate } from '@/api/generated'
import type { HomeApi, HomeResult } from '@/setup/api'
import { cleanHomeName } from '@/setup/logic'
import { connectSetup } from '@/setup/setup-store'

export interface DemoSetupOptions {
  /** Whether a settings PIN has been chosen (the sample "Phones" knows). */
  pinChosen: () => boolean
  /** How long the home takes to answer. */
  delayMs?: number
}

export function createDemoHomeApi(options: DemoSetupOptions): HomeApi {
  const delayMs = options.delayMs ?? 300
  let home: HomeInfo = { set_up: false }
  const listeners = new Set<() => void>()

  const later = <T>(value: T): Promise<T> =>
    new Promise((resolve) => {
      setTimeout(() => {
        resolve(value)
      }, delayMs)
    })

  return {
    read: () => later({ ...home }),

    update(update: HomeUpdate): Promise<HomeResult> {
      let next = { ...home }
      if (update.name !== undefined) {
        const name = cleanHomeName(update.name)
        if (name === null) return later({ ok: false, problem: 'invalid_name' })
        next = { ...next, name }
      }
      if (update.set_up === false) return later({ ok: false, problem: 'failed' })
      if (update.set_up === true && !home.set_up) {
        if (!options.pinChosen()) return later({ ok: false, problem: 'pin_not_set' })
        next = { ...next, set_up: true }
      }
      home = next
      for (const listener of [...listeners]) listener()
      return later({ ok: true, home: { ...home } })
    },

    subscribe(listener) {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
  }
}

/** Show the first run in demo mode (its step remembered apart from a real home's). Returns a stop function. */
export function startDemoSetup(pinChosen: () => boolean): () => void {
  return connectSetup(createDemoHomeApi({ pinChosen }), 'vesta.demo.firstRun.step')
}
