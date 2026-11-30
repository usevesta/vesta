/**
 * "Connect an app" for the sample home: one made-up app that lives in this
 * browser tab, so the whole screen can be tried without a home, an app or
 * the internet. Nothing is really added to the sample home.
 *
 * The app's name and its instructions are data here, exactly as they are
 * data when they come from a real home: the screen itself knows no app.
 */
import i18n from 'i18next'

import type {
  AccountProviderInfo,
  AccountSession,
  AccountStep,
  EndpointType,
  FoundStatus,
  FoundThing,
  LocalizedText,
  QrMatrix,
} from '@/api/generated'
import type { AccountsApi, SessionResult } from '@/accounts/api'
import { connectAccounts } from '@/accounts/accounts-store'
import { localized } from '@/accounts/logic'

/**
 * A real code, made once with a standard encoder. It only says
 * `https://example.com/vesta/sample-app`: scanning it is harmless.
 */
const CODE_ROWS = [
  '11111110111110111100001111111',
  '10000010111100000111001000001',
  '10111010110000011001101011101',
  '10111010001110000100101011101',
  '10111010110010101101001011101',
  '10000010000110001100001000001',
  '11111110101010101010101111111',
  '00000000001001000010000000000',
  '10011111110001010101110010111',
  '01001001011011010011010110110',
  '01110111101111011110010010100',
  '11111000100011001101101001001',
  '01110011111101011010101100001',
  '10111100101011111110101111111',
  '01000011110111010101100110101',
  '00110001101110000000001010101',
  '10100010010010100001100101000',
  '11001000001101111101100010110',
  '11110111010000010011001111001',
  '11110000100010101000010001100',
  '11000011111011111100111111110',
  '00000000110110110010100011000',
  '11111110100010110111101011000',
  '10000010110100100101100010001',
  '10111010111001101001111111001',
  '10111010111110011110000100001',
  '10111010011000111001010110111',
  '10000010011000101000010111101',
  '11111110100011111001111010000',
]

export const DEMO_QR: QrMatrix = { size: CODE_ROWS.length, modules: CODE_ROWS.join('') }

/** The one app of the sample home. An invented name, not a real product. */
export const DEMO_PROVIDER: AccountProviderInfo = {
  id: 'sample_home',
  name: 'Sample Home',
  summary: {
    en: 'Lights, plugs and blinds you use with this app',
    es: 'Luces, enchufes y persianas que usas con esta app',
  },
}

/** Typing this is refused, to show what a wrong code looks like. */
export const DEMO_WRONG_CODE = '0000'
/** With this one nobody scans the code on screen, so it runs out. */
export const DEMO_UNSCANNED_CODE = '9999'

const ASK_TITLE: LocalizedText = { en: 'Type your code from the app', es: 'Escribe tu código de la app' }
const ASK_HELP: readonly LocalizedText[] = [
  { en: 'Open the Sample Home app on your phone.', es: 'Abre la app Sample Home en tu móvil.' },
  { en: 'Tap "Me", then the gear at the top.', es: 'Toca "Yo" y luego la rueda de arriba.' },
  {
    en: 'Tap "My code". Type here the letters and numbers you see.',
    es: 'Toca "Mi código". Escribe aquí las letras y números que veas.',
  },
  {
    en: `This is a sample: any code works. Try ${DEMO_WRONG_CODE} for a wrong code, or ${DEMO_UNSCANNED_CODE} for a code nobody scans.`,
    es: `Esto es una muestra: vale cualquier código. Prueba ${DEMO_WRONG_CODE} para ver un código incorrecto, o ${DEMO_UNSCANNED_CODE} para un código que nadie escanea.`,
  },
]
const ASK_LABEL: LocalizedText = { en: 'Your code', es: 'Tu código' }

const SCAN_TITLE: LocalizedText = { en: 'Scan this code with the app', es: 'Escanea este código con la app' }
const SCAN_HELP: readonly LocalizedText[] = [
  { en: 'In the Sample Home app, tap the square at the top right.', es: 'En la app Sample Home, toca el cuadrado de arriba a la derecha.' },
  { en: 'Point your phone at this code.', es: 'Apunta con el móvil a este código.' },
  { en: 'Tap "Accept" on your phone.', es: 'Toca "Aceptar" en tu móvil.' },
]
const WORKING_TITLE: LocalizedText = { en: 'Looking for your things…', es: 'Buscando tus cosas…' }

interface DemoFound {
  readonly id: string
  readonly name: LocalizedText
  readonly kind: EndpointType
  readonly status: FoundStatus
}

const FOUND: readonly DemoFound[] = [
  { id: 'lamp', name: { en: 'Reading lamp', es: 'Lámpara de lectura' }, kind: 'light', status: 'ready' },
  { id: 'plug', name: { en: 'Coffee machine plug', es: 'Enchufe de la cafetera' }, kind: 'outlet', status: 'ready' },
  { id: 'blind', name: { en: 'Study blind', es: 'Persiana del despacho' }, kind: 'window_covering', status: 'ready' },
  { id: 'fan', name: { en: 'Ceiling fan', es: 'Ventilador de techo' }, kind: 'fan', status: 'already_added' },
  { id: 'feeder', name: { en: 'Pet feeder', es: 'Comedero' }, kind: 'sensor', status: 'unsupported' },
  { id: 'terrace', name: { en: 'Terrace plug', es: 'Enchufe de la terraza' }, kind: 'outlet', status: 'not_found' },
]

export interface DemoAccountsOptions {
  now?: () => number
  /** Language the app's things are named in (as the app would name them). */
  language?: () => string
  /** The code on screen is "scanned" this long after it appears. */
  scanAfterMs?: number
  /** "Looking for your things" lasts this long. */
  workMs?: number
  /** A code nobody scans runs out after this long. */
  expireAfterMs?: number
}

type Phase =
  | { readonly at: 'ask'; readonly refused: boolean }
  | { readonly at: 'scan'; readonly since: number; readonly scanned: boolean }
  | { readonly at: 'working'; readonly since: number }
  | { readonly at: 'review' }
  | { readonly at: 'done'; readonly added: number }
  | { readonly at: 'expired' }

interface DemoSession {
  readonly id: string
  readonly found: readonly FoundThing[]
  phase: Phase
}

export function createDemoAccountsApi(options: DemoAccountsOptions = {}): AccountsApi {
  const now = options.now ?? (() => Date.now())
  const language = options.language ?? (() => i18n.language)
  const scanAfterMs = options.scanAfterMs ?? 6_000
  const workMs = options.workMs ?? 2_500
  const expireAfterMs = options.expireAfterMs ?? 20_000

  let counter = 0
  /** One sign-in at a time, like one person at the panel. */
  let current: DemoSession | null = null

  /** Time passes: the code gets scanned (or runs out), the search finishes. */
  const advance = (session: DemoSession): void => {
    const { phase } = session
    if (phase.at === 'scan') {
      const waited = now() - phase.since
      if (phase.scanned && waited >= scanAfterMs) session.phase = { at: 'working', since: phase.since + scanAfterMs }
      else if (!phase.scanned && waited >= expireAfterMs) session.phase = { at: 'expired' }
    }
    if (session.phase.at === 'working' && now() - session.phase.since >= workMs) session.phase = { at: 'review' }
  }

  const step = (session: DemoSession): AccountStep => {
    const { phase } = session
    switch (phase.at) {
      case 'ask':
        return {
          step: 'ask',
          title: ASK_TITLE,
          help: [...ASK_HELP],
          input: { kind: 'code', label: ASK_LABEL, max_chars: 12 },
          ...(phase.refused ? { error: 'wrong_answer' as const } : {}),
        }
      case 'scan':
        return {
          step: 'scan',
          title: SCAN_TITLE,
          help: [...SCAN_HELP],
          qr: DEMO_QR,
          expires_at: new Date(phase.since + expireAfterMs).toISOString(),
        }
      case 'working':
        return { step: 'working', title: WORKING_TITLE }
      case 'review':
        return { step: 'review', found: [...session.found] }
      case 'done':
        return { step: 'done', added: phase.added }
      case 'expired':
        return { step: 'failed', reason: 'expired' }
    }
  }

  const answerFor = (sessionId: string, change?: (session: DemoSession) => void): Promise<SessionResult> => {
    const session = current
    if (session?.id !== sessionId) return Promise.resolve({ ok: false, problem: 'gone' })
    advance(session)
    change?.(session)
    const shown: AccountSession = { id: session.id, provider: DEMO_PROVIDER, step: step(session) }
    return Promise.resolve({ ok: true, session: shown })
  }

  return {
    providers() {
      return Promise.resolve([DEMO_PROVIDER])
    },

    start(providerId) {
      if (providerId !== DEMO_PROVIDER.id) return Promise.resolve({ ok: false, problem: 'not_offered' })
      counter += 1
      const spoken = language()
      current = {
        id: `sample-${String(counter)}`,
        found: FOUND.map((thing) => ({ ...thing, name: localized(thing.name, spoken) })),
        phase: { at: 'ask', refused: false },
      }
      return answerFor(current.id)
    },

    read(sessionId) {
      return answerFor(sessionId)
    },

    answer(sessionId, answer) {
      return answerFor(sessionId, (session) => {
        if (session.phase.at !== 'ask') return
        const value = answer.value.trim()
        session.phase =
          value === '' || value === DEMO_WRONG_CODE
            ? { at: 'ask', refused: true }
            : { at: 'scan', since: now(), scanned: value !== DEMO_UNSCANNED_CODE }
      })
    },

    // The made-up app asks nothing that can be left out.
    skip() {
      return Promise.resolve({ ok: false, problem: 'refused' })
    },

    add(sessionId, choice) {
      return answerFor(sessionId, (session) => {
        if (session.phase.at !== 'review') return
        const ready = new Set(session.found.filter((thing) => thing.status === 'ready').map((thing) => thing.id))
        session.phase = { at: 'done', added: new Set(choice.things.filter((id) => ready.has(id))).size }
      })
    },

    cancel(sessionId) {
      if (current?.id === sessionId) current = null
      return Promise.resolve()
    },
  }
}

/** Use the sample home for "Connect an app". Returns a stop function. */
export function startDemoAccounts(): () => void {
  return connectAccounts(createDemoAccountsApi())
}
