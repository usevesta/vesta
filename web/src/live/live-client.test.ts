import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import type { CommandRequest, EndpointEvent } from '@/api/generated'
import type { ConfirmOutcome } from '@/api/generated/phone-shell'
import { commandErrorKey } from '@/live/command-errors'
import { createDeviceStore, selectEndpointView } from '@/live/device-store'
import {
  COMMAND_TIMEOUT_MS,
  createLiveClient,
  requestIdGenerator,
  SLOW_COMMAND_TIMEOUT_MS,
  type CommandFailure,
  type LiveClientOptions,
} from '@/live/live-client'
import { FakeSockets, NO_WAKE_SIGNALS, sampleSnapshot } from '@/live/test-fixtures'

const FAN_LIGHT = 'living_room_fan/light'

function setup(extra: Pick<LiveClientOptions, 'confirmWithPhone'> = {}) {
  const sockets = new FakeSockets()
  const store = createDeviceStore()
  const failures: CommandFailure[] = []
  const client = createLiveClient({
    url: 'ws://localhost/api/v1/ws',
    createSocket: sockets.factory,
    wakeSignals: NO_WAKE_SIGNALS,
    store,
    newRequestId: requestIdGenerator('test'),
    onCommandFailed: (failure) => failures.push(failure),
    ...extra,
  })
  client.start()
  sockets.open()
  sockets.receive({ type: 'snapshot', ...sampleSnapshot() })
  const view = () => selectEndpointView(store.getState(), FAN_LIGHT)
  return { sockets, store, failures, client, view }
}

beforeEach(() => {
  vi.useFakeTimers()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('live client', () => {
  it('waits for a fresh snapshot after every (re)connect', () => {
    const { sockets, store } = setup()
    expect(store.getState().synced).toBe(true)
    sockets.drop()
    expect(store.getState().synced).toBe(false)
    vi.advanceTimersByTime(1_000)
    sockets.open()
    expect(store.getState().synced).toBe(false)
    sockets.receive({ type: 'snapshot', ...sampleSnapshot() })
    expect(store.getState().synced).toBe(true)
  })

  it('sends typed commands with unique request ids', () => {
    const { sockets, client } = setup()
    void client.sendCommand(FAN_LIGHT, { capability: 'on_off', action: 'on' })
    void client.sendCommand('front_door_strike/main', { capability: 'trigger', action: 'fire' }, { confirmed: true })
    expect(sockets.sent).toEqual([
      {
        type: 'command',
        request_id: 'c-test-1',
        target: FAN_LIGHT,
        command: { capability: 'on_off', action: 'on' },
        confirmed: false,
      },
      {
        type: 'command',
        request_id: 'c-test-2',
        target: 'front_door_strike/main',
        command: { capability: 'trigger', action: 'fire' },
        confirmed: true,
      },
    ])
  })

  it('shows the change at once and resolves when the device confirms', async () => {
    const { sockets, client, view, failures } = setup()
    const outcome = client.sendCommand(FAN_LIGHT, { capability: 'on_off', action: 'on' })
    expect(view()).toMatchObject({ pending: true, endpoint: { capabilities: { on_off: { state: { on: true } } } } })

    // Results may come before or after the state they cause.
    sockets.receive({ type: 'command_result', request_id: 'c-test-1', ok: true })
    await expect(outcome).resolves.toEqual({ ok: true })
    expect(view()?.pending).toBe(true)
    sockets.receive({ type: 'state', target: FAN_LIGHT, capability: 'on_off', state: { on: true } })
    expect(view()).toMatchObject({ pending: false, endpoint: { capabilities: { on_off: { state: { on: true } } } } })

    vi.advanceTimersByTime(COMMAND_TIMEOUT_MS * 2)
    expect(failures).toEqual([])
  })

  it('reverts and reports the reason when the home says no', async () => {
    const { sockets, client, view, failures } = setup()
    const outcome = client.sendCommand(FAN_LIGHT, { capability: 'on_off', action: 'on' }, { label: 'Fan Light' })
    sockets.receive({ type: 'command_result', request_id: 'c-test-1', ok: false, error: { code: 'offline' } })
    await expect(outcome).resolves.toMatchObject({ ok: false, reason: 'offline', label: 'Fan Light' })
    expect(view()).toMatchObject({ pending: false, endpoint: { capabilities: { on_off: { state: { on: false } } } } })
    expect(failures.map(commandErrorKey)).toEqual(['commandError.offline'])
  })

  it('says why a door stayed shut from away', () => {
    const away = { reason: 'rejected', command: { capability: 'cover', action: 'open' } } as const
    expect(commandErrorKey({ ...away, rejectReason: 'at_home_only' })).toBe('commandError.atHomeOnly')
    expect(commandErrorKey({ ...away, rejectReason: 'phone_prompt_required' })).toBe('commandError.phonePromptRequired')
    expect(commandErrorKey({ ...away, rejectReason: 'not_allowed' })).toBe('commandError.notAllowed')
  })

  it('says why the phone itself sent nothing: not tied yet, or its faces or fingerprints changed', () => {
    const phone = { reason: 'not_confirmed', command: { capability: 'cover', action: 'open' } } as const
    expect(commandErrorKey({ ...phone, phoneRefusal: 'not_tied' })).toBe('commandError.phoneNotTied')
    expect(commandErrorKey({ ...phone, phoneRefusal: 'changed' })).toBe('commandError.phoneChanged')
    expect(commandErrorKey({ ...phone, phoneRefusal: 'not_allowed' })).toBe('commandError.notAllowed')
  })

  it('passes the reason for rejected commands', async () => {
    const { sockets, client } = setup()
    const outcome = client.sendCommand('garage_door/main', { capability: 'cover', action: 'open' })
    sockets.receive({
      type: 'command_result',
      request_id: 'c-test-1',
      ok: false,
      error: { code: 'rejected', reason: 'confirmation_required' },
    })
    await expect(outcome).resolves.toMatchObject({ ok: false, reason: 'rejected', rejectReason: 'confirmation_required' })
  })

  it('reverts after 5 s without an answer', async () => {
    const { client, view, failures } = setup()
    const outcome = client.sendCommand(FAN_LIGHT, { capability: 'on_off', action: 'on' })
    vi.advanceTimersByTime(COMMAND_TIMEOUT_MS - 1)
    expect(view()?.pending).toBe(true)
    vi.advanceTimersByTime(1)
    await expect(outcome).resolves.toMatchObject({ ok: false, reason: 'no_response' })
    expect(view()).toMatchObject({ pending: false, endpoint: { capabilities: { on_off: { state: { on: false } } } } })
    expect(failures.map(commandErrorKey)).toEqual(['widget.commandFailed'])
  })

  it('gives saving charging hours longer, and says what to check when it fails', async () => {
    const { client, failures } = setup()
    const save = client.sendCommand('car_charger/charger', {
      capability: 'ev_charger',
      action: 'set_charging_schedule',
      enabled: true,
      windows: [{ start: '22:00', end: '06:00', days: ['saturday'] }],
    })
    vi.advanceTimersByTime(COMMAND_TIMEOUT_MS)
    expect(failures).toEqual([])
    vi.advanceTimersByTime(SLOW_COMMAND_TIMEOUT_MS - COMMAND_TIMEOUT_MS)
    await expect(save).resolves.toMatchObject({ ok: false, reason: 'no_response' })
    expect(failures.map(commandErrorKey)).toEqual(['ev.hours.saveFailed'])
    // Other reasons keep their own message.
    expect(commandErrorKey({ reason: 'offline', command: { capability: 'ev_charger', action: 'pause' } })).toBe(
      'commandError.offline',
    )
  })

  it('reads a charger’s hours quietly: longer, no message, done when the home answers', async () => {
    const { sockets, client, failures, store } = setup()
    const refresh = { capability: 'ev_charger', action: 'refresh_charging_schedule' } as const
    const read = client.sendCommand('car_charger/charger', refresh, { quiet: true })
    vi.advanceTimersByTime(COMMAND_TIMEOUT_MS)
    // The home has not answered yet: still waiting, nothing said.
    expect(failures).toEqual([])
    sockets.receive({ type: 'command_result', request_id: 'c-test-1', ok: true })
    await expect(read).resolves.toEqual({ ok: true })
    // Nothing to confirm on the charger itself.
    expect(store.getState().pending).toEqual({})

    const failed = client.sendCommand('car_charger/charger', refresh, { quiet: true })
    sockets.receive({ type: 'command_result', request_id: 'c-test-2', ok: false, error: { code: 'device' } })
    await expect(failed).resolves.toMatchObject({ ok: false, reason: 'device' })
    const lost = client.sendCommand('car_charger/charger', refresh, { quiet: true })
    vi.advanceTimersByTime(SLOW_COMMAND_TIMEOUT_MS)
    await expect(lost).resolves.toMatchObject({ ok: false, reason: 'no_response' })
    // The editor says it itself; no message from the app.
    expect(failures).toEqual([])
  })

  it('counts a visible change as success even if the answer got lost', async () => {
    const { sockets, client, failures } = setup()
    const outcome = client.sendCommand(FAN_LIGHT, { capability: 'on_off', action: 'on' })
    sockets.drop()
    vi.advanceTimersByTime(600)
    sockets.open()
    const snapshot = sampleSnapshot()
    const light = snapshot.devices[1]?.endpoints[1]
    if (light?.capabilities.on_off === undefined) throw new Error('fixture changed')
    light.capabilities.on_off.state = { on: true }
    sockets.receive({ type: 'snapshot', ...snapshot })
    vi.advanceTimersByTime(COMMAND_TIMEOUT_MS)
    await expect(outcome).resolves.toEqual({ ok: true })
    expect(failures).toEqual([])
  })

  it('refuses to send while disconnected', async () => {
    const { sockets, client, failures, view } = setup()
    sockets.drop()
    await expect(client.sendCommand(FAN_LIGHT, { capability: 'on_off', action: 'on' })).resolves.toMatchObject({
      ok: false,
      reason: 'not_connected',
    })
    expect(view()?.pending).toBe(false)
    expect(failures.map(commandErrorKey)).toEqual(['commandError.notConnected'])
  })

  it('delivers events and ignores garbage', () => {
    const { sockets, client, store } = setup()
    const events: EndpointEvent[] = []
    client.onEvent((event) => events.push(event))
    const before = store.getState()
    sockets.receive({ type: 'mystery' })
    sockets.receive({ type: 'state', target: FAN_LIGHT, capability: 'on_off' })
    expect(store.getState()).toBe(before)
    sockets.receive({ type: 'event', target: 'front_doorbell/main', event: 'doorbell.pressed', at: '2026-01-01T12:00:00Z' })
    expect(events).toEqual([
      { type: 'event', target: 'front_doorbell/main', event: 'doorbell.pressed', at: '2026-01-01T12:00:00Z' },
    ])
  })
})

describe('the phone’s own check before a sensitive command', () => {
  const GARAGE = 'garage_door/main'
  const OPEN = { capability: 'cover', action: 'open' } as const

  /** A phone whose check answers `answer` (or never, until `answer` is called). */
  function phoneAnswering(answer?: ConfirmOutcome) {
    const asked: { request: CommandRequest; label: string | undefined }[] = []
    let settle: (outcome: ConfirmOutcome) => void = () => undefined
    const confirmWithPhone = (request: CommandRequest, label: string | undefined) => {
      asked.push({ request, label })
      return answer === undefined
        ? new Promise<ConfirmOutcome>((resolve) => {
            settle = resolve
          })
        : Promise.resolve(answer)
    }
    return {
      asked,
      confirmWithPhone,
      answer: (outcome: ConfirmOutcome) => {
        settle(outcome)
      },
    }
  }

  it('lets the app send it once the phone confirmed: nothing on the WebSocket', async () => {
    const phone = phoneAnswering({ outcome: 'sent', result: { request_id: 'c-test-1', ok: true } })
    const { sockets, client, failures } = setup({ confirmWithPhone: phone.confirmWithPhone })
    const outcome = client.sendCommand(GARAGE, OPEN, { confirmed: true, label: 'Garage' })
    await expect(outcome).resolves.toEqual({ ok: true })
    expect(phone.asked).toEqual([
      {
        request: { request_id: 'c-test-1', target: GARAGE, command: OPEN, confirmed: true },
        label: 'Garage',
      },
    ])
    expect(sockets.sent).toEqual([])
    expect(failures).toEqual([])
  })

  it('reports what the home answered to the app', async () => {
    const phone = phoneAnswering({
      outcome: 'sent',
      result: { request_id: 'c-test-1', ok: false, error: { code: 'rejected', reason: 'not_allowed' } },
    })
    const { client } = setup({ confirmWithPhone: phone.confirmWithPhone })
    await expect(client.sendCommand(GARAGE, OPEN, { confirmed: true })).resolves.toMatchObject({
      ok: false,
      reason: 'rejected',
      rejectReason: 'not_allowed',
    })
  })

  it('sends nothing at all when the phone did not confirm, and says why', async () => {
    for (const refusal of ['not_set_up', 'no_screen_lock', 'locked_out', 'not_recognised', 'cannot_check'] as const) {
      const phone = phoneAnswering({ outcome: refusal })
      const { sockets, client, failures, store } = setup({ confirmWithPhone: phone.confirmWithPhone })
      const outcome = await client.sendCommand(GARAGE, OPEN, { confirmed: true, label: 'Garage' })
      expect(outcome).toMatchObject({ ok: false, reason: 'not_confirmed', phoneRefusal: refusal })
      expect(sockets.sent).toEqual([])
      expect(selectEndpointView(store.getState(), GARAGE)?.pending).toBe(false)
      expect(failures).toHaveLength(1)
    }
  })

  it('says nothing when the person cancelled', async () => {
    const phone = phoneAnswering({ outcome: 'cancelled' })
    const { sockets, client, failures } = setup({ confirmWithPhone: phone.confirmWithPhone })
    await expect(client.sendCommand(GARAGE, OPEN, { confirmed: true })).resolves.toMatchObject({
      ok: false,
      phoneRefusal: 'cancelled',
    })
    expect(sockets.sent).toEqual([])
    expect(failures).toEqual([])
  })

  it('fails closed when the app does not answer', async () => {
    const { sockets, client } = setup({ confirmWithPhone: () => Promise.reject(new Error('gone')) })
    await expect(client.sendCommand(GARAGE, OPEN, { confirmed: true })).resolves.toMatchObject({
      ok: false,
      reason: 'not_confirmed',
      phoneRefusal: 'cannot_check',
    })
    expect(sockets.sent).toEqual([])
  })

  it('says the home could not be reached when the app could not send it', async () => {
    const phone = phoneAnswering({ outcome: 'not_sent' })
    const { sockets, client } = setup({ confirmWithPhone: phone.confirmWithPhone })
    await expect(client.sendCommand(GARAGE, OPEN, { confirmed: true })).resolves.toMatchObject({
      ok: false,
      reason: 'not_connected',
    })
    expect(sockets.sent).toEqual([])
  })

  it('waits for the device when the app sent it but its answer was lost', async () => {
    const shown = phoneAnswering({ outcome: 'unanswered' })
    const { sockets, client, failures } = setup({ confirmWithPhone: shown.confirmWithPhone })
    const opened = client.sendCommand(GARAGE, OPEN, { confirmed: true, label: 'Garage' })
    await vi.waitFor(() => {
      expect(shown.asked).toHaveLength(1)
    })
    // The garage shows it opened: that is good enough.
    sockets.receive({ type: 'state', target: GARAGE, capability: 'cover', state: { motion: 'opening', open: false } })
    vi.advanceTimersByTime(COMMAND_TIMEOUT_MS)
    await expect(opened).resolves.toEqual({ ok: true })
    expect(sockets.sent).toEqual([])
    expect(failures).toEqual([])

    const lost = phoneAnswering({ outcome: 'unanswered' })
    const second = setup({ confirmWithPhone: lost.confirmWithPhone })
    const outcome = second.client.sendCommand(GARAGE, OPEN, { confirmed: true, label: 'Garage' })
    await vi.waitFor(() => {
      expect(lost.asked).toHaveLength(1)
    })
    vi.advanceTimersByTime(COMMAND_TIMEOUT_MS)
    await expect(outcome).resolves.toMatchObject({ ok: false, reason: 'no_response' })
  })

  it('says the home needs an update when it does not know the phone’s way yet', async () => {
    const phone = phoneAnswering({ outcome: 'home_too_old' })
    const { client, failures } = setup({ confirmWithPhone: phone.confirmWithPhone })
    await client.sendCommand(GARAGE, OPEN, { confirmed: true, label: 'Garage' })
    expect(failures.map(commandErrorKey)).toEqual(['commandError.homeTooOld'])
  })

  it('confirms on screen, on the WebSocket, where there is no prompt', async () => {
    const phone = phoneAnswering({ outcome: 'unavailable' })
    const { sockets, client } = setup({ confirmWithPhone: phone.confirmWithPhone })
    const outcome = client.sendCommand(GARAGE, OPEN, { confirmed: true })
    await vi.waitFor(() => {
      expect(sockets.sent).toHaveLength(1)
    })
    expect(sockets.sent[0]).toMatchObject({ type: 'command', request_id: 'c-test-1', confirmed: true })
    sockets.receive({ type: 'command_result', request_id: 'c-test-1', ok: true })
    await expect(outcome).resolves.toEqual({ ok: true })
  })

  it('asks once while the prompt is up, and never for everyday commands', async () => {
    const phone = phoneAnswering()
    const { sockets, client } = setup({ confirmWithPhone: phone.confirmWithPhone })
    const first = client.sendCommand(GARAGE, OPEN, { confirmed: true })
    const again = client.sendCommand(GARAGE, OPEN, { confirmed: true })
    void client.sendCommand(FAN_LIGHT, { capability: 'on_off', action: 'on' })
    expect(phone.asked).toHaveLength(1)
    expect(sockets.sent).toEqual([expect.objectContaining({ target: FAN_LIGHT })])
    phone.answer({ outcome: 'sent', result: { request_id: 'c-test-1', ok: true } })
    await expect(first).resolves.toEqual({ ok: true })
    await expect(again).resolves.toEqual({ ok: true })
  })
})
