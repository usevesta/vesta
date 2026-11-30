/**
 * Invitations and notices (`docs/architecture/invitations.md`, section 1):
 * "Invite someone who isn't here", the open invitations with "Cancel the
 * invitation", letting in the phone that answered one (the settings PIN,
 * then the number on the invited person's phone), and what the household
 * must see, with this viewer's own "Seen". Only the panel and admins' phones
 * get here; the home refuses the rest anyway.
 *
 * The PIN and the number live in this module while they are needed and
 * never in the store: nothing on screen or in a debugger's view of the
 * state holds them.
 */
import i18n from 'i18next'
import { toast } from 'sonner'
import { create } from 'zustand'

import type { Invitation, InvitationMade, Notice, Phone } from '@/api/generated'
import { useViewerStore } from '@/app/viewer'
import type { InviteResult, LetInAnswer, PhonesApi, PhonesEvent, PinRefusal, RefuseResult, SetPinProblem } from '@/phones/api'
import { guestUntil, type GuestStay } from '@/phones/logic'
import { usePhonesStore, type PinProblem } from '@/phones/phones-store'

/** At most this many invitations wait at once (the home's limit, `invitations.md` decision 5). */
export const MAX_OPEN_INVITATIONS = 4

/** Who an invitation is for, as typed on "Who is it for?". */
export interface InviteDraft {
  readonly name: string
  readonly role: 'member' | 'guest'
  /** A guest's end, worked out when the invitation is made. */
  readonly stay: GuestStay
}

export const NEW_DRAFT: InviteDraft = { name: '', role: 'member', stay: 'tonight' }

export type InviteFlow =
  | { readonly step: 'loading' }
  /** "Use it away from home" is off: say how to turn it on. */
  | { readonly step: 'away_off' }
  /** The home cannot send invitations right now. */
  | { readonly step: 'unavailable' }
  /** 4 are open already. */
  | { readonly step: 'too_many' }
  | { readonly step: 'who'; readonly draft: InviteDraft; readonly failed: boolean }
  | {
      readonly step: 'pin'
      readonly draft: InviteDraft
      /** `choose`: no settings PIN yet, pick one (typed twice), then go on. */
      readonly mode: 'enter' | 'choose'
      readonly busy: boolean
      readonly problem: PinProblem | null
      readonly retryAt: string | null
    }
  /** The home cannot check its settings PIN, so nobody can be invited. */
  | { readonly step: 'pin_unknown'; readonly draft: InviteDraft }
  /** No settings PIN yet, and a phone cannot choose one: the panel does. */
  | { readonly step: 'pin_on_panel'; readonly draft: InviteDraft }
  /** Made: "Send" and "Copy". The link is only here, and only until the screen closes. */
  | { readonly step: 'send'; readonly made: InvitationMade }

/** The invitation a phone answered, as the screens name it. */
export interface Answered {
  readonly id: string
  readonly name: string
}

export type LetInStep =
  | {
      readonly step: 'pin'
      readonly mode: 'enter' | 'choose'
      readonly busy: boolean
      readonly problem: PinProblem | null
      readonly retryAt: string | null
    }
  /** `wrong`: that was not the number on the person's phone (the home counts 3). */
  | { readonly step: 'number'; readonly busy: boolean; readonly problem: 'wrong' | 'failed' | null }
  | { readonly step: 'pin_unknown' }
  /** No settings PIN yet, and a phone cannot choose one. */
  | { readonly step: 'pin_on_panel' }
  /** The third wrong number. */
  | { readonly step: 'not_let_in' }
  | { readonly step: 'let_in'; readonly phone: Phone }
  /** Let in, not let in, cancelled or ended meanwhile (another screen, or its time). */
  | { readonly step: 'gone' }

export type LetInFlow = { readonly invitation: Answered } & LetInStep

export interface InvitationsState {
  /** null: not asked yet; false: this home does not offer invitations. */
  readonly offered: boolean | null
  /** Every invitation the home still lists (open, answered, or just decided). */
  readonly invitations: readonly Invitation[]
  /** Newest first, with this viewer's "seen"; null until loaded. */
  readonly notices: readonly Notice[] | null
  /** null: "Invite someone who isn't here" is not open. */
  readonly invite: InviteFlow | null
  /** null: nobody is letting a phone in from this screen. */
  readonly letIn: LetInFlow | null
}

const INITIAL: InvitationsState = { offered: null, invitations: [], notices: null, invite: null, letIn: null }

export const useInvitationsStore = create<InvitationsState>()(() => INITIAL)

/** Waiting for the person to open them. */
export function openInvitations(invitations: readonly Invitation[]): Invitation[] {
  return invitations.filter((invitation) => invitation.state.state === 'open')
}

/** A phone opened them: waiting for an admin to let it in, or not. */
export function answeredInvitations(invitations: readonly Invitation[]): Invitation[] {
  return invitations.filter((invitation) => invitation.state.state === 'answered')
}

/** What counts toward the home's limit of 4. */
function waiting(invitations: readonly Invitation[]): number {
  return openInvitations(invitations).length + answeredInvitations(invitations).length
}

let api: PhonesApi | null = null
/** Screens showing notices (the panel's banner): they are read again after a reconnection. */
let watchers = 0
/** The PIN typed for letting a phone in, until the home has taken or refused it. */
let letInPin: string | null = null
/** The number typed, kept while the PIN is asked again so it is not typed twice. */
let letInNumber: string | null = null
/** Decided elsewhere (an alert) while this screen's request was on its way. */
let decidedMeanwhile: string | null = null
/** The home answered `GET /api/v1/pairing` at least once: its PIN's state is known. */
let pinKnown = false
/** Reads on their way: an answer older than the last read, or than a change made here, is dropped. */
let invitationsRead = 0
let noticesRead = 0

function forgetLetIn(): void {
  letInPin = null
  letInNumber = null
  decidedMeanwhile = null
}

/** Viewed on a phone (an admin's): a phone never chooses the settings PIN. */
function onPhone(): boolean {
  return useViewerStore.getState().role !== null
}

/** Where the PIN pad starts, from what the home last said about its PIN. */
type FirstPin =
  | { readonly kind: 'pad'; readonly mode: 'enter' | 'choose'; readonly problem: PinProblem | null; readonly retryAt: string | null }
  | { readonly kind: 'unknown' }
  | { readonly kind: 'on_panel' }

function firstPin(): FirstPin {
  if (!pinKnown) return { kind: 'pad', mode: 'enter', problem: null, retryAt: null }
  const { pinSet, pinUnknown, pinLocked, pinRetryAt } = usePhonesStore.getState()
  if (pinUnknown) return { kind: 'unknown' }
  if (!pinSet) return onPhone() ? { kind: 'on_panel' } : { kind: 'pad', mode: 'choose', problem: null, retryAt: null }
  if (pinLocked) return { kind: 'pad', mode: 'enter', problem: 'locked', retryAt: pinRetryAt }
  return { kind: 'pad', mode: 'enter', problem: null, retryAt: null }
}

/** Ask the home about its settings PIN (set, unknown, locked), for where the pad starts. */
async function refreshPin(current: PhonesApi): Promise<void> {
  const status = await current.pairingStatus()
  if (status === null || api !== current) return
  pinKnown = true
  const locked = status.pin_retry_at !== undefined
  usePhonesStore.setState((state) => ({
    pinSet: status.pin_set,
    pinUnknown: status.pin_unknown,
    pinLocked: locked,
    // Only this screen's own clock counts down; the home's time only says "locked".
    pinRetryAt: locked ? state.pinRetryAt : null,
  }))
}

function setInvite(invite: InviteFlow | null): void {
  useInvitationsStore.setState({ invite })
}

function setLetIn(letIn: LetInFlow | null): void {
  useInvitationsStore.setState({ letIn })
}

/**
 * A new PIN that was not taken: `pin_wrong` means someone chose one
 * meanwhile, so that one is asked for instead.
 */
function afterChoosing(problem: SetPinProblem, retryAt: string | undefined) {
  if (problem === 'pin_wrong') return { mode: 'enter' as const, problem: null, retryAt: null }
  return {
    mode: 'choose' as const,
    problem: problem === 'failed' ? ('failed' as const) : pinProblem(problem),
    retryAt: problem === 'pin_locked' ? (retryAt ?? null) : null,
  }
}

function pinProblem(refusal: PinRefusal): PinProblem | null {
  switch (refusal) {
    case 'pin_wrong':
      return 'wrong'
    case 'pin_locked':
      return 'locked'
    case 'pin_invalid':
      return 'invalid'
    default:
      return null
  }
}

/** Use `next` as the home for invitations and notices. Returns a function that disconnects it. */
export function connectInvitations(next: PhonesApi): () => void {
  api = next
  const unsubscribe = next.subscribe(onEvent)
  return () => {
    unsubscribe()
    if (api !== next) return
    forgetLetIn()
    pinKnown = false
    api = null
    useInvitationsStore.setState(INITIAL, true)
  }
}

export async function loadInvitations(): Promise<void> {
  if (api === null) return
  invitationsRead += 1
  const read = invitationsRead
  const answer = await api.invitations()
  // Could not ask (keep what is on screen), or a newer read or change came meanwhile.
  if (answer === null || read !== invitationsRead) return
  if (!answer.offered) {
    useInvitationsStore.setState({ offered: false, invitations: [] })
    return
  }
  useInvitationsStore.setState({ offered: true, invitations: answer.invitations })
}

/**
 * The panel's main screen (or an admin's phone) shows what happened: read
 * the notices and the invitations now, and again after every reconnection.
 * Returns a function that stops.
 */
export function watchNotices(): () => void {
  watchers += 1
  void loadNotices()
  void loadInvitations()
  if (api !== null) void refreshPin(api)
  return () => {
    watchers -= 1
  }
}

export async function loadNotices(): Promise<void> {
  if (api === null) return
  noticesRead += 1
  const read = noticesRead
  const notices = await api.notices()
  if (notices !== null && read === noticesRead) useInvitationsStore.setState({ notices })
}

/** "Seen", for this viewer only (the panel, or this admin's phone). No PIN. */
export async function seeNotices(ids: readonly string[]): Promise<void> {
  if (api === null || ids.length === 0) return
  const seen = new Set(ids)
  // A read already on its way says they are unseen: it is dropped.
  noticesRead += 1
  useInvitationsStore.setState((state) => ({
    notices: state.notices?.map((notice) => (seen.has(notice.id) ? { ...notice, seen: true } : notice)) ?? null,
  }))
  // Not marked at the home: read again, so they come back rather than vanish.
  if (!(await api.seeNotices(ids))) await loadNotices()
}

// --- Inviting ---------------------------------------------------------------

/** Open "Invite someone who isn't here". */
export async function openInviteFlow(): Promise<void> {
  const current = api
  if (current === null) {
    setInvite({ step: 'unavailable' })
    return
  }
  const loading: InviteFlow = { step: 'loading' }
  setInvite(loading)
  invitationsRead += 1
  const read = invitationsRead
  const [away, answer] = await Promise.all([current.away(), current.invitations(), refreshPin(current)])
  if (useInvitationsStore.getState().invite !== loading) return
  if (answer !== null && read === invitationsRead) {
    useInvitationsStore.setState(
      answer.offered ? { offered: true, invitations: answer.invitations } : { offered: false, invitations: [] },
    )
  }
  if (answer?.offered !== true || away?.offered !== true) {
    setInvite({ step: 'unavailable' })
  } else if (!away.on) {
    setInvite({ step: 'away_off' })
  } else if (waiting(answer.invitations) >= MAX_OPEN_INVITATIONS) {
    setInvite({ step: 'too_many' })
  } else {
    setInvite({ step: 'who', draft: NEW_DRAFT, failed: false })
  }
}

export function closeInviteFlow(): void {
  setInvite(null)
}

/** From the PIN back to "Who is it for?", with what was typed. */
export function inviteBack(): void {
  const { invite } = useInvitationsStore.getState()
  // Not while the PIN is being checked: the invitation may be made all the same.
  if ((invite?.step === 'pin' && !invite.busy) || invite?.step === 'pin_unknown' || invite?.step === 'pin_on_panel') {
    setInvite({ step: 'who', draft: invite.draft, failed: false })
  }
}

/** "Next" on "Who is it for?": the settings PIN, always (or why it cannot be asked). */
export function chooseInvitee(draft: InviteDraft): void {
  const { invite } = useInvitationsStore.getState()
  if (invite?.step !== 'who' || draft.name.trim() === '') return
  const trimmed = { ...draft, name: draft.name.trim() }
  const first = firstPin()
  if (first.kind === 'unknown') setInvite({ step: 'pin_unknown', draft: trimmed })
  else if (first.kind === 'on_panel') setInvite({ step: 'pin_on_panel', draft: trimmed })
  else setInvite({ step: 'pin', draft: trimmed, mode: first.mode, busy: false, problem: first.problem, retryAt: first.retryAt })
}

function inviteRefused(draft: InviteDraft, result: Exclude<InviteResult, { ok: true }>, mode: 'enter' | 'choose'): InviteFlow {
  const pin = (problem: PinProblem | null, retryAt: string | null = null, nextMode = mode): InviteFlow => ({
    step: 'pin',
    draft,
    mode: nextMode,
    busy: false,
    problem,
    retryAt,
  })
  switch (result.problem) {
    case 'pin_not_set':
      usePhonesStore.setState({ pinSet: false })
      return onPhone() ? { step: 'pin_on_panel', draft } : pin(null, null, 'choose')
    case 'pin_required':
      return pin(null, null, 'enter')
    case 'pin_wrong':
    case 'pin_invalid':
      return pin(pinProblem(result.problem), null, 'enter')
    case 'pin_locked':
      return pin('locked', result.retryAt ?? null, 'enter')
    case 'pin_unknown':
      return { step: 'pin_unknown', draft }
    case 'too_many_invitations':
      return { step: 'too_many' }
    case 'invitations_off':
      useInvitationsStore.setState({ offered: false, invitations: [] })
      return { step: 'unavailable' }
    case 'invitations_unavailable':
    case 'guests_at_home_only':
      return { step: 'unavailable' }
    case 'invalid_name':
    case 'invalid_grant':
      return { step: 'who', draft, failed: true }
    case 'failed':
      return pin('failed', null, 'enter')
  }
}

/** The PIN pad's OK while inviting: the settings PIN (or a new one, typed twice). */
export async function submitInvitePin(pin: string): Promise<void> {
  const current = api
  const { invite } = useInvitationsStore.getState()
  if (current === null || invite?.step !== 'pin' || invite.busy) return
  const busy: InviteFlow = { ...invite, busy: true, problem: null }
  const still = () => useInvitationsStore.getState().invite === busy
  setInvite(busy)
  const { draft } = invite
  if (invite.mode === 'choose') {
    const chosen = await current.setPin({ new: pin })
    if (!still()) return
    if (!chosen.ok) {
      setInvite(
        chosen.problem === 'pin_unknown'
          ? { step: 'pin_unknown', draft }
          : { ...invite, ...afterChoosing(chosen.problem, chosen.retryAt) },
      )
      return
    }
  }
  const result = await current.invite({
    name: draft.name,
    role: draft.role,
    ...(draft.role === 'guest' ? { guest_until: guestUntil(draft.stay, new Date()).toISOString() } : {}),
    pin,
  })
  if (!still()) {
    // Closed meanwhile: made, and shown to nobody. It must not wait a day for someone.
    if (result.ok) void current.cancelInvitation(result.made.invitation.id).then(() => loadInvitations())
    return
  }
  if (result.ok) {
    setInvite({ step: 'send', made: result.made })
    void loadInvitations()
    return
  }
  setInvite(inviteRefused(draft, result, invite.mode))
}

/** "Cancel the invitation": no PIN, it only takes access away. True once it is gone. */
export async function cancelInvitation(invitation: Pick<Invitation, 'id'>): Promise<boolean> {
  if (api === null) return false
  const done = await api.cancelInvitation(invitation.id)
  if (done) {
    // A read already on its way still lists it: dropped.
    invitationsRead += 1
    useInvitationsStore.setState((state) => ({
      invitations: state.invitations.filter((other) => other.id !== invitation.id),
    }))
  }
  void loadInvitations()
  return done
}

// --- Letting the phone that answered in ------------------------------------

/** "Enter the number": the settings PIN first, then the number. */
export function startLetIn(invitation: Answered): void {
  forgetLetIn()
  const first = firstPin()
  if (first.kind === 'unknown') setLetIn({ invitation, step: 'pin_unknown' })
  else if (first.kind === 'on_panel') setLetIn({ invitation, step: 'pin_on_panel' })
  else setLetIn({ invitation, step: 'pin', mode: first.mode, busy: false, problem: first.problem, retryAt: first.retryAt })
}

export function closeLetIn(): void {
  forgetLetIn()
  setLetIn(null)
}

async function sendNumber(flow: LetInFlow, busy: LetInFlow): Promise<void> {
  const current = api
  const pin = letInPin
  const number = letInNumber
  if (current === null || pin === null || number === null) return
  const { invitation } = flow
  const still = () => useInvitationsStore.getState().letIn === busy
  setLetIn(busy)
  const answer: LetInAnswer = await current.letIn(invitation.id, number, pin)
  if (!still()) return
  if (!answer.ok && decidedMeanwhile === invitation.id) {
    // Let in, refused, cancelled or ended from somewhere else while this was on its way.
    forgetLetIn()
    setLetIn({ invitation, step: 'gone' })
    void loadInvitations()
    return
  }
  if (answer.ok) {
    const { result } = answer
    if (result.result === 'wrong_number') {
      // The PIN was right: it is not asked again for the next try.
      letInNumber = null
      setLetIn({ invitation, step: 'number', busy: false, problem: 'wrong' })
      return
    }
    forgetLetIn()
    setLetIn(result.result === 'let_in' ? { invitation, step: 'let_in', phone: result.phone } : { invitation, step: 'not_let_in' })
    void loadInvitations()
    return
  }
  const pinStep = (problem: PinProblem | null, retryAt: string | null = null, mode: 'enter' | 'choose' = 'enter') => {
    letInPin = null
    setLetIn({ invitation, step: 'pin', mode, busy: false, problem, retryAt })
  }
  switch (answer.problem) {
    case 'pin_not_set':
      usePhonesStore.setState({ pinSet: false })
      if (onPhone()) {
        forgetLetIn()
        setLetIn({ invitation, step: 'pin_on_panel' })
      } else {
        pinStep(null, null, 'choose')
      }
      return
    case 'pin_required':
      pinStep(null)
      return
    case 'pin_wrong':
    case 'pin_invalid':
      pinStep(pinProblem(answer.problem))
      return
    case 'pin_locked':
      pinStep('locked', answer.retryAt ?? null)
      return
    case 'pin_unknown':
      forgetLetIn()
      setLetIn({ invitation, step: 'pin_unknown' })
      return
    case 'not_answered':
    case 'invitation_decided':
    case 'invitation_ended':
    case 'unknown_invitation':
      forgetLetIn()
      setLetIn({ invitation, step: 'gone' })
      void loadInvitations()
      return
    case 'number_invalid':
    case 'failed':
      letInNumber = null
      setLetIn({ invitation, step: 'number', busy: false, problem: 'failed' })
  }
}

/** The PIN pad's OK while letting a phone in. */
export async function submitLetInPin(pin: string): Promise<void> {
  const current = api
  const flow = useInvitationsStore.getState().letIn
  if (current === null || flow?.step !== 'pin' || flow.busy) return
  if (flow.mode === 'choose') {
    const busy: LetInFlow = { ...flow, busy: true, problem: null }
    setLetIn(busy)
    const chosen = await current.setPin({ new: pin })
    if (useInvitationsStore.getState().letIn !== busy) return
    if (decidedMeanwhile === flow.invitation.id) {
      forgetLetIn()
      setLetIn({ invitation: flow.invitation, step: 'gone' })
      return
    }
    if (!chosen.ok) {
      setLetIn(
        chosen.problem === 'pin_unknown'
          ? { invitation: flow.invitation, step: 'pin_unknown' }
          : { ...flow, ...afterChoosing(chosen.problem, chosen.retryAt) },
      )
      return
    }
  }
  letInPin = pin
  if (letInNumber !== null) {
    // Typed already, before the PIN was asked again.
    await sendNumber(flow, { invitation: flow.invitation, step: 'number', busy: true, problem: null })
    return
  }
  setLetIn({ invitation: flow.invitation, step: 'number', busy: false, problem: null })
}

/** The number pad's OK: the six digits the invited person read out. */
export async function submitLetInNumber(number: string): Promise<void> {
  const flow = useInvitationsStore.getState().letIn
  if (flow?.step !== 'number' || flow.busy) return
  letInNumber = number
  await sendNumber(flow, { ...flow, busy: true, problem: null })
}

/**
 * "Don't let in": no PIN, it only takes access away. `gone`: decided or
 * ended meanwhile, so there was nobody left to refuse.
 */
export async function refuseInvitation(invitation: Answered): Promise<RefuseResult> {
  if (api === null) return 'failed'
  const result = await api.refuseInvitation(invitation.id)
  const { letIn } = useInvitationsStore.getState()
  if (result !== 'failed' && letIn?.invitation.id === invitation.id) closeLetIn()
  void loadInvitations()
  return result
}

// --- What the home says -------------------------------------------------------

const ENDS_LETTING_IN = new Set(['invitation_let_in', 'invitation_not_let_in', 'invitation_ended', 'invitation_cancelled'])

function onEvent(event: PhonesEvent): void {
  const { offered, notices, letIn } = useInvitationsStore.getState()
  if (event.type === 'resync') {
    // What the home said meanwhile was missed: read again what is on screen.
    if (offered !== null || watchers > 0) void loadInvitations()
    if (notices !== null || watchers > 0) void loadNotices()
    return
  }
  if (event.type !== 'pairing_alert') return
  const { kind, invitation } = event
  const aboutInvitations = kind.startsWith('invitation') || kind === 'invitations_lost'
  if (!aboutInvitations && kind !== 'used_away' && kind !== 'notices_missed') return
  if (aboutInvitations) void loadInvitations()
  if (notices !== null || watchers > 0) void loadNotices()
  if (invitation === undefined) return
  const { name } = invitation

  if (ENDS_LETTING_IN.has(kind) && letIn?.invitation.id === invitation.id && (letIn.step === 'pin' || letIn.step === 'number')) {
    if (letIn.busy) {
      // Its own end (let in, or the third wrong number) is said by the
      // answer itself; if the answer is a failure, this alert is why.
      decidedMeanwhile = invitation.id
      return
    }
    forgetLetIn()
    setLetIn({ invitation: letIn.invitation, step: 'gone' })
    return
  }
  if (kind === 'invitation_answered') {
    // Every admin sees it at once, wherever the screen is.
    toast(i18n.t('phones.letIn.answeredTitle', { name }), {
      id: `invitation-answered:${invitation.id}`,
      description: i18n.t('phones.letIn.answeredBody', { name }),
      action: {
        label: i18n.t('phones.letIn.enterNumber'),
        onClick: () => {
          startLetIn({ id: invitation.id, name })
        },
      },
    })
  } else if (kind === 'invitation_tried_again') {
    toast.warning(i18n.t('phones.notices.triedAgain', { name }), {
      id: `invitation-tried-again:${invitation.id}`,
      description: i18n.t('phones.notices.triedAgainBody', { name }),
    })
  }
}
