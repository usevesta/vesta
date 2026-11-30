import { useId, useState, type SubmitEvent } from 'react'
import { useTranslation } from 'react-i18next'

import type { InvitationMade } from '@/api/generated'
import { BusyIcon } from '@/components/BusyIcon'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { canShare, copyText, shareText } from '@/lib/share'
import { useNow } from '@/lib/use-now'
import { BigChoice, FullScreenFlow, Message } from '@/phones/FlowParts'
import { formatWhen } from '@/phones/format'
import {
  chooseInvitee,
  closeInviteFlow,
  inviteBack,
  submitInvitePin,
  useInvitationsStore,
  type InviteDraft,
  type InviteFlow as Flow,
} from '@/phones/invitations-store'
import { GUEST_STAYS, guestUntil, MAX_PHONE_NAME_CHARS, type GuestStay } from '@/phones/logic'
import { PinPad } from '@/phones/PinPad'

/** "Who is it for?": a name, someone who lives here or a guest (until when). Never someone who can change settings. */
function WhoStep({ draft, failed }: { draft: InviteDraft; failed: boolean }) {
  const { t, i18n } = useTranslation()
  const now = useNow('minute')
  const nameId = useId()
  const [name, setName] = useState(draft.name)
  const [role, setRole] = useState<InviteDraft['role']>(draft.role)
  const [stay, setStay] = useState<GuestStay>(draft.stay)
  const ready = name.trim() !== ''

  const next = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (ready) chooseInvitee({ name, role, stay })
  }

  return (
    <form onSubmit={next} className="mx-auto flex w-full max-w-3xl flex-col gap-6 short-wide:gap-4">
      <h3 data-step-heading tabIndex={-1} className="text-center text-3xl font-semibold outline-none short-wide:text-2xl">
        {t('phones.who.title')}
      </h3>

      <div className="flex flex-col gap-2">
        <label htmlFor={nameId} className="text-xl font-medium">
          {t('phones.invite.name')}
        </label>
        <Input
          id={nameId}
          value={name}
          maxLength={MAX_PHONE_NAME_CHARS}
          autoComplete="off"
          placeholder={t('phones.invite.namePlaceholder')}
          className="h-auto min-h-14 px-4 text-lg md:text-lg"
          onChange={(event) => {
            setName(event.target.value)
          }}
        />
      </div>

      <div role="group" aria-label={t('phones.who.title')} className="flex flex-col gap-3 md:flex-row">
        <BigChoice
          icon="household"
          title={t('phones.who.member')}
          hint={t('phones.who.memberHint')}
          selected={role === 'member'}
          onSelect={() => {
            setRole('member')
          }}
        />
        <BigChoice
          icon="guest"
          title={t('phones.who.guest')}
          hint={t('phones.who.guestHint')}
          selected={role === 'guest'}
          onSelect={() => {
            setRole('guest')
          }}
        />
      </div>

      {role === 'guest' && (
        <div className="flex flex-col gap-2">
          <h4 className="text-base font-medium text-muted-foreground">{t('phones.who.stayTitle')}</h4>
          <div role="group" aria-label={t('phones.who.stayTitle')} className="flex flex-col gap-3 sm:flex-row">
            {GUEST_STAYS.map((option) => (
              <Button
                key={option}
                type="button"
                variant={option === stay ? 'default' : 'secondary'}
                aria-pressed={option === stay}
                className="h-auto min-h-20 flex-1 flex-col gap-1 px-4 py-3 whitespace-normal"
                onClick={() => {
                  setStay(option)
                }}
              >
                <span className="text-xl font-semibold">{t(`phones.who.stay.${option}`)}</span>
                <span className="text-sm font-normal opacity-80">
                  {t('phones.who.until', { when: formatWhen(guestUntil(option, now), now, i18n.language) })}
                </span>
              </Button>
            ))}
          </div>
        </div>
      )}

      {/* No admins by invitation (the owner's decision 3). */}
      <p className="flex items-start gap-3 text-base text-pretty text-muted-foreground">
        <Icon name="can_change_settings" className="mt-0.5 size-5 shrink-0" />
        {t('phones.invite.noAdmin')}
      </p>

      <p role="alert" className="min-h-6 text-center text-base font-medium text-destructive">
        {failed ? t('phones.invite.failed') : null}
      </p>

      <Button type="submit" className="mx-auto h-auto min-h-16 w-full max-w-md text-xl" disabled={!ready}>
        {t('phones.who.next')}
      </Button>
    </form>
  )
}

/** "Send the invitation to Sam": the share sheet where there is one, and "Copy" everywhere. */
function SendStep({ made }: { made: InvitationMade }) {
  const { t, i18n } = useTranslation()
  const now = useNow('minute')
  const { name, ends_at: endsAt } = made.invitation
  const when = formatWhen(new Date(endsAt), now, i18n.language)
  // The message names neither the home nor the person (invitations.md, section 2).
  const message = `${t('phones.invite.message', { when })}\n${made.link}`
  const [copied, setCopied] = useState<'copied' | 'failed' | null>(null)
  const [sharing, setSharing] = useState(false)
  const shareable = canShare()

  const send = () => {
    setSharing(true)
    void shareText(message).then(async (outcome) => {
      // No share sheet after all: copy it instead.
      if (outcome === 'failed') setCopied((await copyText(message)) ? 'copied' : 'failed')
      setSharing(false)
    })
  }

  const copy = () => {
    void copyText(message).then((done) => {
      setCopied(done ? 'copied' : 'failed')
    })
  }

  return (
    <Message
      icon="invite"
      tone="success"
      title={t('phones.invite.sendTitle', { name })}
      body={t('phones.invite.sendBody', { when })}
    >
      <div className="flex w-full flex-col gap-3 sm:flex-row">
        {shareable && (
          <Button
            className="h-auto min-h-16 flex-1 gap-2 text-xl aria-busy:opacity-100"
            disabled={sharing}
            aria-busy={sharing || undefined}
            onClick={send}
          >
            <BusyIcon busy={sharing} name="share" className="size-6" />
            {t('phones.invite.send')}
          </Button>
        )}
        <Button variant={shareable ? 'secondary' : 'default'} className="h-auto min-h-16 flex-1 gap-2 text-xl" onClick={copy}>
          <Icon name="copy" className="size-6" />
          {t('phones.invite.copy')}
        </Button>
      </div>
      <p role="status" className="min-h-7 text-base font-medium text-pretty">
        {copied === 'copied' && t('phones.invite.copied', { name })}
        {copied === 'failed' && t('phones.invite.copyFailed')}
      </p>
      {copied === 'failed' && (
        <textarea
          readOnly
          aria-label={t('phones.invite.messageLabel')}
          value={message}
          rows={4}
          className="w-full rounded-xl border border-border bg-card p-3 text-base text-card-foreground"
          onFocus={(event) => {
            event.currentTarget.select()
          }}
        />
      )}
      <Button variant="secondary" className="h-auto min-h-16 w-full max-w-md gap-2 text-xl" onClick={closeInviteFlow}>
        <Icon name="check" className="size-6" />
        {t('phones.invite.done')}
      </Button>
    </Message>
  )
}

function Step({ flow }: { flow: Flow }) {
  const { t } = useTranslation()
  switch (flow.step) {
    case 'loading':
      return (
        <p role="status" className="flex items-center justify-center gap-3 text-xl text-muted-foreground">
          <BusyIcon busy className="size-6" />
          {t('phones.flow.working')}
        </p>
      )
    case 'unavailable':
      return (
        <Message icon="invite" title={t('phones.invite.unavailableTitle')} body={t('phones.flow.unavailableBody')}>
          <Button className="h-auto min-h-16 w-full max-w-md text-xl" onClick={closeInviteFlow}>
            {t('common.close')}
          </Button>
        </Message>
      )
    case 'away_off':
      return (
        <Message icon="invite" title={t('phones.away.title')} body={t('phones.invite.awayOff')}>
          <Button className="h-auto min-h-16 w-full max-w-md text-xl" onClick={closeInviteFlow}>
            {t('phones.letIn.ok')}
          </Button>
        </Message>
      )
    case 'too_many':
      return (
        <Message icon="warning" tone="warning" title={t('phones.invite.tooMany')}>
          <Button className="h-auto min-h-16 w-full max-w-md text-xl" onClick={closeInviteFlow}>
            {t('phones.letIn.ok')}
          </Button>
        </Message>
      )
    case 'who':
      return <WhoStep draft={flow.draft} failed={flow.failed} />
    case 'pin':
      return (
        <PinPad
          key={flow.mode}
          mode={flow.mode}
          busy={flow.busy}
          problem={flow.problem}
          retryAt={flow.retryAt}
          body={t('phones.invite.pinBody')}
          onPin={(pin) => {
            void submitInvitePin(pin)
          }}
        />
      )
    case 'pin_unknown':
      return (
        <Message icon="warning" tone="warning" title={t('phones.pinUnknown.title')}>
          <Button className="h-auto min-h-16 w-full max-w-md text-xl" onClick={inviteBack}>
            {t('phones.pinUnknown.back')}
          </Button>
        </Message>
      )
    case 'pin_on_panel':
      return (
        <Message icon="can_change_settings" title={t('phones.invite.pinOnPanel')}>
          <Button className="h-auto min-h-16 w-full max-w-md text-xl" onClick={closeInviteFlow}>
            {t('phones.letIn.ok')}
          </Button>
        </Message>
      )
    case 'send':
      return <SendStep made={flow.made} />
  }
}

function focusKey(flow: Flow | null): string | null {
  if (flow === null || flow.step === 'loading' || flow.step === 'pin') return null
  return flow.step
}

/**
 * "Invite someone who isn't here" (`docs/architecture/invitations.md`,
 * section 1): who it is for, the settings PIN, then "Send" and "Copy". The
 * same full screen as "Add a phone", and never a code to scan: a code on
 * the panel is for people who are there.
 */
export function InviteFlow() {
  const { t } = useTranslation()
  const flow = useInvitationsStore((state) => state.invite)
  // Not while the PIN is being checked: the invitation may be made all the same.
  const canGoBack = (flow?.step === 'pin' && !flow.busy) || flow?.step === 'pin_unknown'
  return (
    <FullScreenFlow
      open={flow !== null}
      title={t('phones.invite.choice')}
      onClose={closeInviteFlow}
      onBack={canGoBack ? inviteBack : undefined}
      focusKey={focusKey(flow)}
    >
      {flow !== null && <Step flow={flow} />}
    </FullScreenFlow>
  )
}
