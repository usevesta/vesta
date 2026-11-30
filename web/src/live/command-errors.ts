import type { RejectReason } from '@/api/generated'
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
  | 'commandError.atHomeOnly'
  | 'commandError.phonePromptRequired'
  | 'commandError.phoneNotTied'
  | 'commandError.phoneChanged'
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
      return rejectedKey(failure.rejectReason)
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
    case 'not_tied':
      return 'commandError.phoneNotTied'
    case 'changed':
      return 'commandError.phoneChanged'
    case 'not_allowed':
      return 'commandError.notAllowed'
    case 'cannot_check':
    case undefined:
      return 'commandError.phoneCannotCheck'
  }
}

/** Why the home refused a command, in plain words. */
function rejectedKey(reason: RejectReason | undefined): CommandErrorKey {
  switch (reason) {
    case 'confirmation_required':
      return 'commandError.confirmationRequired'
    case 'at_home_only':
      return 'commandError.atHomeOnly'
    case 'phone_prompt_required':
      return 'commandError.phonePromptRequired'
    case 'not_allowed':
    case undefined:
      return 'commandError.notAllowed'
  }
}
