import { afterEach, describe, expect, it, vi } from 'vitest'

/** What the screen says in passing (sonner's toasts), as translation keys. */
const toasts = vi.hoisted(() => {
  const said: string[] = []
  const say = (message: string) => {
    said.push(message)
  }
  return { said, toast: Object.assign(say, { success: say, error: say, warning: say }) }
})
vi.mock('sonner', () => ({ toast: toasts.toast }))
vi.mock('i18next', () => ({ default: { t: (key: string) => key } }))

import type { Invitation, InvitationMade, LetInResult, Notice, PairingStatus, Phone, UseAway } from '@/api/generated'
import { setViewerRole } from '@/app/viewer'
import type { InvitationsAnswer, InviteResult, LetInAnswer, PhonesApi, PhonesEvent } from '@/phones/api'
import {
  cancelInvitation,
  chooseInvitee,
  closeInviteFlow,
  closeLetIn,
  connectInvitations,
  inviteBack,
  loadInvitations,
  loadNotices,
  NEW_DRAFT,
  openInviteFlow,
  refuseInvitation,
  seeNotices,
  startLetIn,
  submitInvitePin,
  submitLetInNumber,
  submitLetInPin,
  useInvitationsStore,
  watchNotices,
} from '@/phones/invitations-store'
import { invitedThrough } from '@/phones/logic'
import { usePhonesStore } from '@/phones/phones-store'

const AWAY_ON: UseAway = { offered: true, on: true, doors_only_at_home: false }

function invitation(id: string, name: string, state: Invitation['state'] = { state: 'open' }): Invitation {
  return {
    id,
    name,
    role: 'member',
    by: { by: 'panel' },
    made_at: '2026-01-10T12:00:00Z',
    ends_at: '2026-01-11T12:00:00Z',
    state,
  }
}

const MADE: InvitationMade = { invitation: invitation('inv-1', 'Sam'), link: 'https://example.com/p#secret' }
const JOINED: Phone = { id: 'p9', name: 'Sam', role: 'member', added_at: '2026-01-10T13:00:00Z', connected: false }

/** A home whose answers the test decides, with a way to send its messages. */
function scripted(overrides: Partial<PhonesApi> = {}) {
  let listener: ((event: PhonesEvent) => void) | null = null
  const fail = { ok: false as const, problem: 'failed' as const }
  const api: PhonesApi = {
    list: vi.fn(() => Promise.resolve([])),
    rename: vi.fn(() => Promise.resolve(fail)),
    remove: vi.fn(() => Promise.resolve({ ok: true as const })),
    pairingStatus: vi.fn(() => Promise.resolve(null)),
    openPairing: vi.fn(() => Promise.resolve(fail)),
    closePairing: vi.fn(() => Promise.resolve()),
    setPin: vi.fn(() => Promise.resolve({ ok: true as const })),
    away: vi.fn(() => Promise.resolve<UseAway | null>(AWAY_ON)),
    changeAway: vi.fn(() => Promise.resolve(fail)),
    invitations: vi.fn(() => Promise.resolve<InvitationsAnswer | null>({ offered: true, invitations: [] })),
    invite: vi.fn(() => Promise.resolve<InviteResult>({ ok: true, made: MADE })),
    cancelInvitation: vi.fn(() => Promise.resolve(true)),
    letIn: vi.fn(() => Promise.resolve<LetInAnswer>(fail)),
    refuseInvitation: vi.fn(() => Promise.resolve('done' as const)),
    notices: vi.fn(() => Promise.resolve<Notice[] | null>([])),
    seeNotices: vi.fn(() => Promise.resolve(true)),
    subscribe: (next) => {
      listener = next
      return () => {
        listener = null
      }
    },
    ...overrides,
  }
  return { api, send: (event: PhonesEvent) => listener?.(event) }
}

const invite = () => useInvitationsStore.getState().invite
const letIn = () => useInvitationsStore.getState().letIn
const answers = (...results: LetInAnswer[]) => {
  const queue = [...results]
  return vi.fn(() => Promise.resolve(queue.shift() ?? { ok: false as const, problem: 'failed' as const }))
}
const ok = (result: LetInResult): LetInAnswer => ({ ok: true, result })

let disconnect: () => void = () => undefined

afterEach(() => {
  disconnect()
  toasts.said.length = 0
  setViewerRole(null)
  usePhonesStore.setState({ pinSet: false, pinUnknown: false, pinLocked: false, pinRetryAt: null })
})

const status = (over: Partial<PairingStatus> = {}): PairingStatus => ({ available: true, pin_set: true, pin_unknown: false, ...over })

describe('inviting someone who is not here', () => {
  it('asks who, then the PIN, then offers to send it, with the guest\'s end worked out when it is made', async () => {
    const home = scripted()
    disconnect = connectInvitations(home.api)
    await openInviteFlow()
    expect(invite()).toEqual({ step: 'who', draft: NEW_DRAFT, failed: false })

    // A name is needed.
    chooseInvitee({ ...NEW_DRAFT, name: '   ' })
    expect(invite()?.step).toBe('who')

    chooseInvitee({ name: ' Sam ', role: 'guest', stay: 'week' })
    expect(invite()).toMatchObject({ step: 'pin', mode: 'enter', draft: { name: 'Sam', role: 'guest' } })
    // Back keeps what was typed.
    inviteBack()
    expect(invite()).toEqual({ step: 'who', draft: { name: 'Sam', role: 'guest', stay: 'week' }, failed: false })
    chooseInvitee({ name: 'Sam', role: 'guest', stay: 'week' })

    await submitInvitePin('2468')
    expect(invite()).toEqual({ step: 'send', made: MADE })
    expect(home.api.invite).toHaveBeenCalledWith(
      expect.objectContaining({ name: 'Sam', role: 'guest', pin: '2468', guest_until: expect.any(String) as string }),
    )
  })

  it('never asks for a guest\'s end for someone who lives here', async () => {
    const home = scripted()
    disconnect = connectInvitations(home.api)
    await openInviteFlow()
    chooseInvitee({ name: 'Sam', role: 'member', stay: 'tonight' })
    await submitInvitePin('2468')
    expect(home.api.invite).toHaveBeenCalledWith({ name: 'Sam', role: 'member', pin: '2468' })
  })

  it('says how to turn on Use it away from home when it is off, and that it cannot be done when not offered', async () => {
    disconnect = connectInvitations(scripted({ away: () => Promise.resolve({ ...AWAY_ON, on: false }) }).api)
    await openInviteFlow()
    expect(invite()).toEqual({ step: 'away_off' })
    disconnect()

    disconnect = connectInvitations(scripted({ away: () => Promise.resolve({ ...AWAY_ON, offered: false, on: false }) }).api)
    await openInviteFlow()
    expect(invite()).toEqual({ step: 'unavailable' })
    disconnect()

    // A home that does not offer invitations (every real home until step 5).
    disconnect = connectInvitations(scripted({ invitations: () => Promise.resolve({ offered: false }) }).api)
    await openInviteFlow()
    expect(invite()).toEqual({ step: 'unavailable' })
    expect(useInvitationsStore.getState().offered).toBe(false)
  })

  it('says 4 are open before anything is typed, counting only those still waiting', async () => {
    const four = ['a', 'b', 'c'].map((id) => invitation(id, id))
    const waiting = [...four, invitation('d', 'd', { state: 'answered', at: '2026-01-10T12:30:00Z' })]
    disconnect = connectInvitations(scripted({ invitations: () => Promise.resolve({ offered: true, invitations: waiting }) }).api)
    await openInviteFlow()
    expect(invite()).toEqual({ step: 'too_many' })
    disconnect()

    // One let in no longer counts.
    const decided = [...four, invitation('d', 'd', { state: 'let_in', phone_id: 'p1' })]
    disconnect = connectInvitations(scripted({ invitations: () => Promise.resolve({ offered: true, invitations: decided }) }).api)
    await openInviteFlow()
    expect(invite()?.step).toBe('who')
  })

  it('keeps the PIN pad for a wrong PIN, and chooses one first where none was chosen', async () => {
    const results: InviteResult[] = [
      { ok: false, problem: 'pin_wrong' },
      { ok: false, problem: 'pin_locked', retryAt: '2026-01-10T12:05:00Z' },
      { ok: false, problem: 'pin_not_set' },
      { ok: true, made: MADE },
    ]
    const home = scripted({ invite: vi.fn(() => Promise.resolve<InviteResult>(results.shift() ?? { ok: false, problem: 'failed' })) })
    disconnect = connectInvitations(home.api)
    await openInviteFlow()
    chooseInvitee({ ...NEW_DRAFT, name: 'Sam' })

    await submitInvitePin('1111')
    expect(invite()).toMatchObject({ step: 'pin', mode: 'enter', problem: 'wrong', busy: false })
    await submitInvitePin('1111')
    expect(invite()).toMatchObject({ step: 'pin', problem: 'locked', retryAt: '2026-01-10T12:05:00Z' })
    await submitInvitePin('2468')
    expect(invite()).toMatchObject({ step: 'pin', mode: 'choose', problem: null })
    await submitInvitePin('2468')
    expect(home.api.setPin).toHaveBeenCalledWith({ new: '2468' })
    expect(invite()).toEqual({ step: 'send', made: MADE })
  })

  it('turns every refusal into something the screen can say', async () => {
    const cases: [InviteResult, string][] = [
      [{ ok: false, problem: 'too_many_invitations' }, 'too_many'],
      [{ ok: false, problem: 'invitations_unavailable' }, 'unavailable'],
      [{ ok: false, problem: 'invitations_off' }, 'unavailable'],
      [{ ok: false, problem: 'pin_unknown' }, 'pin_unknown'],
      [{ ok: false, problem: 'invalid_name' }, 'who'],
      [{ ok: false, problem: 'failed' }, 'pin'],
    ]
    for (const [result, step] of cases) {
      disconnect = connectInvitations(scripted({ invite: () => Promise.resolve(result) }).api)
      await openInviteFlow()
      chooseInvitee({ ...NEW_DRAFT, name: 'Sam' })
      await submitInvitePin('2468')
      expect(invite()?.step, result.ok ? 'ok' : result.problem).toBe(step)
      disconnect()
    }
  })

  it('cancels an invitation made after the screen was left, and keeps Back away while the PIN is checked', async () => {
    let made: (result: InviteResult) => void = () => undefined
    const home = scripted({
      invite: vi.fn(
        () =>
          new Promise<InviteResult>((resolve) => {
            made = resolve
          }),
      ),
    })
    disconnect = connectInvitations(home.api)
    await openInviteFlow()
    chooseInvitee({ ...NEW_DRAFT, name: 'Sam' })
    const asking = submitInvitePin('2468')
    inviteBack()
    expect(invite()).toMatchObject({ step: 'pin', busy: true })

    closeInviteFlow()
    made({ ok: true, made: MADE })
    await asking
    // Shown to nobody: it must not wait a day for someone.
    await vi.waitFor(() => {
      expect(home.api.cancelInvitation).toHaveBeenCalledWith('inv-1')
    })
    expect(invite()).toBeNull()
  })

  it('cancels an invitation without the PIN', async () => {
    const home = scripted({
      invitations: vi.fn(() => Promise.resolve({ offered: true as const, invitations: [invitation('inv-1', 'Sam')] })),
    })
    disconnect = connectInvitations(home.api)
    await loadInvitations()
    expect(await cancelInvitation({ id: 'inv-1' })).toBe(true)
    expect(home.api.cancelInvitation).toHaveBeenCalledWith('inv-1')
  })
})

describe('the settings PIN, as the home last said', () => {
  async function inviteWith(pairing: PairingStatus) {
    disconnect = connectInvitations(scripted({ pairingStatus: () => Promise.resolve(pairing) }).api)
    await openInviteFlow()
    chooseInvitee({ ...NEW_DRAFT, name: 'Sam' })
    const flow = invite()
    disconnect()
    return flow
  }

  it('starts the pad where the home is: a PIN to choose, unknown, locked, or there', async () => {
    expect(await inviteWith(status({ pin_set: false }))).toMatchObject({ step: 'pin', mode: 'choose' })
    expect(await inviteWith(status({ pin_unknown: true }))).toMatchObject({ step: 'pin_unknown' })
    expect(await inviteWith(status({ pin_retry_at: '2026-01-10T12:05:00Z' }))).toMatchObject({ step: 'pin', problem: 'locked' })
    expect(await inviteWith(status())).toMatchObject({ step: 'pin', mode: 'enter', problem: null })
  })

  it('sends an admin\'s phone to the wall panel when no PIN was chosen, as a phone cannot choose one', async () => {
    setViewerRole('admin')
    expect(await inviteWith(status({ pin_set: false }))).toMatchObject({ step: 'pin_on_panel' })

    // The same when only the home's refusal says so.
    disconnect = connectInvitations(scripted({ letIn: answers({ ok: false, problem: 'pin_not_set' }) }).api)
    startLetIn({ id: 'inv-1', name: 'Sam' })
    await submitLetInPin('2468')
    await submitLetInNumber('481273')
    expect(letIn()).toMatchObject({ step: 'pin_on_panel' })
  })
})

describe('letting in the phone that answered', () => {
  const SAM = { id: 'inv-1', name: 'Sam' }

  it('asks the PIN, then the number, and says a wrong number without asking the PIN again', async () => {
    const letInCall = answers(ok({ result: 'wrong_number', tries_left: 2 }), ok({ result: 'let_in', phone: JOINED }))
    disconnect = connectInvitations(scripted({ letIn: letInCall }).api)
    startLetIn(SAM)
    expect(letIn()).toMatchObject({ step: 'pin', mode: 'enter', invitation: SAM })

    // Nothing goes to the home before the number.
    await submitLetInPin('2468')
    expect(letInCall).not.toHaveBeenCalled()
    expect(letIn()).toMatchObject({ step: 'number', problem: null })

    await submitLetInNumber('111111')
    expect(letInCall).toHaveBeenLastCalledWith('inv-1', '111111', '2468')
    expect(letIn()).toMatchObject({ step: 'number', problem: 'wrong', busy: false })

    await submitLetInNumber('481273')
    expect(letInCall).toHaveBeenLastCalledWith('inv-1', '481273', '2468')
    expect(letIn()).toEqual({ invitation: SAM, step: 'let_in', phone: JOINED })
  })

  it('asks the PIN again after a wrong one, and sends the number already typed', async () => {
    const letInCall = answers({ ok: false, problem: 'pin_wrong' }, ok({ result: 'let_in', phone: JOINED }))
    disconnect = connectInvitations(scripted({ letIn: letInCall }).api)
    startLetIn(SAM)
    await submitLetInPin('1111')
    await submitLetInNumber('481273')
    expect(letIn()).toMatchObject({ step: 'pin', problem: 'wrong' })

    await submitLetInPin('2468')
    expect(letInCall).toHaveBeenLastCalledWith('inv-1', '481273', '2468')
    expect(letIn()?.step).toBe('let_in')
  })

  it('never sends a number or a PIN typed before the screen was closed', async () => {
    const letInCall = answers({ ok: false, problem: 'pin_wrong' })
    disconnect = connectInvitations(scripted({ letIn: letInCall }).api)
    startLetIn(SAM)
    await submitLetInPin('1111')
    await submitLetInNumber('481273')
    expect(letIn()).toMatchObject({ step: 'pin', problem: 'wrong' })
    closeLetIn()

    startLetIn(SAM)
    await submitLetInPin('2468')
    // The number is asked for again, not sent from before.
    expect(letIn()).toMatchObject({ step: 'number', problem: null })
    expect(letInCall).toHaveBeenCalledTimes(1)
  })

  it('says its own let-in even when the alert arrives first, and "no longer waiting" when another screen decided', async () => {
    let home = scripted()
    home = scripted({
      letIn: vi.fn(() => {
        home.send({ type: 'pairing_alert', kind: 'invitation_let_in', invitation: SAM })
        return Promise.resolve(ok({ result: 'let_in', phone: JOINED }))
      }),
    })
    disconnect = connectInvitations(home.api)
    startLetIn(SAM)
    await submitLetInPin('2468')
    await submitLetInNumber('481273')
    expect(letIn()).toMatchObject({ step: 'let_in' })
    disconnect()

    // Decided elsewhere while this screen's request was on its way, which then failed.
    let other = scripted()
    other = scripted({
      letIn: vi.fn(() => {
        other.send({ type: 'pairing_alert', kind: 'invitation_not_let_in', invitation: { ...SAM, reason: 'refused' } })
        return Promise.resolve<LetInAnswer>({ ok: false, problem: 'failed' })
      }),
    })
    disconnect = connectInvitations(other.api)
    startLetIn(SAM)
    await submitLetInPin('2468')
    await submitLetInNumber('481273')
    expect(letIn()).toEqual({ invitation: SAM, step: 'gone' })
  })

  it('says the phone was not let in after the third wrong number', async () => {
    const letInCall = answers(
      ok({ result: 'wrong_number', tries_left: 2 }),
      ok({ result: 'wrong_number', tries_left: 1 }),
      ok({ result: 'not_let_in' }),
    )
    disconnect = connectInvitations(scripted({ letIn: letInCall }).api)
    startLetIn(SAM)
    await submitLetInPin('2468')
    for (const number of ['000001', '000002', '000003']) await submitLetInNumber(number)
    expect(letIn()).toEqual({ invitation: SAM, step: 'not_let_in' })
  })

  it('says the invitation is no longer waiting when it was decided or ended meanwhile', async () => {
    for (const problem of ['invitation_decided', 'invitation_ended', 'not_answered', 'unknown_invitation'] as const) {
      disconnect = connectInvitations(scripted({ letIn: answers({ ok: false, problem }) }).api)
      startLetIn(SAM)
      await submitLetInPin('2468')
      await submitLetInNumber('481273')
      expect(letIn(), problem).toEqual({ invitation: SAM, step: 'gone' })
      disconnect()
    }
  })

  it('goes away when another screen decides while this one asks', async () => {
    const home = scripted()
    disconnect = connectInvitations(home.api)
    startLetIn(SAM)
    await submitLetInPin('2468')
    home.send({ type: 'pairing_alert', kind: 'invitation_not_let_in', invitation: { ...SAM, reason: 'refused' } })
    expect(letIn()).toEqual({ invitation: SAM, step: 'gone' })
    // An alert about another invitation changes nothing.
    closeLetIn()
    startLetIn(SAM)
    home.send({ type: 'pairing_alert', kind: 'invitation_let_in', invitation: { id: 'other', name: 'Alex' } })
    expect(letIn()?.step).toBe('pin')
  })

  it('refuses without the PIN, and says when there was nobody left to refuse', async () => {
    const home = scripted()
    disconnect = connectInvitations(home.api)
    startLetIn(SAM)
    expect(await refuseInvitation(SAM)).toBe('done')
    expect(home.api.refuseInvitation).toHaveBeenCalledWith('inv-1')
    expect(letIn()).toBeNull()
    disconnect()

    disconnect = connectInvitations(scripted({ refuseInvitation: () => Promise.resolve('gone' as const) }).api)
    expect(await refuseInvitation(SAM)).toBe('gone')
  })

  it('announces a phone answering, with a way to enter the number', () => {
    const home = scripted()
    disconnect = connectInvitations(home.api)
    home.send({ type: 'pairing_alert', kind: 'invitation_answered', invitation: SAM })
    home.send({ type: 'pairing_alert', kind: 'invitation_tried_again', invitation: SAM })
    expect(toasts.said).toEqual(['phones.letIn.answeredTitle', 'phones.notices.triedAgain'])
    expect(home.api.invitations).toHaveBeenCalledTimes(2)
  })
})

describe('notices', () => {
  const NOTICE: Notice = { id: 'n1', kind: 'invitation_made', at: '2026-01-10T12:00:00Z', invitation: { id: 'i', name: 'Sam' }, seen: false }

  it('marks them seen for this screen at once, and reads them again if the home did not', async () => {
    const seen = vi.fn(() => Promise.resolve(false))
    const notices = vi.fn(() => Promise.resolve([NOTICE]))
    disconnect = connectInvitations(scripted({ notices, seeNotices: seen }).api)
    const stop = watchNotices()
    await vi.waitFor(() => {
      expect(useInvitationsStore.getState().notices).toEqual([NOTICE])
    })
    await seeNotices(['n1'])
    expect(seen).toHaveBeenCalledWith(['n1'])
    // Not marked at the home: they come back rather than vanish.
    expect(notices).toHaveBeenCalledTimes(2)
    expect(useInvitationsStore.getState().notices).toEqual([NOTICE])
    stop()
  })

  it('never lets an older read bring back a notice marked seen', async () => {
    let reply: (notices: Notice[]) => void = () => undefined
    const notices = vi.fn(
      () =>
        new Promise<Notice[] | null>((resolve) => {
          reply = resolve
        }),
    )
    disconnect = connectInvitations(scripted({ notices }).api)
    useInvitationsStore.setState({ notices: [NOTICE] })
    const reading = loadNotices()
    await seeNotices(['n1'])
    reply([NOTICE])
    await reading
    expect(useInvitationsStore.getState().notices).toEqual([{ ...NOTICE, seen: true }])
  })

  it('reads them again after a reconnection while the banner is on screen', async () => {
    const home = scripted()
    disconnect = connectInvitations(home.api)
    const stop = watchNotices()
    home.send({ type: 'resync' })
    await vi.waitFor(() => {
      expect(home.api.notices).toHaveBeenCalledTimes(2)
    })
    stop()
  })
})

describe('invited through a phone', () => {
  it('counts the phones a phone invited or let in, never itself', () => {
    const sam: Phone = { id: 'sam', name: "Sam's phone", role: 'admin', added_at: '2026-01-01T00:00:00Z', connected: true }
    const invited: Phone = { ...JOINED, id: 'a', invited_by: { by: 'phone', id: 'sam' } }
    const letInOnly: Phone = { ...JOINED, id: 'b', invited_by: { by: 'panel' }, let_in_by: { by: 'phone', id: 'sam' } }
    const other: Phone = { ...JOINED, id: 'c', invited_by: { by: 'phone', id: 'someone' } }
    expect(invitedThrough(sam, [sam, invited, letInOnly, other]).map((phone) => phone.id)).toEqual(['a', 'b'])
  })
})
