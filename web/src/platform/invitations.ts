/**
 * Invitations on a phone (`docs/architecture/invitations.md`, section 1,
 * "The invited person"; the shell's side is
 * `apps/tauri/src-tauri/src/phone/invite.rs`): the calls the invitation's
 * screens make. Where each invitation stands is in the phone's view
 * (`PhoneState.invitations`), which the shell updates as it goes.
 *
 * The link and its secret stay in Rust: a link the system opens never
 * reaches the page, and one the person pastes ("I have an invitation") is
 * handed straight to the shell, which only reads it. Nothing is sent
 * anywhere before "Open". Types are generated from Rust.
 */
import type { Arrival } from '@/api/generated/phone-shell'
import type { Invoke } from '@/platform/platform'

export interface InvitationsPlatform {
  /** "I have an invitation": what the person pasted. Only read; keep nothing. */
  paste: (link: string) => Promise<Arrival>
  /** "Open" (or again after it could not reach the home). False: not done (gone, or busy). */
  open: (id: string) => Promise<boolean>
  /** "Join" (or again after it could not reach the home or keep the answer). */
  join: (id: string) => Promise<boolean>
  /** "Not now", or the screen showed how it ended. A waiting answer is not dismissed. */
  dismiss: (id: string) => Promise<boolean>
}

/**
 * The shell's answer to `phone_invitation_paste`, read strictly: anything
 * this page does not know is `not_vesta` (nothing arrived).
 */
export function decodeArrival(value: unknown): Arrival {
  if (typeof value !== 'object' || value === null) return { result: 'not_vesta' }
  const record = value as Record<string, unknown>
  switch (record.result) {
    case 'arrived':
      return typeof record.id === 'string' && record.id !== '' ? { result: 'arrived', id: record.id } : { result: 'not_vesta' }
    case 'damaged':
    case 'outdated':
    case 'code':
    case 'not_vesta':
      return { result: record.result }
    default:
      return { result: 'not_vesta' }
  }
}

async function succeeds(invoke: Invoke, command: string, args: Record<string, unknown>): Promise<boolean> {
  try {
    await invoke<null>(command, args)
    return true
  } catch {
    return false
  }
}

/** The shell's invitation commands. */
export function shellInvitations(invoke: Invoke): InvitationsPlatform {
  return {
    paste: async (link) => {
      try {
        return decodeArrival(await invoke<unknown>('phone_invitation_paste', { link }))
      } catch {
        return { result: 'not_vesta' }
      }
    },
    open: (id) => succeeds(invoke, 'phone_invitation_open', { id }),
    join: (id) => succeeds(invoke, 'phone_invitation_join', { id }),
    dismiss: (id) => succeeds(invoke, 'phone_invitation_dismiss', { id }),
  }
}
