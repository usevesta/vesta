import type { CommandFailure, PhoneRefusal } from '@/live/live-client'

/** Translation keys for failed commands. Every one takes `{{name}}` except `notConnected`. */
export type CommandErrorKey =
  | 'widget.commandFailed'
  | 'commandError.unsupported'
  | 'commandError.offline'
  | 'commandError.notAllowed'
  | 'commandError.confirmationRequired'
  | 'commandError.device'
  | 'commandError.notConnected'
  | 'commandError.phoneCancelled'
  | 'commandError.phoneNotSetUp'
  | 'commandError.phoneNoScreenLock'
  | 'commandError.phoneLockedOut'
  | 'commandError.phoneNotRecognised'
  | 'commandError.phoneCannotCheck'
  | 'commandError.homeTooOld'
  | 'ev.hours.saveFailed'

/** Plain-language message for why a command did not happen. */
export function commandErrorKey(
  failure: Pick<CommandFailure, 'reason' | 'rejectReason'> &
    Partial<Pick<CommandFailure, 'command' | 'phoneRefusal'>>,
): CommandErrorKey {
  // Saving a charger's hours goes through the internet: say so.
  const savingHours =
    failure.command?.capability === 'ev_charger' && failure.command.action === 'set_charging_schedule'
  if (savingHours && ['device', 'timeout', 'no_response'].includes(failure.reason)) return 'ev.hours.saveFailed'
  switch (failure.reason) {
    case 'unsupported':
      return 'commandError.unsupported'
    case 'offline':
      return 'commandError.offline'
    case 'timeout':
    case 'no_response':
      return 'widget.commandFailed'
    case 'rejected':
      return failure.rejectReason === 'confirmation_required'
        ? 'commandError.confirmationRequired'
        : 'commandError.notAllowed'
    case 'device':
      return 'commandError.device'
    case 'not_connected':
      return 'commandError.notConnected'
    case 'not_confirmed':
      return phoneRefusalKey(failure.phoneRefusal)
  }
}

/** Why the phone's own check sent nothing, in plain words. */
function phoneRefusalKey(refusal: PhoneRefusal | undefined): CommandErrorKey {
  switch (refusal) {
    case 'cancelled':
      return 'commandError.phoneCancelled'
    case 'not_set_up':
      return 'commandError.phoneNotSetUp'
    case 'no_screen_lock':
      return 'commandError.phoneNoScreenLock'
    case 'locked_out':
      return 'commandError.phoneLockedOut'
    case 'not_recognised':
      return 'commandError.phoneNotRecognised'
    case 'home_too_old':
      return 'commandError.homeTooOld'
    case 'cannot_check':
    case undefined:
      return 'commandError.phoneCannotCheck'
  }
}
