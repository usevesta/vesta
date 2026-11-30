/**
 * A key typed on the panel (a thing's settings, or "Connect an app") goes
 * to the home once and is never kept by the browser: not in its local or
 * session storage. The whole way is run with storage that records every
 * write, and the code that handles typed secrets never touches storage.
 */
import { afterEach, beforeEach, describe, expect, it } from 'vitest'

import { connectAccounts, openFlow, submitAnswer, useAccountsStore } from '@/accounts/accounts-store'
import { createLiveAccountsApi } from '@/live/accounts'
import { createDeviceStore } from '@/live/device-store'
import { createLiveThingsApi } from '@/live/things'
import { changeSettings, connectThings } from '@/things/things-store'

const SECRET = 'SECRET-typed-key-0042'

/** Storage that keeps nothing and remembers every write. */
class RecordingStorage implements Storage {
  readonly writes: string[] = []
  private readonly items = new Map<string, string>()

  get length() {
    return this.items.size
  }

  clear() {
    this.items.clear()
  }

  getItem(key: string) {
    return this.items.get(key) ?? null
  }

  key(index: number) {
    return [...this.items.keys()][index] ?? null
  }

  removeItem(key: string) {
    this.items.delete(key)
  }

  setItem(key: string, value: string) {
    this.writes.push(`${key}=${value}`)
    this.items.set(key, value)
  }
}

function reply(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
}

const TEXT = { en: 'Key', es: 'Clave' }
const KEY_SETTINGS = {
  settings: [{ key: 'cloud_key', label: TEXT, help: [], value: { kind: 'secret', set: true, max_chars: 512 } }],
}
const SESSION = {
  id: 's1',
  provider: { id: 'sample', name: 'Sample', summary: TEXT },
  step: { step: 'ask', title: TEXT, help: [], input: { kind: 'secret', label: TEXT, max_chars: 512 } },
}

let local: RecordingStorage
let session: RecordingStorage
const sent: string[] = []

beforeEach(() => {
  local = new RecordingStorage()
  session = new RecordingStorage()
  Object.defineProperty(globalThis, 'localStorage', { value: local, configurable: true })
  Object.defineProperty(globalThis, 'sessionStorage', { value: session, configurable: true })
  sent.length = 0
})

afterEach(() => {
  Reflect.deleteProperty(globalThis, 'localStorage')
  Reflect.deleteProperty(globalThis, 'sessionStorage')
})

describe('a typed key', () => {
  it("goes to the home once from a thing's settings, and nowhere else", async () => {
    const fetch: typeof globalThis.fetch = (_input, init) => {
      sent.push(typeof init?.body === 'string' ? init.body : '')
      return Promise.resolve(reply(200, KEY_SETTINGS))
    }
    const stop = connectThings(createLiveThingsApi({ fetch, baseUrl: 'http://home' }, createDeviceStore()))
    const result = await changeSettings('car_charger', [{ key: 'cloud_key', to: { kind: 'secret', value: SECRET } }], '2468')
    stop()
    expect(result.ok).toBe(true)
    expect(sent.filter((body) => body.includes(SECRET))).toHaveLength(1)
    expect(JSON.stringify(result)).not.toContain(SECRET)
    expect([...local.writes, ...session.writes].join('\n')).not.toContain(SECRET)
  })

  it('goes to the home once from "Connect an app", and nowhere else', async () => {
    const fetch: typeof globalThis.fetch = (_input, init) => {
      sent.push(typeof init?.body === 'string' ? init.body : '')
      return Promise.resolve(reply(200, SESSION))
    }
    const stop = connectAccounts(createLiveAccountsApi({ fetch, baseUrl: 'http://home' }))
    await openFlow(SESSION.provider)
    await submitAnswer(SECRET)
    stop()
    expect(sent.filter((body) => body.includes(SECRET))).toHaveLength(1)
    expect(JSON.stringify(useAccountsStore.getState())).not.toContain(SECRET)
    expect([...local.writes, ...session.writes].join('\n')).not.toContain(SECRET)
  })

  it('is handled by code that never uses browser storage', () => {
    const sources = import.meta.glob<string>(
      [
        '/src/things/ThingSettings.tsx',
        '/src/things/things-store.ts',
        '/src/things/settings.ts',
        '/src/live/things.ts',
        '/src/accounts/AccountFlow.tsx',
        '/src/accounts/accounts-store.ts',
        '/src/live/accounts.ts',
      ],
      { query: '?raw', import: 'default', eager: true },
    )
    expect(Object.keys(sources)).toHaveLength(7)
    for (const [file, text] of Object.entries(sources)) {
      expect(text, file).not.toMatch(/localStorage|sessionStorage|indexedDB|document\.cookie/)
    }
  })
})
