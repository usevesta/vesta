/**
 * A `vesta-hubd` for the end-to-end tests: either the one at
 * `VESTA_HUB_URL` (already running), or a fresh one started with
 * `cargo run` on a free port and stopped afterwards.
 *
 * `startHub()` is `--dev` (sign-in off). `startHub({ home })` is a real
 * home kept in a folder (`--home DIR`, sign-in on): the helper signs in
 * like the panel does, with the one-time link the hub prints, and hands
 * back a `fetch` that carries the session.
 */
import { spawn } from 'node:child_process'
import { createServer } from 'node:net'
import { fileURLToPath } from 'node:url'

const REPO_ROOT = fileURLToPath(new URL('../..', import.meta.url))

export interface RunningHub {
  /** e.g. `http://127.0.0.1:8080` */
  baseUrl: string
  /** `fetch` as the panel: with its session cookie when the hub has sign-in on. */
  fetch: typeof fetch
  stop: () => Promise<void>
}

export interface HubOptions {
  /** Run the home kept in this folder (`--home`), sign-in on, instead of `--dev`. */
  home?: string
  /** Offer the made-up "Demo app" (`--demo-app`). */
  demoApp?: boolean
  /**
   * More of the hub's environment, for this hub only (e.g. the simulated
   * doorbell's `VESTA_SIM_RING_EVERY_SEC`). A hub already running at
   * `VESTA_HUB_URL` keeps its own.
   */
  env?: Record<string, string>
}

/** What the hub prints for the panel to open: `…/api/v1/session?code=…`. */
const SIGN_IN = /http:\/\/127\.0\.0\.1:\d+\/api\/v1\/session\?code=[A-Za-z0-9_-]+/

/** `fetch` with `cookie` on every request. */
function withCookie(cookie: string): typeof fetch {
  return (input, init) => {
    const headers = new Headers(init?.headers)
    headers.set('Cookie', cookie)
    return fetch(input, { ...init, headers })
  }
}

/** Open the one-time sign-in link as the panel would, and keep the session cookie. */
async function signIn(link: string): Promise<string> {
  const response = await fetch(link, { redirect: 'manual' })
  const cookie = response.headers.get('set-cookie')?.split(';')[0]
  if (response.status !== 303 || cookie === undefined) {
    throw new Error(`signing in failed: ${String(response.status)}`)
  }
  return cookie
}

export function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = createServer()
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => {
      const address = server.address()
      server.close(() => {
        if (address !== null && typeof address === 'object') resolve(address.port)
        else reject(new Error('no port'))
      })
    })
  })
}

const sleep = (ms: number) =>
  new Promise<void>((resolve) => {
    setTimeout(resolve, ms)
  })

async function waitForHealth(baseUrl: string, timeoutMs: number, exited: () => string | null): Promise<void> {
  const deadline = Date.now() + timeoutMs
  for (;;) {
    const exit = exited()
    if (exit !== null) throw new Error(`vesta-hubd exited before it was ready:\n${exit}`)
    try {
      const response = await fetch(`${baseUrl}/api/v1/health`)
      if (response.ok) return
    } catch {
      // Not listening yet.
    }
    if (Date.now() > deadline) throw new Error(`vesta-hubd at ${baseUrl} was not ready after ${String(timeoutMs)} ms`)
    await sleep(250)
  }
}

export async function startHub(options: HubOptions = {}): Promise<RunningHub> {
  const external = process.env.VESTA_HUB_URL
  if (options.home === undefined && external !== undefined && external !== '') {
    const baseUrl = external.replace(/\/+$/, '')
    await waitForHealth(baseUrl, 10_000, () => null)
    return { baseUrl, fetch, stop: () => Promise.resolve() }
  }

  const port = await freePort()
  const baseUrl = `http://127.0.0.1:${String(port)}`
  const where = options.home === undefined ? ['--dev'] : ['--home', options.home]
  const args = [...where, '--port', String(port), ...(options.demoApp === true ? ['--demo-app'] : [])]
  // Own process group, so stopping it also stops cargo's child.
  const child = spawn('cargo', ['run', '--quiet', '-p', 'vesta-hubd', '--', ...args], {
    cwd: REPO_ROOT,
    env: { ...process.env, ...options.env },
    detached: true,
    stdio: ['ignore', 'ignore', 'pipe'],
  })
  let stderr = ''
  /** Set from the hub's log, as it comes. */
  const printed: { link: string | null } = { link: null }
  child.stderr.setEncoding('utf8')
  child.stderr.on('data', (chunk: string) => {
    stderr = (stderr + chunk).slice(-4_000)
    printed.link ??= SIGN_IN.exec(stderr)?.[0] ?? null
  })
  let exitCode: number | null = null
  let exited = false
  const done = new Promise<void>((resolve) => {
    child.once('exit', (code) => {
      exited = true
      exitCode = code
      resolve()
    })
  })

  const signal = (name: NodeJS.Signals) => {
    if (exited || child.pid === undefined) return
    try {
      process.kill(-child.pid, name)
    } catch {
      // Already gone.
    }
  }
  const stop = async () => {
    signal('SIGINT')
    const killTimer = setTimeout(() => {
      signal('SIGKILL')
    }, 10_000)
    await done
    clearTimeout(killTimer)
  }

  try {
    // The first run may need to build the hub.
    await waitForHealth(baseUrl, 300_000, () => (exited ? `exit code ${String(exitCode)}\n${stderr}` : null))
    if (options.home === undefined) return { baseUrl, fetch, stop }
    // The link is printed just before the hub answers; its line may still be on its way.
    for (let waited = 0; printed.link === null && waited < 5_000; waited += 50) await sleep(50)
    if (printed.link === null) throw new Error(`no sign-in link from vesta-hubd:\n${stderr}`)
    return { baseUrl, fetch: withCookie(await signIn(printed.link)), stop }
  } catch (error) {
    await stop()
    throw error
  }
}
