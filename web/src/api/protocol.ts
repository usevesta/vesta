/**
 * Runtime guards for everything the home sends. Wire types come only from
 * `src/api/generated` (exported from Rust); this file checks that an
 * incoming value really has that shape before the app trusts it.
 *
 * Forward compatible on purpose: a newer home may send message types,
 * capabilities, events or endpoint types this version does not know. Those
 * are dropped (or skipped inside a list) instead of breaking the screen.
 */
import type {
  Capabilities,
  CapabilityKind,
  CommandError,
  CommandResult,
  Dashboard,
  Device,
  DoorbellOverlay,
  Endpoint,
  EndpointType,
  EventKind,
  EventRef,
  HomeInfo,
  Invitation,
  InvitationAlert,
  InvitationMade,
  InvitationReason,
  InvitationState,
  Inviter,
  JsonValue,
  Kiosk,
  LetInResult,
  Notice,
  Page,
  PairingAlertKind,
  PairingStatus,
  PairingWindow,
  Phone,
  PhoneList,
  PhoneRole,
  QrMatrix,
  RejectReason,
  Room,
  ServerMessage,
  Snapshot,
  StateChange,
  Theme,
  TouchScale,
  Widget,
} from '@/api/generated'

type UnknownRecord = Record<string, unknown>

function isRecord(value: unknown): value is UnknownRecord {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function isString(value: unknown): value is string {
  return typeof value === 'string'
}

function isCount(value: unknown): value is number {
  return typeof value === 'number' && Number.isInteger(value) && value >= 0
}

function optionalString(value: unknown): value is string | undefined {
  return value === undefined || typeof value === 'string'
}

function isOneOf<T extends string>(set: Readonly<Record<T, unknown>>, value: unknown): value is T {
  return typeof value === 'string' && Object.hasOwn(set, value)
}

/** Every capability, and whether its wire form must carry `features`. */
const CAPABILITY_FEATURES: Readonly<Record<CapabilityKind, boolean>> = {
  on_off: false,
  level: false,
  color_temperature: true,
  color: false,
  cover: true,
  fan: true,
  lock: true,
  trigger: false,
  camera: true,
  doorbell: false,
  occupancy: false,
  contact: false,
  temperature: false,
  humidity: false,
  power_meter: true,
  ev_charger: true,
  battery: false,
  robot_vacuum: true,
}

/** Capabilities that have a state (and so appear in `state` messages). */
const STATEFUL_CAPABILITIES: Readonly<Record<StateChange['capability'], true>> = {
  on_off: true,
  level: true,
  color_temperature: true,
  color: true,
  cover: true,
  fan: true,
  lock: true,
  camera: true,
  occupancy: true,
  contact: true,
  temperature: true,
  humidity: true,
  power_meter: true,
  ev_charger: true,
  battery: true,
  robot_vacuum: true,
}

const EVENT_KINDS: Readonly<Record<EventKind, true>> = {
  'doorbell.pressed': true,
  'occupancy.detected': true,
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

const ERROR_CODES: Readonly<Record<CommandError['code'], true>> = {
  unsupported: true,
  offline: true,
  timeout: true,
  rejected: true,
  device: true,
}

const REJECT_REASONS: Readonly<Record<RejectReason, true>> = {
  not_allowed: true,
  confirmation_required: true,
  at_home_only: true,
  phone_prompt_required: true,
}

const TOUCH_SCALES: Readonly<Record<TouchScale, true>> = {
  normal: true,
  large: true,
  extra_large: true,
}

export function isEventKind(value: unknown): value is EventKind {
  return isOneOf(EVENT_KINDS, value)
}

export function decodeCapabilities(value: unknown): Capabilities | null {
  if (!isRecord(value)) return null
  const capabilities: UnknownRecord = {}
  for (const [kind, capability] of Object.entries(value)) {
    // A capability this version does not know: ignore it, keep the rest.
    if (!isOneOf(CAPABILITY_FEATURES, kind)) continue
    if (!isRecord(capability)) return null
    const { features, state } = capability
    if (CAPABILITY_FEATURES[kind] ? !isRecord(features) : features !== undefined && !isRecord(features)) {
      return null
    }
    if (state !== undefined && !isRecord(state)) return null
    capabilities[kind] = capability
  }
  // Every key is a known capability whose features/state are objects.
  return capabilities
}

export function decodeEndpoint(value: unknown): Endpoint | null {
  if (!isRecord(value)) return null
  const { id, name, type, room } = value
  if (!isString(id) || !isString(name) || !isOneOf(ENDPOINT_TYPES, type) || !optionalString(room)) return null
  const capabilities = decodeCapabilities(value.capabilities)
  if (capabilities === null) return null
  return { id, name, type, capabilities, ...(room === undefined ? {} : { room }) }
}

export function decodeDevice(value: unknown): Device | null {
  if (!isRecord(value)) return null
  const { id, name, room, online, last_seen: lastSeen, endpoints } = value
  if (
    !isString(id) ||
    !isString(name) ||
    typeof online !== 'boolean' ||
    !optionalString(room) ||
    !optionalString(lastSeen) ||
    !Array.isArray(endpoints)
  ) {
    return null
  }
  return {
    id,
    name,
    online,
    // Endpoints this version cannot show (e.g. a newer type) are skipped.
    endpoints: endpoints.map(decodeEndpoint).filter((endpoint) => endpoint !== null),
    ...(room === undefined ? {} : { room }),
    ...(lastSeen === undefined ? {} : { last_seen: lastSeen }),
  }
}

function decodeRoom(value: unknown): Room | null {
  if (!isRecord(value)) return null
  const { id, name } = value
  return isString(id) && isString(name) ? { id, name } : null
}

export function decodeSnapshot(value: unknown): Snapshot | null {
  if (!isRecord(value) || !Array.isArray(value.devices)) return null
  const devices = value.devices.map(decodeDevice).filter((device) => device !== null)
  // Older homes send no rooms: their names then come from the ids.
  const rooms = Array.isArray(value.rooms) ? value.rooms.map(decodeRoom).filter((room) => room !== null) : []
  return rooms.length === 0 ? { devices } : { devices, rooms }
}

function decodeStateChange(value: UnknownRecord): StateChange | null {
  const { target, capability, state } = value
  if (!isString(target) || !isOneOf(STATEFUL_CAPABILITIES, capability) || !isRecord(state)) return null
  // `capability` and `state` travel together as generated by the home.
  return { target, capability, state } as StateChange
}

function decodeCommandError(value: unknown): CommandError {
  if (!isRecord(value) || !isOneOf(ERROR_CODES, value.code)) {
    // Unknown failure from a newer home: still a failure the user must see.
    return { code: 'device' }
  }
  switch (value.code) {
    case 'rejected':
      return { code: 'rejected', reason: isOneOf(REJECT_REASONS, value.reason) ? value.reason : 'not_allowed' }
    case 'device':
      // `message` is for diagnostics only and never shown; drop it.
      return { code: 'device' }
    default:
      return { code: value.code }
  }
}

function decodeCommandResult(value: UnknownRecord): CommandResult | null {
  const { request_id: requestId, ok } = value
  if (!isString(requestId) || typeof ok !== 'boolean') return null
  return ok ? { request_id: requestId, ok } : { request_id: requestId, ok, error: decodeCommandError(value.error) }
}

/**
 * Check one parsed WebSocket message from the home. Returns null for
 * anything that is not a well-formed `ServerMessage` this version knows.
 */
export function decodeServerMessage(value: unknown): ServerMessage | null {
  if (!isRecord(value)) return null
  switch (value.type) {
    case 'snapshot': {
      const snapshot = decodeSnapshot(value)
      return snapshot === null ? null : { type: 'snapshot', ...snapshot }
    }
    case 'state': {
      const change = decodeStateChange(value)
      return change === null ? null : { type: 'state', ...change }
    }
    case 'event': {
      const { target, event, at } = value
      if (!isString(target) || !isEventKind(event) || !isString(at)) return null
      return { type: 'event', target, event, at }
    }
    case 'availability': {
      const { device_id: deviceId, online } = value
      if (!isString(deviceId) || typeof online !== 'boolean') return null
      return { type: 'availability', device_id: deviceId, online }
    }
    case 'command_result': {
      const result = decodeCommandResult(value)
      return result === null ? null : { type: 'command_result', ...result }
    }
    case 'dashboard_changed': {
      const { revision } = value
      return isString(revision) && revision !== '' ? { type: 'dashboard_changed', revision } : null
    }
    case 'phones_changed': {
      // The list is reloaded either way; a phone this version cannot read
      // only loses its "just added" notice.
      const added = value.added === undefined ? null : decodePhone(value.added)
      return { type: 'phones_changed', ...(added === null ? {} : { added }) }
    }
    case 'pairing_alert': {
      if (!isOneOf(PAIRING_ALERT_KINDS, value.kind)) return null
      const phone = value.phone === undefined ? null : decodePhone(value.phone)
      const invitation = value.invitation === undefined ? null : decodeInvitationAlert(value.invitation)
      // An invitation's alert that does not say which invitation tells nothing.
      if (invitation === null && value.kind.startsWith('invitation_')) return null
      return {
        type: 'pairing_alert',
        kind: value.kind,
        ...(phone === null ? {} : { phone }),
        ...(invitation === null ? {} : { invitation }),
      }
    }
    default:
      return null
  }
}

const PHONE_ROLES: Readonly<Record<PhoneRole, true>> = {
  admin: true,
  member: true,
  guest: true,
}

/** Every alert kind (also a notice's kind). */
const PAIRING_ALERT_KINDS: Readonly<Record<PairingAlertKind, true>> = {
  code_reused: true,
  window_closed: true,
  used_away: true,
  phone_check_again: true,
  phone_check_wrong_pin: true,
  pin_chosen: true,
  pin_changed: true,
  invitation_made: true,
  invitation_answered: true,
  invitation_tried_again: true,
  invitation_let_in: true,
  invitation_not_let_in: true,
  invitation_ended: true,
  invitation_cancelled: true,
  invitations_lost: true,
  notices_missed: true,
}

const INVITATION_REASONS: Readonly<Record<InvitationReason, true>> = {
  refused: true,
  wrong_numbers: true,
  unanswered: true,
  not_let_in_in_time: true,
  by_admin: true,
  inviter_removed: true,
  away_off: true,
}

/** Who made an invitation, or let a phone in: the panel or an admin's phone. */
export function decodeInviter(value: unknown): Inviter | null {
  if (!isRecord(value)) return null
  if (value.by === 'panel') return { by: 'panel' }
  if (value.by === 'phone' && isString(value.id) && value.id !== '') return { by: 'phone', id: value.id }
  return null
}

/** Which invitation an alert or a notice is about. */
export function decodeInvitationAlert(value: unknown): InvitationAlert | null {
  if (!isRecord(value)) return null
  const { id, name, reason } = value
  if (!isString(id) || id === '' || !isString(name)) return null
  return { id, name, ...(isOneOf(INVITATION_REASONS, reason) ? { reason } : {}) }
}

function decodeInvitationState(value: unknown): InvitationState | null {
  if (!isRecord(value)) return null
  switch (value.state) {
    case 'open':
      return { state: 'open' }
    case 'answered':
      return isString(value.at) ? { state: 'answered', at: value.at } : null
    case 'let_in':
      return isString(value.phone_id) ? { state: 'let_in', phone_id: value.phone_id } : null
    case 'not_let_in':
      return { state: 'not_let_in' }
    default:
      return null
  }
}

/** One invitation of `GET /api/v1/invitations` (never its link). */
export function decodeInvitation(value: unknown): Invitation | null {
  if (!isRecord(value)) return null
  const { id, name, role, guest_until: guestUntil, made_at: madeAt, ends_at: endsAt } = value
  const by = decodeInviter(value.by)
  const state = decodeInvitationState(value.state)
  if (
    !isString(id) ||
    id === '' ||
    !isString(name) ||
    !isOneOf(PHONE_ROLES, role) ||
    !optionalString(guestUntil) ||
    !isString(madeAt) ||
    !isString(endsAt) ||
    by === null ||
    state === null
  ) {
    return null
  }
  return {
    id,
    name,
    role,
    by,
    made_at: madeAt,
    ends_at: endsAt,
    state,
    ...(guestUntil === undefined ? {} : { guest_until: guestUntil }),
  }
}

/** The body of `GET /api/v1/invitations`; invitations this version cannot read are skipped. */
export function decodeInvitations(value: unknown): Invitation[] | null {
  if (!isRecord(value) || !Array.isArray(value.invitations)) return null
  return value.invitations.map(decodeInvitation).filter((invitation) => invitation !== null)
}

/** The answer to whoever made an invitation: the invitation and its link. */
export function decodeInvitationMade(value: unknown): InvitationMade | null {
  if (!isRecord(value) || !isString(value.link) || !value.link.startsWith('https://')) return null
  const invitation = decodeInvitation(value.invitation)
  return invitation === null ? null : { invitation, link: value.link }
}

/** What typing the number did. */
export function decodeLetInResult(value: unknown): LetInResult | null {
  if (!isRecord(value)) return null
  switch (value.result) {
    case 'let_in': {
      const phone = decodePhone(value.phone)
      return phone === null ? null : { result: 'let_in', phone }
    }
    case 'wrong_number':
      return isCount(value.tries_left) ? { result: 'wrong_number', tries_left: value.tries_left } : null
    case 'not_let_in':
      return { result: 'not_let_in' }
    default:
      return null
  }
}

/** One notice of `GET /api/v1/notices`. */
export function decodeNotice(value: unknown): Notice | null {
  if (!isRecord(value)) return null
  const { id, kind, at, seen } = value
  if (!isString(id) || id === '' || !isOneOf(PAIRING_ALERT_KINDS, kind) || !isString(at) || typeof seen !== 'boolean') {
    return null
  }
  const invitation = value.invitation === undefined ? null : decodeInvitationAlert(value.invitation)
  const by = value.by === undefined ? null : decodeInviter(value.by)
  let phone: Notice['phone'] | null = null
  if (isRecord(value.phone) && isString(value.phone.id) && isString(value.phone.name)) {
    phone = { id: value.phone.id, name: value.phone.name }
  }
  return {
    id,
    kind,
    at,
    seen,
    ...(invitation === null ? {} : { invitation }),
    ...(phone === null ? {} : { phone }),
    ...(by === null ? {} : { by }),
  }
}

/** The body of `GET /api/v1/notices`; notices this version cannot read are skipped. */
export function decodeNotices(value: unknown): Notice[] | null {
  if (!isRecord(value) || !Array.isArray(value.notices)) return null
  return value.notices.map(decodeNotice).filter((notice) => notice !== null)
}

/** One phone of `GET /api/v1/phones` (also inside the two WebSocket messages). */
export function decodePhone(value: unknown): Phone | null {
  if (!isRecord(value)) return null
  const { id, name, role, added_at: addedAt, expires_at: expiresAt, last_seen_at: lastSeenAt, connected } = value
  if (
    !isString(id) ||
    id === '' ||
    !isString(name) ||
    !isOneOf(PHONE_ROLES, role) ||
    !isString(addedAt) ||
    !optionalString(expiresAt) ||
    !optionalString(lastSeenAt) ||
    typeof connected !== 'boolean'
  ) {
    return null
  }
  // Who invited it, and who let it in: read leniently, never a reason to drop the phone.
  const invitedBy = value.invited_by === undefined ? null : decodeInviter(value.invited_by)
  const letInBy = value.let_in_by === undefined ? null : decodeInviter(value.let_in_by)
  return {
    id,
    name,
    role,
    added_at: addedAt,
    connected,
    ...(expiresAt === undefined ? {} : { expires_at: expiresAt }),
    ...(lastSeenAt === undefined ? {} : { last_seen_at: lastSeenAt }),
    ...(invitedBy === null ? {} : { invited_by: invitedBy }),
    ...(letInBy === null ? {} : { let_in_by: letInBy }),
  }
}

/** Check the body of `GET /api/v1/phones`. Phones this version cannot read are skipped. */
export function decodePhoneList(value: unknown): PhoneList | null {
  if (!isRecord(value) || !Array.isArray(value.phones)) return null
  return { phones: value.phones.map(decodePhone).filter((phone) => phone !== null) }
}

/** A code to draw: `size * size` characters, each `1` or `0`. */
export function decodeQrMatrix(value: unknown): QrMatrix | null {
  if (!isRecord(value)) return null
  const { size, modules } = value
  if (!isCount(size) || size === 0 || !isString(modules)) return null
  if (modules.length !== size * size || !/^[01]+$/.test(modules)) return null
  return { size, modules }
}

function decodePairingWindow(value: unknown): PairingWindow | null {
  if (!isRecord(value)) return null
  const { role, guest_until: guestUntil, rotates_at: rotatesAt, closes_at: closesAt } = value
  const qr = decodeQrMatrix(value.qr)
  if (!isOneOf(PHONE_ROLES, role) || !optionalString(guestUntil) || qr === null || !isString(rotatesAt) || !isString(closesAt)) {
    return null
  }
  return {
    role,
    qr,
    rotates_at: rotatesAt,
    closes_at: closesAt,
    ...(guestUntil === undefined ? {} : { guest_until: guestUntil }),
  }
}

/** Check the body of `GET /api/v1/home` (and of a successful `PATCH`). */
export function decodeHomeInfo(value: unknown): HomeInfo | null {
  if (!isRecord(value)) return null
  const { name, set_up: setUp } = value
  if (typeof setUp !== 'boolean' || !optionalString(name)) return null
  return name === undefined || name.trim() === '' ? { set_up: setUp } : { name, set_up: setUp }
}

/** Check the body of `GET /api/v1/pairing` (and of a successful `POST`). */
export function decodePairingStatus(value: unknown): PairingStatus | null {
  if (!isRecord(value)) return null
  const { pin_set: pinSet, pin_unknown: pinUnknown, pin_retry_at: pinRetryAt, available } = value
  if (typeof pinSet !== 'boolean' || typeof available !== 'boolean' || !optionalString(pinRetryAt)) return null
  if (pinUnknown !== undefined && typeof pinUnknown !== 'boolean') return null
  const window = value.window === undefined || value.window === null ? undefined : decodePairingWindow(value.window)
  if (window === null) return null
  return {
    pin_set: pinSet,
    // Older homes do not say: they can always check their PIN.
    pin_unknown: pinUnknown ?? false,
    available,
    ...(window === undefined ? {} : { window }),
    ...(pinRetryAt === undefined ? {} : { pin_retry_at: pinRetryAt }),
  }
}

function decodeTheme(value: unknown): Theme | null {
  if (!isRecord(value)) return null
  const { preset, auto_dark_mode: autoDarkMode, touch_scale: touchScale } = value
  if (!isString(preset) || typeof autoDarkMode !== 'boolean') return null
  return {
    preset,
    auto_dark_mode: autoDarkMode,
    touch_scale: isOneOf(TOUCH_SCALES, touchScale) ? touchScale : 'normal',
  }
}

function decodeEventRef(value: unknown): EventRef | null {
  if (!isRecord(value)) return null
  const { target, event } = value
  return isString(target) && isEventKind(event) ? { target, event } : null
}

function decodeKiosk(value: unknown): Kiosk | null {
  if (!isRecord(value)) return null
  const { screensaver_timeout_sec: timeout, wake_on: wakeOn = [] } = value
  if (!isCount(timeout) || !Array.isArray(wakeOn)) return null
  return {
    screensaver_timeout_sec: timeout,
    // Events this version does not know are skipped.
    wake_on: wakeOn.map(decodeEventRef).filter((ref) => ref !== null),
  }
}

function decodeDoorbellOverlay(value: unknown): DoorbellOverlay | null {
  if (!isRecord(value)) return null
  const {
    doorbell_target: doorbellTarget,
    camera_target: cameraTarget,
    open_target: openTarget,
    auto_dismiss_sec: autoDismiss,
  } = value
  if (!isString(doorbellTarget) || !isCount(autoDismiss) || !optionalString(cameraTarget) || !optionalString(openTarget)) {
    return null
  }
  return {
    doorbell_target: doorbellTarget,
    auto_dismiss_sec: autoDismiss,
    ...(cameraTarget === undefined ? {} : { camera_target: cameraTarget }),
    ...(openTarget === undefined ? {} : { open_target: openTarget }),
  }
}

function decodeWidget(value: unknown): Widget | null {
  if (!isRecord(value)) return null
  const { type, target, col_span: colSpan, row_span: rowSpan, props } = value
  if (!isString(type) || !optionalString(target) || !isCount(colSpan) || !isCount(rowSpan)) return null
  if (props !== undefined && !isRecord(props)) return null
  return {
    type,
    col_span: colSpan,
    row_span: rowSpan,
    ...(target === undefined ? {} : { target }),
    // Parsed JSON: every value is a JsonValue.
    ...(props === undefined ? {} : { props: props as Record<string, JsonValue> }),
  }
}

function decodePage(value: unknown): Page | null {
  if (!isRecord(value)) return null
  const { id, title, icon, grid_columns: columns, widgets } = value
  if (!isString(id) || !isString(title) || !optionalString(icon) || !isCount(columns) || !Array.isArray(widgets)) {
    return null
  }
  const decoded = widgets.map(decodeWidget)
  if (decoded.some((widget) => widget === null)) return null
  return {
    id,
    title,
    grid_columns: Math.max(1, columns),
    widgets: decoded.filter((widget) => widget !== null),
    ...(icon === undefined ? {} : { icon }),
  }
}

/** Check the body of `GET /api/v1/dashboard`. */
export function decodeDashboard(value: unknown): Dashboard | null {
  if (!isRecord(value) || !isCount(value.schema_version) || !Array.isArray(value.pages)) return null
  const theme = decodeTheme(value.theme)
  const kiosk = decodeKiosk(value.kiosk)
  const pages = value.pages.map(decodePage)
  if (theme === null || kiosk === null || pages.some((page) => page === null)) return null
  const overlay = value.doorbell_overlay === undefined ? undefined : decodeDoorbellOverlay(value.doorbell_overlay)
  if (overlay === null) return null
  return {
    schema_version: value.schema_version,
    theme,
    kiosk,
    pages: pages.filter((page) => page !== null),
    ...(overlay === undefined ? {} : { doorbell_overlay: overlay }),
  }
}
