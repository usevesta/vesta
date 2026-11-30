/**
 * Invitations where the household sees them: "Invite someone who isn't
 * here" under "Add a phone", the phone that opened one waiting to be let
 * in, and the open ones with "Cancel the invitation".
 */
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import type { Invitation } from '@/api/generated'
import { BusyIcon } from '@/components/BusyIcon'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { useNow } from '@/lib/use-now'
import { formatWhen } from '@/phones/format'
import {
  answeredInvitations,
  cancelInvitation,
  openInvitations,
  openInviteFlow,
  refuseInvitation,
  startLetIn,
  useInvitationsStore,
} from '@/phones/invitations-store'

/** "Invite someone who isn't here", only where the home offers invitations. */
export function InviteChoice() {
  const { t } = useTranslation()
  const offered = useInvitationsStore((state) => state.offered)
  if (offered !== true) return null
  return (
    <Button
      variant="secondary"
      className="h-auto min-h-16 w-full justify-start gap-4 px-5 py-3 text-left whitespace-normal"
      onClick={() => {
        void openInviteFlow()
      }}
    >
      <Icon name="invite" className="size-6 shrink-0" />
      <span className="flex flex-col gap-0.5">
        <span className="text-xl font-medium">{t('phones.invite.choice')}</span>
        <span className="text-base font-normal text-muted-foreground">{t('phones.invite.choiceHint')}</span>
      </span>
    </Button>
  )
}

/**
 * "A phone opened Sam's invitation": call Sam, then "Enter the number", or
 * "Don't let in" (no PIN: it only takes access away). Never says who
 * answered: the home cannot know.
 */
export function AnsweredInvitation({ invitation }: { invitation: Pick<Invitation, 'id' | 'name'> }) {
  const { t } = useTranslation()
  const [busy, setBusy] = useState(false)
  const { name } = invitation

  const refuse = () => {
    setBusy(true)
    void refuseInvitation(invitation).then((result) => {
      setBusy(false)
      if (result === 'done') toast(t('phones.letIn.notLetIn', { name }))
      else if (result === 'gone') toast(t('phones.letIn.gone', { name }))
      else toast.error(t('phones.letIn.refuseFailed'))
    })
  }

  return (
    <div className="flex flex-col gap-4 rounded-2xl border border-warning/50 bg-warning/10 p-4 text-card-foreground">
      <div className="flex items-start gap-4">
        <span className="flex size-12 shrink-0 items-center justify-center rounded-xl bg-warning/15 text-warning-strong">
          <Icon name="phone" className="size-6" />
        </span>
        <div className="flex min-w-0 flex-1 flex-col gap-1">
          <p className="text-lg leading-snug font-semibold text-balance">{t('phones.letIn.answeredTitle', { name })}</p>
          <p className="text-base text-pretty text-muted-foreground">{t('phones.letIn.answeredBody', { name })}</p>
        </div>
      </div>
      <div className="flex flex-col gap-3 sm:flex-row">
        <Button
          className="h-auto min-h-14 flex-1 gap-2 text-lg"
          disabled={busy}
          onClick={() => {
            startLetIn({ id: invitation.id, name })
          }}
        >
          <Icon name="check" className="size-5" />
          {t('phones.letIn.enterNumber')}
        </Button>
        <Button
          variant="secondary"
          className="h-auto min-h-14 flex-1 gap-2 text-lg aria-busy:opacity-100"
          disabled={busy}
          aria-busy={busy || undefined}
          onClick={refuse}
        >
          <BusyIcon busy={busy} name="close" className="size-5" />
          {t('phones.letIn.refuse')}
        </Button>
      </div>
    </div>
  )
}

function OpenInvitation({ invitation }: { invitation: Invitation }) {
  const { t, i18n } = useTranslation()
  const now = useNow('minute')
  const [busy, setBusy] = useState(false)
  const { name } = invitation

  const cancel = () => {
    setBusy(true)
    void cancelInvitation(invitation).then((done) => {
      setBusy(false)
      if (done) toast.success(t('phones.invite.cancelled', { name }))
      else toast.error(t('phones.invite.cancelFailed'))
    })
  }

  return (
    <li className="flex flex-wrap items-center gap-3 rounded-xl border border-dashed border-border p-3">
      <span className="flex size-12 shrink-0 items-center justify-center rounded-xl bg-muted text-muted-foreground">
        <Icon name="invite" className="size-6" />
      </span>
      <span className="min-w-40 flex-1 text-lg leading-snug font-medium text-pretty">
        {t('phones.invite.listed', { name, when: formatWhen(new Date(invitation.ends_at), now, i18n.language) })}
      </span>
      <Button
        variant="secondary"
        className="h-auto min-h-14 gap-2 px-4 text-base aria-busy:opacity-100 max-sm:w-full"
        aria-label={t('phones.invite.cancelLabel', { name })}
        disabled={busy}
        aria-busy={busy || undefined}
        onClick={cancel}
      >
        <BusyIcon busy={busy} name="close" className="size-5" />
        {t('phones.invite.cancel')}
      </Button>
    </li>
  )
}

/** In "Phones": the phones waiting to be let in, then the invitations nobody has opened yet. */
export function InvitationsList() {
  const invitations = useInvitationsStore((state) => state.invitations)
  const answered = answeredInvitations(invitations)
  const open = openInvitations(invitations)
  if (answered.length === 0 && open.length === 0) return null
  return (
    <div className="flex flex-col gap-2">
      {answered.map((invitation) => (
        <AnsweredInvitation key={invitation.id} invitation={invitation} />
      ))}
      {open.length > 0 && (
        <ul className="flex flex-col gap-2">
          {open.map((invitation) => (
            <OpenInvitation key={invitation.id} invitation={invitation} />
          ))}
        </ul>
      )}
    </div>
  )
}
