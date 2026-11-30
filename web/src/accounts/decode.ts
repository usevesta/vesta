/**
 * Checks what the home answered for "Connect an app" before the screen
 * trusts it. The types come from Rust (`vesta_core::account`); anything
 * that does not fit them is `null`.
 */
import type {
  AccountFailure,
  AccountInput,
  AccountInputKind,
  AccountProviderInfo,
  AccountProviders,
  AccountSession,
  AccountStep,
  EndpointType,
  FoundStatus,
  FoundThing,
  LocalizedText,
} from '@/api/generated'
import { decodeQrMatrix } from '@/api/protocol'

type UnknownRecord = Readonly<Record<string, unknown>>

function isRecord(value: unknown): value is UnknownRecord {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function isString(value: unknown): value is string {
  return typeof value === 'string'
}

function isOneOf<T extends string>(set: Readonly<Record<T, true>>, value: unknown): value is T {
  return isString(value) && Object.hasOwn(set, value)
}

const FAILURES: Readonly<Record<AccountFailure, true>> = {
  expired: true,
  wrong_answer: true,
  declined: true,
  offline: true,
  try_later: true,
  nothing_found: true,
  gone: true,
  save_failed: true,
  other: true,
}

const INPUT_KINDS: Readonly<Record<AccountInputKind, true>> = { code: true, text: true, secret: true }

const FOUND_STATUSES: Readonly<Record<FoundStatus, true>> = {
  ready: true,
  already_added: true,
  unsupported: true,
  not_found: true,
}

const ENDPOINT_TYPES: Readonly<Record<EndpointType, true>> = {
  light: true,
  outlet: true,
  switch: true,
  fan: true,
  window_covering: true,
  garage_door: true,
  gate: true,
  door: true,
  lock: true,
  camera: true,
  doorbell: true,
  sensor: true,
  meter: true,
  ev_charger: true,
  robot_vacuum: true,
}

function decodeText(value: unknown): LocalizedText | null {
  if (!isRecord(value) || !isString(value.en) || !isString(value.es)) return null
  return { en: value.en, es: value.es }
}

/** null when any entry is not a text: instructions with a step missing would mislead. */
function decodeTexts(value: unknown): LocalizedText[] | null {
  if (!Array.isArray(value)) return null
  const texts: LocalizedText[] = []
  for (const entry of value) {
    const text = decodeText(entry)
    if (text === null) return null
    texts.push(text)
  }
  return texts
}

function decodeProvider(value: unknown): AccountProviderInfo | null {
  if (!isRecord(value) || !isString(value.id) || value.id === '' || !isString(value.name)) return null
  const summary = decodeText(value.summary)
  if (summary === null) return null
  return { id: value.id, name: value.name, summary }
}

/** `GET /accounts`. Entries this version cannot read are left out. */
export function decodeProviders(value: unknown): AccountProviders | null {
  if (!isRecord(value) || !Array.isArray(value.providers)) return null
  return { providers: value.providers.map(decodeProvider).filter((provider) => provider !== null) }
}

function decodeInput(value: unknown): AccountInput | null {
  if (!isRecord(value) || !isOneOf(INPUT_KINDS, value.kind)) return null
  const label = decodeText(value.label)
  const maxChars = value.max_chars
  if (label === null || typeof maxChars !== 'number' || !Number.isInteger(maxChars) || maxChars <= 0) return null
  if (value.skip === undefined || value.skip === null) return { kind: value.kind, label, max_chars: maxChars }
  // A way on without an answer that cannot be shown is not offered.
  const skip = decodeText(value.skip)
  return skip === null ? { kind: value.kind, label, max_chars: maxChars } : { kind: value.kind, label, max_chars: maxChars, skip }
}

/**
 * One thing the app knows about. null: a thing this version cannot show
 * (a kind of thing it does not know yet), left out of the list rather
 * than failing all of it. A state it does not know means "cannot be added
 * from here": nothing is added that the screen does not understand.
 */
function decodeFound(value: unknown): FoundThing | null {
  if (!isRecord(value) || !isString(value.id) || value.id === '' || !isString(value.name)) return null
  if (!isOneOf(ENDPOINT_TYPES, value.kind)) return null
  const status = isOneOf(FOUND_STATUSES, value.status) ? value.status : 'unsupported'
  return { id: value.id, name: value.name, kind: value.kind, status }
}

function decodeStep(value: unknown): AccountStep | null {
  if (!isRecord(value)) return null
  switch (value.step) {
    case 'ask': {
      const title = decodeText(value.title)
      const help = decodeTexts(value.help)
      const input = decodeInput(value.input)
      if (title === null || help === null || input === null) return null
      if (value.error === undefined || value.error === null) return { step: 'ask', title, help, input }
      // A refusal this version has no words for is still a refusal.
      return { step: 'ask', title, help, input, error: isOneOf(FAILURES, value.error) ? value.error : 'other' }
    }
    case 'scan': {
      const title = decodeText(value.title)
      const help = decodeTexts(value.help)
      const qr = decodeQrMatrix(value.qr)
      if (title === null || help === null || qr === null) return null
      return isString(value.expires_at)
        ? { step: 'scan', title, help, qr, expires_at: value.expires_at }
        : { step: 'scan', title, help, qr }
    }
    case 'working': {
      const title = decodeText(value.title)
      return title === null ? null : { step: 'working', title }
    }
    case 'review': {
      if (!Array.isArray(value.found)) return null
      return { step: 'review', found: value.found.map(decodeFound).filter((thing) => thing !== null) }
    }
    case 'done': {
      const { added } = value
      if (typeof added !== 'number' || !Number.isInteger(added) || added < 0) return null
      return { step: 'done', added }
    }
    case 'failed':
      return { step: 'failed', reason: isOneOf(FAILURES, value.reason) ? value.reason : 'other' }
    default:
      return null
  }
}

/** `POST /accounts/{provider}/sessions`, `GET /account-sessions/{id}` and friends. */
export function decodeSession(value: unknown): AccountSession | null {
  if (!isRecord(value) || !isString(value.id) || value.id === '') return null
  const provider = decodeProvider(value.provider)
  const step = decodeStep(value.step)
  if (provider === null || step === null) return null
  return { id: value.id, provider, step }
}
