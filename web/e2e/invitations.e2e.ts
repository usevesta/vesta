/**
 * End to end: invitations against `vesta-hubd --dev`, through the app's
 * own layers (the REST calls of `src/live/phones.ts`, the WebSocket's
 * alerts, and the stores behind the screens). The simulated home's
 * development route plays the invited phone answering and says the number
 * it shows. Its settings PIN starts cleared, so inviting chooses it first.
 *
 * Every real home keeps invitations off until step 5; only `--dev` (no
 * household behind it) has them on.
 *
 *   pnpm test:e2e    # starts a hub with cargo; skipped against a running hub
 */
import { afterAll, beforeAll, describe, expect, it } from 'vitest'

import { startHub, type RunningHub } from './hub'

import { createDeviceStore } from '@/live/device-store'
import { createLiveClient, requestIdGenerator, type LiveClient } from '@/live/live-client'
import { createLivePhonesApi } from '@/live/phones'
import { WS_PATH } from '@/lib/ws/url'
import type { PhonesApi, PhonesEvent } from '@/phones/api'
import {
  answeredInvitations,
  cancelInvitation,
  chooseInvitee,
  closeInviteFlow,
  connectInvitations,
  loadInvitations,
  NEW_DRAFT,
  openInvitations,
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
import { changeAway, connectPhones, loadPhones, removePhone, submitPromptPin, usePhonesStore } from '@/phones/phones-store'

const NO_WAKE_SIGNALS = { subscribe: () => () => undefined }
const PIN = '2468'
/** A hub this run started: fresh, and its phones may be removed. */
const OWN_HUB = (process.env.VESTA_HUB_URL ?? '') === ''

function waitUntil(check: () => boolean, timeoutMs = 10_000): Promise<void> {
  return new Promise((resolve, reject) => {
    const started = Date.now()
    const poll = () => {
      if (check()) resolve()
      else if (Date.now() - started > timeoutMs) reject(new Error('timed out'))
      else setTimeout(poll, 20)
    }
    poll()
  })
}

let hub: RunningHub | undefined
let client: LiveClient | undefined
let api: PhonesApi | undefined
let disconnect: () => void = () => undefined
let stopWatching: () => void = () => undefined
const heard: PhonesEvent[] = []
/** The first invitation's link, to look for where it must never be. */
let link = ''

function home(): PhonesApi {
  if (api === undefined) throw new Error('not connected')
  return api
}

/** The simulated invited phone answers; returns the number it shows. */
async function answer(id: string): Promise<string> {
  if (hub === undefined) throw new Error('no hub')
  const response = await fetch(`${hub.baseUrl}/api/v1/dev/invitations/${encodeURIComponent(id)}/answer`, { method: 'POST' })
  expect(response.status).toBe(200)
  const body = (await response.json()) as { number: string }
  expect(body.number).toMatch(/^[0-9]{6}$/)
  return body.number
}

/** Another six digits than `number`. */
function wrong(number: string, n: number): string {
  const candidate = String(100000 + n)
  return candidate === number ? String(200000 + n) : candidate
}

const invitationNamed = (name: string) => useInvitationsStore.getState().invitations.find((one) => one.name === name)
const heardAlert = (kind: string, name: string) =>
  heard.some((event) => event.type === 'pairing_alert' && event.kind === kind && event.invitation?.name === name)

beforeAll(async () => {
  if (!OWN_HUB) return
  hub = await startHub()
  const store = createDeviceStore()
  client = createLiveClient({
    url: `${hub.baseUrl.replace(/^http/, 'ws')}${WS_PATH}`,
    wakeSignals: NO_WAKE_SIGNALS,
    store,
    newRequestId: requestIdGenerator('e2e-invitations'),
  })
  client.start()
  await waitUntil(() => store.getState().synced)
  api = createLivePhonesApi(client, { baseUrl: hub.baseUrl })
  const stopPhones = connectPhones(api)
  const stopInvitations = connectInvitations(api)
  disconnect = () => {
    stopInvitations()
    stopPhones()
  }
  api.subscribe((event) => heard.push(event))
  stopWatching = watchNotices()
}, 600_000)

afterAll(async () => {
  stopWatching()
  closeInviteFlow()
  disconnect()
  client?.stop()
  await hub?.stop()
})

describe.skipIf(!OWN_HUB)('invitations in the simulated home, end to end', () => {
  it('invites someone with the settings PIN (chosen first), and the link is only in the answer', async () => {
    await openInviteFlow()
    expect(useInvitationsStore.getState()).toMatchObject({ offered: true, invite: { step: 'who' } })
    chooseInvitee({ ...NEW_DRAFT, name: 'Jordan' })

    // The simulated home has no PIN yet: the pad asks to choose one, then the invitation is made.
    expect(useInvitationsStore.getState().invite).toMatchObject({ step: 'pin', mode: 'choose' })
    await submitInvitePin(PIN)
    const sent = useInvitationsStore.getState().invite
    if (sent?.step !== 'send') throw new Error(`expected "Send", got ${String(sent?.step)}`)
    expect(sent.made.invitation).toMatchObject({ name: 'Jordan', role: 'member', state: { state: 'open' } })
    expect(sent.made.link.startsWith('https://')).toBe(true)
    closeInviteFlow()

    await waitUntil(() => heardAlert('invitation_made', 'Jordan'))
    await loadInvitations()
    await waitUntil(() => openInvitations(useInvitationsStore.getState().invitations).some((one) => one.name === 'Jordan'))
    expect(openInvitations(useInvitationsStore.getState().invitations).map((one) => one.name)).toEqual(['Jordan'])
    const listed = await fetch(`${hub?.baseUrl ?? ''}/api/v1/invitations`).then((response) => response.text())
    expect(listed).not.toContain(sent.made.link)
    link = sent.made.link
  })

  it('lets the phone in after the PIN and the number; a wrong PIN never counts as a wrong number', async () => {
    const jordan = invitationNamed('Jordan')
    if (jordan === undefined) throw new Error('no invitation')
    const number = await answer(jordan.id)
    await waitUntil(() => answeredInvitations(useInvitationsStore.getState().invitations).some((one) => one.id === jordan.id))
    expect(heardAlert('invitation_answered', 'Jordan')).toBe(true)

    startLetIn(jordan)
    await submitLetInPin('0000')
    await submitLetInNumber(number)
    // The PIN is checked first: asked again, the number kept.
    expect(useInvitationsStore.getState().letIn).toMatchObject({ step: 'pin', problem: 'wrong' })
    await submitLetInPin(PIN)
    const done = useInvitationsStore.getState().letIn
    if (done?.step !== 'let_in') throw new Error(`expected let in, got ${String(done?.step)}`)
    expect(done.phone).toMatchObject({ name: 'Jordan', role: 'member', invited_by: { by: 'panel' }, let_in_by: { by: 'panel' } })

    // "Joined from away · invited from the wall panel".
    await waitUntil(() => usePhonesStore.getState().phones.some((phone) => phone.id === done.phone.id))
    expect(usePhonesStore.getState().phones.find((phone) => phone.id === done.phone.id)?.invited_by).toEqual({ by: 'panel' })
  })

  it('says three wrong numbers end it', async () => {
    const made = await home().invite({ name: 'Casey', role: 'member', pin: PIN })
    if (!made.ok) throw new Error(made.problem)
    const number = await answer(made.made.invitation.id)
    startLetIn(made.made.invitation)
    await submitLetInPin(PIN)
    await submitLetInNumber(wrong(number, 1))
    expect(useInvitationsStore.getState().letIn).toMatchObject({ step: 'number', problem: 'wrong' })
    await submitLetInNumber(wrong(number, 2))
    await submitLetInNumber(wrong(number, 3))
    expect(useInvitationsStore.getState().letIn).toMatchObject({ step: 'not_let_in' })
    // The right number is no use any more.
    expect(await home().letIn(made.made.invitation.id, number, PIN)).toEqual({ ok: false, problem: 'invitation_decided' })
  })

  it('keeps the notices with this screen\'s own "Seen"', async () => {
    const kinds = () => (useInvitationsStore.getState().notices ?? []).map((notice) => notice.kind)
    await waitUntil(() => kinds().includes('invitation_let_in') && kinds().includes('invitation_not_let_in'))
    const notices = useInvitationsStore.getState().notices ?? []
    expect(notices.map((notice) => notice.kind)).toEqual(
      expect.arrayContaining(['invitation_made', 'invitation_answered', 'invitation_let_in', 'invitation_not_let_in']),
    )
    expect(notices.find((notice) => notice.kind === 'invitation_made')?.by).toEqual({ by: 'panel' })
    expect(notices.every((notice) => !notice.seen)).toBe(true)

    // The link is never in an alert or a notice.
    expect(link).not.toBe('')
    expect(JSON.stringify(heard)).not.toContain(link)
    expect(JSON.stringify(await home().notices())).not.toContain(link)

    await seeNotices(notices.map((notice) => notice.id))
    const again = await home().notices()
    expect(again?.filter((notice) => notices.some((seen) => seen.id === notice.id)).every((notice) => notice.seen)).toBe(true)
  })

  it('counts only the invitations still waiting toward the 4, then says to cancel one', async () => {
    // Jordan (let in) and Casey (not let in) take no place.
    const ids: string[] = []
    for (const name of ['Ana', 'Ben', 'Cleo', 'Dan']) {
      const made = await home().invite({ name, role: 'guest', guest_until: new Date(Date.now() + 3_600_000).toISOString(), pin: PIN })
      if (!made.ok) throw new Error(`${name}: ${made.problem}`)
      ids.push(made.made.invitation.id)
    }
    expect(await home().invite({ name: 'Eve', role: 'member', pin: PIN })).toMatchObject({ ok: false, problem: 'too_many_invitations' })
    await openInviteFlow()
    expect(useInvitationsStore.getState().invite).toEqual({ step: 'too_many' })
    closeInviteFlow()

    // Cancelling makes room, without the PIN.
    expect(await cancelInvitation({ id: ids[3] ?? '' })).toBe(true)
    await openInviteFlow()
    expect(useInvitationsStore.getState().invite?.step).toBe('who')
    closeInviteFlow()

    // A second phone tries Ana's; Ben's phone is not let in, without the PIN.
    await answer(ids[0] ?? '')
    const second = await fetch(`${hub?.baseUrl ?? ''}/api/v1/dev/invitations/${ids[0] ?? ''}/answer`, { method: 'POST' })
    expect(second.status).toBe(409)
    await waitUntil(() => heardAlert('invitation_tried_again', 'Ana'))
    await answer(ids[1] ?? '')
    expect(await refuseInvitation({ id: ids[1] ?? '', name: 'Ben' })).toBe('done')
    // The newest read wins: wait for it rather than for this one.
    await loadInvitations()
    await waitUntil(() => invitationNamed('Ben')?.state.state === 'not_let_in')
  })

  it('removes a phone and the phones it invited, with the PIN', async () => {
    await loadPhones()
    const sam = usePhonesStore.getState().phones.find((phone) => phone.id === 'phone-sam')
    if (sam === undefined) throw new Error("no Sam's phone")
    expect(usePhonesStore.getState().phones.find((phone) => phone.id === 'phone-robin')?.invited_by).toEqual({
      by: 'phone',
      id: 'phone-sam',
    })
    expect(await removePhone(sam, true)).toBe('asking')
    await submitPromptPin(PIN)
    await waitUntil(() => !usePhonesStore.getState().phones.some((phone) => phone.id === 'phone-robin'))
    expect(usePhonesStore.getState().phones.some((phone) => phone.id === 'phone-sam')).toBe(false)
  })

  it('cancels every invitation when Use it away from home is switched off, and then says how to turn it on', async () => {
    expect(await changeAway({ on: false })).toBe('asking')
    await submitPromptPin(PIN)
    await waitUntil(() => heardAlert('invitation_cancelled', 'Cleo'))
    const cancelled = heard.find(
      (event) => event.type === 'pairing_alert' && event.kind === 'invitation_cancelled' && event.invitation?.name === 'Cleo',
    )
    expect(cancelled?.type === 'pairing_alert' ? cancelled.invitation?.reason : undefined).toBe('away_off')
    await openInviteFlow()
    expect(useInvitationsStore.getState().invite).toEqual({ step: 'away_off' })
    closeInviteFlow()
  })
})
