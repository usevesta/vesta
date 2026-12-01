import { afterEach, describe, expect, it } from 'vitest'

import type { JoinOutcome, PhoneState } from '@/api/generated/phone-shell'
import { useConnectionStore } from '@/lib/ws/connection-store'
import type { Camera, CameraAccess, PhonePlatform, ScanResult } from '@/platform/phone'
import {
  cancelScan,
  checkCamera,
  dismissJoin,
  openCameraSettings,
  removeHome,
  scanCode,
  setAdding,
  showHome,
  startPhone,
  usePhoneStore,
  watchNotAnswering,
} from '@/phone/phone-store'

const BASE: PhoneState = {
  version: 1,
  homes: [],
  link: { state: 'no_home' },
  join: { status: 'idle' },
  camera: 'system',
  dev_join: false,
  long_way: false,
}

/** A shell that answers like the real one: one view, waited on by version. */
function fakeShell(start: PhoneState = BASE) {
  let view = start
  const waiting: ((state: PhoneState) => void)[] = []
  const joined: string[] = []
  let access: CameraAccess = 'ask'
  let afterAsking: CameraAccess = 'granted'
  let scanResult: ScanResult = { kind: 'read', text: 'https://pair.usevesta.org/p#secret' }
  const calls: string[] = []
  const change = (patch: Partial<PhoneState>) => {
    view = { ...view, ...patch, version: view.version + 1 }
    for (const wake of waiting.splice(0)) wake(view)
  }
  const joinInShell = (link: string): JoinOutcome => {
    joined.push(link)
    const outcome: JoinOutcome = { outcome: 'joined', home: 'h1', name: 'Casa' }
    change({
      homes: [{ id: 'h1', name: 'Casa', role: 'member', reach: 'anywhere' }],
      join: { status: 'done', outcome },
    })
    return outcome
  }
  const camera: Camera = {
    access: () => Promise.resolve(access),
    ask: () => {
      calls.push('ask')
      access = afterAsking
      return Promise.resolve(access)
    },
    openSettings: () => {
      calls.push('settings')
      access = 'granted'
      return Promise.resolve()
    },
    scan: () => {
      calls.push('scan')
      return Promise.resolve(scanResult)
    },
    cancel: () => {
      calls.push('cancel')
      return Promise.resolve()
    },
  }
  // The app's own scanner (Android): the shell reads and joins; the page
  // only hears that it did.
  const own: Camera = {
    ...camera,
    scan: () => {
      calls.push('own scan')
      if (scanResult.kind !== 'read') return Promise.resolve(scanResult)
      joinInShell(scanResult.text)
      return Promise.resolve({ kind: 'handed' })
    },
  }
  const platform: PhonePlatform = {
    state: (after) =>
      after === undefined || after !== view.version
        ? Promise.resolve(view)
        : new Promise((resolve) => {
            waiting.push(resolve)
          }),
    join: (link) => Promise.resolve(joinInShell(link)),
    show: (home) => {
      calls.push(`show ${home}`)
      return Promise.resolve(home === 'h1')
    },
    remove: (home) => {
      calls.push(`remove ${home}`)
      return Promise.resolve(home === 'h1')
    },
    dismiss: () => {
      calls.push('dismiss')
      change({ join: { status: 'idle' } })
      return Promise.resolve()
    },
    confirmCommand: () => Promise.resolve({ outcome: 'cancelled' }),
    tieStatus: () => Promise.resolve('tied'),
    tie: () => Promise.resolve({ outcome: 'tied' }),
    vibrate: () => Promise.resolve(),
    cameras: { system: camera, app: own },
  }
  return {
    platform,
    joined,
    calls,
    change,
    setAccess: (now: CameraAccess, next: CameraAccess = now) => {
      access = now
      afterAsking = next
    },
    setScan: (result: ScanResult) => {
      scanResult = result
    },
  }
}

let stop: (() => void) | null = null

afterEach(() => {
  stop?.()
  stop = null
})

async function settle() {
  for (let i = 0; i < 5; i++) await Promise.resolve()
}

describe('the phone store', () => {
  it('follows the shell, and hands the link it read straight over', async () => {
    const shell = fakeShell()
    stop = startPhone(shell.platform, BASE)
    expect(usePhoneStore.getState().state).toEqual(BASE)

    await checkCamera()
    expect(usePhoneStore.getState().camera).toBe('ask')

    // "Scan the code": the phone's own question first, then the camera.
    await scanCode()
    expect(shell.calls).toEqual(['ask', 'scan'])
    expect(shell.joined).toEqual(['https://pair.usevesta.org/p#secret'])
    await settle()
    const now = usePhoneStore.getState()
    expect(now.scanning).toBe(false)
    expect(now.camera).toBe('granted')
    expect(now.state?.join).toEqual({ status: 'done', outcome: { outcome: 'joined', home: 'h1', name: 'Casa' } })
    // Nothing of the link is kept on the page.
    expect(JSON.stringify(now)).not.toContain('secret')
  })

  it("on Android, the app's own scanner joins in the shell: the page never holds the link", async () => {
    const android = { ...BASE, camera: 'app' as const }
    const shell = fakeShell(android)
    stop = startPhone(shell.platform, android)
    await scanCode()
    expect(shell.calls).toEqual(['ask', 'own scan'])
    // Joined by the shell itself, not through the page's `join`.
    expect(shell.joined).toEqual(['https://pair.usevesta.org/p#secret'])
    await settle()
    const now = usePhoneStore.getState()
    expect(now.scanning).toBe(false)
    expect(now.problem).toBeNull()
    expect(now.state?.join).toEqual({ status: 'done', outcome: { outcome: 'joined', home: 'h1', name: 'Casa' } })
    expect(JSON.stringify(now)).not.toContain('secret')

    // The camera turned out to be off after all: the screen asks for the settings.
    shell.setScan({ kind: 'refused' })
    await scanCode()
    expect(usePhoneStore.getState().camera).toBe('refused')
  })

  it('after a "no" for good, offers the phone\'s settings and looks again on return', async () => {
    const shell = fakeShell()
    shell.setAccess('refused')
    stop = startPhone(shell.platform, BASE)
    await scanCode()
    expect(usePhoneStore.getState().camera).toBe('refused')
    expect(shell.calls).toEqual([])
    await openCameraSettings()
    expect(shell.calls).toEqual(['settings'])
    expect(usePhoneStore.getState().camera).toBe('granted')
  })

  it('a first "no" can be asked again', async () => {
    const shell = fakeShell()
    shell.setAccess('ask', 'ask')
    stop = startPhone(shell.platform, BASE)
    await scanCode()
    expect(usePhoneStore.getState().camera).toBe('ask')
    expect(shell.calls).toEqual(['ask'])
  })

  it('says when the camera did not start, and nothing when the person cancelled', async () => {
    const shell = fakeShell()
    shell.setAccess('granted')
    stop = startPhone(shell.platform, BASE)
    shell.setScan({ kind: 'failed' })
    await scanCode()
    expect(usePhoneStore.getState().problem).toBe('scan_failed')
    shell.setScan({ kind: 'cancelled' })
    await scanCode()
    expect(usePhoneStore.getState().problem).toBeNull()
    expect(shell.joined).toEqual([])
    await cancelScan()
    expect(shell.calls.at(-1)).toBe('cancel')
  })

  it('a desktop without a camera never scans', async () => {
    const shell = fakeShell({ ...BASE, camera: 'none' })
    stop = startPhone(shell.platform, { ...BASE, camera: 'none' })
    await scanCode()
    await checkCamera()
    expect(shell.calls).toEqual([])
    expect(usePhoneStore.getState().camera).toBeNull()
  })

  it('shows, removes and dismisses through the shell', async () => {
    const shell = fakeShell()
    stop = startPhone(shell.platform, BASE)
    setAdding(true)
    await showHome('h1')
    expect(usePhoneStore.getState()).toMatchObject({ busy: false, problem: null, adding: false })
    await showHome('nope')
    expect(usePhoneStore.getState().problem).toBe('failed')
    expect(await removeHome('h1')).toBe(true)
    expect(await removeHome('nope')).toBe(false)
    await dismissJoin()
    expect(shell.calls).toEqual(['show h1', 'show nope', 'remove h1', 'remove nope', 'dismiss'])
  })

  it('knows since when the home on screen has not answered, from the link or the page', async () => {
    let clock = 1_000
    const shell = fakeShell({ ...BASE, link: { state: 'connected' } })
    stop = startPhone(shell.platform, { ...BASE, link: { state: 'connected' } })
    const open = { ...useConnectionStore.getState(), status: 'open' as const }
    const waiting = { ...useConnectionStore.getState(), status: 'waiting' as const }
    useConnectionStore.setState(open, true)
    const unwatch = watchNotAnswering(() => clock)
    expect(usePhoneStore.getState().notAnsweringSince).toBeNull()

    // The page's connection drops first.
    useConnectionStore.setState(waiting, true)
    expect(usePhoneStore.getState().notAnsweringSince).toBe(1_000)
    // The link gives up on the quiet connection later: still since then.
    clock = 30_000
    shell.change({ link: { state: 'unreachable', attempts: 1 } })
    await settle()
    expect(usePhoneStore.getState().notAnsweringSince).toBe(1_000)
    // Back.
    shell.change({ link: { state: 'connected' } })
    await settle()
    useConnectionStore.setState(open, true)
    expect(usePhoneStore.getState().notAnsweringSince).toBeNull()
    unwatch()
  })

  it('stops following when asked, and a new home ends "adding another"', async () => {
    const shell = fakeShell()
    stop = startPhone(shell.platform, BASE)
    setAdding(true)
    shell.change({ join: { status: 'done', outcome: { outcome: 'joined', home: 'h2', name: 'Pueblo' } } })
    await settle()
    expect(usePhoneStore.getState().adding).toBe(false)
    stop()
    stop = null
    expect(usePhoneStore.getState().state).toBeNull()
  })
})
