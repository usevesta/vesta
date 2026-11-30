import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import type { IconName } from '@/lib/icons'
import { cn } from '@/lib/utils'
import { closeLetIn, submitLetInNumber, submitLetInPin, useInvitationsStore } from '@/phones/invitations-store'
import { NumberPad } from '@/phones/NumberPad'
import { PinPad } from '@/phones/PinPad'
import { useSetupStore } from '@/setup/setup-store'

function Outcome({
  icon,
  tone,
  text,
  button,
}: {
  icon: IconName
  tone: 'success' | 'warning' | 'muted'
  text: string
  button: string
}): ReactNode {
  return (
    <div className="flex flex-col items-center gap-5 text-center">
      <span
        className={cn(
          'flex size-16 items-center justify-center rounded-2xl',
          tone === 'success' && 'bg-primary/15 text-primary',
          tone === 'warning' && 'bg-warning/15 text-warning-strong',
          tone === 'muted' && 'bg-muted text-muted-foreground',
        )}
      >
        <Icon name={icon} className="size-8" />
      </span>
      <p className="text-2xl font-semibold text-balance">{text}</p>
      <Button className="h-auto min-h-14 w-full text-lg" onClick={closeLetIn}>
        {button}
      </Button>
    </div>
  )
}

/**
 * Letting in the phone that opened an invitation: the settings PIN, then
 * the number the invited person reads out (3 tries; a wrong PIN is not
 * one). Always mounted with the panel's main screen and with settings, so
 * "Enter the number" works from the banner and from a toast alike.
 */
export function LetInDialog() {
  const { t } = useTranslation()
  const flow = useInvitationsStore((state) => state.letIn)
  const homeName = useSetupStore((state) => state.home?.name ?? null)
  const name = flow?.invitation.name ?? ''
  const asking = flow?.step === 'pin' || flow?.step === 'number'
  const title = flow?.step === 'number' ? t('phones.letIn.numberTitle', { name }) : t('phones.letIn.answeredTitle', { name })

  let content: ReactNode = null
  switch (flow?.step) {
    case 'pin':
      content = (
        <PinPad
          key={flow.mode}
          mode={flow.mode}
          busy={flow.busy}
          problem={flow.problem}
          retryAt={flow.retryAt}
          body={t('phones.letIn.pinBody', { name })}
          onPin={(pin) => {
            void submitLetInPin(pin)
          }}
        />
      )
      break
    case 'number':
      content = (
        <NumberPad
          title={t('phones.letIn.numberTitle', { name })}
          busy={flow.busy}
          problem={
            flow.problem === 'wrong'
              ? t('phones.letIn.wrong', { name })
              : flow.problem === 'failed'
                ? t('phones.pin.failed')
                : null
          }
          onNumber={(number) => {
            void submitLetInNumber(number)
          }}
        />
      )
      break
    case 'pin_unknown':
      content = <Outcome icon="warning" tone="warning" text={t('phones.pinUnknown.title')} button={t('phones.letIn.ok')} />
      break
    case 'pin_on_panel':
      content = <Outcome icon="can_change_settings" tone="muted" text={t('phones.invite.pinOnPanel')} button={t('phones.letIn.ok')} />
      break
    case 'not_let_in':
      content = <Outcome icon="warning" tone="warning" text={t('phones.letIn.notLetIn', { name })} button={t('phones.letIn.ok')} />
      break
    case 'let_in':
      content = (
        <Outcome
          icon="success"
          tone="success"
          text={t('phones.letIn.letIn', { name, home: homeName ?? t('phones.letIn.thisHome') })}
          button={t('phones.invite.done')}
        />
      )
      break
    case 'gone':
      content = <Outcome icon="info" tone="muted" text={t('phones.letIn.gone', { name })} button={t('phones.letIn.ok')} />
      break
    case undefined:
      break
  }

  return (
    <Dialog
      open={flow !== null}
      onOpenChange={(open) => {
        if (!open) closeLetIn()
      }}
    >
      <DialogContent
        showCloseButton={false}
        // As the PIN prompt: never taller than the screen; keys beside the words on a wall tablet in landscape.
        className="flex max-h-[calc(100dvh-2rem)] flex-col gap-6 p-6 sm:max-w-md short-wide:max-w-3xl short-wide:gap-4"
        onOpenAutoFocus={(event) => {
          // The pads take the focus themselves, so typing works at once.
          if (asking) event.preventDefault()
        }}
      >
        <DialogTitle className="sr-only">{title}</DialogTitle>
        <DialogDescription className="sr-only">{t('phones.letIn.answeredBody', { name })}</DialogDescription>
        {asking ? (
          <>
            <div className="-m-1 min-h-0 overflow-y-auto p-1">{content}</div>
            <Button variant="secondary" className="h-auto min-h-14 w-full shrink-0 text-lg" onClick={closeLetIn}>
              {t('common.cancel')}
            </Button>
          </>
        ) : (
          content
        )}
      </DialogContent>
    </Dialog>
  )
}
